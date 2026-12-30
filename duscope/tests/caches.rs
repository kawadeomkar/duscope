//! P2-QRY-05: `caches` on the fixture tree: goldens on the fixture
//! projects (npm, cargo, python, gradle, pods, composer, Xcode), each cache
//! and by project; names without their marker, absent unless `--loose`;
//! `CACHEDIR.TAG` detection; the default `--min-size`; a saved scan read
//! below its root.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::Path;
use std::process::Output;

use duscope_testkit::{TestEnv, golden};

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn ok(out: &Output) -> serde_json::Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Each row's path relative to `root`.
fn paths(rows: &serde_json::Value, root: &Path) -> Vec<String> {
    let root = format!("{}/", root.to_str().unwrap());
    rows["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            let path = r["path"].as_str().unwrap();
            path.strip_prefix(&root).unwrap_or(path).to_owned()
        })
        .collect()
}

#[test]
fn p2_qry_05_goldens_on_the_fixture_projects() {
    let env = TestEnv::new();
    let home = fs::canonicalize(env.fixtures().path("home")).unwrap();
    let os = std::env::consts::OS;
    let base = [
        "caches",
        home.to_str().unwrap(),
        "--min-size",
        "0",
        "--limit",
        "100",
        "--threads",
        "4",
        "--no-save",
    ];
    let cases: [(&str, &[&str]); 3] = [
        ("json_projects", &["--json"]),
        ("json_by_project", &["--json", "--by-project"]),
        ("plain_projects", &["--plain", "--header"]),
    ];
    for (name, extra) in cases {
        let mut args = base.to_vec();
        args.extend(extra);
        let out = run(&env, &args);
        assert!(out.status.success(), "{args:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        golden(
            &format!("caches_{name}@{os}.snap"),
            &duscope_testkit::normalize(&text, &home),
        );
    }
    let mut args = base.to_vec();
    args.push("--json");
    let listed = ok(&run(&env, &args));
    let rows = paths(&listed, &home);
    // One cache per ecosystem the package names, each with its command.
    for (path, by) in [
        ("Projects/npm-app/node_modules", "npm install"),
        ("Projects/rust-cli/target", "cargo build"),
        ("Projects/py-pyproject/.venv", "pip install"),
        ("Projects/gradle-app/build", "gradle build"),
        ("Projects/cmake-app/build", "cmake --build"),
        ("Projects/ios-app/Pods", "pod install"),
        ("Projects/php-app/vendor", "composer install"),
        ("Library/Developer/Xcode/DerivedData", "xcodebuild"),
    ] {
        let at = rows
            .iter()
            .position(|r| r == path)
            .unwrap_or_else(|| panic!("{path} is not listed: {rows:?}"));
        assert_eq!(listed["entries"][at]["regenerable_by"], by, "{path}");
    }
    // A cache inside a cache is part of it; a vendor without composer.json
    // is not one.
    assert!(
        !rows
            .iter()
            .any(|r| r.contains("node_modules/outer/node_modules"))
    );
    assert!(!rows.iter().any(|r| r == "Projects/go-mod/vendor"));
    // cargo's target holds a valid tag; the farther marker names the
    // project.
    let at = |path: &str| &listed["entries"][rows.iter().position(|r| r == path).unwrap()];
    assert_eq!(at("Projects/rust-cli/target")["cachedir_tag"], true);
    assert_eq!(
        at("Projects/monorepo/tools/scratch/node_modules")["project_root"],
        home.join("Projects/monorepo").to_str().unwrap()
    );
    assert!(at("Library/Developer/Xcode/DerivedData")["project_root"].is_null());
}

