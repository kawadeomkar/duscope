//! P5-CORE-25: `diff` of two scans of one unchanged tree that do not hold
//! the same entries. A directory one scan read and the other did not (a
//! cache rule, an exclude pattern, a directory it could not read) is not
//! compared below itself, and against an import, what its file's format
//! cannot hold is no change: neither is a row nor in the totals; both are
//! counted apart, in the warning `compared_in_part`. In either order, in
//! `--json` and in the ndjson `end` line.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Output;

use duscope_testkit::TestEnv;
use serde_json::{Value, json};

/// A valid `CACHEDIR.TAG`.
const TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55\n";

/// The hint of a diff of two scans.
const SCANS_HINT: &str = "Compare two scans saved with the same options and by the same user \
                          (duscope scan --save)";

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

/// Its stdout as JSON, the run having succeeded.
fn json(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// `root/docs/a.txt` and `root/photos/p.jpg` beside `root/cache`, a cache
/// its `CACHEDIR.TAG` marks: canonical.
fn tree(env: &TestEnv) -> PathBuf {
    let root = env.tmp_dir().join("tree");
    for (path, bytes) in [
        ("docs/a.txt", 30_000),
        ("photos/p.jpg", 50_000),
        ("photos/2024/q.jpg", 20_000),
        ("cache/blob", 70_000),
        ("cache/sub/more", 9_000),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, vec![b'x'; bytes]).unwrap();
    }
    fs::write(root.join("cache/CACHEDIR.TAG"), TAG).unwrap();
    fs::canonicalize(root).unwrap()
}

/// A saved scan of `root` with `options`: its id and its total.
fn saved(env: &TestEnv, root: &Path, options: &[&str]) -> (String, i64) {
    let mut args = vec!["scan", root.to_str().unwrap(), "--save", "--json"];
    args.extend(options);
    let out = run(env, &args);
    let scan: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!("{args:?}: {e}: {}", String::from_utf8_lossy(&out.stderr));
    });
    let total = scan["scan"]["total_allocated_bytes"].as_i64().unwrap();
    (scan["scan"]["id"].as_str().unwrap().to_owned(), total)
}

/// `diff old new` in `--json`, and the `end` line of its ndjson.
fn diffed(env: &TestEnv, old: &str, new: &str) -> (Value, Value) {
    let envelope = json(&run(env, &["diff", old, new, "--json"]));
    let out = run(env, &["diff", old, new, "--format", "ndjson"]);
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let closing: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    assert_eq!(closing["type"], "end", "{text}");
    (envelope, closing)
}

/// The warning `compared_in_part` among `warnings`: its count, message and
/// hint.
fn in_part(warnings: &Value) -> Option<(u64, String, String)> {
    warnings.as_array().unwrap().iter().find_map(|w| {
        (w["code"] == "compared_in_part").then(|| {
            (
                w["count"].as_u64().unwrap(),
                w["message"].as_str().unwrap().to_owned(),
                w["hint"].as_str().unwrap().to_owned(),
            )
        })
    })
}

/// The bytes a `compared_in_part` message counts apart in each scan, the
/// old's and the new's.
fn bytes_apart(message: &str) -> (i64, i64) {
    let figure = |text: &str| text.replace(',', "").parse::<i64>().unwrap();
    // "...; {old} bytes of the old scan and {new} of the new are counted
    // apart"
    let (_, tail) = message.rsplit_once("; ").unwrap();
    let (old, new) = tail
        .strip_suffix(" of the new are counted apart")
        .and_then(|rest| rest.split_once(" bytes of the old scan and "))
        .unwrap_or_else(|| panic!("{message}"));
    (figure(old), figure(new))
}

/// What `diff` says of two scans of one unchanged tree, `read` and `left`
/// (each an id and its total), the second of which did not read `dirs`
/// directories for the reason `cause` names (`{side}` the scan's place),
/// in both orders: no row, no change, and those directories counted apart.
/// Their bytes are the difference of the two totals, which `net_bytes`
/// leaves out.
fn counted_apart(env: &TestEnv, read: (&str, i64), left: (&str, i64), dirs: u64, cause: &str) {
    for (old, new, side) in [(left, read, "old"), (read, left, "new")] {
        let (envelope, closing) = diffed(env, old.0, new.0);
        assert_eq!(envelope["entries"], json!([]), "{side}: {envelope}");
        for totals in [&envelope["diff"], &closing] {
            for field in [
                "added_bytes",
                "removed_bytes",
                "net_bytes",
                "added_count",
                "removed_count",
                "changed_count",
            ] {
                assert_eq!(totals[field], 0, "{side}, {field}: {totals}");
            }
        }
        let lead = format!(
            "the totals leave out what the two scans do not both hold: {}; ",
            cause.replace("{side}", side)
        );
        for warnings in [&envelope["warnings"], &closing["warnings"]] {
            let (count, message, hint) = in_part(warnings).unwrap_or_else(|| panic!("{warnings}"));
            assert_eq!(count, dirs, "{message}");
            assert!(message.starts_with(&lead), "{message}");
            assert_eq!(hint, SCANS_HINT);
            // The new total less the old is what the two scans did not
            // both read: what is counted apart.
            let (old_bytes, new_bytes) = bytes_apart(&message);
            assert_eq!(new.1 - old.1, new_bytes - old_bytes, "{message}");
            assert_ne!(new_bytes, old_bytes, "{message}");
        }
    }
    // Two scans that read the same: nothing counted apart.
    let (envelope, closing) = diffed(env, read.0, read.0);
    assert_eq!(in_part(&envelope["warnings"]), None);
    assert_eq!(in_part(&closing["warnings"]), None);
}

