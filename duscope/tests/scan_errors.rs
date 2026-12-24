//! P1-WALK-08: what a scan reports of unreadable directories, symbolic
//! links and its root, and how Ctrl-C ends it.
//!
//! P5-SEC-12: a root given through a symbolic link, and a link followed
//! under `--follow-symlinks`, are read whole when the walk keeps fewer
//! descriptors than the tree's directories; on macOS the Data volume's root
//! is read where a scan enters it by its mount point.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::io::Read;
use std::path::Path;
use std::process::{Command as StdCommand, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use duscope_testkit::TestEnv;

fn duscope(env: &TestEnv) -> Command {
    Command::from_std(env.cmd())
}

fn envelope(env: &TestEnv, args: &[&str]) -> serde_json::Value {
    let out = duscope(env).args(args).arg("--json").output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn p1_walk_08_an_unreadable_directory_counts_one_error() {
    let env = TestEnv::new();
    let fixtures = env.fixtures();
    if !fixtures.unreadable_effective() {
        eprintln!("skipped: running as root, the mode-000 directory is readable");
        return;
    }
    let root = fixtures.case_root("unreadable");
    let envelope = envelope(&env, &["scan", root.to_str().unwrap()]);
    assert_eq!(envelope["scan"]["error_count"], 1);
    let warning = &envelope["warnings"][0];
    assert_eq!(warning["code"], "partial_read");
    assert_eq!(warning["count"], 1);
    // The unreadable directory is listed, flagged, with no contents.
    let rows = envelope["entries"].as_array().unwrap();
    let closed = rows.iter().find(|r| r["name"] == "closed").unwrap();
    assert_eq!(closed["flags"], serde_json::json!(["unreadable"]));
    assert_eq!(closed["file_count"], 0);
}

#[test]
fn p1_walk_08_a_symlink_cycle_terminates_under_follow_symlinks() {
    let env = TestEnv::new();
    let root = env.fixtures().case_root("symlinks");
    let root = root.to_str().unwrap();
    // Not followed: every link is an entry of its own, and nothing fails.
    let plain = envelope(&env, &["scan", root]);
    assert_eq!(plain["scan"]["error_count"], 0);
    // Followed: the five links that loop or lead back up are errors, and
    // the scan ends.
    let started = Instant::now();
    let followed = envelope(&env, &["scan", root, "--follow-symlinks"]);
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(followed["scan"]["error_count"], 5);
    // to-dir and to-file now count their targets' bytes.
    let total = |e: &serde_json::Value| e["scan"]["total_apparent_bytes"].as_u64().unwrap();
    assert!(total(&followed) > total(&plain));
}

#[test]
fn p1_walk_08_a_root_given_as_a_symlink_is_resolved() {
    let env = TestEnv::new();
    let target =
        std::fs::canonicalize(env.fixtures().case_root("symlinks").join("real-dir")).unwrap();
    let link = env.tmp_dir().join("root-link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let envelope = envelope(&env, &["scan", link.to_str().unwrap()]);
    assert_eq!(envelope["scan"]["root"], target.to_str().unwrap());
    assert_eq!(envelope["scan"]["root_as_given"], link.to_str().unwrap());
    // The directory it leads to was scanned, not the link.
    assert_eq!(envelope["scan"]["file_count"], 1);
}

#[test]
fn p1_walk_08_a_root_link_that_leads_nowhere_fails() {
    let env = TestEnv::new();
    let links = env.fixtures().case_root("symlinks");
    // Dangling: not found (exit 3), as a missing path is.
    let out = duscope(&env)
        .args(["scan", "--json"])
        .arg(links.join("dangling"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    let error: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "scan_not_found");
    // A link to itself: a runtime error, not a scan of the link.
    let out = duscope(&env)
        .args(["scan", "--json"])
        .arg(links.join("self"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let error: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "io_error");
}

/// The `--json` envelope of `args` under a limit of 64 descriptors, soft and
/// hard: the walk keeps 32 directories' descriptors open, and opens a
/// directory whose parent's is not kept by the names below the nearest one
/// it keeps.
fn envelope_under_64(env: &TestEnv, args: &[&str]) -> serde_json::Value {
    let mut scan = env.cmd();
    scan.args(args).arg("--json");
    let out = env
        .command("/bin/sh")
        .args(["-c", "ulimit -n 64 && exec \"$@\"", "sh"])
        .arg(scan.get_program())
        .args(scan.get_args())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// A spine of `levels` directories `mNNN` below `root`, each level also
/// holding an empty directory on either side of the next (`aNNN`, `zNNN`)
/// and a file `f` of as many bytes as its depth. One thread takes its
/// newest job first, so a level whose spine directory is not the first
/// listed keeps its descriptor while the spine below is read: under a limit
/// of 64 the walk keeps 32, and opens the levels past them by their names
/// below the nearest one it keeps.
fn spine(root: &Path, levels: usize) {
    let mut dir = root.to_path_buf();
    for level in 0..levels {
        for side in ["a", "m", "z"] {
            std::fs::create_dir_all(dir.join(format!("{side}{level:03}"))).unwrap();
        }
        std::fs::write(dir.join("f"), vec![b'x'; level + 1]).unwrap();
        dir.push(format!("m{level:03}"));
    }
}

/// What a scan found: its root, directories, files, bytes, errors and
/// vanished entries.
fn found(envelope: &serde_json::Value) -> [serde_json::Value; 6] {
    let scan = &envelope["scan"];
    [
        "root",
        "dir_count",
        "file_count",
        "total_apparent_bytes",
        "error_count",
        "vanished_count",
    ]
    .map(|field| scan[field].clone())
}

#[test]
fn p5_sec_12_a_root_given_through_a_link_is_scanned_whole_past_the_keep_limit() {
    // The root as a person may give it: a link to the tree, a path through
    // a link to its parent, and on macOS the path under /var or /tmp, links
    // into /private. Under a limit of 64 descriptors each reads what a scan
    // of the resolved path reads under the usual limit: the scan holds the
    // resolved root and opens what lies below it through the root's
    // descriptor, never by a path through the link.
    let env = TestEnv::new();
    let top = env.tmp_dir().join("top");
    let tree = top.join("tree");
    spine(&tree, 120);
    let real = std::fs::canonicalize(&tree).unwrap();
    let (link, via) = (env.tmp_dir().join("link"), env.tmp_dir().join("via"));
    std::os::unix::fs::symlink(&tree, &link).unwrap();
    std::os::unix::fs::symlink(&top, &via).unwrap();
    let mut given = vec![link, via.join("tree")];
    if cfg!(target_os = "macos") {
        let short = real
            .strip_prefix("/private")
            .expect("a directory under /private");
        given.push(Path::new("/").join(short));
    }
    let real = real.to_str().unwrap();
    let whole = envelope(&env, &["scan", real, "--threads", "1"]);
    assert_eq!(whole["scan"]["file_count"], 120);
    assert_eq!(whole["scan"]["error_count"], 0);
    assert_eq!(whole["scan"]["vanished_count"], 0);
    for path in &given {
        let path = path.to_str().unwrap();
        let limited = envelope_under_64(&env, &["scan", path, "--threads", "1"]);
        assert_eq!(found(&limited), found(&whole), "{path}");
        assert_eq!(limited["scan"]["root_as_given"], path);
        assert_eq!(limited["warnings"], serde_json::json!([]), "{path}");
    }
}

#[test]
fn p5_sec_12_a_link_followed_mid_tree_is_scanned_whole_past_the_keep_limit() {
    // root/a/b/link, a link to a spine outside the root, scanned with
    // --follow-symlinks under a limit of 64 descriptors: what a scan under
    // the usual limit reads, the spine once, nothing vanished. Below the
    // followed directory a directory is opened by the names below the
    // nearest kept descriptor at or below it, or below the followed
    // directory opened again by the path the link resolved to.
    let env = TestEnv::new();
    let (root, target) = (env.tmp_dir().join("root"), env.tmp_dir().join("target"));
    std::fs::create_dir_all(root.join("a/b")).unwrap();
    std::fs::write(root.join("a/b/own"), b"own").unwrap();
    spine(&target, 120);
    std::os::unix::fs::symlink(&target, root.join("a/b/link")).unwrap();
    let args = [
        "scan",
        root.to_str().unwrap(),
        "--threads",
        "1",
        "--follow-symlinks",
    ];
    let whole = envelope(&env, &args);
    assert_eq!(whole["scan"]["file_count"], 121);
    assert_eq!(whole["scan"]["error_count"], 0);
    assert_eq!(whole["scan"]["vanished_count"], 0);
    let limited = envelope_under_64(&env, &args);
    assert_eq!(found(&limited), found(&whole));
    assert_eq!(limited["warnings"], serde_json::json!([]));
}

#[test]
fn p5_sec_12_a_root_that_may_be_read_but_not_searched_is_scanned_with_its_errors() {
    // Mode 0444: the root's names may be listed, but nothing in it looked
    // up. The scan holds it and reads its entry through the descriptor it
    // holds, which needs no search permission, and lists it: one directory,
    // its one file an entry that could not be read.
    use std::os::unix::fs::PermissionsExt as _;
    let env = TestEnv::new();
    let uid = env.command("id").arg("-u").output().unwrap();
    if String::from_utf8_lossy(&uid.stdout).trim() == "0" {
        eprintln!("skipped: root passes any mode");
        return;
    }
    let root = env.tmp_dir().join("read-only");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("file"), b"x").unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o444)).unwrap();
    let out = duscope(&env)
        .args(["scan", root.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        out.status.success(),
        "{:?}: {}{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["scan"]["dir_count"], 1, "{value}");
    assert_eq!(value["scan"]["error_count"], 1, "{value}");
    assert_eq!(value["scan"]["vanished_count"], 0, "{value}");
}

#[cfg(target_os = "macos")]
#[test]
fn p5_sec_12_macos_a_scan_of_the_system_volumes_reads_the_data_volumes_root() {
    // A scan rooted at /System/Volumes enters the Data volume by its mount
    // point, whose listing and descriptor give the volume's own device and
    // inode 2 (`FSOPT_RETURN_REALDEV`), where `fstat` gives another inode.
    // The volume has not changed: it has its row and nothing vanished. What
    // it holds is left out, so the scan reads the small volumes beside it.
    if !Path::new("/System/Volumes/Data").is_dir() {
        duscope_testkit::skip("no /System/Volumes/Data here");
        return;
    }
    let env = TestEnv::new();
    let value = envelope(&env, &["scan", "/System/Volumes", "--exclude", "Data/*"]);
    assert_eq!(value["scan"]["vanished_count"], 0, "{}", value["warnings"]);
    let rows: Vec<&str> = value["scan"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|volume| volume["mount_point"].as_str().unwrap())
        .collect();
    assert!(rows.contains(&"/System/Volumes/Data"), "{rows:?}");
}

#[cfg(target_os = "macos")]
#[test]
fn p5_sec_12_macos_a_followed_link_to_another_volume_gives_that_volumes_row() {
    // Under --follow-symlinks a link to a directory on another volume
    // crosses into that volume. A scan from a shell holds its root and reads
    // each volume it enters through a descriptor: the descriptor of the
    // directory the link leads to, opened by the path it resolved to, never
    // the link's own name, which is on the root's volume and is a link. The
    // volume the link leads to (the system's swap volume) has its row.
    let vm = Path::new("/System/Volumes/VM");
    if !vm.is_dir() {
        duscope_testkit::skip("no /System/Volumes/VM here");
        return;
    }
    let env = TestEnv::new();
    let root = env.tmp_dir().join("follow");
    std::fs::create_dir(&root).unwrap();
    std::os::unix::fs::symlink(vm, root.join("vm")).unwrap();
    let value = envelope(&env, &["scan", root.to_str().unwrap(), "--follow-symlinks"]);
    let rows: Vec<&str> = value["scan"]["volumes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|volume| volume["mount_point"].as_str().unwrap())
        .collect();
    assert!(rows.contains(&"/System/Volumes/VM"), "{rows:?}");
    assert_eq!(value["scan"]["vanished_count"], 0, "{}", value["warnings"]);
}

/// What a child wrote to one of its pipes, read to the end on a thread of
/// its own: the bytes, when `awaited` had come through (if it did), and
/// when the pipe ended.
struct Output {
    bytes: Vec<u8>,
    came: Option<Instant>,
    ended: Instant,
}

fn read_on_thread(
    mut pipe: impl Read + Send + 'static,
    awaited: Option<&'static [u8]>,
) -> thread::JoinHandle<Output> {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let mut came = None;
        let mut chunk = [0; 4096];
        loop {
            let read = pipe.read(&mut chunk).unwrap();
            if read == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..read]);
            if came.is_none()
                && awaited.is_some_and(|text| bytes.windows(text.len()).any(|w| w == text))
            {
                came = Some(Instant::now());
            }
        }
        Output {
            bytes,
            came,
            ended: Instant::now(),
        }
    })
}

#[test]
fn p1_walk_08_sigint_exits_130_within_200_ms() {
    let env = TestEnv::new();
    let tree = env.fixtures().root();
    // macOS checks a newly built binary on its first launch, which can
    // take longer than the wait below: launch it once first.
    duscope(&env).arg("--version").assert().success();
    let bound = Duration::from_millis(200);
    // One worker on the whole fixture tree takes about a second; the signal
    // comes once it is under way. A scan that finished and wrote its result
    // first is retried with a shorter wait, one the signal reached before it
    // started (killed by SIGINT itself) with a longer one.
    //
    // The exit is timed by waitpid(2), not by the end of the child's
    // output, which a command another test starts at that moment can hold
    // open: on macOS the standard library makes a new pipe close-on-exec
    // only after creating it. The watcher reports and exits at once, but a
    // process ends only once each of its threads has left the kernel, and
    // on a loaded disk the worker's read of a directory can hold the exit
    // back past the bound. A try whose report came in time and whose exit
    // did not is made again; a late report fails at once, and so does a
    // third late exit.
    let mut wait = 300;
    let mut late = Vec::new();
    for _ in 0..9 {
        let mut child = env
            .cmd()
            .args(["scan", "--threads", "1", "--json"])
            .arg(&tree)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = read_on_thread(child.stdout.take().unwrap(), None);
        let stderr = read_on_thread(
            child.stderr.take().unwrap(),
            Some(b"duscope: interrupted\n"),
        );
        thread::sleep(Duration::from_millis(wait));
        let killed = StdCommand::new("kill")
            .args(["-INT", &child.id().to_string()])
            .status()
            .unwrap();
        let signalled = Instant::now();
        let status = child.wait().unwrap();
        let exited = signalled.elapsed();
        let (stdout, stderr) = (stdout.join().unwrap(), stderr.join().unwrap());
        match status.code() {
            // The scan finished, and wrote its result, before the signal.
            Some(_) if !stdout.bytes.is_empty() => {
                eprintln!("the scan finished within {wait} ms; trying sooner");
                wait /= 2;
                continue;
            }
            None => {
                eprintln!("the signal came before the scan began at {wait} ms; trying later");
                wait *= 2;
                continue;
            }
            Some(code) => assert_eq!(code, 130, "{}", String::from_utf8_lossy(&stderr.bytes)),
        }
        assert!(killed.success());
        // One line on stderr, and nothing written to stdout.
        assert_eq!(
            String::from_utf8_lossy(&stderr.bytes),
            "duscope: interrupted\n"
        );
        assert!(stdout.bytes.is_empty());
        let reported = stderr
            .came
            .map(|at| at.saturating_duration_since(signalled));
        let ended = stdout
            .ended
            .max(stderr.ended)
            .saturating_duration_since(signalled);
        let timings = format!(
            "after the signal, reported {}, exited {exited:?}, output ended {ended:?}",
            reported.map_or("never".to_owned(), |reported| format!("{reported:?}"))
        );
        assert!(
            reported.is_some_and(|reported| reported < bound),
            "the interrupt was reported late: {timings}"
        );
        if exited < bound {
            return;
        }
        late.push(timings);
        assert!(
            late.len() < 3,
            "the exit took over {bound:?} three times: {late:#?}"
        );
        eprintln!(
            "the exit took over {bound:?}, the report did not; trying again: {}",
            late[late.len() - 1]
        );
    }
    panic!("no scan was under way when the signal came");
}

#[test]
fn p1_walk_08_an_ignored_sigint_is_left_ignored() {
    let env = TestEnv::new();
    let tree = env.fixtures().root();
    duscope(&env).arg("--version").assert().success();
    // A shell starts a background job with SIGINT ignored; the scan keeps
    // it so, and a Ctrl-C meant for the foreground does not end it.
    let child = env
        .command("sh")
        .args(["-c", "trap '' INT; exec \"$0\" \"$@\""])
        .arg(env.cmd().get_program())
        .args(["scan", "--threads", "1", "--json"])
        .arg(&tree)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    thread::sleep(Duration::from_millis(300));
    StdCommand::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(envelope["scan"]["file_count"].as_u64() > Some(0));
}
