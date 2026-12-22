//! P5-CORE-19: `clean` acts on the plan it asked about. A folder holding a
//! file the scan's excludes left out has not changed since the scan, however
//! the scan was told to leave it out: its plan is priced from the scan, with
//! the files left out counted apart (an upper bound), and a handle to it
//! still plans. A handle is held to the scan it was signed from. Ctrl-C
//! while `clean` deletes stops it between two items, with what went and
//! what is left said, and exit 130. Only that test deletes, its own files;
//! every other plan is a dry run.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use duscope_core::query::timegrammar;
use duscope_testkit::TestEnv;
use serde_json::Value;

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: {}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    json(out)
}

fn s(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// A tree under `env`'s scratch directory holding `proj`: `main.rs` and
/// `build/out.bin`, beside `app.log` and `build/debug.log`, the files the
/// tests' excludes leave out.
fn project(env: &TestEnv) -> PathBuf {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    let proj = root.join("proj");
    fs::create_dir_all(proj.join("build")).unwrap();
    fs::write(proj.join("main.rs"), vec![1u8; 100]).unwrap();
    fs::write(proj.join("app.log"), vec![2u8; 3000]).unwrap();
    fs::write(proj.join("build/out.bin"), vec![3u8; 5000]).unwrap();
    fs::write(proj.join("build/debug.log"), vec![4u8; 7000]).unwrap();
    root
}

/// The plan's only item, from a dry run of `clean` with `args`, which must
/// warn of no change since the scan.
fn unchanged(env: &TestEnv, args: &[&str]) -> Value {
    let mut all = vec!["clean", "--dry-run", "--json"];
    all.extend(args);
    let value = ok(&run(env, &all));
    let warnings = value["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().all(|w| w["code"] != "changed_since_scan"),
        "{args:?}: {value}"
    );
    value["result"]["plan"]["items"][0].clone()
}

#[test]
fn p5_core_19_a_folder_holding_files_the_scans_excludes_left_out_has_not_changed() {
    // Each way a scan is told to leave the logs out: a pattern of one name
    // at any depth, written both ways; patterns anchored at the scan's root
    // and patterns of two components, which match a path below the root and
    // not below the folder planned; a file of patterns; an ignore file; and
    // the configuration's [excludes].
    let cases: [(&str, &[&str]); 7] = [
        ("one name", &["--exclude", "*.log"]),
        ("any depth", &["--exclude", "**/*.log"]),
        (
            "anchored",
            &[
                "--exclude",
                "/proj/*.log",
                "--exclude",
                "./proj/build/*.log",
            ],
        ),
        (
            "two components",
            &["--exclude", "proj/*.log", "--exclude", "build/*.log"],
        ),
        ("exclude-from", &["--exclude-from"]),
        ("ignore-from", &["--ignore-from"]),
        ("configuration", &[]),
    ];
    for (case, flags) in cases {
        let env = TestEnv::new();
        let root = project(&env);
        let proj = root.join("proj");
        let patterns = env.tmp_dir().join("patterns");
        fs::write(&patterns, "# the logs\n*.log\n").unwrap();
        let mut args = vec!["scan", s(&root), "--save", "--json"];
        args.extend(flags);
        if flags.last().is_some_and(|flag| flag.ends_with("-from")) {
            args.push(s(&patterns));
        }
        if flags.is_empty() {
            let config = env.xdg_config_home().join("duscope");
            fs::create_dir_all(&config).unwrap();
            fs::write(
                config.join("config.toml"),
                "[excludes]\npatterns = [\"*.log\"]\n",
            )
            .unwrap();
        }
        let saved = ok(&run(&env, &args));
        assert_eq!(saved["scan"]["excluded_count"], 2, "{case}: {saved}");
        let id = saved["scan"]["id"].as_str().unwrap().to_owned();
        for folder in [proj.clone(), proj.join("build")] {
            let item = unchanged(&env, &[s(&folder), "--scan", &id]);
            // The logs are on disk and go with the folder: counted, as an
            // upper bound, beside the scan's figures.
            assert_eq!(item["frees_kind"], "upper_bound", "{case}: {item}");
            let facts = ok(&run(&env, &["explain", s(&folder), "--json"]));
            let scanned = facts["result"]["allocated_bytes"].as_u64().unwrap();
            assert!(
                item["frees_bytes"].as_u64().unwrap() > scanned,
                "{case}: {item} {facts}"
            );
            // A handle read from the scan plans: the folder is what explain
            // examined.
            let handle = facts["result"]["handle"].as_str().unwrap();
            unchanged(&env, &["--from", handle]);
        }
        // A file the excludes do not leave out, made since the scan, is a
        // change still.
        fs::write(proj.join("build/new.bin"), vec![5u8; 9000]).unwrap();
        let value = json(&run(
            &env,
            &["clean", s(&proj), "--scan", &id, "--dry-run", "--json"],
        ));
        let warnings = value["warnings"].as_array().unwrap();
        assert!(
            warnings.iter().any(|w| w["code"] == "changed_since_scan"),
            "{case}: {value}"
        );
    }
}

/// The plan of `clean` with `args`, a dry run, which must end with `exit`
/// and the error `code`.
fn refused_with(env: &TestEnv, args: &[&str], exit: i32, code: &str) -> Value {
    let mut all = vec!["clean"];
    all.extend(args);
    all.extend(["--dry-run", "--json"]);
    let out = run(env, &all);
    assert_eq!(
        out.status.code(),
        Some(exit),
        "{args:?}: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let value = json(&out);
    assert_eq!(value["error"]["code"], code, "{args:?}: {value}");
    value
}

#[test]
fn p5_core_19_a_handle_is_held_to_the_scan_it_was_signed_from() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    let cache = root.join("cache");
    fs::create_dir_all(&cache).unwrap();
    fs::write(cache.join("a.bin"), vec![1u8; 20_000]).unwrap();
    let other = root.join("other.bin");
    fs::write(&other, vec![2u8; 3000]).unwrap();
    // Each scan an hour after the one before, as `latest` tells them apart.
    let scan = |env: &TestEnv, hours: i64| {
        let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
        let at = timegrammar::iso8601(now + hours * 3_600_000_000_000);
        let out = env
            .cmd()
            .env("DUSCOPE_TEST_NOW", at)
            .args(["scan", s(&root), "--save", "--json"])
            .output()
            .unwrap();
        ok(&out)["scan"]["id"].as_str().unwrap().to_owned()
    };
    let first = scan(&env, 0);
    let facts = ok(&run(&env, &["explain", s(&cache), "--json"]));
    assert_eq!(facts["scan"]["id"], first.as_str());
    let handle = facts["result"]["handle"].as_str().unwrap().to_owned();
    // The folder grows, and a second scan sees it as it is now.
    fs::write(cache.join("b.bin"), vec![3u8; 400_000]).unwrap();
    let second = scan(&env, 1);
    // Alone, or with its own scan named, the handle is planned against the
    // scan explain read it from, where the folder has changed.
    refused_with(&env, &["--from", &handle], 1, "path_changed");
    refused_with(
        &env,
        &["--from", &handle, "--scan", &first],
        1,
        "path_changed",
    );
    // With another scan named, or beside a path the newest scan holds, it
    // would be held to a scan explain did not read: a usage error.
    for args in [
        vec!["--from", handle.as_str(), "--scan", second.as_str()],
        vec![s(&other), "--from", handle.as_str()],
    ] {
        let value = refused_with(&env, &args, 2, "usage");
        let message = value["error"]["message"].as_str().unwrap();
        assert!(
            message.contains(&first) && message.contains(&second),
            "{args:?}: {message}"
        );
    }
    assert!(cache.join("b.bin").exists() && other.exists());
}

/// How long a test waits for a state before it fails.
const PATIENCE: Duration = Duration::from_secs(30);

/// Sends `child` SIGINT, as Ctrl-C at a terminal does.
fn interrupt(child: &Child) {
    let sent = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success());
}

