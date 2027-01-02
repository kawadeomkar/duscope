//! P5-WALK-10: `o` in the viewer the binary runs. On a saved scan that names
//! a file as a folder (its root, or a folder below it), the command lines
//! `o` would start go through the test knob, which writes them to a file;
//! none may hand that file to `xdg-open`, which would open it with its
//! default application. Where the file manager does not answer, `o` starts
//! the stand-ins on a `PATH` of their own: nothing follows the failed
//! call, and the key line shows the folder's path, shell-quoted where it
//! holds a shell's metacharacter. Where it answers, the keys stay; while it
//! has not, the viewer answers its keys; where no program can start, the
//! key line shows the folder too. On macOS the one line is `open -R`, which
//! only reveals.

use std::fmt::Write as _;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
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
        .wait_until(|screen| screen.logical_text().contains(what))
        .unwrap_or_else(|e| panic!("{what}: {e}:\n{}", terminal.screen().logical_text()));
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
            terminal.screen().logical_text()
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

/// What the key line starts with once the file manager did not show the
/// selection: the folder's path follows.
const NOT_SHOWN: &str = " not shown · folder ";

/// A folder of stand-ins for the programs `o` may start (`dbus-send`,
/// `xdg-open`, `open`), to be the only folder on the viewer's `PATH`, so
/// that no real one starts. Each writes its name and arguments to `log`,
/// one line, and exits with a failure, as `dbus-send` does where no file
/// manager answers: no session bus, no owner of
/// `org.freedesktop.FileManager1`, or an error reply.
fn stand_ins(env: &TestEnv, log: &Path) -> PathBuf {
    stand_ins_ending(env, log, "exit 1")
}