#[test]
fn p2_qry_05_a_target_without_cargo_toml_is_absent_unless_loose() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.fixtures().case_root("cache-names-without-markers")).unwrap();
    let args = [
        "caches",
        root.to_str().unwrap(),
        "--min-size",
        "0",
        "--threads",
        "4",
        "--no-save",
        "--json",
    ];
    // The tree lies inside the checkout's target directory, whose
    // Cargo.toml confirms that target and not the ones inside it.
    let strict = ok(&run(&env, &args));
    assert_eq!(strict["entries"], serde_json::json!([]));
    let mut loose_args = args.to_vec();
    loose_args.push("--loose");
    let out = run(&env, &loose_args);
    let loose = ok(&out);
    let rows = paths(&loose, &root);
    for name in [
        "target",
        "node_modules",
        "build",
        "vendor",
        "Pods",
        ".venv",
        "__pycache__",
        ".gradle",
        "DerivedData",
    ] {
        assert!(rows.iter().any(|r| r == name), "{name}: {rows:?}");
    }
    let entries = loose["entries"].as_array().unwrap();
    assert!(entries.iter().all(|r| r["confirmed"] == false));
    assert!(entries.iter().all(|r| r["project_root"].is_null()));
    assert!(
        loose["query"]["filters"]
            .as_array()
            .unwrap()
            .contains(&"--loose".into())
    );
    let os = std::env::consts::OS;
    golden(
        &format!("caches_json_loose@{os}.snap"),
        &duscope_testkit::normalize(&String::from_utf8(out.stdout).unwrap(), &root),
    );
}

#[test]
fn p2_qry_05_cachedir_tag_is_a_regular_file_with_the_signature() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.fixtures().case_root("cachedir-tag")).unwrap();
    let listed = ok(&run(
        &env,
        &[
            "caches",
            root.to_str().unwrap(),
            "--min-size",
            "0",
            "--sort",
            "path",
            "--no-save",
            "--json",
        ],
    ));
    // Not a wrong signature, a truncated tag, a directory named
    // CACHEDIR.TAG or a symbolic link to a valid tag.
    assert_eq!(paths(&listed, &root), ["exact", "valid"]);
    for row in listed["entries"].as_array().unwrap() {
        assert_eq!(row["rule"], "CACHEDIR.TAG");
        assert_eq!(row["regenerable_by"], "unknown");
        assert_eq!(row["cachedir_tag"], true);
        assert!(row["project_root"].is_null());
    }
}

#[test]
fn p2_qry_05_min_size_defaults_to_10_mib() {
    let env = TestEnv::new();
    let home = fs::canonicalize(env.fixtures().path("home")).unwrap();
    let listed = ok(&run(
        &env,
        &["caches", home.to_str().unwrap(), "--no-save", "--json"],
    ));
    assert_eq!(listed["query"]["filters"][0], "--min-size=10485760");
    let entries = listed["entries"].as_array().unwrap();
    assert!(!entries.is_empty());
    assert!(
        entries
            .iter()
            .all(|r| r["allocated_bytes"].as_u64().unwrap() >= 10 << 20)
    );
    // By project, the threshold is a project's total.
    let projects = ok(&run(
        &env,
        &[
            "caches",
            home.to_str().unwrap(),
            "--by-project",
            "--min-size",
            "1M",
            "--no-save",
            "--json",
        ],
    ));
    assert_eq!(projects["query"]["command"], "caches --by-project");
    for row in projects["entries"].as_array().unwrap() {
        assert!(row["allocated_bytes"].as_u64().unwrap() >= 1 << 20, "{row}");
        assert_eq!(
            row["cache_count"].as_u64().unwrap(),
            row["caches"].as_array().unwrap().len() as u64
        );
    }
}

#[test]
fn p2_qry_05_a_saved_scan_read_below_its_root_finds_the_marker_above() {
    let env = TestEnv::new();
    let home = fs::canonicalize(env.fixtures().path("home")).unwrap();
    ok(&run(
        &env,
        &["scan", home.to_str().unwrap(), "--save", "--json"],
    ));
    let target = home.join("Projects/rust-cli/target");
    let listed = ok(&run(
        &env,
        &[
            "caches",
            target.to_str().unwrap(),
            "--min-size",
            "0",
            "--no-scan",
            "--json",
        ],
    ));
    assert!(listed["scan"]["id"].is_string(), "read from the saved scan");
    let entries = listed["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["path"], target.to_str().unwrap());
    assert_eq!(
        entries[0]["project_root"],
        home.join("Projects/rust-cli").to_str().unwrap()
    );
}

#[test]
fn p2_qry_05_exclude_caches_is_refused() {
    let env = TestEnv::new();
    let home = fs::canonicalize(env.fixtures().path("home")).unwrap();
    let out = run(
        &env,
        &[
            "caches",
            home.to_str().unwrap(),
            "--exclude-caches",
            "--json",
        ],
    );
    assert_eq!(out.status.code(), Some(2));
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "usage");
}