#[test]
fn p5_core_19_ctrl_c_while_clean_deletes_stops_between_items_and_exits_130() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    let folders: Vec<PathBuf> = (0..3).map(|n| root.join(format!("d{n}"))).collect();
    for folder in &folders {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("a.bin"), vec![1u8; 8000]).unwrap();
    }
    ok(&run(&env, &["scan", s(&root), "--save", "--json"]));
    // Each item, once deleted, holds the act until it is stopped.
    let mut child = env
        .cmd()
        .arg("clean")
        .args(folders.iter().map(|f| s(f)))
        .args(["--permanent", "--yes", "--json"])
        .env("DUSCOPE_TEST_SLOW_CLEAN_MS", "120000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let started = Instant::now();
    while folders[0].exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("clean ended before it deleted the first item: {status}");
        }
        assert!(
            started.elapsed() < PATIENCE,
            "the first item is still there"
        );
        thread::sleep(Duration::from_millis(5));
    }
    interrupt(&child);
    let signalled = Instant::now();
    let out = child.wait_with_output().unwrap();
    assert!(signalled.elapsed() < PATIENCE, "{:?}", signalled.elapsed());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(130), "{stderr}");
    assert!(
        stderr.contains("duscope: interrupted: clean stops once the item under way is done"),
        "{stderr}"
    );
    // The failure says on stderr too what was not reached.
    assert!(
        stderr.contains("duscope: interrupted: 1 of the 3 items was deleted, and 2 were not"),
        "{stderr}"
    );
    let value = json(&out);
    assert_eq!(value["ok"], false, "{value}");
    assert_eq!(value["error"]["code"], "interrupted", "{value}");
    let message = value["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("interrupted: 1 of the 3 items was deleted, and 2 were not reached: "),
        "{message}"
    );
    assert!(
        message.contains(s(&folders[1])) && message.contains(s(&folders[2])),
        "{message}"
    );
    let items = value["result"]["plan"]["items"].as_array().unwrap();
    let outcomes: Vec<&Value> = items.iter().map(|item| &item["outcome"]).collect();
    assert_eq!(
        outcomes,
        [&Value::from("deleted"), &Value::Null, &Value::Null]
    );
    assert_eq!(value["result"]["deleted_count"], 1, "{value}");
    // What was not reached is where it was.
    assert!(folders[1].join("a.bin").exists() && folders[2].join("a.bin").exists());
}
