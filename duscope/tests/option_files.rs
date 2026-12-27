//! P5-CLI-10: the files of patterns a saved scan's options name
//! (`--exclude-from`, `--ignore-from`). A list verb, or `scan --reuse`,
//! takes a saved scan for its own only while each file is the one the scan
//! read, unchanged, as a rescan checks them; and a path that is not UTF-8
//! is saved by its bytes, so that a rescan reads the file the scan read.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use duscope_core::query::timegrammar;
use duscope_testkit::{TestEnv, duscope_bin};
use serde_json::Value;

/// `duscope ARGS` at `hours` after the environment's clock: a rescan
/// starts after the scan it renews, which `latest` tells by.
fn run_at(env: &TestEnv, hours: i64, args: &[&OsStr]) -> Output {
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    env.cmd()
        .env(
            "DUSCOPE_TEST_NOW",
            timegrammar::iso8601(now + hours * 3_600_000_000_000),
        )
        .args(args)
        .output()
        .unwrap()
}

/// The envelope of a command that succeeded.
fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

fn os(text: &str) -> &OsStr {
    OsStr::new(text)
}

/// The scan block's id.
fn id(envelope: &Value) -> String {
    envelope["scan"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no scan id: {envelope}"))
        .to_owned()
}

/// The saved scan `scan`'s options, as `scan_meta` holds them.
fn options(env: &TestEnv, scan: &str) -> Value {
    let answer = ok(&run_at(
        env,
        0,
        &[
            os("query"),
            os("--scan"),
            os(scan),
            os("--sql"),
            os("SELECT value FROM scan_meta WHERE key = 'options'"),
            os("--max-chars"),
            os("0"),
            os("--json"),
        ],
    ));
    serde_json::from_str(answer["result"]["rows"][0][0].as_str().unwrap()).unwrap()
}

/// A tree of its own: `drop/` holds 90,000 bytes, `keep/` 50,000.
fn tree(base: &Path) -> PathBuf {
    let root = base.join("tree");
    for (dir, size) in [("keep", 50_000), ("drop", 90_000)] {
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("f"), vec![b'x'; size]).unwrap();
    }
    root
}