// P5-CORE-22: a cache rule confirms a cache, not a source folder of the
// same name.

/// Writes `len` bytes to `rel` under `root`, making its directories.
fn put(root: &Path, rel: &str, len: usize) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![b'x'; len]).unwrap();
}

/// Source folders that share a cache's name, each below its project's
/// marker: the `cc` crate's `src/target`, Laravel's published `vendor`
/// folders, a Java package `build`, the `scripts/build` and `tools/build`
/// of a project with a `CMakeLists.txt`, a checked-in Go `vendor`, a Python
/// package `venv`, an app's `Pods` folder.
const SOURCE_FOLDERS: [&str; 10] = [
    "cc/src/target",
    "laravel/resources/views/vendor",
    "laravel/lang/vendor",
    "laravel/public/vendor",
    "gradle-app/src/main/java/com/acme/build",
    "cmake-proj/scripts/build",
    "cmake-proj/tools/build",
    "php-repo/tools/gomod/vendor",
    "hatch/src/hatch/venv",
    "ios/App/Views/Pods",
];

/// The caches beside the same markers, each with what regenerates it.
const CACHES_BESIDE: [(&str, &str); 6] = [
    ("cc/target", "cargo build"),
    ("laravel/vendor", "composer install"),
    ("gradle-app/build", "gradle build"),
    ("cmake-proj/build", "cmake --build"),
    ("hatch/venv", "pip install"),
    ("ios/Pods", "pod install"),
];

/// A nested cache of a name only its tool gives, without a marker beside it.
const NESTED: (&str, &str) = ("mono/tools/scratch/node_modules", "npm install");

/// The tree of [`SOURCE_FOLDERS`], [`CACHES_BESIDE`] and [`NESTED`].
fn ecosystem_tree(env: &TestEnv) -> std::path::PathBuf {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("eco");
    for marker in [
        "cc/Cargo.toml",
        "laravel/composer.json",
        "gradle-app/build.gradle",
        "cmake-proj/CMakeLists.txt",
        "php-repo/composer.json",
        "php-repo/tools/gomod/go.mod",
        "hatch/pyproject.toml",
        "ios/Podfile",
        "mono/package.json",
    ] {
        put(&root, marker, 100);
    }
    for folder in SOURCE_FOLDERS {
        put(&root, &format!("{folder}/source.txt"), 8 << 10);
    }
    for (cache, _) in CACHES_BESIDE {
        put(&root, &format!("{cache}/built.bin"), 16 << 10);
    }
    put(&root, &format!("{}/x/index.js", NESTED.0), 16 << 10);
    root
}

/// Each row's path below `root` and what regenerates it, sorted.
fn offered(listed: &serde_json::Value, root: &Path) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = paths(listed, root)
        .into_iter()
        .zip(listed["entries"].as_array().unwrap())
        .map(|(path, row)| {
            assert_eq!(row["confirmed"], true, "{row}");
            (path, row["regenerable_by"].as_str().unwrap().to_owned())
        })
        .collect();
    rows.sort();
    rows
}