/// [`stand_ins`] that, once they have written their line, run `ending`
/// (shell), which ends them.
fn stand_ins_ending(env: &TestEnv, log: &Path, ending: &str) -> PathBuf {
    let bin = env.work_dir().join("bin");
    fs::create_dir_all(&bin).unwrap();
    for program in ["dbus-send", "xdg-open", "open"] {
        let stand_in = bin.join(program);
        fs::write(
            &stand_in,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"${{0##*/}} $*\" >> '{}'\n{ending}\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&stand_in, fs::Permissions::from_mode(0o755)).unwrap();
    }
    bin
}

/// `duscope view <tree>` in a 120×40 pseudo-terminal with `bin` alone on
/// its `PATH` and no test knob: `o` starts what `bin` holds.
fn viewer_on(env: &TestEnv, tree: &Path, bin: &Path) -> Terminal {
    viewer_wide(env, tree, bin, 120)
}

/// [`viewer_on`], `columns` wide.
fn viewer_wide(env: &TestEnv, tree: &Path, bin: &Path, columns: u16) -> Terminal {
    let script = format!(
        "'{}' view '{}'; echo \"exit=$?\"",
        duscope_bin().display(),
        tree.display()
    );
    let mut terminal = Terminal::builder()
        .size(columns, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .envs([("PATH", bin.as_os_str())])
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap();
    wait(&mut terminal, "treemap · ");
    terminal
}

/// A folder `tree` holding one file, the selection when the viewer opens.
fn tree_at(tree: &Path) -> PathBuf {
    fs::create_dir_all(tree).unwrap();
    let file = tree.join("setup.sh");
    fs::write(&file, vec![b'x'; 64 * 1024]).unwrap();
    file
}

/// Presses `o` and waits for the reveal to be over: the key line says the
/// file manager did not show the selection, or an `xdg-open` started.
/// Polled, as `press_o` polls: no screen change need come. The stand-ins'
/// log, and the key line.
fn press_o_unanswered(terminal: &mut Terminal, log: &Path) -> (String, String) {
    terminal.send(Key::Char('o')).unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let ran = fs::read_to_string(log).unwrap_or_default();
        let key_line = terminal.screen().row_text(39).trim_end().to_owned();
        if ran.contains("xdg-open") || key_line.starts_with(NOT_SHOWN) {
            return (ran, key_line);
        }
        assert!(
            Instant::now() < deadline,
            "no answer: {ran:?}\n{}",
            terminal.screen().logical_text()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn quit(mut terminal: Terminal) {
    terminal.send(Key::Char('q')).unwrap();
    wait(&mut terminal, "exit=0");
}

#[test]
fn p5_walk_10_where_the_file_manager_does_not_answer_nothing_else_is_started() {
    // The call to the file manager fails. Nothing follows it: `xdg-open`
    // opened the folder with the default handler of folders, which need not
    // be a file manager, and a program on its way could read the folder's
    // path as another path. The folder is a plain directory, which
    // `xdg-open` was handed before.
    let env = TestEnv::new();
    let tree = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    let selection = tree_at(&tree);
    let log = env.work_dir().join("ran");
    let bin = stand_ins(&env, &log);
    let mut terminal = viewer_on(&env, &tree, &bin);
    let (ran, key_line) = press_o_unanswered(&mut terminal, &log);
    assert!(!ran.contains("xdg-open"), "{ran}");
    assert_eq!(ran, shown_only(&selection), "{key_line}");
    quit(terminal);
}

#[test]
fn p5_walk_10_where_the_file_manager_does_not_answer_the_key_line_shows_the_folder() {
    // The person is at a terminal: the folder holding the selection is on
    // the key line to copy, cut from the front where it is longer than the
    // line, until the next key.
    let env = TestEnv::new();
    let tree = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    tree_at(&tree);
    let log = env.work_dir().join("ran");
    let bin = stand_ins(&env, &log);
    let mut terminal = viewer_on(&env, &tree, &bin);
    let (ran, key_line) = press_o_unanswered(&mut terminal, &log);
    let shown = key_line
        .strip_prefix(NOT_SHOWN)
        .unwrap_or_else(|| panic!("{key_line}\n{ran}"));
    assert!(is_folder(shown, tree.to_str().unwrap()), "{shown}");
    terminal.send(Key::Char('x')).unwrap();
    terminal
        .wait_until(|screen| !screen.row_text(39).starts_with(NOT_SHOWN))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    quit(terminal);
}

#[test]
fn p5_walk_10_a_control_character_in_the_folder_reaches_the_key_line_as_its_escape() {
    // The folder's name holds the escape sequence that sets the terminal's
    // title, and a bell; its path is longer than the key line. The key line
    // spells it as the viewer spells names, each control character as its
    // escape, in single quotes (a control character, like `;`, has it
    // quoted), and cuts it from the front inside them, so that its end
    // shows.
    let env = TestEnv::new();
    let padding = "a-folder-name-long-enough-to-pass-the-end-of-the-key-line-".repeat(2);
    let tree = fs::canonicalize(env.work_dir())
        .unwrap()
        .join(padding)
        .join("odd\x1b]0;PWNED\x07name");
    tree_at(&tree);
    let log = env.work_dir().join("ran");
    let bin = stand_ins(&env, &log);
    let mut terminal = viewer_on(&env, &tree, &bin);
    let (ran, key_line) = press_o_unanswered(&mut terminal, &log);
    let shown = key_line
        .strip_prefix(NOT_SHOWN)
        .unwrap_or_else(|| panic!("{key_line}\n{ran}"));
    let spelled = tree
        .to_str()
        .unwrap()
        .replace('\x1b', "\\x1b")
        .replace('\x07', "\\x07");
    let tail = shown
        .strip_prefix("'…")
        .and_then(|shown| shown.strip_suffix('\''))
        .unwrap_or_else(|| panic!("not quoted and cut: {shown}"));
    assert!(tail.ends_with("/odd\\x1b]0;PWNED\\x07name"), "{shown}");
    assert!(spelled.ends_with(tail), "{shown}");
    let screen = terminal.screen();
    assert!(!screen.title().contains("PWNED"), "{}", screen.title());
    quit(terminal);
}

/// Whether `shown`, a key line's path, is `folder`, or its end where the
/// line cut it from the front, quoted.
fn is_folder(shown: &str, folder: &str) -> bool {
    shown == folder
        || shown
            .strip_prefix("'…")
            .and_then(|shown| shown.strip_suffix('\''))
            .is_some_and(|tail| tail.len() > 40 && folder.ends_with(tail))
}

/// Waits until `log` holds `what`, polled every 10 ms to a 60 s deadline:
/// the stand-ins write it without a change to the screen. What it holds.
fn poll_log(log: &Path, what: &str, terminal: &Terminal) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let ran = fs::read_to_string(log).unwrap_or_default();
        if ran.contains(what) {
            return ran;
        }
        assert!(
            Instant::now() < deadline,
            "{what:?} not in {ran:?}:\n{}",
            terminal.screen().logical_text()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn p5_walk_10_where_the_reveals_program_cannot_start_the_key_line_shows_the_folder() {
    // No `dbus-send` (a container, a server with no desktop), no `open`:
    // nothing showed the selection, as where no file manager answers, so
    // the key line shows its folder, not why the program did not start.
    let env = TestEnv::new();
    let tree = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    tree_at(&tree);
    let bin = env.work_dir().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let mut terminal = viewer_on(&env, &tree, &bin);
    terminal.send(Key::Char('o')).unwrap();
    terminal
        .wait_until(|screen| {
            let key_line = screen.row_text(39);
            key_line.starts_with(NOT_SHOWN) || key_line.contains("could not show it")
        })
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    let key_line = terminal.screen().row_text(39).trim_end().to_owned();
    let shown = key_line
        .strip_prefix(NOT_SHOWN)
        .unwrap_or_else(|| panic!("{key_line}"));
    assert!(is_folder(shown, tree.to_str().unwrap()), "{shown}");
    quit(terminal);
}

#[test]
fn p5_walk_10_where_the_file_manager_shows_the_selection_the_keys_stay() {
    // `dbus-send`, or `open -R`, succeeds: the file manager showed the
    // selection, and the key line keeps the keys. The viewer looks at the
    // reveal at least every 100 ms; once the stand-in has ended, it has 3 s
    // to show a folder line it must not show.
    let env = TestEnv::new();
    let tree = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    let selection = tree_at(&tree);
    let log = env.work_dir().join("ran");
    let ending = format!("printf 'ended\\n' >> '{}'\nexit 0", log.display());
    let bin = stand_ins_ending(&env, &log, &ending);
    let mut terminal = viewer_on(&env, &tree, &bin);
    wait(&mut terminal, "q quit");
    terminal.send(Key::Char('o')).unwrap();
    let ran = poll_log(&log, "ended\n", &terminal);
    assert_eq!(ran, format!("{}ended\n", shown_only(&selection)));
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        let key_line = terminal.screen().row_text(39);
        assert!(
            !key_line.starts_with(NOT_SHOWN) && key_line.contains("q quit"),
            "{key_line}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    quit(terminal);
}

#[test]
fn p5_walk_10_a_key_is_answered_while_the_file_manager_has_not_answered() {
    // A file manager that owns the name but has not answered: `dbus-send`
    // waits for its reply. The viewer answers `y` meanwhile. The stand-in
    // waits for the test's word (a file), at most a minute; `y`'s answer is
    // waited for 30 s, hundreds of times what it takes. Once the stand-in
    // ends with a failure, the folder line comes: the reveal was still read.
    let env = TestEnv::new();
    let tree = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    tree_at(&tree);
    let log = env.work_dir().join("ran");
    let answer = env.work_dir().join("answer");
    let ending = format!(
        "i=0\nwhile [ ! -e '{answer}' ] && [ $i -lt 1200 ]; do /bin/sleep 0.05; i=$((i + 1)); done\n\
         printf 'ended\\n' >> '{log}'\nexit 1",
        answer = answer.display(),
        log = log.display()
    );
    let bin = stand_ins_ending(&env, &log, &ending);
    let mut terminal = viewer_on(&env, &tree, &bin);
    terminal.send(Key::Char('o')).unwrap();
    poll_log(&log, "\n", &terminal);
    terminal.send(Key::Char('y')).unwrap();
    let answered = terminal.wait_until_for(
        |screen| {
            let key_line = screen.row_text(39);
            key_line.starts_with(" copied ") || key_line.starts_with(" path ")
        },
        Duration::from_secs(30),
    );
    let ran = fs::read_to_string(&log).unwrap();
    fs::write(&answer, b"").unwrap();
    answered.unwrap_or_else(|e| {
        panic!(
            "`y` not answered: {e}:\n{}",
            terminal.screen().logical_text()
        )
    });
    assert!(!ran.contains("ended"), "{ran}");
    terminal
        .wait_until(|screen| screen.row_text(39).starts_with(NOT_SHOWN))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    quit(terminal);
}

/// The shells a test pastes into, where they are installed: `sh` always.
const SHELLS: [&str; 5] = ["/bin/sh", "/bin/bash", "/bin/dash", "/bin/zsh", "/bin/ksh"];

#[test]
fn p5_walk_10_the_folder_line_pasted_into_a_shell_runs_nothing_its_name_holds() {
    // A scanned folder's name holds a command three ways: `$(…)`, backticks
    // and `;`. The key line shows its path in single quotes; pasted after
    // `cd` into each shell here, it is one word: the shell goes to the
    // folder and runs nothing. 240 columns: the whole path is on the line.
    let env = TestEnv::new();
    let tree = fs::canonicalize(env.work_dir())
        .unwrap()
        .join("pkg$(touch dollar) `touch tick`;touch semi");
    tree_at(&tree);
    let log = env.work_dir().join("ran");
    let bin = stand_ins(&env, &log);
    let mut terminal = viewer_wide(&env, &tree, &bin, 240);
    let (ran, key_line) = press_o_unanswered(&mut terminal, &log);
    quit(terminal);
    let shown = key_line
        .strip_prefix(NOT_SHOWN)
        .unwrap_or_else(|| panic!("{key_line}\n{ran}"));
    let pasted_in = env.work_dir().join("pasted");
    fs::create_dir_all(&pasted_in).unwrap();
    let shells: Vec<&str> = SHELLS
        .into_iter()
        .filter(|shell| Path::new(shell).exists())
        .collect();
    assert!(shells.contains(&"/bin/sh"), "{shells:?}");
    for shell in shells {
        let out = std::process::Command::new(shell)
            .arg("-c")
            .arg(format!("cd {shown} && pwd"))
            .env_clear()
            .envs(env.vars())
            .env("PATH", "/usr/bin:/bin")
            .current_dir(&pasted_in)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let made: Vec<_> = fs::read_dir(&pasted_in)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert!(made.is_empty(), "{shell} ran {made:?}");
        assert_eq!(
            (
                String::from_utf8_lossy(&out.stdout).into_owned(),
                String::from_utf8_lossy(&out.stderr).into_owned()
            ),
            (format!("{}\n", tree.display()), String::new()),
            "{shell}"
        );
    }
    assert_eq!(shown, format!("'{}'", tree.display()));
}