/// Writes `text` over `file` in place until its status-change time has
/// moved, as an edit moves it: a write within the clock's last tick may
/// leave it as it was.
fn edit(file: &Path, text: &str) {
    let stamp = |file: &Path| {
        let meta = fs::metadata(file).unwrap();
        (meta.ino(), meta.ctime(), meta.ctime_nsec())
    };
    let before = stamp(file);
    for _ in 0..500 {
        fs::write(file, text).unwrap();
        if stamp(file) != before {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{}: its ctime never moved", file.display());
}

/// Writes `text`, as long as what `file` holds, over it in place and puts
/// its access and modification times back (as `touch -r` would), until its
/// status-change time has moved: an edit its size and modification time do
/// not tell.
fn edit_keeping_size_and_times(file: &Path, text: &str) {
    let before = fs::metadata(file).unwrap();
    assert_eq!(before.len(), text.len() as u64, "{}", file.display());
    let times = fs::FileTimes::new()
        .set_accessed(before.accessed().unwrap())
        .set_modified(before.modified().unwrap());
    let stamp = |meta: &fs::Metadata| (meta.ino(), meta.ctime(), meta.ctime_nsec());
    for _ in 0..500 {
        let mut out = fs::OpenOptions::new().write(true).open(file).unwrap();
        out.write_all(text.as_bytes()).unwrap();
        out.set_times(times).unwrap();
        drop(out);
        let after = fs::metadata(file).unwrap();
        if stamp(&after) != stamp(&before) {
            assert_eq!(
                (after.len(), after.modified().unwrap()),
                (before.len(), before.modified().unwrap()),
                "{}",
                file.display()
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{}: its ctime never moved", file.display());
}

/// Standard base64 (RFC 4648, padded), to check `_raw` against.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[test]
fn p5_cli_10_a_list_verb_scans_afresh_once_a_file_of_patterns_changed() {
    for flag in ["--exclude-from", "--ignore-from"] {
        let env = TestEnv::new();
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        let root = tree(&base);
        let list = base.join("patterns.txt");
        fs::write(&list, "drop/\n").unwrap();
        let with_list = |verb: &[&str]| -> Vec<std::ffi::OsString> {
            verb.iter()
                .map(|arg| (*arg).into())
                .chain([flag.into(), list.clone().into(), root.clone().into()])
                .chain([os("--json").into()])
                .collect()
        };
        let run = |verb: &[&str]| {
            let args = with_list(verb);
            let args: Vec<&OsStr> = args.iter().map(std::ffi::OsString::as_os_str).collect();
            ok(&run_at(&env, 0, &args))
        };
        let saved = run(&["scan", "--save"]);
        let first = id(&saved);
        assert_eq!(saved["scan"]["excluded_count"], 1, "{flag}: {saved}");

        // The same file, unchanged: the saved scan answers.
        let top = run(&["top"]);
        assert_eq!(id(&top), first, "{flag}: {top}");
        let total = |envelope: &Value| envelope["scan"]["total_allocated_bytes"].as_u64().unwrap();

        // Edited in place to leave out `keep/` instead, its size and
        // modification time put back: another tree, which a scan run now
        // answers for.
        edit_keeping_size_and_times(&list, "keep/\n");
        // `--no-scan` takes none, and says why.
        let args = with_list(&["top", "--no-scan"]);
        let args: Vec<&OsStr> = args.iter().map(std::ffi::OsString::as_os_str).collect();
        let refused = run_at(&env, 0, &args);
        assert_eq!(refused.status.code(), Some(3), "{flag}");
        let refused: Value = serde_json::from_slice(&refused.stdout).unwrap();
        let message = refused["error"]["message"].as_str().unwrap();
        assert!(
            message.contains("this command's scan options and unchanged files of patterns"),
            "{flag}: {message}"
        );
        let top = run(&["top"]);
        let second = id(&top);
        assert_ne!(second, first, "{flag}: {top}");
        assert_eq!(top["scan"]["excluded_count"], 1, "{flag}: {top}");
        assert!(total(&top) > total(&saved), "{flag}: {top} {saved}");
        assert_eq!(id(&run(&["top"])), second, "{flag}");

        // Edited in place, it leaves nothing out now: the saved scan holds
        // another tree, and a scan run now answers, and is saved.
        edit(&list, "");
        let top = run(&["top"]);
        let third = id(&top);
        assert!(![&first, &second].contains(&&third), "{flag}: {top}");
        assert_eq!(top["scan"]["excluded_count"], 0, "{flag}: {top}");
        assert!(total(&top) > total(&saved), "{flag}: {top} {saved}");
        // That one answers the next, the file unchanged since it read it.
        assert_eq!(id(&run(&["top"])), third, "{flag}");
        let reused = run(&["scan", "--reuse", "1h"]);
        assert_eq!(id(&reused), third, "{flag}: {reused}");

        // Replaced by another file of the same text, through a rename:
        // another file, which no saved scan read. `scan --reuse` scans (and
        // saves nothing, so names no id); a list verb scans and saves.
        let aside = base.join("patterns.new");
        fs::write(&aside, "").unwrap();
        fs::rename(&aside, &list).unwrap();
        let fresh = run(&["scan", "--reuse", "1h"]);
        assert!(fresh["scan"]["id"].is_null(), "{flag}: {fresh}");
        let top = run(&["top"]);
        assert!(
            ![&first, &second, &third].contains(&&id(&top)),
            "{flag}: {top}"
        );
    }
}

/// The configuration's cache rules (`[caches] extra`, read with
/// `--exclude-caches`) are a file the options name too: edited in place,
/// its size and modification time put back, the saved scan answers no
/// list verb, and the scan run now is saved and answers the next.
#[test]
fn p5_cli_10_a_list_verb_scans_afresh_once_the_cache_rules_changed() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = tree(&base);
    // A marker above both: the rules' directory is a cache, left out.
    fs::write(root.join("marker"), "").unwrap();
    let rules = base.join("caches.toml");
    let table = |name: &str| {
        format!(
            "[[rule]]\nname = \"{name}\"\nmarkers = [\"marker\"]\nregenerable_by = \"unknown\"\n"
        )
    };
    fs::write(&rules, table("drop")).unwrap();
    let config = env.xdg_config_home().join("duscope");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        format!("[caches]\nextra = {:?}\n", rules.to_str().unwrap()),
    )
    .unwrap();
    let run = |verb: &str, more: &[&str]| {
        let mut args = vec![os(verb)];
        args.extend(more.iter().map(|arg| os(arg)));
        args.extend([os("--exclude-caches"), root.as_os_str(), os("--json")]);
        ok(&run_at(&env, 0, &args))
    };
    let total = |envelope: &Value| envelope["scan"]["total_allocated_bytes"].as_u64().unwrap();
    let saved = run("scan", &["--save"]);
    let first = id(&saved);
    assert_eq!(
        options(&env, &first)["caches_extra"],
        rules.to_str().unwrap(),
        "{saved}"
    );
    assert_eq!(id(&run("top", &[])), first);

    // `keep` is the cache now, by the same file's other bytes.
    edit_keeping_size_and_times(&rules, &table("keep"));
    let top = run("top", &[]);
    let second = id(&top);
    assert_ne!(second, first, "{top}");
    assert!(total(&top) > total(&saved), "{top} {saved}");
    assert_eq!(id(&run("top", &[])), second);
    assert_eq!(id(&run("scan", &["--reuse", "1h"])), second);
}

/// How a command is handed its file of patterns as a descriptor, as a
/// shell hands one: on its standard input (`< FILE`), or on descriptor 3
/// (`3< FILE`), which only a shell hands a program.
#[derive(Clone, Copy, Debug)]
enum Feed {
    Stdin,
    Fd3,
}

/// Runs `command`, which hands duscope a descriptor to read, while no other
/// test of this file runs one. On macOS a read of `/dev/fd/N` or `/dev/stdin`
/// fails now and then with "Bad file descriptor" while other processes read
/// descriptors: 0.3 to 0.7% of duscope runs, 16 at a time, each reading
/// `/dev/stdin`. Without the turns, one run of this file's tests in 25 failed.
fn one_at_a_time<T>(command: impl FnOnce() -> T) -> T {
    static DESCRIPTORS: Mutex<()> = Mutex::new(());
    let _turn = DESCRIPTORS.lock().unwrap_or_else(PoisonError::into_inner);
    command()
}

/// `duscope ARGS` at `hours` after the environment's clock, `list` handed
/// to it as `feed` says.
fn fed(env: &TestEnv, hours: i64, list: &Path, feed: Feed, args: &[&OsStr]) -> Output {
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    let mut cmd = match feed {
        Feed::Stdin => {
            let mut cmd = env.cmd();
            cmd.stdin(fs::File::open(list).unwrap());
            cmd
        }
        Feed::Fd3 => {
            let mut cmd = env.command("/bin/sh");
            cmd.arg("-c")
                .arg("f=$1; shift; exec \"$0\" \"$@\" 3<\"$f\"")
                .arg(duscope_bin())
                .arg(list);
            cmd
        }
    };
    cmd.env(
        "DUSCOPE_TEST_NOW",
        timegrammar::iso8601(now + hours * 3_600_000_000_000),
    )
    .args(args);
    one_at_a_time(|| cmd.output().unwrap())
}

/// The names of the descriptor `feed` hands a command that this system
/// has: `/dev/stdin` or `/dev/fd/N`, another spelling of the folder, a
/// link elsewhere to one and a name below a link to `/dev` (both made in
/// `base`), and Linux's own names.
fn descriptor_names(base: &Path, feed: Feed) -> Vec<PathBuf> {
    let (fd, standard) = match feed {
        Feed::Stdin => ("0", "/dev/stdin"),
        Feed::Fd3 => ("3", "/dev/fd/3"),
    };
    let link = base.join(format!("link-to-{fd}"));
    std::os::unix::fs::symlink(standard, &link).unwrap();
    let dev = base.join(format!("dev-{fd}"));
    std::os::unix::fs::symlink("/dev", &dev).unwrap();
    let mut names = vec![
        PathBuf::from(standard),
        PathBuf::from(format!("/dev/../dev/fd/{fd}")),
        link,
        dev.join(format!("fd/{fd}")),
    ];
    if Path::new("/proc/self/fd").is_dir() {
        names.push(PathBuf::from(format!("/proc/self/fd/{fd}")));
    }
    names
}

/// A file of patterns named as a descriptor on a regular file, as a shell
/// hands one (`--exclude-from /dev/stdin < FILE`, `/dev/fd/3 3< FILE`),
/// by any name of it: the descriptor's own, another spelling of its
/// folder, a link elsewhere to it, Linux's `/proc/self/fd/N`. The scan
/// leaves out what the file holds; the saved scan holds the file's stamp
/// but no digest, since another run's descriptor holds other bytes (and on
/// macOS a read takes them from the descriptor itself, whose offset it
/// moves, so a second read finds none); so a list verb handed the same
/// file scans afresh, and leaves out the same.
#[test]
fn p5_cli_10_a_file_of_patterns_named_as_a_descriptor_keeps_its_patterns() {
    for feed in [Feed::Stdin, Feed::Fd3] {
        for flag in ["--exclude-from", "--ignore-from"] {
            let env = TestEnv::new();
            let base = fs::canonicalize(env.tmp_dir()).unwrap();
            let root = tree(&base);
            let list = base.join("patterns.txt");
            fs::write(&list, "drop/\n").unwrap();
            for name in descriptor_names(&base, feed) {
                let what = format!("{feed:?} {flag} {}", name.display());
                let run = |verb: &[&str]| {
                    let mut args: Vec<&OsStr> = verb.iter().map(|word| os(word)).collect();
                    args.extend([os(flag), name.as_os_str(), root.as_os_str(), os("--json")]);
                    ok(&fed(&env, 0, &list, feed, &args))
                };
                let saved = run(&["scan", "--save"]);
                assert_eq!(saved["scan"]["excluded_count"], 1, "{what}: {saved}");
                let first = id(&saved);
                let recorded = options(&env, &first);
                let text = name.to_str().unwrap();
                assert!(
                    recorded["option_files"][text].is_object(),
                    "{what}: {recorded}"
                );
                assert_eq!(
                    recorded["option_file_sha256"][text],
                    Value::Null,
                    "{what}: {recorded}"
                );
                let top = run(&["top"]);
                assert_ne!(id(&top), first, "{what}: a saved scan was taken: {top}");
                assert_eq!(top["scan"]["excluded_count"], 1, "{what}: {top}");
            }
        }
    }
}

/// A descriptor named by two flags, `--exclude-from /dev/stdin` twice or
/// beside `--ignore-from /dev/stdin`, is read once: `scan --save`, then
/// each list verb and `scan --reuse` handed the same file, leave out what
/// it holds, each scanning afresh. On macOS a second read of the
/// descriptor would find the file empty.
#[test]
fn p5_cli_10_a_descriptor_named_by_two_flags_keeps_its_patterns_in_every_verb() {
    for (feed, name) in [(Feed::Stdin, "/dev/stdin"), (Feed::Fd3, "/dev/fd/3")] {
        for second in ["--exclude-from", "--ignore-from"] {
            let env = TestEnv::new();
            let base = fs::canonicalize(env.tmp_dir()).unwrap();
            let root = tree(&base);
            let list = base.join("patterns.txt");
            fs::write(&list, "drop/\n").unwrap();
            let what = format!("--exclude-from {name} {second} {name}");
            let run = |verb: &[&str]| {
                let mut args: Vec<&OsStr> = verb.iter().map(|word| os(word)).collect();
                args.extend([os("--exclude-from"), os(name), os(second), os(name)]);
                args.extend([root.as_os_str(), os("--json")]);
                let out = fed(&env, 0, &list, feed, &args);
                assert!(out.status.success(), "{what} {verb:?}: {out:?}");
                ok(&out)
            };
            let saved = run(&["scan", "--save"]);
            assert_eq!(saved["scan"]["excluded_count"], 1, "{what}: {saved}");
            let mut seen = vec![id(&saved)];
            for verb in [
                &["top"][..],
                &["tree"],
                &["by-type"],
                &["summary"],
                &["scan", "--reuse", "1d"],
            ] {
                let answer = run(verb);
                assert_eq!(
                    answer["scan"]["excluded_count"], 1,
                    "{what} {verb:?}: {answer}"
                );
                // `scan --reuse` saves no scan of its own: a fresh one has
                // no id.
                if verb[0] == "scan" {
                    assert!(answer["scan"]["id"].is_null(), "{what} {verb:?}: {answer}");
                    continue;
                }
                let taken = id(&answer);
                assert!(
                    !seen.contains(&taken),
                    "{what} {verb:?}: took {taken}: {answer}"
                );
                seen.push(taken);
            }
        }
    }
}

/// One command reads a file of patterns once, however many flags name it
/// and however many saved scans it checks: `top` beside saved scans of two
/// other roots taken with the same flags (each checked against the file's
/// bytes) and then the scan it runs; `tree` and `scan --reuse` on one of
/// those roots, which take its saved scan; and a rescan of it, whose walk
/// and the full read it may fall back to share the read. Counted in the
/// debug log's line for each read.
#[test]
fn p5_cli_10_a_command_reads_each_file_of_patterns_once() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let [a, b, c] = ["a", "b", "c"].map(|name| tree(&base.join(name)));
    let list = base.join("patterns.txt");
    fs::write(&list, "drop/\n").unwrap();
    // The envelope, and the reads of the file the debug log counts.
    let logged = |hours: i64, args: &[&OsStr]| {
        let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
        let out = env
            .cmd()
            .env("DUSCOPE_LOG", "duscope::verbs::scan=debug")
            .env(
                "DUSCOPE_TEST_NOW",
                timegrammar::iso8601(now + hours * 3_600_000_000_000),
            )
            .args(args)
            .output()
            .unwrap();
        let read = format!("read the file of patterns {}", list.display());
        let stderr = String::from_utf8_lossy(&out.stderr);
        (
            ok(&out),
            stderr.lines().filter(|line| line.contains(&read)).count(),
        )
    };
    let run = |verb: &[&str], root: &Path| {
        let mut args: Vec<&OsStr> = verb.iter().map(|word| os(word)).collect();
        args.extend([os("--exclude-from"), list.as_os_str()]);
        args.extend([os("--ignore-from"), list.as_os_str()]);
        args.extend([root.as_os_str(), os("--json")]);
        logged(0, &args)
    };
    for root in [&b, &c] {
        let (saved, reads) = run(&["scan", "--save"], root);
        assert_eq!(saved["scan"]["excluded_count"], 1, "{saved}");
        assert_eq!(reads, 1, "scan --save {}", root.display());
    }
    let (top, reads) = run(&["top"], &a);
    assert_eq!(top["scan"]["excluded_count"], 1, "{top}");
    assert_eq!(reads, 1, "top beside two saved scans of other roots: {top}");
    let (taken, reads) = run(&["tree"], &b);
    assert_eq!(taken["scan"]["excluded_count"], 1, "{taken}");
    assert_eq!(reads, 1, "tree taking its saved scan: {taken}");
    let (reused, reads) = run(&["scan", "--reuse", "1d"], &b);
    assert_eq!(reused["scan"]["excluded_count"], 1, "{reused}");
    assert_eq!(reads, 1, "scan --reuse taking its saved scan: {reused}");
    for mode in [None, Some("--full")] {
        let mut args = vec![os("rescan"), b.as_os_str(), os("--json")];
        args.extend(mode.map(os));
        let (rescanned, reads) = logged(1, &args);
        assert_eq!(rescanned["scan"]["excluded_count"], 1, "{rescanned}");
        assert_eq!(reads, 1, "rescan {mode:?}: {rescanned}");
    }
}

/// A descriptor named from its own folder (`--exclude-from stdin` run in
/// `/dev`) is one too: the saved scan holds no digest of it, and `top`
/// handed the same file scans afresh and leaves out the same.
#[test]
fn p5_cli_10_a_descriptor_named_from_its_own_folder_keeps_its_patterns() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = tree(&base);
    let list = base.join("patterns.txt");
    fs::write(&list, "drop/\n").unwrap();
    let run = |verb: &str| {
        let mut cmd = env.cmd();
        cmd.current_dir("/dev")
            .stdin(fs::File::open(&list).unwrap())
            .args([verb, "--exclude-from", "stdin"])
            .arg(&root)
            .arg("--json");
        if verb == "scan" {
            cmd.arg("--save");
        }
        ok(&one_at_a_time(|| cmd.output().unwrap()))
    };
    let saved = run("scan");
    assert_eq!(saved["scan"]["excluded_count"], 1, "{saved}");
    let recorded = options(&env, &id(&saved));
    assert_eq!(
        recorded["exclude_files"],
        serde_json::json!(["/dev/stdin"]),
        "{recorded}"
    );
    assert_eq!(
        recorded["option_file_sha256"]["/dev/stdin"],
        Value::Null,
        "{recorded}"
    );
    let top = run("top");
    assert_ne!(id(&top), id(&saved), "a saved scan was taken: {top}");
    assert_eq!(top["scan"]["excluded_count"], 1, "{top}");
}

/// A descriptor's patterns hold beside saved scans of other roots taken
/// with the same flag: a list verb's check of each reads nothing of it, and
/// the scan it runs reads it whole.
#[test]
fn p5_cli_10_a_descriptor_keeps_its_patterns_beside_another_roots_saved_scan() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let a = tree(&base.join("a"));
    let b = tree(&base.join("b"));
    let list = base.join("patterns.txt");
    fs::write(&list, "drop/\n").unwrap();
    let run = |verb: &[&str], root: &Path| {
        let mut args: Vec<&OsStr> = verb.iter().map(|word| os(word)).collect();
        args.extend([
            os("--exclude-from"),
            os("/dev/stdin"),
            root.as_os_str(),
            os("--json"),
        ]);
        ok(&fed(&env, 0, &list, Feed::Stdin, &args))
    };
    // Only another root's scan saved, then this root's too.
    let other = run(&["scan", "--save"], &b);
    assert_eq!(other["scan"]["excluded_count"], 1, "{other}");
    for round in 0..2 {
        for verb in ["top", "tree", "by-type", "summary"] {
            let answer = run(&[verb], &a);
            assert_eq!(
                answer["scan"]["excluded_count"], 1,
                "{round} {verb}: {answer}"
            );
            assert_ne!(id(&answer), id(&other), "{round} {verb}: {answer}");
        }
        let own = run(&["scan", "--save"], &a);
        assert_eq!(own["scan"]["excluded_count"], 1, "{own}");
    }
}

