//! P5-CLI-07B: a verb that saves its scan only as a bonus (`top`, `tree`,
//! `by-type`, `stale`, `caches`, `summary`, `render`, `view`, `export`,
//! `query`) saves it before its output. Where the index directory has no
//! room or no leave for the save, the verb answers all the same, exit 0,
//! with `index_not_saved` naming the directory and the cause and `scan.id`
//! null; an explicit save (`scan --save`, `rescan`, `import`) still fails
//! `index_write_failed`. A command whose paths are all absolute reads no
//! working directory, so one that was removed stops none of them; a
//! relative path then says what to do. An output that cannot be written
//! says what to run: after a saved scan, the verb again on it with `--scan`
//! and `-o FILE`. An empty `index_dir` in the configuration is refused.
//!
//! The index directory with no leave is one of mode 0500, which root writes
//! all the same: those checks skip as root.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::Duration;

use duscope_testkit::TestEnv;
use serde_json::Value;

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A small tree under the test's temporary directory.
fn tree(env: &TestEnv) -> PathBuf {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    fs::create_dir_all(root.join("dir")).unwrap();
    fs::write(root.join("a.bin"), vec![7u8; 3000]).unwrap();
    fs::write(root.join("dir/b.bin"), vec![9u8; 5000]).unwrap();
    root
}

/// An index directory of mode 0500: no `scans` can be made in it.
fn no_leave(env: &TestEnv) -> PathBuf {
    let dir = fs::canonicalize(env.tmp_dir()).unwrap().join("no-leave");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o500)).unwrap();
    dir
}

fn run(env: &TestEnv, dir: &Path, args: &[&str]) -> Output {
    env.cmd()
        .args(args)
        .env("DUSCOPE_INDEX_DIR", dir)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// The one JSON value on `out`'s stdout.
fn value(out: &Output, line: &[&str]) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{line:?}: {e}: {}\n{}",
            text(&out.stdout),
            text(&out.stderr)
        )
    })
}

/// The hint of `index_not_saved` for `verb` and a directory it could not
/// save in.
fn hint(verb: &str) -> String {
    format!(
        "Run duscope {verb} with --index-dir naming a writable directory to save the scan, or \
         with --no-save"
    )
}

/// `envelope`'s `index_not_saved`, once among its warnings: about `dir`,
/// for want of leave, with `verb`'s hint.
fn not_saved_in(envelope: &Value, dir: &Path, verb: &str) {
    let found: Vec<&Value> = envelope["warnings"]
        .as_array()
        .unwrap_or_else(|| panic!("no warnings: {envelope}"))
        .iter()
        .filter(|w| w["code"] == "index_not_saved")
        .collect();
    let [warning] = found[..] else {
        panic!("not one index_not_saved: {envelope}");
    };
    let message = warning["message"].as_str().unwrap();
    let start = format!(
        "the scan was not saved in the index directory {}: ",
        dir.display()
    );
    assert!(message.starts_with(&start), "{message}");
    assert!(message.contains("(os error 13)"), "{message}");
    assert_eq!(warning["hint"], hint(verb), "{envelope}");
    assert!(warning["count"].is_null(), "{envelope}");
}

fn is_root() -> bool {
    duscope_walk::effective_uid() == 0
}