#[test]
fn p5_core_22_no_verb_offers_a_source_folder_and_caches_agree_with_exclude_caches() {
    let env = TestEnv::new();
    let root = ecosystem_tree(&env);
    let s = |p: &Path| p.to_str().unwrap().to_owned();
    // caches: every cache beside its marker and the nested one, no source
    // folder.
    let listed = ok(&run(
        &env,
        &[
            "caches",
            &s(&root),
            "--min-size",
            "0",
            "--no-save",
            "--json",
        ],
    ));
    let mut expected: Vec<(String, String)> = CACHES_BESIDE
        .iter()
        .chain([&NESTED])
        .map(|(p, by)| ((*p).to_owned(), (*by).to_owned()))
        .collect();
    expected.sort();
    assert_eq!(offered(&listed, &root), expected);
    // scan --exclude-caches leaves out the same caches of the names a
    // source folder takes too; the nested node_modules, whose marker is
    // not in its parent, it enters (docs/rules.md).
    let scanned = ok(&run(
        &env,
        &["scan", &s(&root), "--exclude-caches", "--json"],
    ));
    let mut excluded: Vec<String> = scanned["scan"]["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            assert_eq!(e["reason"], "excluded_cache", "{e}");
            let path = e["path"].as_str().unwrap();
            path.strip_prefix(&format!("{}/", s(&root)))
                .unwrap()
                .to_owned()
        })
        .collect();
    excluded.sort();
    let mut beside: Vec<&str> = CACHES_BESIDE.iter().map(|(p, _)| *p).collect();
    beside.sort_unstable();
    assert_eq!(excluded, beside);
    // explain on a saved scan: no command regenerates a source folder; each
    // cache beside its marker names its own.
    ok(&run(&env, &["scan", &s(&root), "--save", "--json"]));
    for folder in SOURCE_FOLDERS {
        let facts = ok(&run(&env, &["explain", &s(&root.join(folder)), "--json"]));
        assert!(
            facts["result"]["regenerable_by"].is_null(),
            "{folder}: {facts}"
        );
        assert_ne!(facts["result"]["confidence"], "high", "{folder}");
    }
    for (cache, by) in CACHES_BESIDE.iter().chain([&NESTED]) {
        let facts = ok(&run(&env, &["explain", &s(&root.join(cache)), "--json"]));
        assert_eq!(facts["result"]["regenerable_by"], *by, "{cache}");
    }
    // clean's plan (a dry run: no --yes) carries the same facts.
    let plan = |items: &[String]| {
        let mut args = vec!["clean".to_owned()];
        args.extend(items.iter().cloned());
        args.push("--json".to_owned());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let out = run(&env, &args);
        assert_eq!(
            out.status.code(),
            Some(1),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(value["error"]["code"], "confirmation_required", "{value}");
        value["result"]["plan"]["items"].as_array().unwrap().clone()
    };
    let folders: Vec<String> = SOURCE_FOLDERS.iter().map(|f| s(&root.join(f))).collect();
    let items = plan(&folders);
    assert_eq!(items.len(), SOURCE_FOLDERS.len());
    for item in &items {
        assert!(item["regenerable_by"].is_null(), "{item}");
    }
    let caches: Vec<String> = CACHES_BESIDE
        .iter()
        .map(|(c, _)| s(&root.join(c)))
        .collect();
    let items = plan(&caches);
    for (item, (cache, by)) in items.iter().zip(CACHES_BESIDE) {
        assert_eq!(item["regenerable_by"], by, "{cache}: {item}");
    }
    // Nothing moved.
    for folder in SOURCE_FOLDERS {
        assert!(root.join(folder).join("source.txt").exists(), "{folder}");
    }
}

