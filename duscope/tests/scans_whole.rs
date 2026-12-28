//! P5-CLI-11: `scans` reads every saved scan however many there are. Each
//! index file is read and closed before the next is opened, so 2,000 saved
//! scans list whole, with their total, under the descriptor limit a login
//! shell gets, through the command line and MCP's `duscope_scans` alike,
//! and `--prune` ranks all of them. A file the listing leaves out is an
//! envelope warning (`partial_read`), never a silent gap. `--prune` goes
//! past a removal that fails, removes the rest, and says what it could not
//! remove. `scans --check` leaves the index directory out of the sweep
//! however the scan's root spells the way to it.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::HashSet;
#[cfg(target_os = "linux")]
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime};

use duscope_testkit::TestEnv;
use rusqlite::Connection;
use serde_json::{Value, json};

/// 2030-01-01T00:00:00Z, Unix nanoseconds: the first copy's start.
const T0_NS: i64 = 1_893_456_000 * 1_000_000_000;

/// A minute, in nanoseconds: the copies of one root are this far apart.
const MINUTE_NS: i64 = 60 * 1_000_000_000;

/// The soft descriptor limit a login shell gets where the system sets it:
/// macOS's `launchctl limit maxfiles` (256), and the kernel's and systemd's
/// default on Linux (1,024). A test runner may run with a raised one; each
/// command of the 2,000-scan test runs under this one, never above it.
const DEFAULT_NOFILE: &str = if cfg!(target_os = "macos") {
    "256"
} else {
    "1024"
};

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

/// `duscope ARGS` under the default soft descriptor limit
/// ([`DEFAULT_NOFILE`]).
fn limited(env: &TestEnv, args: &[&str]) -> Command {
    let duscope = env.cmd().get_program().to_owned();
    let mut cmd = env.command("sh");
    cmd.arg("-c")
        .arg("ulimit -S -n \"$0\" && exec \"$@\"")
        .arg(DEFAULT_NOFILE)
        .arg(duscope)
        .args(args);
    cmd
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn envelope(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "{e}: stdout {} stderr {}",
            String::from_utf8_lossy(&out.stdout),
            stderr(out)
        )
    })
}

fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        stderr(out)
    );
    envelope(out)
}

/// Saves a scan of `root`: the path of its index file.
fn save(env: &TestEnv, root: &Path) -> PathBuf {
    let out = ok(&run(
        env,
        &["scan", root.to_str().unwrap(), "--save", "--json"],
    ));
    let id = out["scan"]["id"].as_str().unwrap();
    env.index_dir().join("scans").join(format!("{id}.db"))
}

/// A scan id from `n`, spread over the 48 bits as random ids are
/// (splitmix64's finaliser), so that each one's shortest prefix stays short.
fn spread_id(n: u64) -> String {
    let mut z = n.wrapping_add(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^= z >> 31;
    format!("{:012x}", z & 0xffff_ffff_ffff)
}

/// A saved scan made from the saved scan `template`: a copy of its file
/// under the id `id`, which its `scan_meta` records too, started at
/// `started_ns` and finished a second later.
fn copy_as(template: &Path, id: &str, started_ns: i64) {
    let file = template.with_file_name(format!("{id}.db"));
    fs::copy(template, &file).unwrap();
    let db = Connection::open(&file).unwrap();
    db.execute_batch("PRAGMA journal_mode = OFF; PRAGMA synchronous = OFF;")
        .unwrap();
    let mut set = db
        .prepare("UPDATE scan_meta SET value = ?2 WHERE key = ?1")
        .unwrap();
    assert_eq!(set.execute(rusqlite::params!["scan_id", id]).unwrap(), 1);
    for (key, at) in [
        ("started_at", started_ns),
        ("finished_at", started_ns + 1_000_000_000),
    ] {
        assert_eq!(set.execute(rusqlite::params![key, at]).unwrap(), 1);
    }
}

/// The ids of a listing's rows, in order.
fn ids(listing: &Value) -> Vec<String> {
    listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap().to_owned())
        .collect()
}