/// One scan made with `--exclude-caches`, the other without.
#[test]
fn p5_core_25_a_cache_one_scan_left_out_is_counted_apart() {
    let env = TestEnv::new();
    let root = tree(&env);
    let (read, read_total) = saved(&env, &root, &[]);
    let (left, left_total) = saved(&env, &root, &["--exclude-caches"]);
    counted_apart(
        &env,
        (&read, read_total),
        (&left, left_total),
        1,
        "1 directory a cache rule kept the {side} scan out of",
    );
}

/// One scan made with `--exclude photos`, the other without.
#[test]
fn p5_core_25_a_directory_an_exclude_kept_out_is_counted_apart() {
    let env = TestEnv::new();
    let root = tree(&env);
    let (read, read_total) = saved(&env, &root, &[]);
    let (left, left_total) = saved(&env, &root, &["--exclude", "photos"]);
    counted_apart(
        &env,
        (&read, read_total),
        (&left, left_total),
        1,
        "1 directory an exclude pattern kept the {side} scan out of",
    );
}

/// Whether the tests run as root, whom a directory's mode does not keep
/// out.
fn is_root(env: &TestEnv) -> bool {
    let uid = env.command("id").arg("-u").output().unwrap();
    String::from_utf8_lossy(&uid.stdout).trim() == "0"
}

/// A folder of mode 000 in one scan, readable in the other.
#[test]
fn p5_core_25_a_directory_one_scan_could_not_read_is_counted_apart() {
    let env = TestEnv::new();
    if is_root(&env) {
        duscope_testkit::skip("root reads a directory of mode 000");
        return;
    }
    let root = tree(&env);
    let (read, read_total) = saved(&env, &root, &[]);
    let photos = root.join("photos");
    fs::set_permissions(&photos, Permissions::from_mode(0o000)).unwrap();
    let left = saved(&env, &root, &[]);
    fs::set_permissions(&photos, Permissions::from_mode(0o755)).unwrap();
    counted_apart(
        &env,
        (&read, read_total),
        (&left.0, left.1),
        1,
        "1 directory the {side} scan could not read",
    );
}

/// A tree holding, beside files of some size, an empty file, an empty
/// directory, a hard-linked file's second link, a symbolic link, a FIFO
/// and a name holding a line feed.
fn odd_tree(env: &TestEnv) -> PathBuf {
    let root = env.tmp_dir().join("odd");
    for (path, bytes) in [
        ("a.bin", 50_000),
        ("a/zero.txt", 0),
        ("docs/h1", 9_000),
        ("new\nline", 4_096),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, vec![b'x'; bytes]).unwrap();
    }
    fs::create_dir_all(root.join("empty_dir")).unwrap();
    fs::hard_link(root.join("docs/h1"), root.join("docs/h2")).unwrap();
    symlink("a.bin", root.join("link")).unwrap();
    let made = env
        .command("mkfifo")
        .arg(root.join("fifo"))
        .status()
        .unwrap();
    assert!(made.success());
    fs::canonicalize(root).unwrap()
}

/// `diff` of a scan and the import of its `.gpscan`, in either
/// order: what the format cannot hold (the empty file, the second link, the
/// symbolic link and the FIFO, of no bytes on disk; the empty directory
/// where it has none; the bytes the directories take themselves) is
/// counted apart, and the name it writes with a space is the same entry.
/// No row and no change.
#[test]
fn p5_core_25_what_a_gpscan_cannot_hold_is_counted_apart() {
    let env = TestEnv::new();
    let root = odd_tree(&env);
    let path = root.to_str().unwrap();
    let (scan, _) = saved(&env, &root, &[]);
    let file = env.tmp_dir().join("odd.gpscan");
    let exported = run(
        &env,
        &[
            "export",
            path,
            "--format",
            "gpscan",
            "-o",
            file.to_str().unwrap(),
        ],
    );
    assert!(exported.status.success());
    let import = json(&run(&env, &["import", file.to_str().unwrap(), "--json"]));
    let import = import["scan"]["id"].as_str().unwrap().to_owned();
    for (old, new, side, other) in [
        (&import, &scan, "old", "new"),
        (&scan, &import, "new", "old"),
    ] {
        let (envelope, closing) = diffed(&env, old, new);
        assert_eq!(envelope["entries"], json!([]), "{side}: {envelope}");
        for totals in [&envelope["diff"], &closing] {
            for field in [
                "added_bytes",
                "removed_bytes",
                "net_bytes",
                "added_count",
                "removed_count",
                "changed_count",
            ] {
                assert_eq!(totals[field], 0, "{side}, {field}: {totals}");
            }
        }
        let held = format!(
            "entries of the {other} scan that the {side} scan's .gpscan file cannot hold (no \
             bytes, or a later hard link)"
        );
        for warnings in [&envelope["warnings"], &closing["warnings"]] {
            let (count, message, hint) = in_part(warnings).unwrap_or_else(|| panic!("{warnings}"));
            // At least the empty file, the second link, the symbolic link
            // and the FIFO.
            assert!(count >= 4, "{message}");
            assert!(message.contains(&held), "{message}");
            assert_eq!(
                hint,
                "Compare two scans saved with duscope scan --save, rather than an import"
            );
        }
    }
}
