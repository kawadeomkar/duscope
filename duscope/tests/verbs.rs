//! P1-CLI-03: the phase-1 verbs on the arena: `--json` goldens on the
//! fixture tree under the manifest's `DUSCOPE_TEST_NOW`, `stale --atime` on
//! a basic scan, `--strict`, and a closed pipe under long output. The
//! cut-through example is a query test (`duscope-core`, `query/tests.rs`).
//! P5-CORE-21: on macOS, where only the first read after a change moves a
//! file's access time, `stale --atime` leaves out a file read since its
//! change (a platform test).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::process::Stdio;

use assert_cmd::Command;
use duscope_core::query::timegrammar;
use duscope_testkit::{TestEnv, golden, replace_values};

/// The shared normalisation, and the files' ctimes: a fixture's ctime is
/// when the tree was built.
fn normalize(text: &str, root: &Path) -> String {
    let mut text = duscope_testkit::normalize(text, root);
    replace_values(&mut text, "\"ctime\":\"", '"', "<built>");
    text
}

fn duscope(env: &TestEnv) -> Command {
    Command::from_std(env.cmd())
}

fn json(env: &TestEnv, args: &[&str]) -> (String, serde_json::Value) {
    let out = duscope(env).args(args).arg("--json").output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    let value = serde_json::from_str(&text).unwrap();
    (text, value)
}

#[test]
fn p1_cli_03_json_goldens_for_the_four_verbs() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.fixtures().path("home")).unwrap();
    let home = root.to_str().unwrap();
    let os = std::env::consts::OS;
    // stale needs a file's ctime before its cutoff too, and a fixture's
    // ctime is when the tree was built (only its mtime is set): the stale
    // golden holds while the tree is built more than a year before the
    // manifest's instant, DUSCOPE_TEST_NOW.
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    let cutoff = now - timegrammar::parse_age("1y").unwrap();
    let built = fs::metadata(&root)
        .unwrap()
        .ctime()
        .saturating_mul(1_000_000_000);
    assert!(
        built < cutoff,
        "the fixture tree was built after {}, so stale lists none of it: move the manifest's instant later",
        timegrammar::iso8601(cutoff)
    );
    let cases: [(&str, Vec<&str>); 4] = [
        ("top", vec!["top", home, "--depth", "2", "--limit", "10"]),
        (
            "tree",
            vec![
                "tree",
                home,
                "--depth",
                "2",
                "--min-pct",
                "5",
                "--limit",
                "20",
            ],
        ),
        ("by_type", vec!["by-type", home, "--examples", "2"]),
        (
            "stale",
            vec![
                "stale",
                home,
                "--older-than",
                "1y",
                "--min-size",
                "1M",
                "--limit",
                "10",
            ],
        ),
    ];
    for (name, mut args) in cases {
        args.extend(["--threads", "4"]);
        let (text, value) = json(&env, &args);
        assert_eq!(value["query"]["command"], args[0]);
        golden(
            &format!("{name}_json_verbs@{os}.snap"),
            &normalize(&text, &root),
        );
    }
}

#[test]
fn p1_cli_03_stale_atime_on_a_basic_scan_returns_attrs_not_collected() {
    let env = TestEnv::new();
    let root = env.fixtures().case_root("timestamps");
    // A saved basic scan, named with --scan, lacks access times.
    let (_, saved) = json(&env, &["scan", root.to_str().unwrap(), "--save"]);
    let id = saved["scan"]["id"].as_str().unwrap();
    let out = duscope(&env)
        .args(["stale", "--atime", "--json", "--scan", id])
        .arg(&root)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "attrs_not_collected");
    // With --attrs full it answers.
    let (_, value) = json(
        &env,
        &[
            "stale",
            "--atime",
            "--attrs",
            "full",
            "--min-size",
            "0",
            root.to_str().unwrap(),
        ],
    );
    assert!(
        value["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["atime"].is_string())
    );
}

#[test]
fn p1_cli_03_filters_are_reported_and_strict_fails_partial_reads() {
    let env = TestEnv::new();
    let fixtures = env.fixtures();
    let home = fs::canonicalize(fixtures.path("home")).unwrap();
    let (_, value) = json(
        &env,
        &[
            "top",
            home.to_str().unwrap(),
            "--files",
            "--glob",
            "*.mov",
            "--min-size",
            "1M",
            "--newer-than",
            "1y",
        ],
    );
    assert_eq!(
        value["query"]["filters"],
        serde_json::json!(["--glob=*.mov", "--min-size=1048576", "--newer-than=1y"])
    );
    assert!(value["entries"].as_array().unwrap().iter().all(|r| {
        Path::new(r["path"].as_str().unwrap())
            .extension()
            .is_some_and(|e| e == "mov")
    }));
    if fixtures.unreadable_effective() {
        let unreadable = fixtures.case_root("unreadable");
        duscope(&env)
            .args(["top", "--strict"])
            .arg(&unreadable)
            .assert()
            .code(4);
        duscope(&env).arg("top").arg(&unreadable).assert().code(0);
    }
}

#[test]
fn p1_cli_03_a_closed_pipe_under_long_output_exits_zero() {
    let env = TestEnv::new();
    // Every file of the fixture tree, one ndjson line each: far more than
    // a pipe holds, so the writer meets EPIPE.
    let mut child = env
        .cmd()
        .args(["top", "--files", "--format", "ndjson"])
        .arg(env.fixtures().root())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    // The read end closes here, with the rest unread.
    let out = child.wait_with_output().unwrap();
    assert!(first.starts_with("{\"type\":\"scan\""), "{first}");
    assert_eq!(out.status.code(), Some(0));
    // The footer goes to stderr in machine formats; nothing else does.
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.lines().count() <= 1, "{stderr}");
}