/// A FIFO of patterns is refused before it is opened, so it never blocks,
/// whether a name of a file in the tree or `/dev/stdin` reaches it: no
/// scan is run or saved, and no saved scan taken with the file it stands
/// for now is taken.
#[test]
fn p5_cli_10_a_fifo_of_patterns_is_refused_and_never_reused() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = tree(&base);
    let list = base.join("patterns.txt");
    fs::write(&list, "drop/\n").unwrap();
    let args = |verb: &'static str| {
        let mut args = vec![os(verb), os("--exclude-from"), list.as_os_str()];
        args.extend([root.as_os_str(), os("--json")]);
        args
    };
    let saved = ok(&run_at(
        &env,
        0,
        &[&args("scan")[..], &[os("--save")]].concat(),
    ));
    assert_eq!(saved["scan"]["excluded_count"], 1, "{saved}");
    let scans = || {
        let listed = ok(&run_at(&env, 0, &[os("scans"), os("--json")]));
        listed["entries"].as_array().unwrap().len()
    };
    assert_eq!(scans(), 1);
    fs::remove_file(&list).unwrap();
    let made = env.command("mkfifo").arg(&list).status().unwrap();
    assert!(made.success(), "mkfifo {}", list.display());
    // The refusal: on stdout under --json, else on stderr.
    let refused = |out: &Output, what: &str| {
        assert_eq!(out.status.code(), Some(2), "{what}: {out:?}");
        let said = [&out.stdout[..], &out.stderr[..]].concat();
        let said = String::from_utf8_lossy(&said);
        assert!(said.contains("not a regular file"), "{what}: {said}");
    };
    for verb in ["top", "scan"] {
        refused(&run_at(&env, 0, &args(verb)), verb);
    }
    refused(
        &run_at(
            &env,
            0,
            &[&args("scan")[..], &[os("--reuse"), os("1d")]].concat(),
        ),
        "scan --reuse",
    );
    // A pipe on standard input, as `cat FILE |` hands one. The command
    // may refuse it, and close it, before the write.
    let piped = one_at_a_time(|| {
        let mut piped = env
            .cmd()
            .args([
                os("top"),
                os("--exclude-from"),
                os("/dev/stdin"),
                root.as_os_str(),
            ])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let _ = piped.stdin.take().unwrap().write_all(b"drop/\n");
        piped.wait_with_output().unwrap()
    });
    refused(&piped, "a pipe");
    assert_eq!(scans(), 1);
}

