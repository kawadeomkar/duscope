//! P5-SEC-08: what the globs of one tool call may make the server hold and
//! do. A call's own `exclude` and `glob` arguments hold at most 1,024 globs
//! and 64 KiB of glob text together, counted before any is compiled; the
//! configuration's `[excludes]` as many, each glob a bounded regex, and past
//! its limit an error, never a panic; a call's scan runs at most 32
//! workers, each of which keeps the excludes' lazy DFA; no glob nests its
//! braces more than 80 deep, from a shell as in a call; a call stopped at
//! its deadline matches no more globs; and a call's `exclude` and `glob`
//! match no path longer than 4,096 bytes, where its scan's `[excludes]`
//! match at any depth. From a shell nothing is counted, but a pattern the
//! gitignore rules match (one ending in `/`, or an `--ignore-from` line)
//! holds at most 8 `**`, as in a call.

use std::fs;
use std::path::Path;

use duscope_testkit::TestEnv;
use serde_json::{Value, json};

use super::Server;

/// The error code of a reply, or `ok`; and its message.
fn code(reply: &Value) -> String {
    let error = &reply["structuredContent"]["error"];
    let code = error["code"].as_str().unwrap_or("ok");
    format!("{code} {}", error["message"].as_str().unwrap_or(""))
}

/// A root of a few files, its configuration `config.toml` within it, as
/// the recipe's `--roots ~` has it.
fn served(
    env: &TestEnv,
    config: &str,
) -> (std::path::PathBuf, impl Fn(&mut std::process::Command)) {
    let root = env.work_dir().canonicalize().unwrap().join("served");
    for file in ["a/x.rs", "a/y.txt", "b/z.log", "c.md"] {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "x").unwrap();
    }
    let file = root.join(".config/duscope/config.toml");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, config).unwrap();
    let xdg = root.join(".config");
    (root, move |command: &mut std::process::Command| {
        command.env("XDG_CONFIG_HOME", &xdg);
    })
}

/// `count` globs of `len` bytes each, plain words, then `extra` bytes more
/// on the last; none matches a file of the tree.
fn words(count: usize, len: usize, extra: usize) -> Vec<String> {
    let mut words: Vec<String> = (0..count)
        .map(|i| {
            let mut word = format!("w{i}");
            word.push_str(&"q".repeat(len - word.len()));
            word
        })
        .collect();
    if let Some(last) = words.last_mut() {
        last.push_str(&"q".repeat(extra));
    }
    words
}

#[test]
fn p5_sec_08_a_calls_glob_arguments_hold_at_most_64_kib() {
    let env = TestEnv::new();
    let (root, setup) = served(&env, "");
    let mut server = Server::start_in(&env, &root, &[], setup);
    let scanned = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(scanned["isError"], false, "{scanned}");
    // 64 KiB in all: four `exclude` globs and four `glob` globs of 8 KiB.
    let at_bound = (words(4, 8 << 10, 0), words(4, 8 << 10, 0));
    // One byte more: the last `glob` is no glob at all, so the reply that
    // names the budget shows nothing was compiled.
    let mut past = at_bound.clone();
    past.1[3] = format!("[{}", &past.1[3][1..]);
    past.1[3].push('q');
    for tool in ["duscope_top", "duscope_stale", "duscope_by_type"] {
        let reply = server.call(
            tool,
            &json!({"path": root, "exclude": at_bound.0, "glob": at_bound.1}),
        );
        assert!(code(&reply).starts_with("ok"), "{tool}: {reply}");
        let reply = server.call(
            tool,
            &json!({"path": root, "exclude": past.0, "glob": past.1}),
        );
        assert_eq!(
            code(&reply),
            "usage --glob and --exclude hold 65537 bytes of globs together, more than the \
             65536 an MCP tool call compiles",
            "{tool}"
        );
    }
    server.stop();
    // From a shell nothing is counted: the same globs, with the last made a
    // glob again, answer.
    past.1[3].replace_range(..1, "w");
    for verb in ["top", "stale", "by-type"] {
        let mut command = env.cmd();
        command.args([verb, "--json"]);
        for glob in &past.0 {
            command.arg(format!("--exclude={glob}"));
        }
        for glob in &past.1 {
            command.arg(format!("--glob={glob}"));
        }
        let out = command.arg(&root).output().unwrap();
        assert!(out.status.success(), "{verb}: {out:?}");
    }
}

/// `[excludes]` of `patterns`, each a TOML string.
fn excludes(patterns: &[String]) -> String {
    let quoted: Vec<String> = patterns.iter().map(|p| format!("{p:?}")).collect();
    format!("[excludes]\npatterns = [{}]\n", quoted.join(", "))
}