#[test]
fn p1_cli_03_top_reports_the_depth_it_listed_and_takes_a_file_root() {
    let env = TestEnv::new();
    let fixtures = env.fixtures();
    let tree = fixtures.case_root("empty");
    // Depth counts from 1: --depth 0 is a usage error, and top lists
    // depth 1 by default, and says so.
    let out = duscope(&env)
        .args(["top", "--depth", "0", "--json"])
        .arg(&tree)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let (_, top) = json(&env, &["top", tree.to_str().unwrap()]);
    assert_eq!(top["query"]["depth"], 1);
    // A file as the root: one row for top --files and tree, none for top.
    let file = fixtures.case_root("symlinks").join("target.txt");
    let file = file.to_str().unwrap();
    let (_, files) = json(&env, &["top", "--files", file]);
    assert_eq!(files["total_count"], 1);
    let (_, dirs) = json(&env, &["top", file]);
    assert_eq!(dirs["total_count"], 0);
    let (_, rows) = json(&env, &["tree", file]);
    assert_eq!(rows["entries"][0]["kind"], "file");
}

#[test]
fn p1_cli_03_by_type_merges_a_classes_file_over_the_vendored_one() {
    let env = TestEnv::new();
    let tree = env.fixtures().case_root("extensions");
    let tree = tree.to_str().unwrap();
    // The class whose examples hold `name`, and its file count.
    let class_of = |value: &serde_json::Value, name: &str| {
        value["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| {
                e["largest"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|x| x["path"].as_str().unwrap().ends_with(&format!("/{name}")))
            })
            .map(|e| {
                (
                    e["class"].as_str().unwrap().to_owned(),
                    e["file_count"].clone(),
                )
            })
            .unwrap()
    };
    let (_, vendored) = json(&env, &["by-type", "--examples", "30", tree]);
    assert_eq!(class_of(&vendored, "run.sh").0, "code");
    // A user's table: its rule wins, the vendored rules it does not name
    // stay.
    let classes = env.tmp_dir().join("classes.toml");
    fs::write(&classes, "[ext]\nsh = \"media\"\n").unwrap();
    let classes = classes.to_str().unwrap();
    let (_, merged) = json(
        &env,
        &["by-type", "--examples", "30", "--classes", classes, tree],
    );
    assert_eq!(class_of(&merged, "run.sh").0, "media");
    assert_eq!(
        class_of(&merged, "PHOTO.JPG"),
        ("media".to_owned(), 3.into())
    );
    assert_eq!(class_of(&merged, "a.tar.gz").0, "archives");
    // A malformed table is a usage error naming the file and the line.
    let bad = env.tmp_dir().join("bad.toml");
    fs::write(&bad, "[ext]\nsh = \"media\"\nrs = \"sideways\"\n").unwrap();
    let out = duscope(&env)
        .args(["by-type", "--json", "--classes"])
        .arg(&bad)
        .arg(tree)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "usage");
    let message = envelope["error"]["message"].as_str().unwrap();
    assert!(message.contains("bad.toml:3:"), "{message}");
}

#[test]
fn p1_cli_03_date_filters_are_reported_and_a_missing_zone_warns() {
    let env = TestEnv::new();
    let tree = env.fixtures().case_root("timestamps");
    let tree = tree.to_str().unwrap();
    let (_, value) = json(
        &env,
        &[
            "top",
            "--files",
            "--since",
            "2020-01-01",
            "--until",
            "2036-12-31T00:00:00Z",
            "--time",
            "ctime",
            tree,
        ],
    );
    assert_eq!(
        value["query"]["filters"],
        serde_json::json!([
            "--since=2020-01-01",
            "--until=2036-12-31T00:00:00Z",
            "--time=ctime"
        ])
    );
    assert_eq!(value["warnings"], serde_json::json!([]));
    // Without zoneinfo for the local zone, a YYYY-MM-DD date is read as
    // UTC midnight and tz_unavailable says so; RFC 3339 needs no zone.
    let out = duscope(&env)
        .env("TZ", "Nowhere/Bogus")
        .args(["top", "--files", "--json", "--since", "2020-01-01", tree])
        .output()
        .unwrap();
    assert!(out.status.success());
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let codes: Vec<&str> = envelope["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["tz_unavailable"]);
    let out = duscope(&env)
        .env("TZ", "Nowhere/Bogus")
        .args([
            "top",
            "--files",
            "--json",
            "--since",
            "2020-01-01T00:00:00Z",
            tree,
        ])
        .output()
        .unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["warnings"], serde_json::json!([]));
}

#[test]
fn p1_cli_03_a_limit_above_100_is_a_usage_error() {
    let env = TestEnv::new();
    let tree = env.fixtures().case_root("empty");
    for verb in ["top", "tree", "by-type", "stale"] {
        // Refused before the scan: a missing path does not get that far.
        let out = duscope(&env)
            .args([verb, "--json", "--limit", "101", "/nonexistent/duscope"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2), "{verb}");
        let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(envelope["error"]["code"], "usage");
        let hint = envelope["error"]["hint"].as_str().unwrap();
        assert!(hint.contains("--format ndjson"), "{hint}");
        duscope(&env)
            .args([verb, "--limit", "100"])
            .arg(&tree)
            .assert()
            .code(0);
    }
    // ndjson streams every row, whatever --limit says.
    duscope(&env)
        .args(["top", "--format", "ndjson", "--limit", "500"])
        .arg(&tree)
        .assert()
        .code(0);
}

