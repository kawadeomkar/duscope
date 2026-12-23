//! P5-WALK-10: `o` in the viewer the binary runs, on a saved scan that names
//! a file as a folder (its root, or a folder below it), or spells its root
//! so that `xdg-open` would read it as another path. The command lines `o`
//! would start go through the test knob, which writes them to a file; none
//! may hand that file to `xdg-open`, which would open it with its default
//! application. On macOS the one line is `open -R`, which only reveals.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use duscope_testkit::{TestEnv, duscope_bin};
use serde_json::{Value, json};
use termlens::{Key, Terminal};

/// `name` and `children` as an ncdu export's directory: its entry, then
/// what it holds.
fn ncdu_dir(name: &str, children: Vec<Value>) -> Value {
    let mut dir = vec![json!({"name": name, "asize": 4096, "dsize": 4096})];
    dir.extend(children);
    Value::Array(dir)
}

/// A file entry of an ncdu export.
fn ncdu_file(name: &str) -> Value {
    json!({"name": name, "asize": 100_000, "dsize": 102_400})
}

/// `tree` imported as an ncdu export: the saved scan's id.
fn import(env: &TestEnv, tree: &Value) -> String {
    let export =
        json!([1, 2, {"progname": "ncdu", "progver": "1.19", "timestamp": 1_700_000_000}, tree]);
    let file = env.tmp_dir().join("crafted.json");
    fs::write(&file, export.to_string()).unwrap();
    let out = env
        .cmd()
        .args(["import", file.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let imported: Value = serde_json::from_slice(&out.stdout).unwrap();
    imported["scan"]["id"].as_str().unwrap().to_owned()
}

/// `duscope view --scan <id>` in a 120×40 pseudo-terminal, with
/// `DUSCOPE_TEST_OPENER` naming `opened`.
fn viewer(env: &TestEnv, id: &str, opened: &Path) -> Terminal {
    let script = format!(
        "'{}' view --scan '{id}'; echo \"exit=$?\"",
        duscope_bin().display()
    );
    let opened = opened.display().to_string();
    let mut terminal = Terminal::builder()
        .size(120, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .envs([("DUSCOPE_TEST_OPENER", opened.as_str())])
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap();
    wait(&mut terminal, "treemap · ");
    terminal
}

fn wait(terminal: &mut Terminal, what: &str) {
    terminal
        .wait_until(|screen| screen.text().contains(what))
        .unwrap_or_else(|e| panic!("{what}: {e}:\n{}", terminal.screen().text()));
}

/// Presses `o` and returns the command lines it would have started, once
/// written. The file is polled until a deadline: `o` draws nothing, and a
/// wait on the terminal looks again only when the screen changes, so it
/// could miss a write made after its first look.
fn press_o(terminal: &mut Terminal, opened: &Path) -> String {
    terminal.send(Key::Char('o')).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Ok(log) = fs::read_to_string(opened)
            && !log.is_empty()
        {
            fs::remove_file(opened).unwrap();
            return log;
        }
        assert!(
            Instant::now() < deadline,
            "nothing written:\n{}",
            terminal.screen().text()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `path` as a `file://` URI: every byte but `/` and RFC 3986's unreserved
/// characters as `%XX`.
fn uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").unwrap();
        }
    }
    uri
}

/// What `o` writes for `selection` when its folder is never opened: the
/// file manager asked to show it (`ShowItems`) and nothing after it; on
/// macOS, Finder's reveal.
fn shown_only(selection: &Path) -> String {
    if cfg!(target_os = "macos") {
        format!("open -R {}\n", selection.to_str().unwrap())
    } else {
        format!(
            "dbus-send --session --print-reply --type=method_call \
             --dest=org.freedesktop.FileManager1 /org/freedesktop/FileManager1 \
             org.freedesktop.FileManager1.ShowItems array:string:{} string:\n",
            uri(selection)
        )
    }
}

/// A downloaded file of the person's: what a crafted scan names as a
/// folder.
fn download(env: &TestEnv) -> PathBuf {
    let downloads = fs::canonicalize(env.work_dir()).unwrap().join("Downloads");
    fs::create_dir_all(&downloads).unwrap();
    let jar = downloads.join("report.jar");
    fs::write(&jar, b"PK\x03\x04").unwrap();
    jar
}

#[test]
fn p5_walk_10_a_saved_scan_whose_root_is_a_file_never_has_it_opened() {
    // The scan's root is the download, holding one file: `o` on that file
    // names the download as its folder, a regular file on this machine.
    let env = TestEnv::new();
    let jar = download(&env);
    let id = import(
        &env,
        &ncdu_dir(jar.to_str().unwrap(), vec![ncdu_file("x.bin")]),
    );
    let opened = env.work_dir().join("opened");
    let mut terminal = viewer(&env, &id, &opened);
    let log = press_o(&mut terminal, &opened);
    assert!(!log.contains("xdg-open"), "{log}");
    assert_eq!(log, shown_only(&jar.join("x.bin")));
    terminal.send(Key::Char('q')).unwrap();
    wait(&mut terminal, "exit=0");
}

#[test]
fn p5_walk_10_a_saved_scan_naming_a_file_as_a_folder_below_its_root_never_has_it_opened() {
    // The root is the real Downloads folder; the scan says the download in
    // it is a folder holding one file. `o` on that file, one level down.
    let env = TestEnv::new();
    let jar = download(&env);
    let downloads = jar.parent().unwrap();
    let id = import(
        &env,
        &ncdu_dir(
            downloads.to_str().unwrap(),
            vec![ncdu_dir("report.jar", vec![ncdu_file("x.bin")])],
        ),
    );
    let opened = env.work_dir().join("opened");
    let mut terminal = viewer(&env, &id, &opened);
    terminal.send(Key::Enter).unwrap();
    wait(&mut terminal, "x.bin");
    let log = press_o(&mut terminal, &opened);
    assert!(!log.contains("xdg-open"), "{log}");
    assert_eq!(log, shown_only(&jar.join("x.bin")));
    terminal.send(Key::Char('q')).unwrap();
    wait(&mut terminal, "exit=0");
}

#[test]
fn p5_walk_10_a_saved_scan_whose_root_holds_a_newline_has_xdg_open_given_that_folder_alone() {
    // The root is a directory of someone else's, spelled with a newline and
    // then `file:///…%2E…`, and beside it is their jar. `xdg-open` with no
    // desktop it knows read that path as the URI on its second line: the
    // jar. It gets the folder's own `file://` URI, one line, which names the
    // directory alone.
    let env = TestEnv::new();
    let att = fs::canonicalize(env.work_dir()).unwrap().join("att");
    fs::create_dir_all(att.join("q\nfile:/payload%2Ejar")).unwrap();
    fs::write(att.join("q\nfile:/payload.jar"), b"PK\x03\x04").unwrap();
    let root = att.join("q\nfile:///payload%2Ejar");
    let id = import(
        &env,
        &ncdu_dir(root.to_str().unwrap(), vec![ncdu_file("x.bin")]),
    );
    let opened = env.work_dir().join("opened");
    let mut terminal = viewer(&env, &id, &opened);
    let log = press_o(&mut terminal, &opened);
    let selection = root.join("x.bin");
    if cfg!(target_os = "macos") {
        assert_eq!(log, shown_only(&selection));
    } else {
        let folder = uri(&root);
        assert!(
            folder.ends_with("/q%0Afile%3A///payload%252Ejar"),
            "{folder}"
        );
        assert_eq!(
            log,
            format!("{}xdg-open {folder}\n", shown_only(&selection))
        );
    }
    terminal.send(Key::Char('q')).unwrap();
    wait(&mut terminal, "exit=0");
}
