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
        "exit {:?}: {}",
        out.status.code(),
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

/// A file of patterns named as a descriptor on a regular file, as a shell
/// hands one (`--exclude-from /dev/stdin < FILE`, `/dev/fd/3 3< FILE`):
/// the scan leaves out what the file holds, the saved scan holds the
/// digest of those bytes, and a list verb handed the same file takes it.
/// On macOS such a name opens as the descriptor itself, whose offset a
/// read moves, so a second read of it would find the file empty.
#[test]
fn p5_cli_10_a_file_of_patterns_named_as_a_descriptor_keeps_its_patterns() {
    // The SHA-256 of `drop/\n`.
    const DROP: &str = "e42706b98ff76ad4156d81eb066ba36cbb5bb6c9d8dd2a980e213f714f19a6a6";
    for flag in ["--exclude-from", "--ignore-from"] {
        for name in ["/dev/stdin", "/dev/fd/3"] {
            let env = TestEnv::new();
            let base = fs::canonicalize(env.tmp_dir()).unwrap();
            let root = tree(&base);
            let list = base.join("patterns.txt");
            fs::write(&list, "drop/\n").unwrap();
            let run = |verb: &str| {
                let mut cmd = if name == "/dev/stdin" {
                    let mut cmd = env.cmd();
                    cmd.stdin(fs::File::open(&list).unwrap());
                    cmd
                } else {
                    // Descriptor 3 on the file, which only a shell hands a
                    // program.
                    let mut cmd = env.command("/bin/sh");
                    cmd.arg("-c")
                        .arg("f=$1; shift; exec \"$0\" \"$@\" 3<\"$f\"")
                        .arg(duscope_bin())
                        .arg(&list);
                    cmd
                };
                let out = cmd.args(verb.split(' ')).args([flag, name]).arg(&root);
                ok(&out.arg("--json").output().unwrap())
            };
            let what = format!("{flag} {name}");
            let saved = run("scan --save");
            assert_eq!(saved["scan"]["excluded_count"], 1, "{what}: {saved}");
            let first = id(&saved);
            assert_eq!(
                options(&env, &first)["option_file_sha256"][name],
                DROP,
                "{what}"
            );
            let top = run("top");
            assert_eq!(id(&top), first, "{what}: {top}");
            assert_eq!(top["scan"]["excluded_count"], 1, "{what}: {top}");
        }
    }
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