#[test]
fn p1_cli_03_by_type_plain_carries_the_share_of_the_root() {
    let env = TestEnv::new();
    let out = duscope(&env)
        .args(["by-type", "--plain", "--header"])
        .arg(env.fixtures().case_root("extensions"))
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.lines();
    assert_eq!(
        lines.next(),
        Some("allocated_bytes\tapparent_bytes\tpct_of_root\tfile_count\tclass")
    );
    // Each class's share is its bytes over the root's total, which also
    // holds the directories' own blocks (4 KiB each on ext4, none on APFS).
    let scan = duscope(&env)
        .args(["scan", "--json"])
        .arg(env.fixtures().case_root("extensions"))
        .output()
        .unwrap();
    let envelope: serde_json::Value = serde_json::from_slice(&scan.stdout).unwrap();
    let total = envelope["scan"]["total_allocated_bytes"].as_f64().unwrap();
    for line in lines {
        let fields: Vec<&str> = line.split('\t').collect();
        let bytes: f64 = fields[0].parse().unwrap();
        let share: f64 = fields[2].parse().unwrap();
        assert!(
            (share - bytes * 100.0 / total).abs() < 0.1,
            "{line}\n{text}"
        );
    }
}

#[test]
fn p1_cli_03_by_type_rows_follow_the_sort_they_report() {
    let env = TestEnv::new();
    let tree = env.fixtures().case_root("extensions");
    let tree = tree.to_str().unwrap();
    // Each sort the flags ask for is the one `query.sort` reports, and the
    // rows follow it, `other` last.
    let cases: [(&[&str], &str); 3] = [
        (&[], "allocated_desc"),
        (&["--sort", "count"], "count_desc"),
        (&["--sort", "size", "-r"], "allocated_asc"),
    ];
    for (flags, sort) in cases {
        let args = [&["by-type"], flags, &[tree]].concat();
        let (_, value) = json(&env, &args);
        assert_eq!(value["query"]["sort"], sort, "{flags:?}");
        let rows = value["entries"].as_array().unwrap();
        let ranked: Vec<&serde_json::Value> =
            rows.iter().filter(|e| e["class"] != "other").collect();
        let key = |e: &serde_json::Value| -> (u64, String) {
            match sort {
                "count_desc" => (e["file_count"].as_u64().unwrap(), String::new()),
                _ => (e["allocated_bytes"].as_u64().unwrap(), String::new()),
            }
        };
        let ascending = sort.ends_with("_asc");
        for pair in ranked.windows(2) {
            let (a, b) = (key(pair[0]), key(pair[1]));
            assert!(
                if ascending { a <= b } else { a >= b },
                "{flags:?}: {} before {}",
                pair[0]["class"],
                pair[1]["class"]
            );
        }
        if let Some(i) = rows.iter().position(|e| e["class"] == "other") {
            assert_eq!(i, rows.len() - 1, "{flags:?}: other is last");
        }
        assert!(
            ranked.len() >= 3,
            "{flags:?}: the fixture has classes to order"
        );
    }
}