#[test]
fn p5_core_22_caches_of_a_scan_saved_with_exclude_caches_is_refused() {
    let env = TestEnv::new();
    let root = ecosystem_tree(&env);
    let s = root.to_str().unwrap();
    let saved = ok(&run(
        &env,
        &["scan", s, "--save", "--exclude-caches", "--json"],
    ));
    let id = saved["scan"]["id"].as_str().unwrap().to_owned();
    let extras: [&[&str]; 4] = [&[], &["--min-size", "0"], &["--by-project"], &["--loose"]];
    for extra in extras {
        let mut args = vec!["caches", s, "--scan", &id, "--json"];
        args.extend(extra);
        let out = run(&env, &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(envelope["error"]["code"], "usage", "{envelope}");
        let message = envelope["error"]["message"].as_str().unwrap();
        assert!(message.contains("--exclude-caches"), "{message}");
        assert!(message.contains(&id), "{message}");
        let hint = envelope["error"]["hint"].as_str().unwrap();
        assert!(hint.starts_with("Run duscope caches"), "{hint}");
    }
    // The same path without --scan passes over that scan and reads the
    // tree afresh, as before.
    let listed = ok(&run(
        &env,
        &["caches", s, "--min-size", "0", "--no-save", "--json"],
    ));
    assert_eq!(
        listed["entries"].as_array().unwrap().len(),
        CACHES_BESIDE.len() + 1
    );
    // A scan saved without the flag still answers by --scan.
    let plain = ok(&run(&env, &["scan", s, "--save", "--json"]));
    let plain_id = plain["scan"]["id"].as_str().unwrap();
    let listed = ok(&run(
        &env,
        &["caches", s, "--scan", plain_id, "--min-size", "0", "--json"],
    ));
    assert_eq!(listed["scan"]["id"], plain_id);
}

#[test]
// The MCP tool runs the same command, so it refuses the same scan; a scan
// saved without the flag still answers through it.
fn p5_core_22_the_mcp_tool_refuses_a_scan_saved_with_exclude_caches() {
    use std::io::Write as _;
    use std::process::Stdio;
    let env = TestEnv::new();
    let root = ecosystem_tree(&env);
    let s = root.to_str().unwrap();
    let saved = ok(&run(
        &env,
        &["scan", s, "--save", "--exclude-caches", "--json"],
    ));
    let id = saved["scan"]["id"].as_str().unwrap().to_owned();
    let plain = ok(&run(&env, &["scan", s, "--save", "--json"]));
    let plain_id = plain["scan"]["id"].as_str().unwrap().to_owned();
    let call = |n: u64, scan: &str| {
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": n,
            "method": "tools/call",
            "params": {
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
                "name": "duscope_caches",
                "arguments": {"scan_id": scan, "min_size": "0"},
            },
        })
    };
    let mut child = env
        .cmd()
        .arg("mcp")
        .arg("--roots")
        .arg(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for request in [call(1, &id), call(2, &plain_id)] {
        writeln!(stdin, "{request}").unwrap();
    }
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let replies: Vec<serde_json::Value> = String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let result = |n: u64| {
        replies
            .iter()
            .find(|r| r["id"] == n)
            .unwrap_or_else(|| panic!("no reply {n}: {replies:?}"))["result"]
            .clone()
    };
    let refused = result(1);
    assert_eq!(refused["isError"], true, "{refused}");
    let error = &refused["structuredContent"]["error"];
    assert_eq!(error["code"], "usage", "{refused}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("--exclude-caches"), "{message}");
    assert!(message.contains(&id), "{message}");
    let answered = result(2);
    assert_eq!(answered["isError"], false, "{answered}");
    assert_eq!(
        answered["structuredContent"]["scan"]["id"],
        plain_id.as_str()
    );
}

#[test]
fn p5_core_22_a_project_above_the_path_has_the_newest_time_under_the_path() {
    use std::time::{Duration, SystemTime};
    let env = TestEnv::new();
    let proj = fs::canonicalize(env.tmp_dir()).unwrap().join("proj");
    put(&proj, "package.json", 100);
    put(&proj, "web/node_modules/x/index.js", 64 << 10);
    put(&proj, "web/src/app.js", 100);
    // Every entry under the path from 2020, but the project's own source,
    // changed in 2025.
    let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    let (old, new) = (at(1_577_836_800), at(1_735_689_600));
    let web = proj.join("web");
    for rel in ["node_modules/x/index.js", "src/app.js"] {
        let time = if rel == "src/app.js" { new } else { old };
        fs::File::options()
            .write(true)
            .open(web.join(rel))
            .unwrap()
            .set_modified(time)
            .unwrap();
    }
    for rel in ["node_modules/x", "node_modules", "src", ""] {
        fs::File::open(web.join(rel))
            .unwrap()
            .set_modified(old)
            .unwrap();
    }
    let listed = ok(&run(
        &env,
        &[
            "caches",
            web.to_str().unwrap(),
            "--by-project",
            "--min-size",
            "0",
            "--no-save",
            "--json",
        ],
    ));
    let rows = listed["entries"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["project_root"], proj.to_str().unwrap());
    // The project's newest time as the path holds it, its source included,
    // not its cache's alone.
    assert_eq!(rows[0]["max_mtime"], "2025-01-01T00:00:00Z", "{}", rows[0]);
    let caches = ok(&run(
        &env,
        &[
            "caches",
            web.to_str().unwrap(),
            "--min-size",
            "0",
            "--no-save",
            "--json",
        ],
    ));
    assert_eq!(caches["entries"][0]["max_mtime"], "2020-01-01T00:00:00Z");
}
