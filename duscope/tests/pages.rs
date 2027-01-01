//! P2-QRY-02: the phase-1 verbs on a saved scan answer as on the scan run
//! for them, and match the phase-1 goldens; pages join into the list;
//! cursors of another query or scan are refused; `--fields`, `--detail`,
//! `-o FILE`, `--max-chars` and `--all`. P5-CORE-23: a later page answers
//! the first page's query, its ages measured from that page's instant and
//! its zone and size kind bound; a cursor that counts its page past the
//! list, or that is not the text duscope writes, is refused; `--limit 0`
//! counts.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Output;

use duscope_testkit::{TestEnv, golden, replace_values};
use serde_json::Value;

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn json(env: &TestEnv, args: &[&str]) -> Value {
    let mut args = args.to_vec();
    args.push("--json");
    ok(&run(env, &args))
}

fn error_code(out: &Output) -> String {
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    value["error"]["code"].as_str().unwrap().to_owned()
}

/// The home tree, saved; its root and the scan's id.
fn saved_home(env: &TestEnv) -> (String, String) {
    let home = fs::canonicalize(env.fixtures().path("home")).unwrap();
    let home = home.to_str().unwrap().to_owned();
    let saved = json(env, &["scan", &home, "--save", "--threads", "4"]);
    (home, saved["scan"]["id"].as_str().unwrap().to_owned())
}

/// P1-CLI-03's normalisation: the shared one, and the files' ctimes.
fn normalize(text: &str, root: &Path) -> String {
    let mut text = duscope_testkit::normalize(text, root);
    replace_values(&mut text, "\"ctime\":\"", '"', "<built>");
    text
}