/// On macOS, where only the first read after a change moves a file's access
/// time, a file read since its last change and read again now keeps the
/// access time of that earlier read, and `stale --atime` leaves it out,
/// keeping the file no read followed; the warning names the rule it kept to.
/// A file whose access and modification times are equal keeps them through a
/// read, so it shows no read and is left out too. The tree lies on the volume of the test's temporary directory, mounted
/// as macOS mounts it (no `strictatime`). Its files' change times are now,
/// so the stale query asks from two hours later on the scan's own arena and
/// saved index, where a release build's clock is the real one; the verb is
/// asked for its volumes and its warning, which need no file to be stale.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "reads access times on the system's volume; DUSCOPE_TEST_PLATFORM=1"]
#[allow(clippy::too_many_lines)] // one volume, asked on both views and through the verbs
fn p5_core_21_macos_stale_atime_never_lists_a_file_read_since_its_change() {
    use std::os::unix::fs::MetadataExt;
    use std::time::{Duration, SystemTime};

    use duscope_core::query::{ArenaView, Filters, SizeKind, SortKey, StaleQuery, TreeView};

    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let env = TestEnv::new();
    let tree = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    fs::create_dir_all(&tree).unwrap();
    // 2020-01-01 and 2020-06-01, UTC.
    let (january, june) = (1_577_836_800u64, 1_590_969_600u64);
    let at = |secs: u64| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    // read-since.bin: written in January, read in June. unread.bin: read in
    // January, written in June, and not read since. read-at-equal-times.bin:
    // both times January, read again below.
    for (name, atime, mtime) in [
        ("read-since.bin", june, january),
        ("unread.bin", january, june),
        ("read-at-equal-times.bin", january, january),
    ] {
        let path = tree.join(name);
        fs::write(&path, vec![0u8; 1 << 20]).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                fs::FileTimes::new()
                    .set_accessed(at(atime))
                    .set_modified(at(mtime)),
            )
            .unwrap();
    }
    std::thread::sleep(Duration::from_secs(2));
    fs::read(tree.join("read-since.bin")).unwrap();
    let atime = fs::metadata(tree.join("read-since.bin")).unwrap().atime();
    assert_eq!(
        atime,
        i64::try_from(june).unwrap(),
        "the read moved the access time of a file read since its change: is {} mounted strictatime?",
        tree.display()
    );
    // A read moves only an access time earlier than the modification time.
    fs::read(tree.join("read-at-equal-times.bin")).unwrap();
    let equal = fs::metadata(tree.join("read-at-equal-times.bin")).unwrap();
    assert_eq!(
        (equal.atime(), equal.atime_nsec()),
        (equal.mtime(), equal.mtime_nsec()),
        "the read moved an access time equal to the modification time"
    );
    let opts = duscope_walk::WalkOptions {
        attrs: duscope_walk::Attrs::Full,
        ..duscope_walk::WalkOptions::default()
    };
    let provider = duscope_walk::provider(&opts).unwrap();
    let mut arena = duscope_core::arena::Arena::new(duscope_walk::Attrs::Full);
    duscope_walk::walk_with(provider.as_ref(), &tree, &opts, |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let rollup = duscope_core::rollup::roll_up(&mut arena);
    let first_read: Vec<u64> = arena
        .volumes()
        .iter()
        .filter(|v| v.atime_updates == Some(duscope_walk::AtimeUpdates::FirstRead))
        .map(|v| v.dev)
        .collect();
    assert_eq!(first_read.len(), 1, "{:?}", arena.volumes());
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let hour = timegrammar::parse_age("1h").unwrap();
    let ask = |first_read: Vec<u64>| StaleQuery {
        now: i64::try_from(now).unwrap() + 2 * hour,
        older_than: hour,
        atime: true,
        first_read,
        min_size: 0,
        filters: Filters::default(),
        sort: SortKey::Size,
        reverse: false,
        limit: Some(10),
        size: SizeKind::Allocated,
        after: None,
    };
    let names = |view: &dyn TreeView, q: &StaleQuery| {
        let mut names: Vec<String> = duscope_core::query::stale(view, q)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.name)
            .collect();
        names.sort();
        names
    };
    let meta = duscope_core::index::ScanMeta {
        scan_id: duscope_core::index::ScanId::new(b"atime", 1, [0; 8]),
        root: tree.as_os_str().as_encoded_bytes().to_vec(),
        root_as_given: tree.as_os_str().as_encoded_bytes().to_vec(),
        started_at: 1,
        finished_at: 2,
        options: "{}".to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
        thread_count: 1,
        size_kind: "allocated",
        volume_total: 0,
        volume_free: 0,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: 0,
        clones_unavailable: true,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.0.0".to_owned(),
    };
    let dir = env.tmp_dir().join("scans");
    fs::create_dir_all(&dir).unwrap();
    let id = duscope_core::index::IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    let index =
        duscope_core::index::Index::open(&duscope_core::index::index_path(&dir, &id)).unwrap();
    let live = ArenaView::new(&arena, &rollup, tree.clone());
    for view in [&live as &dyn TreeView, &index] {
        // Judged as a volume whose every read moves the access times, both.
        assert_eq!(
            names(view, &ask(Vec::new())),
            ["read-at-equal-times.bin", "read-since.bin", "unread.bin"]
        );
        assert_eq!(names(view, &ask(first_read.clone())), ["unread.bin"]);
    }
    // The verb says how the volume moves access times, and the rule.
    let (_, out) = json(
        &env,
        &[
            "stale",
            tree.to_str().unwrap(),
            "--atime",
            "--attrs",
            "full",
            "--min-size",
            "0",
            "--older-than",
            "1h",
        ],
    );
    let volumes = out["scan"]["volumes"].as_array().unwrap();
    assert_eq!(volumes.len(), 1, "{out}");
    assert_eq!(volumes[0]["atime_updates"], "first_read", "{out}");
    let warning = out["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "atime_unreliable")
        .unwrap_or_else(|| panic!("no atime_unreliable: {out}"));
    let message = warning["message"].as_str().unwrap();
    assert!(
        message.starts_with("only the first read after a change moves the access times on ")
            && message.ends_with(
                ", so stale kept a file there only when no read followed its last change"
            ),
        "{message}"
    );
    // `top --time atime` with a bound warns of the same volume, saying what
    // a listing shows there.
    let (_, out) = json(
        &env,
        &[
            "top",
            tree.to_str().unwrap(),
            "--files",
            "--time",
            "atime",
            "--older-than",
            "1h",
            "--attrs",
            "full",
        ],
    );
    let listed = out["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == "atime_unreliable")
        .unwrap_or_else(|| panic!("no atime_unreliable: {out}"));
    assert!(
        listed["message"]
            .as_str()
            .unwrap()
            .ends_with(", so a file read again since shows that first read"),
        "{out}"
    );
    assert_eq!(
        listed["hint"],
        "Run the query with --time mtime, which judges files by their modification times"
    );
}

/// `duscope ARGS --json`, refused as a usage error (exit 2): its error.
fn usage_error(env: &TestEnv, args: &[&str]) -> serde_json::Value {
    let out = duscope(env).args(args).arg("--json").output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(2),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "usage", "{args:?}: {envelope}");
    envelope["error"].clone()
}