/// A saved scan whose options name a descriptor holds no digest of its
/// bytes, so an incremental rescan takes none of its tree on trust: on
/// macOS it says so before its walk reads anything (`options_changed`),
/// and the rescan with neither flag reads the tree whole, leaving out what
/// the descriptor holds. Linux keeps no history to rescan from.
#[test]
fn p5_cli_10_a_rescan_of_a_scan_that_named_a_descriptor_reads_the_tree_whole() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = tree(&base);
    let list = base.join("patterns.txt");
    fs::write(&list, "drop/\n").unwrap();
    let saved = ok(&fed(
        &env,
        0,
        &list,
        Feed::Stdin,
        &[
            os("scan"),
            os("--save"),
            os("--exclude-from"),
            os("/dev/stdin"),
            root.as_os_str(),
            os("--json"),
        ],
    ));
    let parent = id(&saved);
    let rescan = |hours, mode: Option<&str>| {
        let mut args = vec![os("rescan"), root.as_os_str(), os("--json")];
        args.extend(mode.map(os));
        fed(&env, hours, &list, Feed::Stdin, &args)
    };
    let refused = rescan(1, Some("--incremental"));
    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    let error: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(error["error"]["code"], "not_available", "{error}");
    let message = error["error"]["message"].as_str().unwrap();
    if cfg!(target_os = "macos") {
        assert!(
            message.contains("(options_changed)")
                && message.contains(&format!(
                    "saved scan {parent} recorded no digest of /dev/stdin"
                )),
            "{message}"
        );
    } else {
        assert!(message.contains("no change history"), "{message}");
    }
    let full = ok(&rescan(1, None));
    assert_eq!(full["scan"]["excluded_count"], 1, "{full}");
    assert_eq!(full["scan"]["parent_scan_id"], parent.as_str(), "{full}");
    let reason = if cfg!(target_os = "macos") {
        Value::from("options_changed")
    } else {
        Value::Null
    };
    assert_eq!(full["scan"]["fallback_reason"], reason, "{full}");
}