/// The index files in the test's index directory, sorted.
fn index_files(env: &TestEnv) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(env.index_dir().join("scans"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// The warnings of an envelope, as (code, count, message, hint).
fn warnings(envelope: &Value) -> Vec<(String, u64, String, String)> {
    envelope["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| {
            (
                w["code"].as_str().unwrap().to_owned(),
                w["count"].as_u64().unwrap(),
                w["message"].as_str().unwrap().to_owned(),
                w["hint"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// Calls `duscope_scans` on a server whose root is `root`, under the
/// default descriptor limit: the call's `structuredContent`.
fn served_scans(env: &TestEnv, root: &Path) -> Value {
    let mut child = limited(env, &["mcp", "--roots", root.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let call = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"_meta": meta, "name": "duscope_scans", "arguments": {}},
    });
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{call}").unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let reply = String::from_utf8(out.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|message| message["id"] == 1)
        .unwrap_or_else(|| panic!("no reply: {}", stderr(&out)));
    let result = &reply["result"];
    assert_eq!(result["isError"], false, "{reply}");
    result["structuredContent"].clone()
}

/// 2,000 saved scans of the two directories under `tree`, 1,000 of each,
/// made from one scan of each by copying its file: the ids, newest first.
fn two_thousand_scans(env: &TestEnv, tree: &Path) -> Vec<String> {
    let roots = [tree.join("a"), tree.join("b")];
    for root in &roots {
        fs::create_dir_all(root).unwrap();
        fs::write(root.join("file"), b"saved scans").unwrap();
    }
    let templates = roots.each_ref().map(|root| save(env, root));
    // Root a's copies a minute apart, root b's half a minute after each;
    // the newest first: b's 999th, a's 999th, b's 998th, ...
    let mut made: Vec<(i64, String)> = Vec::new();
    for n in 0..1_000u32 {
        for (side, template) in (0u8..).zip(&templates) {
            let id = spread_id(u64::from(n) * 2 + u64::from(side));
            let at = T0_NS + i64::from(n) * MINUTE_NS + i64::from(side) * MINUTE_NS / 2;
            copy_as(template, &id, at);
            made.push((at, id));
        }
    }
    for template in &templates {
        fs::remove_file(template).unwrap();
    }
    let unique: HashSet<&String> = made.iter().map(|(_, id)| id).collect();
    assert_eq!(unique.len(), 2_000);
    made.sort_by(|a, b| b.cmp(a));
    made.into_iter().map(|(_, id)| id).collect()
}

/// What MCP's `duscope_scans` lists on a server whose root is `root`: the
/// envelope whole, read from its spill where the tool's result could not
/// hold it, which then carries the `spilled` warning alone.
fn served_whole(env: &TestEnv, root: &Path) -> Value {
    let served = served_scans(env, root);
    let Some(path) = served["spilled"]["path"].as_str() else {
        return served;
    };
    assert_eq!(served["spilled"]["rows"], 2_000, "{served}");
    let codes: Vec<String> = warnings(&served).into_iter().map(|w| w.0).collect();
    assert_eq!(codes, ["spilled"], "{served}");
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// 2,000 saved scans, 1,000 of each of two roots, list whole with their
/// total under the default descriptor limit, on the command line and
/// through MCP's `duscope_scans`, which runs the same listing; `--prune`,
/// under the same limit, ranks all of them and keeps the five newest of
/// each root.
#[test]
fn p5_cli_11_two_thousand_saved_scans_list_whole_and_prune_at_the_default_limit() {
    let env = TestEnv::new();
    let started = Instant::now();
    let tree = env.work_dir().canonicalize().unwrap().join("tree");
    let newest_first = two_thousand_scans(&env, &tree);
    let made = started.elapsed();

    let out = limited(&env, &["scans", "--json", "--max-chars", "0"])
        .output()
        .unwrap();
    let listed = ok(&out);
    assert_eq!(ids(&listed), newest_first);
    assert_eq!(listed["total_count"], 2_000);
    assert_eq!(listed["returned_count"], 2_000);
    assert_eq!(listed["truncated"], false);
    assert_eq!(listed["warnings"], json!([]), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("2,000 saved scans · "),
        "{}",
        stderr(&out)
    );
    let bytes: u64 = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["index_bytes"].as_u64().unwrap())
        .sum();
    let on_disk: u64 = index_files(&env)
        .iter()
        .map(|name| {
            fs::metadata(env.index_dir().join("scans").join(name))
                .unwrap()
                .len()
        })
        .sum();
    assert_eq!(bytes, on_disk);
    // Into a file, which needs one descriptor more.
    let file = env.tmp_dir().join("scans.json");
    let out = limited(&env, &["scans", "--json", "-o", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let written: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(ids(&written), newest_first);
    // The scans of one root.
    let b = tree.join("b");
    let out = limited(
        &env,
        &["scans", b.to_str().unwrap(), "--json", "--max-chars", "0"],
    )
    .output()
    .unwrap();
    assert_eq!(ok(&out)["total_count"], 1_000);
    let listed_at = started.elapsed();

    // MCP's duscope_scans: the same listing.
    let whole = served_whole(&env, &tree);
    assert_eq!(ids(&whole), newest_first);
    assert_eq!(whole["total_count"], 2_000);
    assert_eq!(whole["warnings"], json!([]));
    let served_at = started.elapsed();

    // Two months on, each root keeps its five newest.
    let out = limited(
        &env,
        &[
            "scans",
            "--prune",
            "--json",
            "--max-chars",
            "0",
            "--test-now",
            "2030-03-01T00:00:00Z",
        ],
    )
    .output()
    .unwrap();
    let pruned = ok(&out);
    let mut removed = ids(&pruned);
    removed.sort();
    let mut gone: Vec<String> = newest_first[10..].to_vec();
    gone.sort();
    assert_eq!(removed, gone);
    assert_eq!(pruned["warnings"], json!([]));
    let text = stderr(&out);
    assert!(
        text.contains("removed 1,990 files, ") && text.contains("kept 10 saved scans"),
        "{text}"
    );
    let mut kept: Vec<String> = newest_first[..10]
        .iter()
        .map(|id| format!("{id}.db"))
        .collect();
    kept.sort();
    assert_eq!(index_files(&env), kept);
    eprintln!(
        "p5_cli_11: 2,000 scans made in {:.1} s; listed three times by {:.1} s, served by {:.1} \
         s, pruned by {:.1} s",
        made.as_secs_f64(),
        listed_at.as_secs_f64(),
        served_at.as_secs_f64(),
        started.elapsed().as_secs_f64()
    );
}

/// Copies of the index fixtures of an older major (2.0 and 2.1), a file
/// named as a saved scan that is no index, and a saved scan marked 4.0, as
/// a later duscope would save one, beside the saved scan `real`: the paths
/// of the two older, of the junk and of the newer.
fn left_out_files(env: &TestEnv, real: &Path) -> ([PathBuf; 2], PathBuf, PathBuf) {
    let scans = env.index_dir().join("scans");
    let fixtures =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/duscope-core/tests/fixtures/index");
    let older = [("v2.0.db", "f17ed0000200"), ("v2.1.db", "f17ed0000210")].map(|(name, id)| {
        let file = scans.join(format!("{id}.db"));
        fs::copy(fixtures.join(name), &file).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        file
    });
    let junk = scans.join("0000000000aa.db");
    fs::write(&junk, b"no database here, not one page of it at all").unwrap();
    fs::set_permissions(&junk, fs::Permissions::from_mode(0o600)).unwrap();
    let newer = scans.join("f17ed0000400.db");
    fs::copy(real, &newer).unwrap();
    Connection::open(&newer)
        .unwrap()
        .execute(
            "UPDATE scan_meta SET value = '4.0' WHERE key = 'index_version'",
            [],
        )
        .unwrap();
    (older, junk, newer)
}

/// The reason the junk file of [`left_out_files`] cannot be read.
fn junk_unread(junk: &Path) -> String {
    format!(
        "cannot read the index {}: file is not a database",
        junk.display()
    )
}

/// A file the listing leaves out is a `partial_read` warning in the
/// envelope: those of an older index version with the hint to prune them,
/// those that cannot be read with the first one's reason. On stderr each
/// unreadable file has its line, and each warning shows once.
#[test]
fn p5_cli_11_a_file_left_out_of_the_list_is_a_warning() {
    let env = TestEnv::new();
    let root = env.work_dir().canonicalize().unwrap().join("tree");
    fs::create_dir_all(&root).unwrap();
    let real = save(&env, &root);
    let (_, junk, newer) = left_out_files(&env, &real);
    let dir = env.index_dir();
    let scans = dir.join("scans");
    let out = run(&env, &["scans", "--json"]);
    let listed = ok(&out);
    assert_eq!(listed["total_count"], 1);
    let first_unread = junk_unread(&junk);
    assert_eq!(
        warnings(&listed),
        [
            (
                "partial_read".to_owned(),
                2,
                format!(
                    "2 saved scans in {} are of an older index version, which this duscope \
                     cannot read, so the listing and its total leave them out",
                    dir.display()
                ),
                "Run duscope scans --prune to remove them".to_owned(),
            ),
            (
                "partial_read".to_owned(),
                2,
                format!(
                    "2 files in {} named as saved scans could not be read, so the listing and \
                     its total leave them out; the first: {first_unread}",
                    scans.display()
                ),
                "Run duscope scans --check 0000000000aa to see why the first cannot be read"
                    .to_owned(),
            ),
        ]
    );
    // Each file's reason on stderr, but not one line for each older file.
    let text = stderr(&out);
    assert!(text.contains(&first_unread), "{text}");
    assert!(
        text.contains(&format!(
            "the index {} is version 4.0, which this duscope cannot read",
            newer.display()
        )),
        "{text}"
    );
    assert!(!text.contains("is version 2.0"), "{text}");
    // People read the warnings on stderr, each once.
    let out = run(&env, &["scans", "--format", "table"]);
    assert!(out.status.success());
    let text = stderr(&out);
    assert_eq!(
        text.matches("are of an older index version").count(),
        1,
        "{text}"
    );
    assert_eq!(
        text.matches("named as saved scans could not be read")
            .count(),
        1,
        "{text}"
    );
}

/// `--prune` removes the saved scans of an older index version and warns
/// of the files it left alone; after it, the older ones' warning is gone,
/// and the others' stays, with its own reason once one file is left.
#[test]
fn p5_cli_11_prune_takes_the_older_scans_and_their_warning_goes() {
    let env = TestEnv::new();
    let root = env.work_dir().canonicalize().unwrap().join("tree");
    fs::create_dir_all(&root).unwrap();
    let real = save(&env, &root);
    let (older, junk, newer) = left_out_files(&env, &real);
    let scans = env.index_dir().join("scans");
    let first_unread = junk_unread(&junk);
    let out = run(&env, &["scans", "--prune", "--json"]);
    let pruned = ok(&out);
    let mut removed: Vec<&str> = pruned["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["path"].as_str().unwrap())
        .collect();
    removed.sort_unstable();
    assert_eq!(
        removed,
        [older[0].to_str().unwrap(), older[1].to_str().unwrap()]
    );
    assert_eq!(
        warnings(&pruned),
        [(
            "partial_read".to_owned(),
            2,
            format!(
                "2 files in {} named as saved scans could not be read, so --prune left them \
                 alone and counted none of them; the first: {first_unread}",
                scans.display()
            ),
            "Run duscope scans --check 0000000000aa to see why the first cannot be read".to_owned(),
        )]
    );
    assert!(junk.exists() && newer.exists() && real.exists());
    // Pruned, the older ones draw no warning; the others still do.
    let out = run(&env, &["scans", "--json"]);
    let listed = ok(&out);
    let left: Vec<u64> = warnings(&listed).iter().map(|w| w.1).collect();
    assert_eq!(left, [2]);
    assert!(
        !stderr(&out).contains("older index version"),
        "{}",
        stderr(&out)
    );
    // One file alone: its own reason, and the hint for it.
    fs::remove_file(&junk).unwrap();
    let listed = ok(&run(&env, &["scans", "--json"]));
    assert_eq!(
        warnings(&listed),
        [(
            "partial_read".to_owned(),
            1,
            format!(
                "1 file in {} named as a saved scan could not be read, so the listing and its \
                 total leave it out: the index {} is version 4.0, which this duscope cannot read",
                scans.display(),
                newer.display()
            ),
            "Run duscope scans --check f17ed0000400 to see why it cannot be read".to_owned(),
        )]
    );
}

fn is_root(env: &TestEnv) -> bool {
    let out = env.command("id").arg("-u").output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim() == "0"
}

/// `--prune` goes past a removal that fails: it removes the rest, lists
/// what it removed, names on stderr what it could not, and exits 1
/// (`io_error`) with its output standing.
#[test]
fn p5_cli_11_prune_goes_past_a_failed_removal_and_says_what_stayed() {
    let env = TestEnv::new();
    if is_root(&env) {
        return duscope_testkit::skip("root removes from a read-only directory");
    }
    let root = env.work_dir().canonicalize().unwrap().join("tree");
    fs::create_dir_all(&root).unwrap();
    let real = save(&env, &root);
    let (older, junk, newer) = left_out_files(&env, &real);
    fs::remove_file(&junk).unwrap();
    fs::remove_file(&newer).unwrap();
    // A spill a week old, which --prune removes from out/.
    let out_dir = env.index_dir().join("out");
    fs::create_dir_all(&out_dir).unwrap();
    let spill = out_dir.join("fresh-top-20291231T000000Z.json");
    fs::write(&spill, b"{}").unwrap();
    fs::File::options()
        .write(true)
        .open(&spill)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(8 * 86_400))
        .unwrap();
    // Nothing can be removed from scans/: its older files stay.
    let scans = env.index_dir().join("scans");
    fs::set_permissions(&scans, fs::Permissions::from_mode(0o500)).unwrap();
    let out = run(&env, &["scans", "--prune", "--json"]);
    fs::set_permissions(&scans, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let pruned = envelope(&out);
    assert_eq!(pruned["ok"], true);
    let removed: Vec<&str> = pruned["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["path"].as_str().unwrap())
        .collect();
    assert_eq!(removed, [spill.to_str().unwrap()]);
    assert!(!spill.exists() && older[0].exists() && older[1].exists());
    let text = stderr(&out);
    assert!(
        text.contains("kept 1 saved scans · 2 not removed"),
        "{text}"
    );
    for file in &older {
        assert!(
            text.contains(&format!(
                "cannot remove {}: Permission denied",
                file.display()
            )),
            "{text}"
        );
    }
    assert!(text.contains(", and 1 more file"), "{text}");
    assert!(
        text.contains("Remove the files by hand, then run duscope scans --prune again"),
        "{text}"
    );
    // Once they can be removed, they go.
    let pruned = ok(&run(&env, &["scans", "--prune", "--json"]));
    assert_eq!(pruned["entries"].as_array().unwrap().len(), 2);
}

/// Scans `root`, spelled as given, saving into `index_dir`: the id.
fn saved_into(env: &TestEnv, root: &Path, index_dir: &Path) -> String {
    let saved = ok(&run(
        env,
        &[
            "scan",
            root.to_str().unwrap(),
            "--save",
            "--json",
            "--index-dir",
            index_dir.to_str().unwrap(),
        ],
    ));
    // A change after the save must get a later time than the tree's own.
    std::thread::sleep(Duration::from_millis(25));
    saved["scan"]["id"].as_str().unwrap().to_owned()
}

/// `scans --check ID` of the saved scans in `index_dir`: its exit code and
/// stderr.
fn checked(env: &TestEnv, id: &str, index_dir: &Path) -> (Option<i32>, String) {
    let flag = index_dir.to_str().unwrap();
    let out = run(
        env,
        &["scans", "--check", id, "--index-dir", flag, "--json"],
    );
    (out.status.code(), stderr(&out))
}

/// [`saved_into`], then [`checked`].
fn saved_and_checked(env: &TestEnv, root: &Path, index_dir: &Path) -> (Option<i32>, String) {
    let id = saved_into(env, root, index_dir);
    checked(env, &id, index_dir)
}

/// A tree that holds its index directory, made so that the scan's save
/// changes nothing but what lies under that directory: the directory and
/// its `scans` made first. The tree and the index directory.
fn tree_holding_its_index(env: &TestEnv) -> (PathBuf, PathBuf) {
    let tree = env.work_dir().canonicalize().unwrap().join("tree");
    let index_dir = tree.join("idx");
    fs::create_dir_all(index_dir.join("scans")).unwrap();
    fs::create_dir_all(tree.join("src")).unwrap();
    fs::write(tree.join("src/lib.rs"), b"pub fn f() {}\n").unwrap();
    for dir in [&index_dir, &index_dir.join("scans")] {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    // --check counts a directory whose later time (modification or status
    // change) lies within 2 s of its scan's start or finish as changed while
    // the scan ran. A release build dates its scans by the system clock, so
    // the tree must be older than that when the first scan starts: 2 s, and
    // 500 ms more for a kernel's coarse clock tick. Its times cannot be set
    // back instead: setting one sets the status-change time to now.
    std::thread::sleep(Duration::from_millis(2_500));
    (tree, index_dir)
}

/// macOS: a scan of a tree spelled through the Data volume's own path,
/// `/System/Volumes/Data/...`, which `realpath` keeps, leaves out the index
/// directory inside it as a scan of its usual spelling does.
#[cfg(target_os = "macos")]
#[test]
fn p5_cli_11_macos_a_root_through_the_data_volume_checks_fresh() {
    use std::os::unix::fs::MetadataExt;
    let env = TestEnv::new();
    let (tree, index_dir) = tree_holding_its_index(&env);
    let data = Path::new("/System/Volumes/Data").join(tree.strip_prefix("/").unwrap());
    let ident = |path: &Path| fs::metadata(path).map(|m| (m.dev(), m.ino())).ok();
    if ident(&data).is_none() || ident(&data) != ident(&tree) {
        return duscope_testkit::skip("the tree is not on the Data volume");
    }
    let (code, text) = saved_and_checked(&env, &tree, &index_dir);
    assert_eq!(code, Some(0), "{text}");
    let (code, text) = saved_and_checked(&env, &data, &index_dir);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("directories are unchanged"), "{text}");
    // The rest of the tree is still swept under that spelling.
    let id = saved_into(&env, &data, &index_dir);
    fs::write(tree.join("src/new"), b"").unwrap();
    let (code, text) = checked(&env, &id, &index_dir);
    assert_eq!(code, Some(1), "{text}");
    assert!(
        text.contains(&format!("{} first", data.join("src").display())),
        "{text}"
    );
}

#[cfg(target_os = "linux")]
fn platform_tests() -> bool {
    let on = std::env::var_os("DUSCOPE_TEST_PLATFORM").is_some_and(|v| v == "1");
    if !on {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
    }
    on
}

/// Unmounts a bind mount however the test ends.
#[cfg(target_os = "linux")]
struct Bound<'a> {
    env: &'a TestEnv,
    point: PathBuf,
}

#[cfg(target_os = "linux")]
impl Drop for Bound<'_> {
    fn drop(&mut self) {
        let _ = self.env.command("umount").arg(&self.point).output();
    }
}

/// Linux: a scan of a tree through a bind mount of it leaves out the index
/// directory inside it as a scan of its own path does.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "bind-mounts a directory; DUSCOPE_TEST_PLATFORM=1, as root"]
fn p5_cli_11_linux_a_root_through_a_bind_mount_checks_fresh() {
    let env = TestEnv::new();
    if !platform_tests() {
        return;
    }
    let (tree, index_dir) = tree_holding_its_index(&env);
    let view = env.work_dir().canonicalize().unwrap().join("view");
    fs::create_dir_all(&view).unwrap();
    let mount = env
        .command("mount")
        .args([
            OsString::from("--bind"),
            tree.clone().into(),
            view.clone().into(),
        ])
        .output()
        .unwrap();
    assert!(mount.status.success(), "mount failed: {}", stderr(&mount));
    let _bound = Bound {
        env: &env,
        point: view.clone(),
    };
    let (code, text) = saved_and_checked(&env, &tree, &index_dir);
    assert_eq!(code, Some(0), "{text}");
    let (code, text) = saved_and_checked(&env, &view, &index_dir);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("directories are unchanged"), "{text}");
    // The index directory named through the mount: left out alike.
    let (code, text) = saved_and_checked(&env, &tree, &view.join("idx"));
    assert_eq!(code, Some(0), "{text}");
}