/// `duscope ARGS --format ndjson`: its rows, and its last line.
fn streamed(env: &TestEnv, args: &[&str]) -> (Vec<serde_json::Value>, serde_json::Value) {
    let out = duscope(env)
        .args(args)
        .args(["--format", "ndjson"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<serde_json::Value> = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let end = lines.last().unwrap().clone();
    assert_eq!(end["type"], "end", "{args:?}: {end}");
    let rows = lines.into_iter().filter(|l| l["type"] == "entry").collect();
    (rows, end)
}

/// A tree of its own under `name`: six directories, `d0` to `d5`, each
/// with a file, of sizes that differ.
fn six_dirs(env: &TestEnv, name: &str) -> std::path::PathBuf {
    let root = env.work_dir().join(name);
    for i in 0..6_usize {
        let dir = root.join(format!("d{i}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("f"), vec![1_u8; (i + 1) * 10_000]).unwrap();
    }
    fs::canonicalize(root).unwrap()
}

/// A `--limit` typed holds for a stream, as for a page, and past 100 too:
/// only the cap is lifted; the configuration file's limit, which stands in
/// for the default of a page, does not cut a stream, which has none.
#[test]
fn p5_core_24a_a_typed_limit_holds_for_a_stream() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let root = root.to_str().unwrap();
    let (rows, end) = streamed(&env, &["top", root, "--limit", "3"]);
    assert_eq!(rows.len(), 3);
    assert_eq!(end["returned_count"], 3);
    assert_eq!(end["total_count"], 6);
    let (rows, _) = streamed(&env, &["top", root, "--limit", "500"]);
    assert_eq!(rows.len(), 6);
    let dir = env.xdg_config_home().join("duscope");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config.toml"), "[defaults]\nlimit = 2\n").unwrap();
    let (rows, _) = streamed(&env, &["top", root]);
    assert_eq!(rows.len(), 6, "the configured limit cut the stream");
    let (_, page) = json(&env, &["top", root]);
    assert_eq!(page["entries"].as_array().unwrap().len(), 2);
    let (rows, _) = streamed(&env, &["top", root, "--limit", "4"]);
    assert_eq!(rows.len(), 4);
}

/// The hint of a `--limit` past a page's 100 works as it says: a stream and
/// a file take that many rows, and `--all`, which does not go with
/// `--limit`, every row in its place.
#[test]
fn p5_core_24a_the_hint_of_a_limit_past_100_works_as_it_says() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let root = root.to_str().unwrap();
    for verb in ["top", "tree", "by-type", "stale", "caches"] {
        let error = usage_error(&env, &[verb, root, "--limit", "101"]);
        assert_eq!(
            error["hint"],
            "Rerun duscope with --format ndjson or -o FILE to take that many rows, or with --all \
             in place of --limit for every row",
            "{verb}"
        );
    }
    let file = env.work_dir().join("rows");
    let ways: [&[&str]; 3] = [
        &["--limit", "101", "--format", "ndjson"],
        &["--limit", "101", "-o", file.to_str().unwrap()],
        &["--all"],
    ];
    for way in ways {
        duscope(&env).args(["top", root]).args(way).assert().code(0);
    }
    usage_error(&env, &["top", root, "--limit", "101", "--all"]);
}

/// `diff` counts its rows as the other lists do: a typed limit holds for a
/// stream, and the configuration file's does not cut one.
#[test]
fn p5_core_24a_diff_takes_the_lists_limit() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let save = || {
        let (_, saved) = json(&env, &["scan", root.to_str().unwrap(), "--save"]);
        saved["scan"]["id"].as_str().unwrap().to_owned()
    };
    let old = save();
    for i in 0..6 {
        fs::write(root.join(format!("d{i}/g")), vec![2_u8; 50_000]).unwrap();
    }
    let new = save();
    let (rows, end) = streamed(&env, &["diff", &old, &new, "--limit", "1"]);
    assert_eq!(rows.len(), 1);
    assert_eq!(end["returned_count"], 1);
    let (all, _) = streamed(&env, &["diff", &old, &new]);
    assert!(all.len() > 1, "{all:?}");
    let dir = env.xdg_config_home().join("duscope");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config.toml"), "[defaults]\nlimit = 1\n").unwrap();
    let (rows, _) = streamed(&env, &["diff", &old, &new]);
    assert_eq!(rows.len(), all.len(), "the configured limit cut the stream");
    let (_, page) = json(&env, &["diff", &old, &new]);
    assert_eq!(page["entries"].as_array().unwrap().len(), 1);
    let error = usage_error(&env, &["diff", &old, &new, "--limit", "101"]);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .starts_with("--limit 101 ")
    );
}

