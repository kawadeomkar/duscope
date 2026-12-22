//! P5-CORE-19: `clean` acts on the plan it asked about. A folder holding a
//! file the scan's excludes left out has not changed since the scan, however
//! the scan was told to leave it out: its plan is priced from the scan, with
//! the files left out counted apart (an upper bound), and a handle to it
//! still plans. Nothing here moves a file: every plan is a dry run.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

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