#[test]
fn p5_cli_10_a_scan_saved_with_a_path_that_is_not_utf8_rescans_by_its_bytes() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = tree(&base);
    // Two files of patterns, the second's name not UTF-8 (Latin-1), and a
    // file of gitignore lines whose name is not either.
    let plain = base.join("plain.txt");
    fs::write(&plain, "*.tmp\n").unwrap();
    let latin1 = base.join(OsStr::from_bytes(b"caf\xe9.txt"));
    if fs::write(&latin1, "drop\n").is_err() {
        assert!(
            !env.fixtures().built("non-utf8-names"),
            "the fixtures hold a name that is not UTF-8, this directory refused one"
        );
        eprintln!("skipped: the filesystem refuses names that are not UTF-8");
        return;
    }
    let ignore = base.join(OsStr::from_bytes(b"ign\xff"));
    fs::write(&ignore, "keep/f\n").unwrap();
    let flags = [
        os("--exclude-from"),
        plain.as_os_str(),
        os("--exclude-from"),
        latin1.as_os_str(),
        os("--ignore-from"),
        ignore.as_os_str(),
    ];
    let with = |head: &[&OsStr], hours| {
        let mut args = head.to_vec();
        args.extend(flags);
        args.extend([root.as_os_str(), os("--json")]);
        ok(&run_at(&env, hours, &args))
    };
    let saved = with(&[os("scan"), os("--save")], 0);
    let parent = id(&saved);
    // `drop/` excluded, `keep/f` ignored.
    assert_eq!(saved["scan"]["excluded_count"], 2, "{saved}");
    let lossy = |path: &Path| String::from_utf8_lossy(path.as_os_str().as_bytes()).into_owned();
    let raw = |path: &Path| base64(path.as_os_str().as_bytes());
    let recorded = options(&env, &parent);
    assert_eq!(
        recorded["exclude_files"],
        serde_json::json!([lossy(&plain), lossy(&latin1)]),
        "{recorded}"
    );
    assert_eq!(
        recorded["exclude_files_raw"],
        serde_json::json!([null, raw(&latin1)]),
        "{recorded}"
    );
    assert_eq!(
        recorded["ignore_files_raw"],
        serde_json::json!([raw(&ignore)]),
        "{recorded}"
    );

    // A full rescan, then one with neither flag, each of the scan before:
    // both read the files the scan read, and leave out what it left out.
    let mut scans = vec![parent];
    for (hours, mode) in [(1, Some("--full")), (2, None)] {
        let mut args = vec![os("rescan"), root.as_os_str(), os("--json")];
        args.extend(mode.map(os));
        let child = ok(&run_at(&env, hours, &args));
        assert_eq!(child["scan"]["excluded_count"], 2, "{mode:?}: {child}");
        assert_eq!(
            child["scan"]["parent_scan_id"],
            scans.last().unwrap().as_str(),
            "{mode:?}: {child}"
        );
        scans.push(id(&child));
        let carried = options(&env, scans.last().unwrap());
        for key in ["exclude_files_raw", "ignore_files_raw"] {
            assert_eq!(carried[key], recorded[key], "{mode:?} {key}: {carried}");
        }
    }

    // A list verb with the same files takes the newest for its own; one
    // naming the file whose UTF-8 name is the other's text, which holds
    // other patterns, does not.
    let latest = scans.last().unwrap();
    let top = with(&[os("top")], 2);
    assert_eq!(&id(&top), latest, "{top}");
    let twin = base.join(lossy(&latin1));
    fs::write(&twin, "keep\n").unwrap();
    let mut args = vec![
        os("top"),
        os("--exclude-from"),
        plain.as_os_str(),
        os("--exclude-from"),
        twin.as_os_str(),
        os("--ignore-from"),
        ignore.as_os_str(),
    ];
    args.extend([root.as_os_str(), os("--json")]);
    let other = ok(&run_at(&env, 2, &args));
    assert!(!scans.contains(&id(&other)), "{other}");
}