/// A file and a hard link to it: the link charged with its bytes has its
/// share of the root in `top --files` as in `tree`, and the other link a
/// share of nothing in both, so the shares add up.
#[test]
fn p5_core_24a_a_hard_linked_files_shares_agree_in_top_and_tree() {
    let env = TestEnv::new();
    let root = env.work_dir().join("linked");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::create_dir_all(root.join("b")).unwrap();
    fs::write(root.join("a/f"), vec![1_u8; 100_000]).unwrap();
    fs::hard_link(root.join("a/f"), root.join("b/g")).unwrap();
    let root = fs::canonicalize(root).unwrap();
    let root = root.to_str().unwrap();
    let shares = |value: &serde_json::Value| -> Vec<(String, f64)> {
        let mut rows: Vec<(String, f64)> = value["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == "file")
            .map(|e| {
                let path = e["path"].as_str().unwrap();
                let rel = path.strip_prefix(root).unwrap_or(path).to_owned();
                (rel, e["pct_of_root"].as_f64().unwrap())
            })
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    };
    let (_, top) = json(&env, &["top", "--files", root]);
    let (_, tree) = json(&env, &["tree", "--depth", "2", root]);
    let (top, tree) = (shares(&top), shares(&tree));
    assert_eq!(top, tree);
    assert_eq!(top.len(), 2, "{top:?}");
    let charged: Vec<f64> = top
        .iter()
        .map(|(_, pct)| *pct)
        .filter(|&p| p > 0.0)
        .collect();
    assert_eq!(charged.len(), 1, "{top:?}");
}

/// `tree --min-pct` takes a share from 0 to 100; anything else is a usage
/// error that names the flag.
#[test]
fn p5_core_24a_min_pct_outside_0_to_100_is_a_usage_error() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let root = root.to_str().unwrap();
    for pct in ["nan", "NaN", "inf", "-inf", "-1", "101", "100.5", "x"] {
        let flag = format!("--min-pct={pct}");
        let error = usage_error(&env, &["tree", root, &flag]);
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("--min-pct"), "{pct}: {message}");
    }
    let error = usage_error(&env, &["tree", root, "--min-pct", "-1"]);
    assert!(error["message"].as_str().unwrap().contains("--min-pct"));
    for pct in ["0", "0.96", "100"] {
        json(&env, &["tree", root, "--min-pct", pct]);
    }
}

/// Depth counts from 1 on every list verb: `--depth 0` on `top` and
/// `tree` and `--max-depth 0` on `by-type`, `stale` and `caches` are usage
/// errors that name the flag.
#[test]
fn p5_core_24a_a_depth_of_0_is_a_usage_error_on_every_list_verb() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let root = root.to_str().unwrap();
    for (args, flag) in [
        (vec!["top", "--depth", "0"], "--depth"),
        (vec!["top", "--files", "--depth=0"], "--depth"),
        (vec!["tree", "--depth", "0"], "--depth"),
        (vec!["by-type", "--max-depth", "0"], "--max-depth"),
        (vec!["stale", "--max-depth", "0"], "--max-depth"),
        (vec!["caches", "--max-depth", "0"], "--max-depth"),
    ] {
        let mut args = args.clone();
        args.push(root);
        let error = usage_error(&env, &args);
        let message = error["message"].as_str().unwrap();
        assert!(message.contains(flag), "{args:?}: {message}");
    }
}

/// `--depth` is how deep `top` and `tree` list, and only that: they take
/// no `--max-depth`. `by-type`, `stale` and `caches`, which filter by
/// depth, take `--max-depth` alone, and record it among the filters.
#[test]
fn p5_core_24a_max_depth_filters_and_depth_lists() {
    let env = TestEnv::new();
    let root = env.work_dir().join("deep");
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::write(root.join("top.bin"), vec![1_u8; 10_000]).unwrap();
    fs::write(root.join("a/mid.bin"), vec![1_u8; 10_000]).unwrap();
    fs::write(root.join("a/b/low.bin"), vec![1_u8; 10_000]).unwrap();
    let root = fs::canonicalize(root).unwrap();
    let root = root.to_str().unwrap();
    let files = |value: &serde_json::Value| -> u64 {
        value["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["file_count"].as_u64().unwrap())
            .sum()
    };
    let (_, all) = json(&env, &["by-type", root]);
    assert_eq!(files(&all), 3);
    for (max, count) in [("1", 1), ("2", 2), ("3", 3)] {
        let (_, value) = json(&env, &["by-type", root, "--max-depth", max]);
        assert_eq!(files(&value), count, "--max-depth {max}");
        assert_eq!(value["query"]["depth"], serde_json::Value::Null);
        assert_eq!(
            value["query"]["filters"],
            serde_json::json!([format!("--max-depth={max}")])
        );
    }
    let (_, stale) = json(
        &env,
        &[
            "stale",
            root,
            "--older-than",
            "0h",
            "--min-size",
            "0",
            "--max-depth",
            "2",
        ],
    );
    let names: Vec<&str> = stale["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert!(
        !names.contains(&"low.bin") && names.contains(&"mid.bin"),
        "{names:?}"
    );
    json(&env, &["caches", root, "--max-depth", "2"]);
    for args in [
        ["top", "--max-depth", "2"],
        ["tree", "--max-depth", "2"],
        ["by-type", "--depth", "2"],
        ["stale", "--depth", "2"],
        ["caches", "--depth", "2"],
    ] {
        let mut args = args.to_vec();
        args.push(root);
        usage_error(&env, &args);
    }
    let (_, top) = json(&env, &["top", root, "--depth", "2"]);
    assert_eq!(top["query"]["depth"], 2);
    let (_, tree) = json(&env, &["tree", root, "--depth", "1"]);
    assert_eq!(tree["query"]["depth"], 1);
}

/// A `--type` that names only kinds a verb's rows never are is a usage
/// error that names the flag; one that names a kind they can be is taken,
/// the others besides it.
#[test]
fn p5_core_24a_a_type_no_row_can_be_is_a_usage_error() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let root = root.to_str().unwrap();
    for args in [
        vec!["top", "--type", "file"],
        vec!["top", "--type", "symlink"],
        vec!["top", "--type", "other"],
        vec!["top", "--type", "file,symlink,other"],
        vec!["top", "--files", "--type", "dir"],
        vec!["by-type", "--type", "dir"],
        vec!["stale", "--type", "dir"],
        vec!["caches", "--type", "file"],
        vec!["caches", "--type", "symlink,other"],
    ] {
        let mut args = args.clone();
        args.push(root);
        let error = usage_error(&env, &args);
        let message = error["message"].as_str().unwrap();
        assert!(message.starts_with("--type "), "{args:?}: {message}");
    }
    for args in [
        vec!["top", "--type", "dir"],
        vec!["top", "--type", "file,dir"],
        vec!["top", "--files", "--type", "file"],
        vec!["top", "--files", "--type", "file,dir"],
        vec!["by-type", "--type", "file,dir"],
        vec!["stale", "--type", "symlink"],
        vec!["caches", "--type", "dir"],
        vec!["tree", "--type", "file"],
        vec!["tree", "--type", "dir"],
    ] {
        let mut args = args.clone();
        args.push(root);
        json(&env, &args);
    }
}