#[test]
fn p5_cli_07b_a_bonus_save_that_finds_no_room_warns_and_answers() {
    let env = TestEnv::new();
    if is_root() {
        return duscope_testkit::skip("root writes a directory of mode 0500");
    }
    let root = tree(&env);
    let root = s(&root);
    let dir = no_leave(&env);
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
        let out = run(&env, &dir, line);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{line:?}\n{}\n{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        let envelope = value(&out, line);
        assert_eq!(envelope["ok"], true, "{line:?}: {envelope}");
        assert!(envelope["scan"]["id"].is_null(), "{line:?}: {envelope}");
        not_saved_in(&envelope, &dir, verb);
    }
    // For people, the warning and its hint on stderr, the rows on stdout.
    let out = run(&env, &dir, &["top", root, "--plain"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).contains("tree/dir"),
        "{}",
        text(&out.stdout)
    );
    let err = text(&out.stderr);
    let warning = format!(
        "warning: the scan was not saved in the index directory {}: ",
        dir.display()
    );
    assert!(err.contains(&warning), "{err}");
    assert!(err.contains(&format!("hint: {}", hint("top"))), "{err}");
    // The verbs that write a file for another program: the file, and the
    // warning on stderr.
    let out = run(&env, &dir, &["render", root, "--format", "svg"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).trim_end().ends_with("</svg>"));
    assert!(
        text(&out.stderr).contains(&warning),
        "{}",
        text(&out.stderr)
    );
    let out = run(&env, &dir, &["export", root, "--format", "ncdu"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).starts_with('['), "{}", text(&out.stdout));
    assert!(
        text(&out.stderr).contains(&warning),
        "{}",
        text(&out.stderr)
    );
    // Nothing was saved, and under --no-save nothing is said of it.
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    let out = run(&env, &dir, &["top", root, "--json", "--no-save"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let envelope = value(&out, &["top", "--no-save"]);
    let codes: Vec<&Value> = envelope["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| &w["code"])
        .collect();
    assert!(
        !codes.contains(&&Value::from("index_not_saved")),
        "{envelope}"
    );
    excluded_beside(&env, &dir);
    saves_asked_for_fail_as_before(&env, &dir, root);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
}

/// A verb's own warnings beside `index_not_saved`: under
/// `--exclude-caches`, more cache directories than an envelope lists add
/// `excluded_truncated`, and the scan is still not saved in `dir`.
fn excluded_beside(env: &TestEnv, dir: &Path) {
    let cached = fs::canonicalize(env.tmp_dir()).unwrap().join("cached");
    for n in 0..25 {
        let cache = cached.join(format!("cache-{n:02}"));
        fs::create_dir_all(&cache).unwrap();
        fs::write(
            cache.join("CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .unwrap();
        fs::write(cache.join("blob"), vec![1u8; 100]).unwrap();
    }
    let cached = s(&cached);
    let sql = "SELECT count(*) AS n FROM files";
    for (verb, line) in [
        ("top", vec!["top", cached, "--exclude-caches", "--json"]),
        (
            "query",
            vec!["query", "--sql", sql, cached, "--exclude-caches", "--json"],
        ),
    ] {
        let out = run(env, dir, &line);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{line:?}: {}",
            text(&out.stderr)
        );
        let envelope = value(&out, &line);
        assert!(envelope["scan"]["id"].is_null(), "{line:?}: {envelope}");
        not_saved_in(&envelope, dir, verb);
        let truncated = envelope["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "excluded_truncated");
        assert!(truncated, "{line:?}: {envelope}");
    }
}

/// The saves asked for (`scan --save`, `rescan`, `import`) into `dir`, an
/// index directory with no leave, fail `index_write_failed` as before.
fn saves_asked_for_fail_as_before(env: &TestEnv, dir: &Path, root: &str) {
    // The output, with the id the scan was to have, then the failure on
    // stderr: exit 1.
    let printed_then_failed = |out: &Output, line: &[&str]| {
        assert_eq!(
            out.status.code(),
            Some(1),
            "{line:?}: {}",
            text(&out.stderr)
        );
        let envelope = value(out, line);
        assert_eq!(envelope["ok"], true, "{envelope}");
        assert!(envelope["scan"]["id"].is_string(), "{envelope}");
        let codes: Vec<&Value> = envelope["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| &w["code"])
            .collect();
        assert!(
            !codes.contains(&&Value::from("index_not_saved")),
            "{envelope}"
        );
        let err = text(&out.stderr);
        assert!(err.contains("duscope: cannot write the index"), "{err}");
        assert!(err.contains("(os error 13)"), "{err}");
    };
    let line = ["scan", root, "--save", "--json"];
    printed_then_failed(&run(env, dir, &line), &line);
    // A rescan of a scan saved in the test's own index directory, and an
    // import of its export, saved where nothing can be.
    let saved = env
        .cmd()
        .args(["scan", root, "--save", "--json"])
        .output()
        .unwrap();
    assert!(saved.status.success(), "{}", text(&saved.stderr));
    let id = value(&saved, &["scan"])["scan"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let index = env.index_dir().join("scans").join(format!("{id}.db"));
    let index = s(&index);
    let line = ["rescan", "--scan", index, "--trust", index, "--json"];
    printed_then_failed(&run(env, dir, &line), &line);
    let export = env.tmp_dir().join("tree.ncdu.json");
    let out = env
        .cmd()
        .args(["export", "--scan", index, "--format", "ncdu", "-o"])
        .arg(&export)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let line = ["import", s(&export), "--json"];
    printed_then_failed(&run(env, dir, &line), &line);
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
}

/// `args`, run by `/bin/sh` from `gone`, a directory it removes first: the
/// command's working directory is then one that no longer exists.
fn from_removed(env: &TestEnv, gone: &Path, args: &[&str]) -> Output {
    fs::create_dir_all(gone).unwrap();
    let bin = env.cmd().get_program().to_owned();
    env.command("/bin/sh")
        .args([
            "-c",
            "cd \"$1\" || exit 97; rmdir \"$1\" || exit 98; shift; exec \"$@\"",
            "sh",
        ])
        .arg(gone)
        .arg(bin)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

#[test]
fn p5_cli_07b_from_a_removed_working_directory_an_absolute_path_answers() {
    let env = TestEnv::new();
    let root = tree(&env);
    let root = s(&root);
    let gone = fs::canonicalize(env.work_dir()).unwrap().join("gone");
    // Two saved scans to read and compare.
    let ids: Vec<String> = (0..2)
        .map(|_| {
            let out = env
                .cmd()
                .args(["scan", root, "--save", "--json"])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", text(&out.stderr));
            value(&out, &["scan"])["scan"]["id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    let answering: Vec<Vec<&str>> = vec![
        vec!["top", root, "--json"],
        vec!["tree", root, "--json", "--no-scan"],
        vec!["summary", root, "--json"],
        vec!["scan", root, "--json"],
        vec!["explain", root, "--json"],
        vec!["scans", "--json"],
        vec!["scans", root, "--json"],
        vec!["diff", &ids[0], &ids[1], "--json"],
        vec![
            "query",
            "--sql",
            "SELECT count(*) AS n FROM files",
            root,
            "--json",
        ],
    ];
    for line in &answering {
        let out = from_removed(&env, &gone, line);
        assert_eq!(
            out.status.code(),
            Some(0),
            "{line:?}\n{}\n{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        assert_eq!(value(&out, line)["ok"], true, "{line:?}");
    }
    // A relative path, no path where the verb reads the working directory,
    // and a relative file of patterns need it: the one failure, which says
    // what to do.
    let needing: Vec<Vec<&str>> = vec![
        vec!["top", "tree", "--json"],
        vec!["top", "--json"],
        vec!["scan", "--json"],
        vec!["explain", "--json"],
        vec!["top", root, "--exclude-from", "patterns", "--json"],
    ];
    for line in &needing {
        let out = from_removed(&env, &gone, line);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{line:?}\n{}\n{}",
            text(&out.stdout),
            text(&out.stderr)
        );
        let envelope = value(&out, line);
        let error = &envelope["error"];
        assert_eq!(error["code"], "io_error", "{line:?}: {envelope}");
        let message = error["message"].as_str().unwrap();
        assert!(
            message.starts_with("cannot read the working directory: "),
            "{line:?}: {message}"
        );
        assert_eq!(
            error["hint"], "cd to an existing directory, or give an absolute path",
            "{line:?}: {envelope}"
        );
        assert_eq!(error["retryable"], false, "{line:?}: {envelope}");
    }
}

#[test]
fn p5_cli_07b_a_failed_output_write_names_the_saved_scan() {
    named_by_its_file_is_run_again();
    let full = Path::new("/dev/full");
    if !full.exists() {
        // Linux's device; macOS has none, and nothing here stands in.
        eprintln!("skipped: no /dev/full on this system");
        return;
    }
    // Each case in an environment of its own, whose index directory holds
    // no scan yet: the verb scans, and saves the scan before its output.
    let fresh = || {
        let env = TestEnv::new();
        let root = s(&tree(&env)).to_owned();
        (env, root)
    };
    // stdout on a full disk: the failure, on stderr once stdout refuses the
    // envelope too, names the scan saved before the output and -o FILE.
    for format in ["--json", "--plain"] {
        let (env, root) = fresh();
        let out = env
            .cmd()
            .args(["top", &root, format])
            .stdout(fs::OpenOptions::new().write(true).open(full).unwrap())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
        let id = saved_id(&env);
        let err = text(&out.stderr);
        assert!(err.contains("cannot write the output: "), "{err}");
        assert!(
            err.contains(&format!("Run duscope top {root} --scan {id} -o FILE")),
            "{err}"
        );
    }
    // -o naming the device: the error envelope, on stdout, says the same.
    let (env, root) = fresh();
    let out = env
        .cmd()
        .args(["top", &root, "--json", "-o", s(full)])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let id = saved_id(&env);
    let envelope = value(&out, &["top", "-o", "/dev/full"]);
    assert_eq!(envelope["error"]["code"], "io_error", "{envelope}");
    let hint = envelope["error"]["hint"].as_str().unwrap();
    assert!(
        hint.starts_with(&format!("Run duscope top {root} --scan {id} -o FILE")),
        "{hint}"
    );
    // A verb that saved nothing, and read no saved scan, is run again.
    let (env, root) = fresh();
    let out = env
        .cmd()
        .args(["top", &root, "--json", "--no-save", "-o", s(full)])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let envelope = value(&out, &["top", "--no-save", "-o", "/dev/full"]);
    let hint = envelope["error"]["hint"].as_str().unwrap();
    assert!(
        hint.starts_with("Run duscope top again with -o FILE"),
        "{hint}"
    );
}

/// A scan read from its file (`--scan FILE --trust FILE`), outside the
/// index directory, so that its id names nothing there: a refused `-o`
/// says to run the command again, which reads the file again, and names no
/// `--scan ID`.
fn named_by_its_file_is_run_again() {
    let env = TestEnv::new();
    let root = s(&tree(&env)).to_owned();
    let out = env
        .cmd()
        .args(["scan", &root, "--save", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let id = saved_id(&env);
    let away = fs::canonicalize(env.tmp_dir()).unwrap().join("away");
    fs::create_dir_all(&away).unwrap();
    let file = away.join(format!("{id}.db"));
    fs::rename(
        env.index_dir().join("scans").join(format!("{id}.db")),
        &file,
    )
    .unwrap();
    let file = s(&file);
    let line = [
        "top", &root, "--json", "--scan", file, "--trust", file, "-o",
    ];
    let out = env.cmd().args(line).arg(&away).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stderr));
    let envelope = value(&out, &line);
    assert_eq!(envelope["error"]["code"], "io_error", "{envelope}");
    let hint = envelope["error"]["hint"].as_str().unwrap();
    assert!(
        hint.starts_with("Run duscope top again with -o FILE"),
        "{hint}"
    );
    assert!(!hint.contains("--scan"), "{hint}");
}

/// The id of the one scan saved in `env`'s index directory.
fn saved_id(env: &TestEnv) -> String {
    let ids: Vec<String> = fs::read_dir(env.index_dir().join("scans"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "db"))
        .map(|p| p.file_stem().unwrap().to_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 1, "{ids:?}");
    ids.into_iter().next().unwrap()
}

#[test]
fn p5_cli_07b_an_empty_index_dir_in_the_configuration_is_refused() {
    let env = TestEnv::new();
    let root = tree(&env);
    let config = env.tmp_dir().join("config.toml");
    fs::write(&config, "[defaults]\nlimit = 5\nindex_dir = \"\"\n").unwrap();
    let out = env
        .cmd()
        .args(["top", s(&root), "--json", "--config", s(&config)])
        .env_remove("DUSCOPE_INDEX_DIR")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    let envelope = value(&out, &["top", "--config"]);
    let error = &envelope["error"];
    assert_eq!(error["code"], "usage", "{envelope}");
    assert_eq!(
        error["message"],
        format!(
            "{}:3: [defaults] index_dir is empty, which names no directory",
            config.display()
        ),
        "{envelope}"
    );
    assert_eq!(
        error["hint"], "Remove index_dir from the configuration file, or give it a directory",
        "{envelope}"
    );
    // --plain: the same, as two lines on stderr, whatever format the file
    // would ask for.
    fs::write(&config, "[defaults]\nformat = \"json\"\nindex_dir = \"\"\n").unwrap();
    let out = env
        .cmd()
        .args(["top", s(&root), "--plain", "--config", s(&config)])
        .env_remove("DUSCOPE_INDEX_DIR")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    assert!(out.stdout.is_empty(), "{}", text(&out.stdout));
    assert_eq!(
        text(&out.stderr),
        format!(
            "duscope: {}:3: [defaults] index_dir is empty, which names no directory\nhint: \
             Remove index_dir from the configuration file, or give it a directory\n",
            config.display()
        )
    );
    // An empty DUSCOPE_INDEX_DIR is unset, as before: the default answers.
    let out = env
        .cmd()
        .args(["top", s(&root), "--json", "--config", "none"])
        .env("DUSCOPE_INDEX_DIR", "")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(value(&out, &["top"])["scan"]["id"].is_string());
}

/// Ctrl-C once `scan --save`'s walk is over and before its save, which
/// follows its output: the envelope's write waits on a stdout the test
/// filled (a socket, which says when it is full), the signal comes there,
/// and the save never starts. Exit 130 with `interrupted` alone, the whole
/// envelope out first, and nothing in the index directory, as for a save
/// stopped once begun.
#[test]
fn p5_cli_07b_scan_save_interrupted_before_its_save_leaves_nothing() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("wide");
    for n in 0..300 {
        let dir = root.join(format!("d{:02}", n / 100));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("file-{n:03}")), b"x").unwrap();
    }
    let (mut reader, writer) = UnixStream::pair().unwrap();
    fill(&writer);
    let mut child = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .args(["--save", "--json", "-v"])
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(writer))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // `-v`'s roll-up line: the walk is over, and the envelope's write waits.
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut said = String::new();
    while !said.contains("roll-up") {
        let mut line = String::new();
        let read = stderr.read_line(&mut line).unwrap();
        assert_ne!(read, 0, "stderr ended before the roll-up: {said}");
        said.push_str(&line);
    }
    thread::sleep(Duration::from_millis(200));
    assert!(
        child.try_wait().unwrap().is_none(),
        "it did not wait: {said}"
    );
    let scans = env.index_dir().join("scans");
    let names = || -> Vec<String> {
        fs::read_dir(&scans).map_or_else(
            |_| Vec::new(),
            |entries| {
                entries
                    .map(|e| e.unwrap().file_name().into_string().unwrap())
                    .collect()
            },
        )
    };
    assert_eq!(names(), Vec::<String>::new(), "the save began");
    let sent = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
    let mut out = Vec::new();
    reader.read_to_end(&mut out).unwrap();
    stderr.read_to_string(&mut said).unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(130), "{said}");
    assert_eq!(said.lines().last(), Some("duscope: interrupted"), "{said}");
    assert_eq!(said.matches("interrupted").count(), 1, "{said}");
    // What the test filled, then the envelope, whole.
    let envelope: Value = serde_json::from_str(text(&out).trim_matches('\n')).unwrap();
    assert_eq!(envelope["ok"], true, "{envelope}");
    assert_eq!(envelope["scan"]["file_count"], 300, "{envelope}");
    let id = envelope["scan"]["id"].as_str().unwrap();
    assert_eq!(names(), Vec::<String>::new(), "{id} left something");
}

/// Fills `stream`, which the process is to write, with empty lines until a
/// write would block: in blocks, then a byte at a time, so that no line of
/// the process fits.
fn fill(stream: &UnixStream) {
    stream.set_nonblocking(true).unwrap();
    let mut writer = stream;
    for block in [&[b'\n'; 4096][..], b"\n"] {
        loop {
            match writer.write(block) {
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(e) => panic!("cannot fill the stream: {e}"),
            }
        }
    }
    stream.set_nonblocking(false).unwrap();
}