/// Whether a scan of `root` from a shell, with the configuration in
/// `config`, succeeds; and what it wrote, stdout and stderr.
fn shell_scan(env: &TestEnv, config: &Path, root: &Path) -> (bool, String) {
    let out = env
        .cmd()
        .env("XDG_CONFIG_HOME", config)
        .args(["scan", "--json"])
        .arg(root)
        .output()
        .unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

#[test]
fn p5_sec_08_a_configurations_excludes_past_their_bounds_fail_a_scan_and_panic_nothing() {
    let env = TestEnv::new();
    let cases = [
        // Past 64 KiB of glob text, of 1 KiB words: a tool call's scan
        // fails before compiling them, where a shell's compiles them.
        (
            excludes(&words(64, 1 << 10, 1)),
            "the configuration's [excludes] hold more than 65536 bytes of globs",
            None,
        ),
        // One glob of 60,000 `?`, within it, compiles to 4.8 MB: past a
        // tool call's 4 MiB, within a shell's 10 MiB.
        (
            excludes(&["?".repeat(60_000)]),
            "the globs compile to more than 4194304 bytes together",
            None,
        ),
        // 30,000 one-letter globs, past a tool call's 1,024; they compile
        // to 13.6 MB, past a shell's limit too: an error, not a panic.
        (
            excludes(&vec!["x".to_owned(); 30_000]),
            "the configuration's [excludes] hold more than 1024 globs",
            Some("the globs compile to more than 10485760 bytes together"),
        ),
    ];
    for (config, logged, shell) in cases {
        let (root, setup) = served(&env, &config);
        let mut server = Server::start_in(&env, &root, &["--log-level", "debug"], setup);
        let reply = server.call("duscope_scan", &json!({"root": root}));
        assert_eq!(
            code(&reply),
            "usage duscope's configuration file cannot be used",
            "{reply}"
        );
        // The server goes on.
        let reply = server.call("duscope_scans", &json!({}));
        assert!(code(&reply).starts_with("ok"), "{reply}");
        let log = server.stop();
        assert!(log.contains(logged), "{log}");
        let (ok, said) = shell_scan(&env, &root.join(".config"), &root);
        assert!(!said.contains("panicked"), "{said}");
        match shell {
            None => assert!(ok, "{said}"),
            Some(error) => assert!(!ok && said.contains(error), "{said}"),
        }
    }
}

#[test]
fn p5_sec_08_a_calls_scan_runs_at_most_32_workers() {
    let env = TestEnv::new();
    let (root, setup) = served(&env, "[defaults]\nthreads = 200\n");
    let mut server = Server::start_in(&env, &root, &[], setup);
    let reply = server.call("duscope_scan", &json!({"root": root}));
    assert!(code(&reply).starts_with("ok"), "{reply}");
    let workers = reply["structuredContent"]["scan"]["thread_count"]
        .as_u64()
        .unwrap();
    assert!((1..=32).contains(&workers), "{workers} workers");
    server.stop();
    // From a shell the configuration's count is run.
    let out = env
        .cmd()
        .env("XDG_CONFIG_HOME", root.join(".config"))
        .args(["scan", "--json"])
        .arg(&root)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let scan: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(scan["scan"]["thread_count"], 200, "{scan}");
}

/// `{` × `depth`, `a`, `}` × `depth`.
fn nested(depth: usize) -> String {
    format!("{}a{}", "{".repeat(depth), "}".repeat(depth))
}

/// Why a glob nested too deep is refused.
const TOO_DEEP: &str = "the glob nests braces more than 80 deep";

/// A classes table of one directory rule, `key`, and a caches table of one
/// rule named `name`: the configuration that names each, and the table.
fn tables(key: &str, name: &str) -> [(String, &'static str, String); 2] {
    [
        (
            "[classes]\nextra = \"classes.toml\"\n".to_owned(),
            "classes.toml",
            format!("[dir]\n{key:?} = \"media\"\n"),
        ),
        (
            "[caches]\nextra = \"caches.toml\"\n".to_owned(),
            "caches.toml",
            format!("[[rule]]\nname = {name:?}\nmarkers = [\"m\"]\nregenerable_by = \"unknown\"\n"),
        ),
    ]
}

#[test]
fn p5_sec_08_a_glob_nested_thousands_deep_fails_the_call_and_the_server_goes_on() {
    // 7,000 levels in 14,001 bytes, within the budget: globset's parser
    // recursed through them on the call's thread, whose stack overflowed,
    // and the server aborted.
    let deep = nested(7_000);
    let env = TestEnv::new();
    let (root, setup) = served(&env, "");
    let mut server = Server::start_in(&env, &root, &[], setup);
    let scanned = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(scanned["isError"], false, "{scanned}");
    for (tool, arg) in [
        ("duscope_top", "glob"),
        ("duscope_stale", "exclude"),
        ("duscope_by_type", "exclude"),
    ] {
        let reply = server.call(tool, &json!({"path": root, arg: [deep]}));
        let said = code(&reply);
        assert!(
            said.starts_with(&format!("usage --{arg} ")) && said.ends_with(TOO_DEEP),
            "{tool}: {}",
            &said[..said.len().min(200)]
        );
        // The server goes on.
        let reply = server.call("duscope_scans", &json!({}));
        assert!(code(&reply).starts_with("ok"), "{reply}");
    }
    server.stop();
    // The configuration's `[excludes]`, a classes table's key and a caches
    // table's name: the call fails as the configuration does, its log says
    // why, and the server goes on.
    let [classes, caches] = tables(&deep, &deep);
    let cases = [
        (
            (excludes(std::slice::from_ref(&deep)), "", String::new()),
            "duscope_scan",
            "usage duscope's configuration file cannot be used",
        ),
        (
            classes,
            "duscope_by_type",
            "usage the file the configuration's [classes] extra names cannot be used",
        ),
        (
            caches,
            "duscope_caches",
            "usage the file the configuration's [caches] extra names cannot be used",
        ),
    ];
    for ((config, table, text), tool, refused) in cases {
        let env = TestEnv::new();
        let (root, setup) = served(&env, &config);
        if !table.is_empty() {
            fs::write(root.join(".config/duscope").join(table), text).unwrap();
        }
        let mut server = Server::start_in(&env, &root, &["--log-level", "debug"], setup);
        if tool != "duscope_scan" {
            let scanned = server.call("duscope_scan", &json!({"root": root}));
            assert_eq!(scanned["isError"], false, "{scanned}");
        }
        let key = if tool == "duscope_scan" {
            "root"
        } else {
            "path"
        };
        let reply = server.call(tool, &json!({key: root}));
        assert_eq!(code(&reply), refused, "{tool}");
        let reply = server.call("duscope_scans", &json!({}));
        assert!(code(&reply).starts_with("ok"), "{reply}");
        let log = server.stop();
        assert!(log.contains(TOO_DEEP), "{tool}");
    }
}

#[test]
fn p5_sec_08_a_glob_nested_sixty_thousand_deep_exits_2_from_a_shell() {
    // 60,000 levels: a shell's main thread overflowed its stack and aborted.
    let deep = nested(60_000);
    let env = TestEnv::new();
    let list = env.work_dir().join("excludes.txt");
    fs::write(&list, format!("{deep}\n")).unwrap();
    let flag = |name: &str, value: &dyn std::fmt::Display| format!("--{name}={value}");
    let [classes, caches] = tables(&deep, &deep);
    let none = (String::new(), "", String::new());
    let cases = [
        (none.clone(), vec!["top".to_owned(), flag("glob", &deep)]),
        (
            none.clone(),
            vec!["by-type".to_owned(), flag("exclude", &deep)],
        ),
        (
            none.clone(),
            vec!["scan".to_owned(), flag("exclude", &deep)],
        ),
        (
            none,
            vec!["scan".to_owned(), flag("exclude-from", &list.display())],
        ),
        (
            (excludes(std::slice::from_ref(&deep)), "", String::new()),
            vec!["scan".to_owned()],
        ),
        (classes, vec!["by-type".to_owned()]),
        (caches, vec!["caches".to_owned()]),
    ];
    for ((config, table, text), args) in cases {
        let (root, _) = served(&env, &config);
        if !table.is_empty() {
            fs::write(root.join(".config/duscope").join(table), text).unwrap();
        }
        let out = env
            .cmd()
            .env("XDG_CONFIG_HOME", root.join(".config"))
            .args(&args)
            .arg("--json")
            .arg(&root)
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let verb = &args[0];
        assert_eq!(
            out.status.code(),
            Some(2),
            "{verb}: {}",
            &said[said.len().saturating_sub(300)..]
        );
        assert!(said.contains(TOO_DEEP), "{verb}");
    }
}

#[test]
fn p5_sec_08_a_calls_glob_arguments_hold_at_most_1024_globs() {
    let env = TestEnv::new();
    let (root, setup) = served(&env, "");
    let mut server = Server::start_in(&env, &root, &[], setup);
    let scanned = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(scanned["isError"], false, "{scanned}");
    // 1,024 one-letter globs hold about 5 MiB while their sets are parsed;
    // 65,536, within 64 KiB, held over 300 MiB.
    let at_bound = (vec!["*".to_owned(); 512], vec!["*".to_owned(); 512]);
    let mut past = at_bound.clone();
    past.1.push("*".to_owned());
    for tool in ["duscope_top", "duscope_stale", "duscope_by_type"] {
        let reply = server.call(
            tool,
            &json!({"path": root, "exclude": at_bound.0, "glob": at_bound.1}),
        );
        assert!(code(&reply).starts_with("ok"), "{tool}: {reply}");
        let reply = server.call(
            tool,
            &json!({"path": root, "exclude": past.0, "glob": past.1}),
        );
        assert_eq!(
            code(&reply),
            "usage --glob and --exclude hold 1025 globs together, more than the 1024 an MCP \
             tool call compiles",
            "{tool}"
        );
        // One array past the count is refused by its schema, before its
        // strings become arguments: 260,000 one-letter globs, a 1 MiB
        // message, held about 300 MiB as arguments.
        for arg in ["exclude", "glob"] {
            let reply = server.call(tool, &json!({"path": root, arg: vec!["*"; 1025]}));
            let said = code(&reply);
            assert!(
                said.starts_with("usage ") && said.contains("at most 1024 long"),
                "{tool} {arg}: {said}"
            );
        }
    }
    server.stop();
    // The configuration's `[excludes]` likewise, in a call's scan.
    let config = excludes(&vec!["*.x".to_owned(); 1025]);
    let (root, setup) = served(&env, &config);
    let mut server = Server::start_in(&env, &root, &["--log-level", "debug"], setup);
    let reply = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(
        code(&reply),
        "usage duscope's configuration file cannot be used",
        "{reply}"
    );
    let log = server.stop();
    assert!(
        log.contains("the configuration's [excludes] hold more than 1024 globs"),
        "{log}"
    );
    // From a shell nothing is counted: the 1,025 globs of both arguments,
    // and the 1,025 of `[excludes]`.
    for verb in ["top", "stale", "by-type"] {
        let mut command = env.cmd();
        command.args([verb, "--json"]);
        for glob in &past.0 {
            command.arg(format!("--exclude={glob}"));
        }
        for glob in &past.1 {
            command.arg(format!("--glob={glob}"));
        }
        let out = command.arg(&root).output().unwrap();
        assert!(out.status.success(), "{verb}: {out:?}");
    }
    let (ok, said) = shell_scan(&env, &root.join(".config"), &root);
    assert!(ok, "{said}");
}

/// A server on `root` whose calls each run at most 300 ms.
fn hurried(env: &TestEnv, root: &Path, setup: impl Fn(&mut std::process::Command)) -> Server {
    Server::start_in(env, root, &[], |command| {
        setup(command);
        command.env("DUSCOPE_TEST_MCP_DEADLINE_MS", "300");
    })
}

/// Scans `root` on a server without the test deadline, then stops it: the
/// index a [`hurried`] server reads, built where no deadline can stop the
/// scan however slow the host.
fn scanned_unhurried(env: &TestEnv, root: &Path, setup: &impl Fn(&mut std::process::Command)) {
    let mut server = Server::start_in(env, root, &[], setup);
    let scanned = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(scanned["isError"], false, "{scanned}");
    server.stop();
}

/// How long after `tool` is called with `arguments`, and answered
/// `deadline_exceeded`, the server answers the next call: a verb that goes
/// on matching globs after its call is answered keeps every later call
/// waiting. A verb that reads a saved scan answers `scan_not_found` at once
/// where there is none, so `deadline_exceeded` also shows it read one.
fn next_call_after(server: &mut Server, tool: &str, arguments: &Value) -> std::time::Duration {
    let started = std::time::Instant::now();
    let reply = server.call(tool, arguments);
    assert!(
        code(&reply).starts_with("deadline_exceeded"),
        "{tool}: {}",
        code(&reply)
    );
    let reply = server.call("duscope_scans", &json!({}));
    assert!(code(&reply).starts_with("ok"), "{reply}");
    started.elapsed()
}

/// The glob of a set that has no lazy DFA in a call, 34 KB: matched by the
/// `PikeVM` alone, it takes about 0.3 s for each KiB of path from a release
/// build, twenty times that from a debug one.
fn slow() -> String {
    format!("{}z", "*".repeat(34_000))
}

/// `count` files of `name_len`-byte names in `dir`, below `root`.
fn wide(root: &Path, dir: &str, count: usize, name_len: usize) {
    let dir = root.join(dir);
    fs::create_dir_all(&dir).unwrap();
    for i in 0..count {
        let name = format!("{i:03}{}", "f".repeat(name_len - 3));
        fs::write(dir.join(name), "x").unwrap();
    }
}

#[test]
fn p5_sec_08_a_call_past_its_deadline_stops_matching_its_globs() {
    // `exclude` is matched against each path and each directory above it:
    // over a chain of 16 directories the verb went on for tens of seconds
    // past its deadline, and the next call waited. `glob` is matched
    // against each path: over 60 files likewise.
    let env = TestEnv::new();
    let (root, setup) = served(&env, "");
    let mut dir = root.join("chain");
    for depth in 1..=16 {
        dir.push(format!("d{depth:02}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("f.rs"), "x").unwrap();
    }
    wide(&root, "wide", 60, 60);
    scanned_unhurried(&env, &root, &setup);
    let mut server = hurried(&env, &root, setup);
    for (arg, under) in [("exclude", "chain"), ("glob", "wide")] {
        let path = root.join(under);
        let waited = next_call_after(
            &mut server,
            "duscope_by_type",
            &json!({"path": path, arg: [slow()]}),
        );
        assert!(
            waited < std::time::Duration::from_secs(5),
            "{arg}: {waited:?}"
        );
    }
    server.stop();
}

#[test]
fn p5_sec_08_a_call_past_its_deadline_stops_matching_its_tables() {
    // A classes table of 340 directory rules of 101 bytes each, and a
    // caches table of 340 names, within their caps: each table's set has no
    // lazy DFA in a call, so each directory's name took the PikeVM tens of
    // ms, hundreds from a debug build; over 40 directories of 200-byte
    // names the verb went on for tens of seconds past its deadline, and the
    // next call waited.
    let globs: Vec<String> = (0..340)
        .map(|i| format!("{}z{i}", "*".repeat(98)))
        .collect();
    let classes: Vec<String> = globs.iter().map(|g| format!("{g:?} = \"media\"")).collect();
    let caches: Vec<String> = globs
        .iter()
        .map(|g| format!("[[rule]]\nname = {g:?}\nmarkers = [\"m\"]\nregenerable_by = \"unknown\""))
        .collect();
    for (table, tool) in [("classes", "duscope_by_type"), ("caches", "duscope_caches")] {
        let env = TestEnv::new();
        let config = format!("[{table}]\nextra = \"{table}.toml\"\n");
        let (root, setup) = served(&env, &config);
        let body = if table == "classes" {
            format!("[dir]\n{}\n", classes.join("\n"))
        } else {
            format!("{}\n", caches.join("\n"))
        };
        fs::write(root.join(format!(".config/duscope/{table}.toml")), body).unwrap();
        for i in 0..40 {
            let dir = root.join("long").join(format!("{i:03}{}", "d".repeat(197)));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("f"), "x").unwrap();
        }
        scanned_unhurried(&env, &root, &setup);
        let mut server = hurried(&env, &root, setup);
        let arguments = if tool == "duscope_caches" {
            json!({"path": root, "min_size": "0"})
        } else {
            json!({"path": root})
        };
        let waited = next_call_after(&mut server, tool, &arguments);
        assert!(
            waited < std::time::Duration::from_secs(8),
            "{tool}: {waited:?}"
        );
        server.stop();
    }
}

#[test]
fn p5_sec_08_a_scan_past_its_deadline_stops_matching_its_excludes() {
    // The configuration's `[excludes]` are matched against each entry a
    // call's scan reads, and the walk asked whether to stop only between
    // directories: over one directory of 60 entries the walk went on for
    // tens of seconds past its deadline, and the next call waited.
    let env = TestEnv::new();
    let config = excludes(&[slow()]);
    let (root, setup) = served(&env, &config);
    wide(&root, "wide", 60, 60);
    let mut server = hurried(&env, &root, setup);
    let waited = next_call_after(&mut server, "duscope_scan", &json!({"root": root}));
    assert!(waited < std::time::Duration::from_secs(5), "{waited:?}");
    server.stop();
}

/// A chain of `depth` directories named `name` in `top`, `top/a/name/...`,
/// with `files` at its bottom: longer than macOS's `PATH_MAX` at 25 levels
/// of 200 bytes. Built from the bottom up, and taken down from the top when
/// dropped, a level at a time, so that no path either names is long: a
/// test cannot change the working directory its threads share, and a chain
/// left in a temporary directory breaks Time Machine.
struct Chain {
    top: std::path::PathBuf,
    name: String,
    depth: usize,
}

impl Chain {
    fn new(top: &Path, depth: usize, name: &str, files: &[&str]) -> Chain {
        let (a, b) = (top.join("a"), top.join("b"));
        fs::create_dir_all(&a).unwrap();
        for file in files {
            fs::write(a.join(file), "x").unwrap();
        }
        let mut chain = Chain {
            top: top.to_owned(),
            name: name.to_owned(),
            depth: 0,
        };
        for _ in 0..depth {
            fs::create_dir(&b).unwrap();
            fs::rename(&a, b.join(name)).unwrap();
            fs::rename(&b, &a).unwrap();
            chain.depth += 1;
        }
        chain
    }

    /// The chain's top directory, `top/a`.
    fn path(&self) -> std::path::PathBuf {
        self.top.join("a")
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        let (a, b) = (self.top.join("a"), self.top.join("b"));
        for _ in 0..self.depth {
            if fs::rename(a.join(&self.name), &b).is_err()
                || fs::remove_dir(&a).is_err()
                || fs::rename(&b, &a).is_err()
            {
                return;
            }
        }
        let _ = fs::remove_dir_all(&a);
    }
}

#[test]
fn p5_sec_08_a_stopped_call_finishes_no_match_longer_than_a_path_it_may_name() {
    // `exclude` is matched against a row's whole path before the directories
    // above it, and a stopped call finishes the match in progress: one match
    // over a chain of 25 directories of 200-byte names (5 KB) took about
    // 1.3 s from a release build and tens of seconds from a debug one past
    // the deadline, and a call's scan records chains of megabytes. In a call
    // no glob matches a path longer than 4,096 bytes.
    let env = TestEnv::new();
    let (root, setup) = served(&env, "");
    let chain = Chain::new(&root.join("chain"), 25, &"d".repeat(200), &["f.rs"]);
    scanned_unhurried(&env, &root, &setup);
    let mut server = hurried(&env, &root, setup);
    let waited = next_call_after(
        &mut server,
        "duscope_by_type",
        &json!({"path": chain.path(), "exclude": [slow()]}),
    );
    assert!(waited < std::time::Duration::from_secs(8), "{waited:?}");
    server.stop();
}

#[test]
fn p5_sec_08_a_calls_scan_leaves_out_what_its_excludes_match_at_any_depth() {
    // A call's `exclude` and `glob` match no path longer than 4,096 bytes;
    // its scan's `[excludes]` match every path, as a shell's do, so that the
    // scan a call saves is the one a shell would. The walk matches each
    // directory on its way down, which bounds what it matches after a stop.
    let env = TestEnv::new();
    let config = excludes(&["?ecret.txt".to_owned()]);
    let (root, setup) = served(&env, &config);
    let chain = Chain::new(
        &root.join("chain"),
        25,
        &"d".repeat(200),
        &["secret.txt", "public.txt"],
    );
    let mut server = Server::start_in(&env, &root, &[], setup);
    let scanned = server.call("duscope_scan", &json!({"root": chain.path()}));
    assert_eq!(scanned["isError"], false, "{scanned}");
    let counted = |scan: &Value| (scan["file_count"].clone(), scan["dir_count"].clone());
    assert_eq!(
        counted(&scanned["structuredContent"]["scan"]),
        (json!(1), json!(26)),
        "{scanned}"
    );
    server.stop();
    let out = env
        .cmd()
        .env("XDG_CONFIG_HOME", root.join(".config"))
        .args(["scan", "--json"])
        .arg(chain.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let shell: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(counted(&shell["scan"]), (json!(1), json!(26)), "{shell}");
}

/// A shell's `scan --json` of the served tree with `config` and `args`: its
/// exit code, its file count, and what it said (the error's message, then
/// stderr).
fn scan_counting(
    env: &TestEnv,
    config: &str,
    args: &[String],
) -> (Option<i32>, Option<u64>, String) {
    let (root, setup) = served(env, config);
    let mut command = env.cmd();
    setup(&mut command);
    let out = command
        .arg("scan")
        .args(args)
        .arg("--json")
        .arg(&root)
        .output()
        .unwrap();
    let reply: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let said = format!(
        "{} {}",
        reply["error"]["message"].as_str().unwrap_or_default(),
        String::from_utf8_lossy(&out.stderr)
    );
    (
        out.status.code(),
        reply["scan"]["file_count"].as_u64(),
        said,
    )
}

/// A shell's `rescan --json` of the served tree: its exit code and reply.
fn rescan_served(env: &TestEnv) -> (Option<i32>, Value) {
    let (root, setup) = served(env, "");
    let mut command = env.cmd();
    setup(&mut command);
    let out = command
        .args(["rescan", "--json"])
        .arg(&root)
        .output()
        .unwrap();
    (
        out.status.code(),
        serde_json::from_slice(&out.stdout).unwrap_or_default(),
    )
}

#[test]
fn p5_sec_08_an_ignore_pattern_past_8_star_stars_exits_2_from_a_shell() {
    // A pattern ending in `/`, and each `--ignore-from` line, is matched by
    // gix-glob's wildmatch, which may double its work with each `**`: one
    // of 34 over 64 levels had not ended minutes later. Past 8 such a
    // pattern is refused, from a shell as in a call; at 8 it leaves out
    // what it matches. An unanchored pattern is matched below a `**/` of
    // its own, which counts.
    let env = TestEnv::new();
    let stars = |count: usize| "**/".repeat(count);
    let count_files = |config: &str, args: &[String]| scan_counting(&env, config, args);
    let (exit, all, said) = count_files("", &[]);
    assert_eq!(exit, Some(0), "{said}");
    let all = all.unwrap();
    let list = env.work_dir().join("list.txt");
    let flag = |name: &str, value: &dyn std::fmt::Display| format!("--{name}={value}");
    // Each source past the count, then at it, leaving out the two files
    // under `a`.
    let past = format!("{}a/", stars(8));
    let at = format!("{}a/", stars(7));
    let anchored = format!("/{}a/", stars(8));
    let counted = "the pattern holds more than 8 `**`, the `**/` that lets it match at any \
                   depth counted";
    for (pattern, refused) in [(&past, true), (&at, false), (&anchored, false)] {
        fs::write(&list, format!("{pattern}\n")).unwrap();
        let cases = [
            (String::new(), vec![flag("exclude", pattern)]),
            (String::new(), vec![flag("exclude-from", &list.display())]),
            (excludes(std::slice::from_ref(pattern)), vec![]),
        ];
        for (config, args) in cases {
            let (exit, files, said) = count_files(&config, &args);
            if refused {
                assert_eq!(exit, Some(2), "{args:?}: {said}");
                assert!(said.contains(&format!("{pattern:?}: {counted}")), "{said}");
            } else {
                assert_eq!((exit, files), (Some(0), Some(all - 2)), "{args:?}: {said}");
            }
        }
    }
    // An `--ignore-from` line, counted as gix-ignore parses it.
    let why = format!(
        "--ignore-from {}: line 2: the pattern holds more than 8 `**`",
        list.display()
    );
    for (line, refused) in [
        (format!("x\n{}a/", stars(9)), true),
        (format!("x\n!{}a/", stars(9)), true),
        (format!("x\n{}a/", stars(8)), false),
    ] {
        fs::write(&list, format!("{line}\n")).unwrap();
        let (exit, files, said) = count_files("", &[flag("ignore-from", &list.display())]);
        if refused {
            assert_eq!(exit, Some(2), "{said}");
            assert!(said.contains(&why), "{said}");
        } else {
            assert_eq!((exit, files), (Some(0), Some(all - 2)), "{said}");
        }
    }
    // A rescan reads again the file a saved scan names: one that now holds
    // a line past the count fails it the same way, and it saves nothing.
    fs::write(&list, format!("{}a/\n", stars(8))).unwrap();
    let saving = ["--save".to_owned(), flag("ignore-from", &list.display())];
    let (exit, _, said) = count_files("", &saving);
    assert_eq!(exit, Some(0), "{said}");
    fs::write(&list, format!("x\n{}a/\n", stars(9))).unwrap();
    let saved = || fs::read_dir(env.index_dir()).unwrap().count();
    let before = saved();
    let (exit, reply) = rescan_served(&env);
    assert_eq!(exit, Some(2), "{reply}");
    assert_eq!(reply["error"]["message"], why.as_str(), "{reply}");
    assert_eq!(saved(), before);
    // In a call, the configuration's `[excludes]` past the count fail the
    // scan as any configuration's fault does.
    let config = excludes(std::slice::from_ref(&past));
    let (root, setup) = served(&env, &config);
    let mut server = Server::start_in(&env, &root, &["--log-level", "debug"], setup);
    let reply = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(
        code(&reply),
        "usage duscope's configuration file cannot be used",
        "{reply}"
    );
    let log = server.stop();
    assert!(log.contains(counted), "{log}");
}

#[test]
fn p5_sec_08_an_ignore_line_past_4096_bytes_exits_2_from_a_shell() {
    // Each `**` aside, one match costs in proportion to the pattern's
    // length, as a class's members are read each time it is tried. A
    // pattern ending in `/`, as the walk matches it (an unanchored one below
    // a `**/` of its own), and an `--ignore-from` line, as written, hold at
    // most 4,096 bytes, from a shell as in a call.
    let env = TestEnv::new();
    let (exit, all, said) = scan_counting(&env, "", &[]);
    assert_eq!(exit, Some(0), "{said}");
    let all = all.unwrap();
    let list = env.work_dir().join("list.txt");
    let flag = |name: &str, value: &dyn std::fmt::Display| format!("--{name}={value}");
    // `[a…a]/` leaves out the directory `a` and its two files: n + 3 bytes
    // as given, matched as `**/[a…a]/` (n + 6) or, anchored, `/[a…a]/`.
    let class = |n: usize| format!("[{}]/", "a".repeat(n));
    let longer = "the pattern is longer than 4096 bytes";
    let counted = ", the `**/` that lets it match at any depth counted";
    for (pattern, refused, counted) in [
        (class(4090), false, counted),
        (class(4091), true, counted),
        (format!("/{}", class(4092)), false, ""),
        (format!("/{}", class(4093)), true, ""),
    ] {
        fs::write(&list, format!("{pattern}\n")).unwrap();
        let cases = [
            (String::new(), vec![flag("exclude", &pattern)]),
            (String::new(), vec![flag("exclude-from", &list.display())]),
            (excludes(std::slice::from_ref(&pattern)), vec![]),
        ];
        for (config, args) in cases {
            let (exit, files, said) = scan_counting(&env, &config, &args);
            if refused {
                assert_eq!(exit, Some(2), "{said}");
                assert!(
                    said.contains(&format!("{pattern:?}: {longer}{counted}")),
                    "{said}"
                );
            } else {
                assert_eq!((exit, files), (Some(0), Some(all - 2)), "{said}");
            }
        }
    }
    // An `--ignore-from` line as written: a negation's `!`, an escaped `#`
    // and the blanks gix-ignore trims count; a comment holds no pattern.
    let why = format!("--ignore-from {}: line 2: {longer}", list.display());
    let ignoring = [flag("ignore-from", &list.display())];
    for (text, refused) in [
        (format!("# {}\n{}", "x".repeat(8192), class(4093)), false),
        (format!("x\n{}", class(4094)), true),
        (format!("x\n!{}", class(4093)), true),
        (format!("x\n\\#{}", "x".repeat(4095)), true),
        (format!("x\n{}{}", class(4091), " ".repeat(3)), true),
    ] {
        fs::write(&list, format!("{text}\n")).unwrap();
        let (exit, files, said) = scan_counting(&env, "", &ignoring);
        if refused {
            assert_eq!(exit, Some(2), "{said}");
            assert!(said.contains(&why), "{said}");
        } else {
            assert_eq!((exit, files), (Some(0), Some(all - 2)), "{said}");
        }
    }
    // A rescan whose file now holds such a line fails the same way and
    // saves nothing.
    fs::write(&list, format!("{}\n", class(4093))).unwrap();
    let saving = ["--save".to_owned(), ignoring[0].clone()];
    let (exit, _, said) = scan_counting(&env, "", &saving);
    assert_eq!(exit, Some(0), "{said}");
    fs::write(&list, format!("x\n{}\n", class(4094))).unwrap();
    let saved = || fs::read_dir(env.index_dir()).unwrap().count();
    let before = saved();
    let (exit, reply) = rescan_served(&env);
    assert_eq!(exit, Some(2), "{reply}");
    assert_eq!(reply["error"]["message"], why.as_str(), "{reply}");
    assert_eq!(saved(), before);
    // In a call, the configuration's `[excludes]` fail the scan.
    let config = excludes(&[class(4091)]);
    let (root, setup) = served(&env, &config);
    let mut server = Server::start_in(&env, &root, &["--log-level", "debug"], setup);
    let reply = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(
        code(&reply),
        "usage duscope's configuration file cannot be used",
        "{reply}"
    );
    let log = server.stop();
    assert!(log.contains(&format!("{longer}{counted}")), "{log}");
}

#[test]
fn p5_sec_08_an_ignore_pattern_whose_bracket_colon_opens_no_class_exits_2_from_a_shell() {
    // In a class, a `[:` that opens no named class made wildmatch read the
    // rest of the pattern again from doubling offsets, and answer otherwise
    // than git. Such a pattern is refused, from a shell as in a call, read
    // as wildmatch reads its classes: a range ending at `[` closes the class
    // at the next `]`. A named class, a class whose first member is `:`, or
    // a range ending at `[`, matches as before.
    let env = TestEnv::new();
    let (exit, all, said) = scan_counting(&env, "", &[]);
    assert_eq!(exit, Some(0), "{said}");
    let all = all.unwrap();
    let list = env.work_dir().join("list.txt");
    let flag = |name: &str, value: &dyn std::fmt::Display| format!("--{name}={value}");
    let opens = "the pattern holds a `[:` that opens no character class";
    for (pattern, refused) in [
        ("[a[:]/", true),
        ("/[a[:digit]]/", true),
        ("[a-[:x:][:a[:]]/", true),
        ("[a[:digit:]]/", false),
        ("[:a]/", false),
        ("[a-[:]/", false),
    ] {
        let pattern = pattern.to_owned();
        fs::write(&list, format!("{pattern}\n")).unwrap();
        let cases = [
            (String::new(), vec![flag("exclude", &pattern)]),
            (String::new(), vec![flag("exclude-from", &list.display())]),
            (excludes(std::slice::from_ref(&pattern)), vec![]),
        ];
        for (config, args) in cases {
            let (exit, files, said) = scan_counting(&env, &config, &args);
            if refused {
                assert_eq!(exit, Some(2), "{args:?}: {said}");
                assert!(said.contains(&format!("{pattern:?}: {opens}")), "{said}");
                // Where it is matched counts for no `[:`.
                assert!(!said.contains("counted"), "{said}");
            } else {
                assert_eq!((exit, files), (Some(0), Some(all - 2)), "{args:?}: {said}");
            }
        }
    }
    let why = format!("--ignore-from {}: line 2: {opens}", list.display());
    fs::write(&list, "x\n[a[:]/\n").unwrap();
    let (exit, _, said) = scan_counting(&env, "", &[flag("ignore-from", &list.display())]);
    assert_eq!(exit, Some(2), "{said}");
    assert!(said.contains(&why), "{said}");
    // In a call, the configuration's `[excludes]` fail the scan as any
    // configuration's fault does, naming neither the pattern nor the cap.
    let config = excludes(&["[a[:]/".to_owned()]);
    let (root, setup) = served(&env, &config);
    let mut server = Server::start_in(&env, &root, &["--log-level", "debug"], setup);
    let reply = server.call("duscope_scan", &json!({"root": root}));
    assert_eq!(
        code(&reply),
        "usage duscope's configuration file cannot be used",
        "{reply}"
    );
    let log = server.stop();
    assert!(log.contains(opens), "{log}");
}