/// `by-type`'s rows are classes, which have no path: `--sort path` is a
/// usage error.
#[test]
fn p5_core_24a_by_type_refuses_sort_path() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let root = root.to_str().unwrap();
    for args in [
        vec!["by-type", "--sort", "path"],
        vec!["by-type", "--sort", "path", "-r"],
    ] {
        let mut args = args.clone();
        args.push(root);
        let error = usage_error(&env, &args);
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .starts_with("--sort path "),
            "{error}"
        );
    }
}

/// A verb's help names no flag that the verb does not take: `--type`'s text
/// is every list verb's, and `--files` is `top`'s alone. `--limit`'s says
/// what a stream takes.
#[test]
fn p5_core_24a_a_list_verbs_help_names_its_own_flags() {
    let env = TestEnv::new();
    for verb in ["top", "tree", "by-type", "stale", "caches"] {
        let out = duscope(&env).args([verb, "--help"]).output().unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        // stale's names the command that judges by the modification time
        // alone.
        let own = text.replace("duscope top --files --older-than AGE", "");
        assert_eq!(own.contains("--files"), verb == "top", "{verb}: {text}");
        assert!(
            text.contains("--format ndjson streams every row, or any N"),
            "{verb}: {text}"
        );
    }
}

/// A class's examples of one size rank by path, as every list ranks its
/// ties: `a/y.bin` before `z.bin`, in whichever order the two were made,
/// from a scan run now and from the scan it saved, of the tree and of the
/// directory that holds them.
#[test]
fn p5_core_24a_by_types_examples_of_one_size_rank_by_path() {
    let env = TestEnv::new();
    for (i, first) in ["z.bin", "a/y.bin"].into_iter().enumerate() {
        let root = env.work_dir().join(format!("order{i}"));
        let sub = root.join("s");
        fs::create_dir_all(sub.join("a")).unwrap();
        let second = if first == "z.bin" { "a/y.bin" } else { "z.bin" };
        for name in [first, second] {
            fs::write(sub.join(name), vec![1_u8; 20_000]).unwrap();
        }
        let root = fs::canonicalize(&root).unwrap();
        let top = root.to_str().unwrap();
        json(&env, &["scan", top, "--save"]);
        for path in [root.clone(), root.join("s")] {
            let path = path.to_str().unwrap();
            // A scan run now, and the saved scan read back.
            for run in ["--no-save", "--no-scan"] {
                let (_, value) = json(&env, &["by-type", path, "--examples", "1", run]);
                let class = value["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|e| e["file_count"] == 2)
                    .unwrap_or_else(|| panic!("{value}"));
                let example = class["largest"][0]["path"].as_str().unwrap();
                assert!(
                    example.ends_with("/s/a/y.bin"),
                    "{first} first, {path}, {run}: {example}"
                );
            }
        }
    }
}

/// `stale --atime` implies `--attrs full`: on the default basic scan it
/// scans with access times and answers; a saved scan without them, named
/// with `--scan`, still says what it lacks.
#[test]
fn p5_core_24a_stale_atime_scans_with_full_attributes() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let root = root.to_str().unwrap();
    let (_, value) = json(
        &env,
        &[
            "stale",
            root,
            "--atime",
            "--older-than",
            "0h",
            "--min-size",
            "0",
        ],
    );
    let rows = value["entries"].as_array().unwrap();
    assert_eq!(rows.len(), 6, "{value}");
    assert!(rows.iter().all(|r| r["atime"].is_string()), "{value}");
    assert_eq!(value["scan"]["attrs"], "full", "{value}");
    let (_, basic) = json(&env, &["scan", root, "--save"]);
    let id = basic["scan"]["id"].as_str().unwrap();
    let out = duscope(&env)
        .args(["stale", root, "--atime", "--scan", id, "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "attrs_not_collected");
}

/// `--atime` and a typed `--attrs basic` contradict each other, so the two
/// are a usage error that names both; each alone, and `--atime` beside
/// `--attrs full`, is taken.
#[test]
fn p5_core_24a_stale_refuses_atime_beside_a_typed_attrs_basic() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let root = root.to_str().unwrap();
    for args in [
        ["stale", root, "--atime", "--attrs", "basic"],
        ["stale", root, "--attrs=basic", "--atime", "--no-save"],
    ] {
        let error = usage_error(&env, &args);
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("--atime") && message.contains("--attrs basic"),
            "{error}"
        );
        assert_eq!(
            error["hint"],
            "Run duscope stale --atime without --attrs basic"
        );
    }
    let taken: [(&[&str], &str); 3] = [
        (&["stale", root, "--attrs", "basic"], "basic"),
        (&["stale", root, "--atime", "--attrs", "full"], "full"),
        (&["stale", root, "--atime"], "full"),
    ];
    for (args, attrs) in taken {
        let (_, value) = json(&env, args);
        assert_eq!(value["scan"]["attrs"], attrs, "{args:?}: {value}");
    }
}

