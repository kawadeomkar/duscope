//! P5-CLI-09: no export format goes to a terminal, whether stdout is one
//! or the `-o` file opens one; a file or a pipe gets the data as it is.

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::{TestEnv, duscope_bin};
use termlens::{ExitStatus, Terminal};

use crate::printed;

const FORMATS: [&str; 5] = ["csv", "ncdu", "ndjson", "qdirstat", "gpscan"];

/// A file name with an escape that turns a terminal's text red.
const RED: &[u8] = b"red\x1b[31mname";

/// A saved scan, with owners (qdirstat's), of a tree that holds [`RED`].
fn saved(env: &TestEnv) -> PathBuf {
    let root = env.tmp_dir().join("tree");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("plain.txt"), [b'x'; 100]).unwrap();
    fs::write(root.join(OsStr::from_bytes(RED)), [b'y'; 50]).unwrap();
    fs::write(root.join("sub").join("x"), b"z").unwrap();
    let path = root.to_str().unwrap();
    let out = env
        .cmd()
        .args(["scan", path, "--save", "--json", "--attrs", "full"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    root
}

/// `duscope export ROOT --format FORMAT` and `extra`, in a pseudo-terminal
/// wide enough that no line wraps, that is its stdout, stderr and controlling terminal:
/// how it ended and what the terminal shows.
fn on_a_terminal(
    env: &TestEnv,
    root: &Path,
    format: &str,
    extra: &[&OsStr],
) -> (ExitStatus, String) {
    let mut terminal = Terminal::builder()
        .size(400, 10)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .current_dir(env.work_dir())
        .arg("export")
        .arg(root)
        .args(["--format", format])
        .args(extra)
        .spawn(duscope_bin())
        .unwrap();
    let status = terminal.wait_exit().unwrap();
    (status, printed(&terminal.screen()))
}

/// The export through a pipe, as the program that reads it gets it.
fn piped(env: &TestEnv, root: &Path, format: &str) -> Vec<u8> {
    let out = env
        .cmd()
        .arg("export")
        .arg(root)
        .args(["--format", format])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.stdout.is_empty());
    out.stdout
}

/// What a terminal refused shows: the usage failure, pointed at a file or a
/// pipe, and nothing of the export. Under `--format ndjson`, a machine
/// format, the failure is the error envelope, on that terminal as stdout.
fn assert_refused(format: &str, (status, shown): &(ExitStatus, String)) {
    assert_eq!(status.code(), Some(2), "{format}: {shown}");
    let lines: Vec<&str> = shown.lines().filter(|l| !l.trim().is_empty()).collect();
    let extension = match format {
        "ncdu" => "json",
        "qdirstat" => "cache",
        other => other,
    };
    let hint =
        format!("Rerun duscope export --format {format} with -o FILE.{extension}, or into a pipe");
    let (message, shown_hint) = if format == "ndjson" {
        assert_eq!(lines.len(), 1, "{format}: {shown}");
        let envelope: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(envelope["error"]["code"], "usage", "{shown}");
        let field = |name: &str| envelope["error"][name].as_str().unwrap().to_owned();
        (field("message"), field("hint"))
    } else {
        assert_eq!(lines.len(), 2, "{format}: {shown}");
        let message = lines[0].strip_prefix("duscope: ").unwrap();
        let shown_hint = lines[1].trim_end().strip_prefix("hint: ").unwrap();
        (message.to_owned(), shown_hint.to_owned())
    };
    assert!(
        message.contains("which a terminal cannot show"),
        "{format}: {shown}"
    );
    assert_eq!(shown_hint, hint, "{format}: {shown}");
    assert!(
        !shown.contains("plain.txt") && !shown.contains("redname"),
        "{format}: {shown}"
    );
}

#[test]
fn p5_cli_09_no_export_format_goes_to_a_terminal() {
    let env = TestEnv::new();
    let root = saved(&env);
    let file = env.tmp_dir().join("export.out");
    for format in FORMATS {
        // stdout a terminal; then an -o file that opens one, by its own
        // name and as stdout's.
        let cases: [&[&str]; 3] = [&[], &["-o", "/dev/tty"], &["-o", "/dev/stdout"]];
        for extra in cases {
            let extra: Vec<&OsStr> = extra.iter().map(OsStr::new).collect();
            assert_refused(format, &on_a_terminal(&env, &root, format, &extra));
        }
        // On that terminal, an -o file gets the export as a pipe does,
        // its bytes as they are.
        let named = [OsStr::new("-o"), file.as_os_str()];
        let (status, shown) = on_a_terminal(&env, &root, format, &named);
        assert!(status.success(), "{format}: {shown}");
        let written = fs::read(&file).unwrap();
        assert_eq!(written, piped(&env, &root, format), "{format}");
        if format == "csv" {
            assert!(written.windows(RED.len()).any(|w| w == RED), "{format}");
        }
        fs::remove_file(&file).unwrap();
    }
}

#[test]
fn p5_cli_09_a_terminal_is_refused_before_any_scan() {
    let env = TestEnv::new();
    // A tree no scan holds, which export would scan and save first.
    let root = env.tmp_dir().join("unscanned");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join(OsStr::from_bytes(RED)), [b'y'; 50]).unwrap();
    let tty = [OsStr::new("-o"), OsStr::new("/dev/tty")];
    for extra in [&[][..], &tty[..]] {
        for format in ["csv", "gpscan"] {
            assert_refused(format, &on_a_terminal(&env, &root, format, extra));
        }
    }
    let out = env.cmd().args(["scans", "--json"]).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let scans: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(scans["total_count"], 0, "{scans}");
}

#[test]
fn p5_cli_09_a_fifo_s_reader_gets_the_whole_export() {
    let env = TestEnv::new();
    let root = saved(&env);
    let fifo = env.tmp_dir().join("fifo");
    assert!(env.command("mkfifo").arg(&fifo).status().unwrap().success());
    // The reader waits in its open for a writer, as `cat FIFO` does, before
    // the export starts; the export's look for a terminal is a writer too.
    let reader = {
        let fifo = fifo.clone();
        thread::spawn(move || fs::read(fifo).unwrap())
    };
    thread::sleep(Duration::from_millis(300));
    let mut export = env
        .cmd()
        .arg("export")
        .arg(&root)
        .args(["--format", "csv", "-o"])
        .arg(&fifo)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = export.try_wait().unwrap() {
            break status;
        }
        if Instant::now() > deadline {
            export.kill().unwrap();
            export.wait().unwrap();
            panic!("the export to a FIFO whose reader had ended never ended");
        }
        thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success());
    assert_eq!(reader.join().unwrap(), piped(&env, &root, "csv"));
}