#[test]
fn p2_qry_02_a_saved_scan_answers_the_phase_1_goldens() {
    let env = TestEnv::new();
    let (home, id) = saved_home(&env);
    let os = std::env::consts::OS;
    // P1-CLI-03's cases (duscope/tests/verbs.rs), read from the index.
    let cases: [(&str, Vec<&str>); 4] = [
        ("top", vec!["top", &home, "--depth", "2", "--limit", "10"]),
        (
            "tree",
            vec![
                "tree",
                &home,
                "--depth",
                "2",
                "--min-pct",
                "5",
                "--limit",
                "20",
            ],
        ),
        ("by_type", vec!["by-type", &home, "--examples", "2"]),
        (
            "stale",
            vec![
                "stale",
                &home,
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
        args.extend(["--scan", &id, "--json"]);
        let out = run(&env, &args);
        ok(&out);
        let text = String::from_utf8(out.stdout).unwrap();
        golden(
            &format!("{name}_json_verbs@{os}.snap"),
            &normalize(&text, Path::new(&home)),
        );
    }
}

#[test]
fn p2_qry_02_a_saved_scan_answers_as_a_fresh_one() {
    let env = TestEnv::new();
    let (home, id) = saved_home(&env);
    // A fresh scan: an empty index directory and nothing saved.
    let empty = env.tmp_dir().join("empty-index");
    fs::create_dir_all(&empty).unwrap();
    let empty = empty.to_str().unwrap();
    for args in [
        vec!["top", home.as_str(), "--depth", "3", "--limit", "100"],
        vec!["top", home.as_str(), "--files", "--limit", "100"],
        vec!["top", home.as_str(), "--files", "--glob", "*.jpg"],
        vec!["tree", home.as_str(), "--depth", "3", "--limit", "100"],
        vec!["by-type", home.as_str(), "--examples", "3"],
        vec![
            "by-type",
            home.as_str(),
            "--examples",
            "3",
            "--sort",
            "count",
        ],
        vec![
            "stale",
            home.as_str(),
            "--older-than",
            "30d",
            "--min-size",
            "0",
        ],
        vec!["caches", home.as_str(), "--min-size", "0", "--limit", "100"],
    ] {
        // Whole envelopes, however long.
        let mut args = args.clone();
        args.extend(["--max-chars", "0"]);
        let mut saved_args = args.clone();
        saved_args.extend(["--scan", &id]);
        let saved = json(&env, &saved_args);
        let mut fresh_args = args.clone();
        fresh_args.extend(["--index-dir", empty, "--no-save", "--threads", "4"]);
        let fresh = json(&env, &fresh_args);
        for key in ["entries", "total_count", "truncated", "query"] {
            assert_eq!(saved[key], fresh[key], "{args:?}: {key}");
        }
        assert!(
            saved["scan"]["id"].is_string(),
            "{args:?}: {}",
            saved["scan"]
        );
        assert!(fresh["scan"]["id"].is_null(), "{args:?}: {}", fresh["scan"]);
    }
}

/// The paths of the first `want` rows of `args`, read in pages of 7, and
/// whether every page agreed on the total and on whether rows remained.
fn paged(env: &TestEnv, args: &[&str], want: usize) -> Vec<String> {
    let mut rows = Vec::new();
    let mut cursor: Option<String> = None;
    let mut total = None;
    while rows.len() < want {
        let mut page_args = args.to_vec();
        page_args.extend(["--limit", "7"]);
        if let Some(cursor) = &cursor {
            page_args.extend(["--cursor", cursor]);
        }
        let page = json(env, &page_args);
        let entries = page["entries"].as_array().unwrap();
        rows.extend(entries.iter().map(|e| {
            e["path"]
                .as_str()
                .or_else(|| e["class"].as_str())
                .unwrap()
                .to_owned()
        }));
        let count = page["total_count"].as_u64().unwrap();
        assert_eq!(*total.get_or_insert(count), count, "{args:?}");
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        assert_eq!(page["truncated"], cursor.is_some(), "{args:?}");
        if cursor.is_none() {
            assert_eq!(rows.len() as u64, count, "{args:?}");
            break;
        }
    }
    rows
}

#[test]
fn p2_qry_02_pages_join_into_the_list() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    for args in [
        vec!["top", home.as_str(), "--files"],
        vec!["top", home.as_str(), "--files", "--sort", "path", "-r"],
        vec!["top", home.as_str(), "--files", "--glob", "*.jpg"],
        vec!["top", home.as_str(), "--depth", "3"],
        vec![
            "stale",
            home.as_str(),
            "--older-than",
            "1y",
            "--min-size",
            "0",
        ],
        vec!["caches", home.as_str(), "--min-size", "0"],
    ] {
        // The whole list, however long its paths: 60 rows under a long
        // temporary directory pass the default 24,000 characters and spill.
        let mut whole = args.clone();
        whole.extend(["--limit", "60", "--max-chars", "0"]);
        let list: Vec<String> = json(&env, &whole)["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap().to_owned())
            .collect();
        assert!(!list.is_empty(), "{args:?}");
        let pages = paged(&env, &args, list.len());
        assert_eq!(pages[..list.len()], list[..], "{args:?}");
    }
}

#[test]
fn p2_qry_02_a_cursor_of_another_query_or_scan_is_refused() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let page = json(&env, &["top", &home, "--files", "--limit", "2"]);
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    // Another query: directories, not files.
    let out = run(
        &env,
        &["top", &home, "--limit", "2", "--cursor", &cursor, "--json"],
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(error_code(&out), "invalid_cursor");
    // Another scan.
    let other = json(&env, &["scan", &home, "--save"]);
    let other = other["scan"]["id"].as_str().unwrap();
    let out = run(
        &env,
        &[
            "top", &home, "--files", "--limit", "2", "--cursor", &cursor, "--scan", other, "--json",
        ],
    );
    assert_eq!(error_code(&out), "invalid_cursor");
    // Not a cursor; a verb that does not page.
    let out = run(&env, &["top", &home, "--cursor", "bogus!", "--json"]);
    assert_eq!(error_code(&out), "invalid_cursor");
    let out = run(&env, &["tree", &home, "--cursor", &cursor, "--json"]);
    assert_eq!(error_code(&out), "invalid_cursor");
    // The cursor itself still pages.
    let next = json(
        &env,
        &["top", &home, "--files", "--limit", "2", "--cursor", &cursor],
    );
    assert_eq!(next["entries"].as_array().unwrap().len(), 2);
}

#[test]
fn p2_qry_02_fields_choose_the_fields_and_their_order() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let listed = json(
        &env,
        &[
            "top",
            &home,
            "--files",
            "--limit",
            "3",
            "--fields",
            "allocated_bytes,name",
        ],
    );
    let text = serde_json::to_string(&listed["entries"][0]).unwrap();
    assert!(text.starts_with("{\"allocated_bytes\":"), "{text}");
    assert_eq!(listed["entries"][0].as_object().unwrap().len(), 2);
    // --plain writes them in that order; --detail writes them all.
    let out = run(
        &env,
        &[
            "top",
            &home,
            "--limit",
            "2",
            "--plain",
            "--header",
            "--fields",
            "name,path",
        ],
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("name\tpath\n"), "{text}");
    let out = run(
        &env,
        &[
            "top", &home, "--limit", "2", "--plain", "--header", "--detail",
        ],
    );
    let header = String::from_utf8(out.stdout).unwrap();
    assert!(
        header.starts_with("path\tname\tname_raw\tkind\tdepth\t"),
        "{header}"
    );
    // help lists them; an unknown one is refused before any scan.
    let help = json(&env, &["stale", "--fields", "help"]);
    assert!(help["fields"].as_array().unwrap().contains(&"atime".into()));
    let out = run(
        &env,
        &["top", "/nonexistent/duscope", "--fields", "nope", "--json"],
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(error_code(&out), "unknown_field");
    // A basic scan has no access times to give.
    let out = run(&env, &["stale", &home, "--fields", "path,atime", "--json"]);
    assert_eq!(error_code(&out), "attrs_not_collected");
}

#[test]
fn p2_qry_02_a_file_takes_more_rows_than_a_list() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let file = env.tmp_dir().join("top.json");
    let out = run(
        &env,
        &[
            "top",
            &home,
            "--files",
            "--limit",
            "150",
            "-o",
            file.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(out.status.success());
    assert!(out.stdout.is_empty());
    let written: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(written["entries"].as_array().unwrap().len(), 150);
    // Without -o, 150 is refused.
    let out = run(&env, &["top", &home, "--limit", "150", "--json"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn p2_qry_02_a_long_envelope_spills_to_a_file() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let args = ["top", home.as_str(), "--files", "--limit", "100"];
    let mut spilled_args = args.to_vec();
    spilled_args.extend(["--max-chars", "2000"]);
    let stub = json(&env, &spilled_args);
    assert_eq!(stub["ok"], true);
    assert_eq!(stub["spilled"]["rows"], 100);
    assert_eq!(stub["preview"].as_array().unwrap().len(), 5);
    assert!(stub["entries"].is_null());
    assert!(
        stub["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "spilled")
    );
    let path = Path::new(stub["spilled"]["path"].as_str().unwrap());
    assert!(path.starts_with(env.index_dir().join("out")), "{path:?}");
    let meta = fs::metadata(path).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(meta.len(), stub["spilled"]["bytes"].as_u64().unwrap());
    let whole: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(whole["entries"].as_array().unwrap().len(), 100);
    assert_eq!(whole["entries"][0], stub["preview"][0]);
    // The default holds 24,000 characters; 0 never spills.
    let mut never = args.to_vec();
    never.extend(["--max-chars", "0"]);
    assert_eq!(json(&env, &never)["entries"].as_array().unwrap().len(), 100);
}

#[test]
fn p2_qry_02_all_streams_every_row() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let total = json(&env, &["top", &home, "--files", "--limit", "1"])["total_count"]
        .as_u64()
        .unwrap();
    let out = run(&env, &["top", &home, "--files", "--all"]);
    assert!(out.status.success());
    let lines = String::from_utf8(out.stdout).unwrap();
    // The scan line, every row, and the end line.
    assert_eq!(lines.lines().count() as u64, total + 2);
    let out = run(&env, &["top", &home, "--files", "--all", "--json"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn p2_qry_02_what_the_review_found() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    // --limit 0: no row, and rows remain.
    let none = json(&env, &["top", &home, "--files", "--limit", "0"]);
    assert_eq!(none["returned_count"], 0);
    assert_eq!(none["truncated"], true);
    // A field named twice is written once; no field at all is refused.
    let twice = json(
        &env,
        &["top", &home, "--limit", "1", "--fields", "path,path,name"],
    );
    let text = serde_json::to_string(&twice["entries"][0]).unwrap();
    assert_eq!(text.matches("\"path\"").count(), 1, "{text}");
    let out = run(&env, &["top", &home, "--fields", ",", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    // A spilled envelope's preview has the chosen fields only.
    let stub = json(
        &env,
        &[
            "top",
            &home,
            "--files",
            "--limit",
            "100",
            "--fields",
            "path",
            "--max-chars",
            "500",
        ],
    );
    assert_eq!(stub["preview"][0].as_object().unwrap().len(), 1);
    // A cursor whose count of rows seen was tampered with is refused,
    // without a panic.
    let page = json(&env, &["top", &home, "--files", "--limit", "2"]);
    let cursor = page["next_cursor"].as_str().unwrap();
    let text = decode(cursor);
    let mut wire: Value = serde_json::from_slice(&text).unwrap();
    wire["seen"] = u64::MAX.into();
    let forged = encode(&serde_json::to_vec(&wire).unwrap());
    let next = run(
        &env,
        &[
            "top", &home, "--files", "--limit", "2", "--cursor", &forged, "--json",
        ],
    );
    assert_eq!(next.status.code(), Some(2));
    assert_eq!(error_code(&next), "invalid_cursor");
}

const URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// base64url without padding, as cursors are written.
fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..=chunk.len() {
            out.push(char::from(URL[(n >> (18 - 6 * i)) as usize & 63]));
        }
    }
    out
}

/// The bytes of base64url `text`.
fn decode(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for byte in text.bytes() {
        let value = URL.iter().position(|&a| a == byte).unwrap();
        acc = (acc << 6) | u32::try_from(value).unwrap();
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).unwrap());
        }
    }
    out
}

/// `args` run with `vars` set over the test environment's.
fn run_with(env: &TestEnv, args: &[&str], vars: &[(&str, &str)]) -> Output {
    let mut cmd = env.cmd();
    cmd.args(args);
    for (name, value) in vars {
        cmd.env(name, value);
    }
    cmd.output().unwrap()
}

/// The JSON a cursor's text holds, as text.
fn wire_of(cursor: &str) -> String {
    String::from_utf8(decode(cursor)).unwrap()
}

/// `cursor` with the number after `"key":` in its JSON replaced by `value`
/// (nothing else moved, so the text stays as a cursor is written), or the
/// key and its value dropped where `value` is `None`.
fn with_number(cursor: &str, key: &str, value: Option<&str>) -> String {
    let wire = wire_of(cursor);
    let at = wire.find(&format!("\"{key}\":")).unwrap();
    let start = at + key.len() + 3;
    let end = start
        + wire[start..]
            .find(|c: char| c != '-' && !c.is_ascii_digit())
            .unwrap();
    let edited = match value {
        Some(value) => format!("{}{value}{}", &wire[..start], &wire[end..]),
        // The comma before it goes with it.
        None => format!("{}{}", &wire[..at - 1], &wire[end..]),
    };
    encode(edited.as_bytes())
}

/// The fixture's instant, `hours` later, RFC 3339.
fn hours_after(env: &TestEnv, hours: u32) -> String {
    let base = env.test_now();
    assert!(base.ends_with("T00:00:00Z"), "{base}");
    format!("{}T{hours:02}:00:00Z", &base[..10])
}

/// Eight files under the work directory's `aged`, `f1` the largest and
/// `f8` the smallest, saved; the root and the scan's id. At the fixture's
/// instant an age of 10 days ends at a cutoff that `f1` and `f5` follow by
/// half an hour: an hour later, both are older than 10 days. `f2` to `f4`
/// are a month older than the cutoff, `f6` to `f8` a day younger than the
/// instant.
fn aged(env: &TestEnv) -> (String, String) {
    use std::time::{Duration, UNIX_EPOCH};
    let root = env.work_dir().join("aged");
    fs::create_dir_all(&root).unwrap();
    let now = UNIX_EPOCH + Duration::from_secs(2_114_380_800);
    assert_eq!(env.test_now(), "2037-01-01T00:00:00Z");
    let cutoff = now - Duration::from_secs(10 * 86_400);
    let day = Duration::from_secs(86_400);
    for (i, name) in ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8"]
        .iter()
        .enumerate()
    {
        let path = root.join(name);
        fs::write(&path, vec![b'x'; (8 - i) * 8192]).unwrap();
        let mtime = match i {
            0 | 4 => cutoff + Duration::from_secs(1800),
            1..=3 => cutoff - 30 * day,
            _ => now - day,
        };
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    }
    let root = fs::canonicalize(&root).unwrap();
    let root = root.to_str().unwrap().to_owned();
    let saved = json(env, &["scan", &root, "--save"]);
    (root, saved["scan"]["id"].as_str().unwrap().to_owned())
}

#[test]
fn p5_core_23_a_later_page_measures_ages_from_the_first_pages_now() {
    let env = TestEnv::new();
    let (root, id) = aged(&env);
    let name = |e: &Value| e["name"].as_str().unwrap().to_owned();
    for args in [
        vec!["top", root.as_str(), "--files", "--older-than", "10d"],
        vec!["top", root.as_str(), "--files", "--newer-than", "10d"],
        vec![
            "stale",
            root.as_str(),
            "--older-than",
            "10d",
            "--min-size",
            "0",
        ],
    ] {
        let mut whole = args.clone();
        whole.extend(["--scan", &id, "--limit", "100", "--json"]);
        let whole = ok(&run(&env, &whole));
        let list: Vec<String> = whole["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(name)
            .collect();
        let total = whole["total_count"].as_u64().unwrap();
        assert!(list.len() >= 3, "{args:?}: {list:?}");
        // Each page an hour after the one before it: f1 and f5 cross the
        // cutoff in between, as measured from each page's own clock.
        let mut rows = Vec::new();
        let mut cursor: Option<String> = None;
        for hour in 0.. {
            let mut page = args.clone();
            page.extend(["--scan", &id, "--limit", "2", "--json"]);
            if let Some(cursor) = &cursor {
                page.extend(["--cursor", cursor]);
            }
            let now = hours_after(&env, hour);
            let page = ok(&run_with(&env, &page, &[("DUSCOPE_TEST_NOW", &now)]));
            rows.extend(page["entries"].as_array().unwrap().iter().map(name));
            assert_eq!(page["total_count"], total, "{args:?} at {now}");
            cursor = page["next_cursor"].as_str().map(str::to_owned);
            assert_eq!(page["truncated"], cursor.is_some(), "{args:?} at {now}");
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(rows, list, "{args:?}: no row skipped or repeated");
    }
}

/// The instant of the first page is part of the query, whether an age
/// reads it through a filter (`top --older-than`), only through it
/// (`stale`'s age), or not at all (a `top` with no age): a cursor whose
/// instant was moved pages another query, and is refused.
#[test]
fn p5_core_23_a_cursor_whose_instant_was_changed_is_refused() {
    let env = TestEnv::new();
    let (root, id) = aged(&env);
    let later = hours_after(&env, 5);
    for query in [
        vec!["top", root.as_str(), "--files", "--older-than", "10d"],
        vec![
            "stale",
            root.as_str(),
            "--older-than",
            "10d",
            "--min-size",
            "0",
        ],
        vec!["top", root.as_str(), "--files"],
    ] {
        let mut args = query.clone();
        args.extend(["--scan", &id, "--limit", "1"]);
        let page = json(&env, &args);
        let cursor = page["next_cursor"].as_str().unwrap();
        let wire = wire_of(cursor);
        assert!(
            wire.contains("\"now\":2114380800000000000"),
            "{query:?} {wire}"
        );
        // An hour later in the cursor: another cutoff, so another query.
        let moved = with_number(cursor, "now", Some("2114384400000000000"));
        let mut again = args.clone();
        again.extend(["--cursor", &moved, "--json"]);
        let out = run(&env, &again);
        assert_eq!(out.status.code(), Some(2), "{query:?}");
        assert_eq!(error_code(&out), "invalid_cursor", "{query:?}");
        // The cursor as written pages, whatever the clock says now.
        let mut next = args.clone();
        next.extend(["--cursor", cursor, "--json"]);
        ok(&run_with(&env, &next, &[("DUSCOPE_TEST_NOW", &later)]));
    }
}

/// A cursor names its scan by the whole id duscope gave it; a cursor
/// that names it any other way (as `--scan` may: a prefix, `latest`, a
/// path) is no cursor of duscope's, refused as such.
#[test]
fn p5_core_23_a_cursor_that_names_its_scan_otherwise_is_refused() {
    let env = TestEnv::new();
    let (root, id) = aged(&env);
    let args = [
        "top",
        root.as_str(),
        "--files",
        "--scan",
        &id,
        "--limit",
        "1",
    ];
    let cursor = json(&env, &args)["next_cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let wire = wire_of(&cursor);
    let named = format!("\"scan\":\"{id}\"");
    assert!(wire.contains(&named), "{wire}");
    for scan in [
        id[..6].to_owned(),
        id.to_uppercase(),
        format!("{id}0"),
        "latest".to_owned(),
        root.clone(),
    ] {
        // An id of digits alone is its own uppercase: that cursor names
        // the scan by its whole id, and is rightly taken.
        if scan == id {
            continue;
        }
        let edited = wire.replace(&named, &format!("\"scan\":{}", serde_json::json!(scan)));
        let forged = encode(edited.as_bytes());
        // With `--scan` and without: the cursor is refused before either is read.
        for given in [&["--scan", id.as_str()][..], &[][..]] {
            let mut again = vec!["top", root.as_str(), "--files", "--limit", "1"];
            again.extend(given);
            again.extend(["--cursor", &forged, "--json"]);
            let out = run(&env, &again);
            assert_eq!(out.status.code(), Some(2), "{scan} {given:?}");
            assert_eq!(error_code(&out), "invalid_cursor", "{scan} {given:?}");
        }
    }
}

#[test]
fn p5_core_23_a_cursor_of_an_earlier_duscope_is_refused() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let page = json(&env, &["top", &home, "--files", "--limit", "2"]);
    let cursor = page["next_cursor"].as_str().unwrap();
    // As an earlier duscope wrote it: the same fields, without the instant
    // of its first page.
    let earlier = with_number(cursor, "now", None);
    assert!(!wire_of(&earlier).contains("now"), "{}", wire_of(&earlier));
    let out = run(
        &env,
        &[
            "top", &home, "--files", "--limit", "2", "--cursor", &earlier, "--json",
        ],
    );
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(error_code(&out), "invalid_cursor");
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    let message = error["error"]["message"].as_str().unwrap();
    assert!(message.contains("earlier duscope"), "{message}");
}

#[test]
fn p5_core_23_a_seen_past_the_list_is_refused() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    for args in [
        // The index's plan, and the walk.
        vec!["top", home.as_str(), "--files"],
        vec!["top", home.as_str(), "--files", "--glob", "*"],
        vec!["top", home.as_str(), "--depth", "3"],
        vec![
            "stale",
            home.as_str(),
            "--older-than",
            "1y",
            "--min-size",
            "0",
        ],
        vec!["caches", home.as_str(), "--min-size", "0"],
    ] {
        let mut first = args.clone();
        first.extend(["--limit", "2"]);
        let page = json(&env, &first);
        let cursor = page["next_cursor"].as_str().unwrap().to_owned();
        let total = page["total_count"].as_u64().unwrap();
        let past = [
            "0".to_owned(),
            total.to_string(),
            (total + 1).to_string(),
            "1000000000000".to_owned(),
            u64::MAX.to_string(),
        ];
        for seen in &past {
            let forged = with_number(&cursor, "seen", Some(seen));
            let mut next = first.clone();
            next.extend(["--cursor", &forged, "--json"]);
            let out = run(&env, &next);
            assert_eq!(out.status.code(), Some(2), "{args:?} seen {seen}");
            assert_eq!(error_code(&out), "invalid_cursor", "{args:?} seen {seen}");
        }
        let mut next = first.clone();
        next.extend(["--cursor", &cursor]);
        assert_eq!(json(&env, &next)["total_count"], total, "{args:?}");
    }
}

#[test]
fn p5_core_23_only_the_text_duscope_writes_is_a_cursor() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let page = json(&env, &["top", &home, "--files", "--limit", "2"]);
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let wire = wire_of(&cursor);
    // The last character with its lowest bit set, which no byte reads
    // where the bytes are not a multiple of three long.
    let last = cursor.bytes().last().unwrap();
    let at = URL.iter().position(|&a| a == last).unwrap();
    let bits = format!("{}{}", &cursor[..cursor.len() - 1], char::from(URL[at | 1]));
    let spaced = encode(wire.replacen(':', ": ", 1).as_bytes());
    let mut texts = vec![
        format!("{cursor}="),
        format!("{cursor}=="),
        format!(" {cursor}"),
        format!("{cursor}\n"),
        spaced,
    ];
    if decode(&cursor).len() % 3 != 0 {
        assert_eq!(decode(&bits), decode(&cursor));
        texts.push(bits);
    }
    for text in &texts {
        assert_ne!(text, &cursor);
        // Refused before any saved scan is read: the scan named is none.
        let out = run(
            &env,
            &[
                "top",
                &home,
                "--files",
                "--cursor",
                text,
                "--scan",
                "000000000000",
                "--json",
            ],
        );
        assert_eq!(out.status.code(), Some(2), "{text:?}");
        assert_eq!(error_code(&out), "invalid_cursor", "{text:?}");
    }
    let next = json(
        &env,
        &["top", &home, "--files", "--limit", "2", "--cursor", &cursor],
    );
    assert_eq!(next["returned_count"], 2);
}

#[test]
fn p5_core_23_a_cursor_binds_the_size_kind_and_the_zone() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    for sort in ["count", "mtime", "path"] {
        let first = [
            "top",
            &home,
            "--files",
            "--sort",
            sort,
            "--min-size",
            "1",
            "--limit",
            "2",
        ];
        let page = json(&env, &first);
        let cursor = page["next_cursor"].as_str().unwrap();
        let mut apparent = first.to_vec();
        apparent.extend(["--size", "apparent", "--cursor", cursor, "--json"]);
        let out = run(&env, &apparent);
        assert_eq!(out.status.code(), Some(2), "--sort {sort}");
        assert_eq!(error_code(&out), "invalid_cursor", "--sort {sort}");
    }
    // A bare date is local midnight: nine hours apart in the two zones.
    let first = [
        "top",
        &home,
        "--files",
        "--since",
        "2030-01-01",
        "--limit",
        "2",
        "--json",
    ];
    let page = ok(&run_with(&env, &first, &[("TZ", "UTC")]));
    let cursor = page["next_cursor"].as_str().unwrap();
    let mut next = first.to_vec();
    next.extend(["--cursor", cursor]);
    let out = run_with(&env, &next, &[("TZ", "JST-9")]);
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(error_code(&out), "invalid_cursor");
    ok(&run_with(&env, &next, &[("TZ", "UTC")]));
}

#[test]
fn p5_core_23_limit_zero_counts_and_gives_no_cursor() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    for args in [
        vec!["top", home.as_str(), "--files"],
        vec!["top", home.as_str()],
        vec![
            "stale",
            home.as_str(),
            "--older-than",
            "1y",
            "--min-size",
            "0",
        ],
        vec!["caches", home.as_str(), "--min-size", "0"],
    ] {
        let mut zero = args.clone();
        zero.extend(["--limit", "0"]);
        let page = json(&env, &zero);
        let mut whole = args.clone();
        whole.extend(["--limit", "100", "--max-chars", "0"]);
        let total = json(&env, &whole)["total_count"].as_u64().unwrap();
        assert!(total > 0, "{args:?}");
        assert_eq!(page["returned_count"], 0, "{args:?}");
        assert_eq!(page["total_count"], total, "{args:?}");
        assert_eq!(page["truncated"], true, "{args:?}");
        assert!(page["next_cursor"].is_null(), "{args:?}");
        let hints = page["next"].as_array().unwrap();
        assert!(
            hints
                .iter()
                .all(|h| !h.as_str().unwrap().contains("--cursor")),
            "{args:?}: {hints:?}"
        );
    }
}

#[test]
fn p5_core_23_a_caches_cursor_binds_its_rules_by_their_bytes() {
    let env = TestEnv::new();
    let (home, _) = saved_home(&env);
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let table = |name: &str| {
        format!(
            "[[rule]]\nname = \"{name}\"\nmarkers = [\"no-such-marker\"]\nregenerable_by = \"unknown\"\n"
        )
    };
    let config = env.xdg_config_home().join("duscope");
    fs::create_dir_all(&config).unwrap();
    let rules_at = |file: &Path| {
        fs::write(
            config.join("config.toml"),
            format!("[caches]\nextra = {:?}\n", file.to_str().unwrap()),
        )
        .unwrap();
    };
    let first = base.join("caches.toml");
    fs::write(&first, table("aaaa")).unwrap();
    rules_at(&first);
    let args = ["caches", &home, "--min-size", "0", "--limit", "2"];
    let page = json(&env, &args);
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let mut next = args.to_vec();
    next.extend(["--cursor", &cursor, "--json"]);
    // The same bytes under another name: the same rules, the same list.
    let moved = base.join("moved.toml");
    fs::write(&moved, table("aaaa")).unwrap();
    rules_at(&moved);
    ok(&run(&env, &next));
    // The same name, other bytes of the same length: other rules.
    fs::write(&moved, table("bbbb")).unwrap();
    let out = run(&env, &next);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(error_code(&out), "invalid_cursor");
}