/// The configuration file's `attrs = "basic"` is a default, which `--atime`
/// overrides as a flag does.
#[test]
fn p5_core_24a_stale_atime_overrides_a_configured_attrs_basic() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let root = root.to_str().unwrap();
    let dir = env.xdg_config_home().join("duscope");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("config.toml"), "[defaults]\nattrs = \"basic\"\n").unwrap();
    let (_, value) = json(&env, &["stale", root]);
    assert_eq!(value["scan"]["attrs"], "basic", "{value}");
    let (_, value) = json(&env, &["stale", root, "--atime"]);
    assert_eq!(value["scan"]["attrs"], "full", "{value}");
}

/// `duscope ARGS --json`, refused as `attrs_not_collected` (exit 1): its
/// hint.
fn lacks_attrs(env: &TestEnv, args: &[&str]) -> String {
    let out = duscope(env).args(args).arg("--json").output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(1),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        envelope["error"]["code"], "attrs_not_collected",
        "{args:?}: {envelope}"
    );
    envelope["error"]["hint"].as_str().unwrap().to_owned()
}

/// The hint of `attrs_not_collected` works as it says. Where the command
/// chose its scan, `--attrs full` is enough; a scan named with `--scan` or a
/// `--cursor` is read whatever attributes it holds, so the flag goes in its
/// place.
#[test]
fn p5_core_24a_the_full_attributes_hint_works_as_it_says() {
    let env = TestEnv::new();
    let root = six_dirs(&env, "tree");
    let root = root.to_str().unwrap();
    let save = |flags: &[&str]| {
        let (_, value) = json(&env, &[&["scan", root, "--save"], flags].concat());
        value["scan"]["id"].as_str().unwrap().to_owned()
    };
    let with = |ask: &[&str], flags: &[&str]| -> Vec<String> {
        ask.iter().chain(flags).map(|&a| a.to_owned()).collect()
    };
    let refused = |ask: &[&str], flags: &[&str]| {
        let args = with(ask, flags);
        lacks_attrs(&env, &args.iter().map(String::as_str).collect::<Vec<_>>())
    };
    let answers = |ask: &[&str], flags: &[&str]| {
        let args = with(ask, flags);
        json(&env, &args.iter().map(String::as_str).collect::<Vec<_>>()).1
    };
    let chosen = "Rerun the command with --attrs full";
    let named = "Rerun the command with --attrs full in place of --scan, or with --scan naming a \
                 scan taken with --attrs full";
    let basic = save(&[]);
    let old = ["--time", "atime", "--older-than", "0h"];
    let asks: [Vec<&str>; 4] = [
        [&["top", root, "--files"][..], &old].concat(),
        [&["tree", root][..], &old].concat(),
        [&["by-type", root][..], &old].concat(),
        vec!["stale", root, "--fields", "path,atime"],
    ];
    for ask in &asks {
        for scan in [&["--no-save"][..], &["--scan", "latest"]] {
            assert_eq!(refused(ask, scan), chosen, "{ask:?} {scan:?}");
        }
        answers(ask, &["--no-save", "--attrs", "full"]);
    }
    let full = save(&["--attrs", "full"]);
    let stale = ["stale", root, "--atime", "--older-than", "0h"];
    for ask in asks.iter().map(Vec::as_slice).chain([&stale[..]]) {
        assert_eq!(refused(ask, &["--scan", &basic]), named, "{ask:?}");
        // What the hint replaces: the flag beside the scan it names.
        refused(ask, &["--scan", &basic, "--attrs", "full"]);
        answers(ask, &["--attrs", "full"]);
        answers(ask, &["--scan", &full]);
    }
    answers(&asks[0], &["--scan", "latest", "--attrs", "full"]);

    // Without a path the named scan is read at its root, which the flag in
    // its place needs.
    assert_eq!(
        refused(&["stale", "--atime"], &["--scan", &basic]),
        "Rerun the command with the scan's path and --attrs full in place of --scan, or with \
         --scan naming a scan taken with --attrs full"
    );

    // A cursor names its scan too.
    let first = ["stale", root, "--older-than", "0h", "--min-size", "0"];
    let first = [&first[..], &["--limit", "2"]].concat();
    let page = answers(&first, &["--scan", &basic]);
    let cursor = page["next_cursor"].as_str().unwrap();
    let next = [&first[..], &["--fields", "path,atime"]].concat();
    let paged = ["--cursor", cursor];
    assert_eq!(
        refused(&next, &paged),
        "Rerun the command with --attrs full in place of --cursor"
    );
    assert_eq!(
        refused(&next, &["--scan", &basic, "--cursor", cursor]),
        "Rerun the command with --attrs full in place of --scan and --cursor"
    );
    answers(&next, &["--attrs", "full"]);

    // export writes its failure on stderr.
    let export = ["export", root, "--format", "qdirstat"];
    let out = duscope(&env)
        .args(export)
        .args(["--scan", &basic])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains(named), "{stderr}");
    for way in [["--attrs", "full"], ["--scan", &full]] {
        duscope(&env).args(export).args(way).assert().code(0);
    }
}
