//! P4-TUI-01: the viewer's terminal lifecycle. `view` on the fixture tree in
//! a pseudo-terminal: it takes the alternate screen and the mouse, and gives
//! the terminal back as it found it after `q`, `Ctrl-C` and a panic, and
//! across resizes; it refuses a terminal below 80×24 and a stdout that is not
//! a terminal. The checks read the terminal's state, not the viewer's
//! panes, which later packages draw. P4-TUI-08: `SIGTERM` and `SIGHUP` give
//! the terminal back too, and end the viewer by the signal.

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use duscope_core::rules::Class;
use duscope_testkit::{TestEnv, duscope_bin};
use duscope_treemap::packs::Pack;
use termlens::{Key, Screen, Terminal};

use crate::printed;

/// The fixture case the viewer opens.
const CASE: &str = "extensions";

/// `duscope view` on the fixture case in a `cols`×`rows` pseudo-terminal,
/// run by `/bin/sh` so that `stty -a` prints the terminal's modes once the
/// viewer has exited; `extra` joins the test environment.
fn viewer(env: &TestEnv, cols: u16, rows: u16, extra: &[(&str, &str)]) -> Terminal {
    let tree = env.fixtures().case_root(CASE);
    let script = format!(
        "'{}' view '{}'; echo \"exit=$?\"; stty -a",
        duscope_bin().display(),
        tree.display()
    );
    Terminal::builder()
        .size(cols, rows)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .envs(extra.iter().copied())
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap()
}

/// Whether the viewer is up: on the alternate screen, with the mouse
/// reported and something drawn.
fn up(screen: &Screen) -> bool {
    screen.alternate_screen()
        && !screen.mouse_modes().is_empty()
        && !screen.logical_text().trim().is_empty()
}

/// Waits for the shell to print the viewer's exit status and the modes, and
/// returns the status.
fn exited(terminal: &mut Terminal) -> i32 {
    terminal.wait_exit().unwrap();
    let screen = terminal.screen();
    let text = printed(&screen);
    let status = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("exit="))
        .unwrap_or_else(|| panic!("no exit status:\n{text}"));
    status.trim().parse().unwrap()
}

/// Asserts the terminal is as the viewer found it: the main screen, the
/// cursor shown, no mouse reporting or bracketed paste, and the line
/// discipline back in canonical mode with echo (`stty -a` names `icanon`
/// and `echo`, not `-icanon` and `-echo`).
fn assert_restored(terminal: &Terminal) {
    let screen = terminal.screen();
    let text = printed(&screen);
    assert!(
        !screen.alternate_screen(),
        "still on the alternate screen:\n{text}"
    );
    assert!(screen.cursor_visible(), "cursor hidden:\n{text}");
    assert!(
        screen.mouse_modes().is_empty(),
        "mouse still reported:\n{text}"
    );
    assert!(
        !screen.bracketed_paste(),
        "bracketed paste left on:\n{text}"
    );
    let words: Vec<&str> = text.split_whitespace().collect();
    for mode in ["icanon", "echo"] {
        assert!(words.contains(&mode), "{mode} not restored:\n{text}");
        assert!(
            !words.contains(&format!("-{mode}").as_str()),
            "-{mode}:\n{text}"
        );
    }
}

#[test]
fn p4_tui_01_q_restores_the_terminal() {
    let env = TestEnv::new();
    let mut terminal = viewer(&env, 100, 30, &[]);
    terminal.wait_until(up).unwrap();
    terminal.send(Key::Char('q')).unwrap();
    assert_eq!(exited(&mut terminal), 0);
    assert_restored(&terminal);
}

#[test]
fn p4_tui_01_ctrl_c_quits_as_q_does() {
    let env = TestEnv::new();
    let mut terminal = viewer(&env, 100, 30, &[]);
    terminal.wait_until(up).unwrap();
    // In raw mode Ctrl-C reaches the viewer as a key, not as SIGINT.
    terminal.send(Key::Ctrl('c')).unwrap();
    assert_eq!(exited(&mut terminal), 0);
    assert_restored(&terminal);
}

#[test]
fn p4_tui_01_a_panic_restores_the_terminal_before_its_message() {
    let env = TestEnv::new();
    // DUSCOPE_TEST_PANIC (debug builds only) panics after the first frame.
    let mut terminal = viewer(&env, 100, 30, &[("DUSCOPE_TEST_PANIC", "1")]);
    let status = exited(&mut terminal);
    assert_ne!(status, 0);
    assert_restored(&terminal);
    // The message was printed after the restore, so it is on the main
    // screen, where people can read it.
    let text = printed(&terminal.screen());
    assert!(text.contains("panicked"), "{text}");
}

#[test]
fn p4_tui_01_a_resize_redraws_at_the_new_size() {
    let env = TestEnv::new();
    let mut terminal = viewer(&env, 100, 30, &[]);
    terminal.wait_until(up).unwrap();
    // The viewer's own frame at `cols`×`rows`: the key line on the last row,
    // and the panes' bottom border ending at the last column of the row
    // above. What a resize leaves of the frame before, cut or padded to the
    // new size, has neither, while a shrink keeps a row of it on the last
    // line: `q` sent on that went out with the resize's SIGWINCH, and
    // crossterm's event source could hold it unread (crossterm#1126).
    let frame_at = |cols: u16, rows: u16| {
        move |s: &Screen| {
            let border = s.row_text(rows - 2);
            let border = border.trim_end();
            up(s)
                && s.row_text(rows - 1).contains("q quit")
                && border.ends_with('╯')
                && border.chars().count() == usize::from(cols)
        }
    };
    terminal.wait_until(frame_at(100, 30)).unwrap();
    for (cols, rows) in [(140, 45), (80, 24)] {
        terminal.resize(cols, rows).unwrap();
        terminal.wait_until(frame_at(cols, rows)).unwrap();
    }
    terminal.send(Key::Char('q')).unwrap();
    assert_eq!(exited(&mut terminal), 0);
    assert_restored(&terminal);
}

#[test]
fn p4_tui_01_a_terminal_below_80x24_is_refused() {
    let env = TestEnv::new();
    for (cols, rows) in [(79, 24), (80, 23)] {
        let mut terminal = viewer(&env, cols, rows, &[]);
        assert_eq!(exited(&mut terminal), 2, "{cols}×{rows}");
        let screen = terminal.screen();
        let text = printed(&screen);
        assert!(!text.contains("exit=0"), "{text}");
        assert!(text.contains("80×24"), "{text}");
        assert!(text.contains("hint: "), "{text}");
        assert_restored(&terminal);
    }
}

/// `duscope <args>` on the fixture case with stdout and stderr piped.
fn piped(env: &TestEnv, args: &[&str]) -> Output {
    let tree = env.fixtures().case_root(CASE);
    env.cmd().args(args).arg(&tree).output().unwrap()
}

#[test]
fn p4_tui_01_a_stdout_that_is_not_a_terminal_is_refused() {
    let env = TestEnv::new();
    for args in [&["view"][..], &["scan", "-i"]] {
        let out = piped(&env, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("terminal"), "{args:?}: {stderr}");
        assert!(stderr.contains("hint: "), "{args:?}: {stderr}");
    }
    // An agent gets the error as the envelope: a usage error it can fix by
    // running another verb.
    let out = piped(&env, &["view", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(envelope["ok"], false);
    assert_eq!(envelope["error"]["code"], "usage");
    assert_eq!(envelope["error"]["fixable_by"], "agent");
}

/// The colours of the cells the viewer drew, foreground and background, in
/// a terminal that answers OSC 11 with `background` and has the environment
/// `extra` (24-bit colour, so the cells carry the pack's own colours).
fn colours_drawn(
    env: &TestEnv,
    background: (u8, u8, u8),
    extra: &[(&str, &str)],
) -> Vec<termlens::Color> {
    let tree = env.fixtures().case_root(CASE);
    // Wide enough for the legend pane, whose squares are each class's
    // own colour (a tile's may be tinted toward the base).
    let mut terminal = Terminal::builder()
        .size(160, 45)
        .timeout(Duration::from_secs(60))
        .background_rgb(background.0, background.1, background.2)
        .env_clear()
        .envs(env.vars())
        .env("COLORTERM", "truecolor")
        .envs(extra.iter().copied())
        .current_dir(env.work_dir())
        .arg("view")
        .arg(&tree)
        .spawn(duscope_bin())
        .unwrap();
    // The frame is whole once its last row, the key line, is drawn.
    terminal
        .wait_until(|s| up(s) && !s.row_text(44).trim().is_empty())
        .unwrap();
    let screen = terminal.screen();
    let mut colours = Vec::new();
    for row in 0..screen.rows() {
        for col in 0..screen.cols() {
            if let Some(cell) = screen.cell(row, col) {
                colours.push(cell.style().fg);
                colours.push(cell.style().bg);
            }
        }
    }
    terminal.send(Key::Char('q')).unwrap();
    assert!(terminal.wait_exit().unwrap().success());
    colours
}

/// The colour `pack` gives archives and media, which the fixture case
/// holds, as the terminal shows it.
fn class_colours(pack: &str) -> Vec<termlens::Color> {
    let pack = Pack::named(pack).unwrap();
    [Class::Archives, Class::Media]
        .into_iter()
        .map(|class| match pack.class(class) {
            duscope_treemap::cells::Color::Rgb(r, g, b) => termlens::Color::Rgb(r, g, b),
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn p4_tui_01_the_terminal_background_picks_dark_or_light() {
    let env = TestEnv::new();
    let (light, mocha) = (class_colours("light"), class_colours("mocha"));
    let drawn_in =
        |colours: &[termlens::Color], pack: &[termlens::Color], other: &[termlens::Color]| {
            pack.iter().all(|c| colours.contains(c)) && !other.iter().any(|c| colours.contains(c))
        };
    // Without COLORFGBG the viewer asks the terminal (OSC 11): a white
    // background gets the light pack, a black one Mocha.
    assert!(drawn_in(
        &colours_drawn(&env, (255, 255, 255), &[]),
        &light,
        &mocha
    ));
    assert!(drawn_in(
        &colours_drawn(&env, (0, 0, 0), &[]),
        &mocha,
        &light
    ));
    // COLORFGBG, when set, decides without asking.
    let colours = colours_drawn(&env, (0, 0, 0), &[("COLORFGBG", "0;15")]);
    assert!(drawn_in(&colours, &light, &mocha));
}

/// `duscope view <arg>` in an 100×30 pseudo-terminal, from the work
/// directory, run by the shell as [`viewer`] runs it.
fn viewer_of(env: &TestEnv, arg: &str) -> Terminal {
    let script = format!(
        "'{}' view '{arg}'; echo \"exit=$?\"; stty -a",
        duscope_bin().display()
    );
    Terminal::builder()
        .size(100, 30)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap()
}

#[test]
fn p4_tui_01_view_opens_a_saved_scan_by_its_id() {
    let env = TestEnv::new();
    let tree = env.fixtures().case_root(CASE);
    let out = env
        .cmd()
        .args(["scan", "--save", "--json"])
        .arg(&tree)
        .output()
        .unwrap();
    assert!(out.status.success());
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = envelope["scan"]["id"].as_str().unwrap().to_owned();
    // The leading digits of the saved scan's id, and latest, name it.
    for arg in [&id[..6], "latest"] {
        let mut terminal = viewer_of(&env, arg);
        terminal.wait_until(up).unwrap();
        terminal.send(Key::Char('q')).unwrap();
        assert_eq!(exited(&mut terminal), 0, "{arg}");
        assert_restored(&terminal);
    }
    // A word that only looks like an id, naming neither a path nor a saved
    // scan, fails as the path it is.
    let mut terminal = viewer_of(&env, "cafe");
    let status = exited(&mut terminal);
    let text = printed(&terminal.screen());
    assert_eq!(status, 3, "{text}");
    assert!(
        text.contains("cafe") && !text.contains("scan_not_found"),
        "{text}"
    );
    assert_restored(&terminal);
}

/// `duscope view` on the fixture case, run by the shell as [`viewer`] runs
/// it, through a second shell that writes its process id to `pid` and then
/// becomes duscope (`exec`): a signal sent to that id reaches the viewer.
fn viewer_with_pid(env: &TestEnv, pid: &Path) -> Terminal {
    let tree = env.fixtures().case_root(CASE);
    let script = format!(
        "sh -c 'echo $$ > \"$0\"; exec \"$1\" view \"$2\"' '{}' '{}' '{}'; echo \"exit=$?\"; stty -a",
        pid.display(),
        duscope_bin().display(),
        tree.display()
    );
    Terminal::builder()
        .size(100, 30)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap()
}

/// Sends `signal` (`TERM`, `HUP`) to the viewer once it is up, and asserts
/// that it ended by that signal, numbered `number`, and gave the terminal
/// back first: the main screen, the cursor shown, no mouse reporting, no
/// bracketed paste, and the line discipline's canonical mode and echo.
fn ended_by(signal: &str, number: i32) {
    let env = TestEnv::new();
    let pid = env.work_dir().join("viewer.pid");
    let mut terminal = viewer_with_pid(&env, &pid);
    terminal.wait_until(up).unwrap();
    let id = std::fs::read_to_string(&pid).unwrap();
    let sent = Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(id.trim())
        .status()
        .unwrap();
    assert!(sent.success(), "kill -{signal} {id}");
    // The shell reports a process that a signal ended as 128 and the
    // signal's number; duscope exits with none of these itself.
    assert_eq!(exited(&mut terminal), 128 + number, "{signal}");
    assert_restored(&terminal);
}

#[test]
fn p4_tui_08_sigterm_restores_the_terminal_and_ends_the_viewer() {
    ended_by("TERM", 15);
}

#[test]
fn p4_tui_08_sighup_restores_the_terminal_and_ends_the_viewer() {
    ended_by("HUP", 1);
}

#[test]
fn p4_tui_01_a_key_sent_as_resizes_land_is_answered() {
    let env = TestEnv::new();
    let mut terminal = viewer(&env, 100, 30, &[]);
    terminal.wait_until(up).unwrap();
    for round in 0..10 {
        // Resizes back to back, the last to where the burst began, and a key
        // straight after them: the key comes in with the last SIGWINCH.
        // crossterm's default event source gave that resize and left the key
        // unread until the next one (crossterm-rs/crossterm#1126), on macOS
        // in every run; `use-dev-tty` reads both through poll(2) (DEV-211).
        for i in 0..20 {
            let (cols, rows) = if i % 2 == 0 { (120, 36) } else { (100, 30) };
            terminal.resize(cols, rows).unwrap();
        }
        let (key, title) = if round % 2 == 0 {
            ('2', "list · ")
        } else {
            ('1', "treemap · ")
        };
        terminal.send(Key::Char(key)).unwrap();
        terminal
            .wait_until_for(|s| s.logical_text().contains(title), Duration::from_secs(5))
            .unwrap_or_else(|e| panic!("round {round}: `{key}` unanswered: {e}"));
    }
    terminal.send(Key::Char('q')).unwrap();
    assert_eq!(exited(&mut terminal), 0);
    assert_restored(&terminal);
}

// P5-TUI-02: the viewer's ending, by a key or a signal, while `r`'s save
// is under way stops the save and waits for it before the terminal goes
// back: nothing of the save is left, and the viewer exits as without one.

/// How long the held save would hold: far longer than a stopped one takes
/// to end.
const HOLD_MS: &str = "120000";

/// How long the tests wait for a state before they fail; a viewer whose
/// ending waited out the hold would take [`HOLD_MS`].
const PATIENCE: Duration = Duration::from_secs(30);

/// A tree of 300 files under the work directory, canonical: rows enough
/// for the save's statements to reach the write's progress handler, where
/// `DUSCOPE_TEST_SLOW_WRITE_MS` holds it.
fn files_tree(env: &TestEnv) -> std::path::PathBuf {
    let root = env.work_dir().canonicalize().unwrap().join("tree");
    for n in 0..300 {
        let dir = root.join(format!("d{:02}", n / 100));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("file-with-a-longer-name-{n:05}")), b"x").unwrap();
    }
    root
}

/// The names under the index directory's `scans`, sorted.
fn saved_names(env: &TestEnv) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(env.index_dir().join("scans"))
        .map(|entries| {
            entries
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// `duscope view --scan <id>` in a 100×30 pseudo-terminal, over a scan of
/// a tree of 300 files saved first, with the saves the viewer makes held
/// (`DUSCOPE_TEST_SLOW_WRITE_MS`), its process id written to `viewer.pid`
/// under the work directory; then `r`, and the wait for the rescan's save
/// to begin: its temporary file is there. The terminal, and the names
/// under `scans` before `r`.
fn held_rescan(env: &TestEnv) -> (Terminal, Vec<String>) {
    let tree = files_tree(env);
    let saved = env
        .cmd()
        .arg("scan")
        .arg(&tree)
        .arg("--save")
        .output()
        .unwrap();
    assert!(saved.status.success(), "{saved:?}");
    let before = saved_names(env);
    let [file] = &before[..] else {
        panic!("one saved scan: {before:?}");
    };
    let id = file.strip_suffix(".db").unwrap();
    let pid = env.work_dir().join("viewer.pid");
    let script = format!(
        "sh -c 'echo $$ > \"$0\"; exec \"$1\" view --scan \"$2\"' '{}' '{}' '{id}'; echo \"exit=$?\"; stty -a",
        pid.display(),
        duscope_bin().display(),
    );
    let mut terminal = Terminal::builder()
        .size(100, 30)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .env("DUSCOPE_TEST_SLOW_WRITE_MS", HOLD_MS)
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap();
    terminal.wait_until(up).unwrap();
    terminal.send(Key::Char('r')).unwrap();
    let began = std::time::Instant::now();
    while !saved_names(env)
        .iter()
        .any(|name| name.contains(".db.tmp-") && !name.contains(".lock"))
    {
        assert!(
            began.elapsed() < PATIENCE,
            "the rescan's save never began: {:?}\n{}",
            saved_names(env),
            printed(&terminal.screen())
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    (terminal, before)
}

#[test]
fn p5_tui_02_q_and_ctrl_c_during_r_s_save_stop_it_and_leave_nothing() {
    for key in [Key::Char('q'), Key::Ctrl('c')] {
        let env = TestEnv::new();
        let (mut terminal, before) = held_rescan(&env);
        terminal.send(key).unwrap();
        let sent = std::time::Instant::now();
        assert_eq!(exited(&mut terminal), 0, "{key:?}");
        assert!(sent.elapsed() < PATIENCE, "{key:?}: the hold ran out");
        assert_restored(&terminal);
        // Neither the temporary nor its lock is left, and no new scan.
        assert_eq!(saved_names(&env), before, "{key:?}");
        let text = printed(&terminal.screen());
        assert!(!text.contains("interrupted"), "{key:?}: {text}");
    }
}

#[test]
fn p5_tui_02_sigterm_and_sighup_during_r_s_save_stop_it_and_end_the_viewer() {
    for (signal, number) in [("TERM", 15), ("HUP", 1)] {
        let env = TestEnv::new();
        let (mut terminal, before) = held_rescan(&env);
        let id = std::fs::read_to_string(env.work_dir().join("viewer.pid")).unwrap();
        let sent = std::time::Instant::now();
        let killed = Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(id.trim())
            .status()
            .unwrap();
        assert!(killed.success(), "kill -{signal} {id}");
        assert_eq!(exited(&mut terminal), 128 + number, "{signal}");
        assert!(sent.elapsed() < PATIENCE, "{signal}: the hold ran out");
        assert_restored(&terminal);
        assert_eq!(saved_names(&env), before, "{signal}");
    }
}

#[test]
fn p5_tui_02_a_sigterm_during_q_s_wait_for_r_s_save_leaves_nothing() {
    use std::io::Write as _;
    // `q` ends the viewer, which stops the held save and waits for it. A
    // SIGTERM sent 0 to 2 ms after `q` lands in that wait in most runs; in
    // the rest it comes before the wait, and does the stopping itself, or
    // after the exit. With the ending taking the signal's hook back before
    // its wait, 115 of 144 runs at these delays left the save's temporary
    // and lock (a debug build on macOS, 25 to 29 of 30 at 0 to 1 ms, 17 and
    // 19 of 27 at 1.5 and 2 ms). At those rates fifteen runs, three at each
    // delay, let such a fault through far less than once in a million.
    for round in 0..15_u64 {
        let delay = Duration::from_micros(500 * (round % 5));
        let env = TestEnv::new();
        let (mut terminal, before) = held_rescan(&env);
        let id = std::fs::read_to_string(env.work_dir().join("viewer.pid")).unwrap();
        // A shell that sends the signal once told, so that it goes without a
        // process to start first; the viewer may have exited by then.
        let mut kill = Command::new("/bin/sh")
            .args([
                "-c",
                "read _ && kill -TERM \"$0\" 2>/dev/null; true",
                id.trim(),
            ])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(50));
        terminal.send(Key::Char('q')).unwrap();
        std::thread::sleep(delay);
        kill.stdin.take().unwrap().write_all(b"\n").unwrap();
        assert!(kill.wait().unwrap().success());
        let code = exited(&mut terminal);
        assert!(code == 0 || code == 128 + 15, "round {round}: exit {code}");
        assert_restored(&terminal);
        assert_eq!(
            saved_names(&env),
            before,
            "round {round}: SIGTERM {delay:?} after `q`"
        );
    }
}

// P5-TUI-02: made smaller than 80×24 while it runs, the viewer takes no
// key but `q`, `Ctrl-C` and `?`, none with the mark pane open but `Ctrl-C`.

/// Whether `s` shows the viewer's own frame at `cols`×`rows`: the key line
/// on the last row, the panes' bottom border ending at the last column of
/// the row above. What a resize leaves of the frame before has neither: a
/// growth from below 80×24 leaves one line.
fn frame_at(s: &Screen, cols: u16, rows: u16) -> bool {
    let border = s.row_text(rows - 2);
    let border = border.trim_end();
    up(s)
        && !s.row_text(rows - 1).trim().is_empty()
        && border.ends_with('╯')
        && border.chars().count() == usize::from(cols)
}

/// Resizes `terminal` to `cols`×`rows` and waits for what the viewer
/// draws there: its frame, or below 80×24 the line asking for more room.
/// A key sent with the resize's SIGWINCH could be lost (crossterm#1126).
fn resized(terminal: &mut Terminal, cols: u16, rows: u16) {
    terminal.resize(cols, rows).unwrap();
    let small = format!("this terminal is {cols}×{rows}");
    terminal
        .wait_until(|s| {
            if cols < 80 || rows < 24 {
                s.logical_text().contains(&small)
            } else {
                frame_at(s, cols, rows)
            }
        })
        .unwrap_or_else(|e| panic!("{cols}×{rows}: {e}:\n{}", terminal.screen().logical_text()));
}

/// `duscope view` of a saved tree of three files, `a.bin` the largest, in
/// a 100×30 pseudo-terminal, up: the terminal and the tree.
fn three_files(env: &TestEnv) -> (Terminal, std::path::PathBuf) {
    let root = env.work_dir().canonicalize().unwrap().join("three");
    std::fs::create_dir_all(&root).unwrap();
    for (name, kib) in [("a.bin", 512), ("b.bin", 128), ("c.bin", 32)] {
        std::fs::write(root.join(name), vec![1u8; kib * 1024]).unwrap();
    }
    let saved = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .arg("--save")
        .output()
        .unwrap();
    assert!(saved.status.success(), "{saved:?}");
    let script = format!(
        "'{}' view '{}'; echo \"exit=$?\"; stty -a",
        duscope_bin().display(),
        root.display()
    );
    let mut terminal = Terminal::builder()
        .size(100, 30)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap();
    terminal.wait_until(|s| frame_at(s, 100, 30)).unwrap();
    (terminal, root)
}

#[test]
fn p5_tui_02_below_80_by_24_marks_and_the_mark_pane_take_no_key() {
    let env = TestEnv::new();
    let (mut terminal, root) = three_files(&env);
    // `d` and `D` on a view too small to see mark nothing and open nothing.
    resized(&mut terminal, 70, 20);
    terminal.send(Key::Char('d')).unwrap();
    terminal.send(Key::Char('D')).unwrap();
    resized(&mut terminal, 100, 30);
    let text = terminal.screen().logical_text();
    assert!(!text.contains("marked"), "{text}");
    assert!(!text.contains("Type yes"), "{text}");
    // The pane opened at full size, then `yes⏎` typed into it while it
    // cannot be seen: nothing moves, and the pane still asks.
    terminal.send(Key::Char('d')).unwrap();
    terminal
        .wait_until(|s| s.logical_text().contains("1 marked"))
        .unwrap();
    terminal.send(Key::Char('D')).unwrap();
    terminal
        .wait_until(|s| {
            s.logical_text()
                .contains("Type yes to move them to the Trash: ▌")
        })
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    resized(&mut terminal, 70, 20);
    for key in [Key::Char('y'), Key::Char('e'), Key::Char('s'), Key::Enter] {
        terminal.send(key).unwrap();
    }
    resized(&mut terminal, 100, 30);
    let text = terminal.screen().logical_text();
    assert!(
        text.contains("Type yes to move them to the Trash: ▌"),
        "{text}"
    );
    assert!(root.join("a.bin").exists());
    terminal.send(Key::Esc).unwrap();
    terminal
        .wait_until(|s| !s.logical_text().contains("Type yes"))
        .unwrap();
    terminal.send(Key::Char('q')).unwrap();
    assert_eq!(exited(&mut terminal), 0);
    assert_restored(&terminal);
    assert!(root.join("a.bin").exists());
    let text = printed(&terminal.screen());
    assert!(!text.contains("moved"), "{text}");
}

// P5-TUI-02: a click on the siblings pane keeps the cursor under the
// zoom's root.

/// `duscope view` in a 120×40 pseudo-terminal of a tree whose largest
/// folder, `big`, holds `x.bin`, `y.bin` and `sub/`, beside `other.bin` and
/// `small/`; up, the cursor on `x.bin`, the largest file.
fn zoom_viewer(env: &TestEnv) -> Terminal {
    let root = env.work_dir().canonicalize().unwrap().join("zoomed");
    for (name, kib) in [
        ("big/x.bin", 400),
        ("big/y.bin", 200),
        ("big/sub/z.bin", 100),
        ("other.bin", 300),
        ("small/w.bin", 50),
    ] {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![1u8; kib * 1024]).unwrap();
    }
    let script = format!(
        "'{}' view '{}'; echo \"exit=$?\"; stty -a",
        duscope_bin().display(),
        root.display()
    );
    let mut terminal = Terminal::builder()
        .size(120, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap();
    terminal.wait_until(|s| frame_at(s, 120, 40)).unwrap();
    terminal
}

/// Puts the viewer of [`zoom_viewer`] in a zoom into `big`, the cursor on
/// it, the zoom's root: `0` first undoes the zooms there are and puts the
/// cursor back on `x.bin`, where the first began; `z` on `x.bin` zooms
/// into its folder, and `⌫` takes the cursor up to the zoom's root.
fn at_the_zoom_root(terminal: &mut Terminal) {
    let unzoomed = |s: &Screen| s.row_text(2).contains("/zoomed · ");
    if !unzoomed(&terminal.screen()) {
        terminal.send(Key::Char('0')).unwrap();
        terminal
            .wait_until(unzoomed)
            .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    }
    terminal.send(Key::Char('z')).unwrap();
    terminal
        .wait_until(|s| {
            s.row_text(1).trim_end().ends_with("big › x.bin")
                && s.row_text(2).contains("/zoomed/big · ")
        })
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    terminal.send(Key::Backspace).unwrap();
    terminal
        .wait_until(|s| s.row_text(1).trim_end().ends_with("zoomed › big"))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
}

#[test]
fn p5_tui_02_a_siblings_click_at_the_zoom_root_keeps_the_cursor_under_it() {
    let env = TestEnv::new();
    let mut terminal = zoom_viewer(&env);
    at_the_zoom_root(&mut terminal);
    let screen = terminal.screen();
    // The siblings pane's rows: from its top border, which names the folder
    // it lists ("in big · …"), down to its bottom border.
    let (top, left) = (0..40)
        .find_map(|y| {
            let row = screen.row_text(y);
            row.rfind("╭─ in ")
                .map(|at| (y, u16::try_from(row[..at].chars().count()).unwrap()))
        })
        .unwrap_or_else(|| panic!("no siblings pane:\n{}", screen.logical_text()));
    let rows: Vec<(u16, String)> = (top + 1..40)
        .map(|y| (y, screen.row_text(y)))
        .take_while(|(_, row)| {
            !row.chars()
                .skip(usize::from(left))
                .take(3)
                .any(|c| c == '╰')
        })
        .filter(|(_, row)| {
            row.chars()
                .skip(usize::from(left) + 1)
                .any(char::is_alphanumeric)
        })
        .collect();
    assert!(!rows.is_empty(), "{}", screen.logical_text());
    for (y, text) in rows {
        // A single click, then a double click, on the same row.
        for clicks in [1, 2] {
            at_the_zoom_root(&mut terminal);
            for _ in 0..clicks {
                terminal.click(left + 4, y).unwrap();
            }
            // The clicks are answered before the keys that follow them: `2`
            // and `1` switch the view and back, a frame drawn for each.
            terminal.send(Key::Char('2')).unwrap();
            terminal
                .wait_until(|s| s.logical_text().contains("list · "))
                .unwrap();
            terminal.send(Key::Char('1')).unwrap();
            terminal
                .wait_until(|s| s.logical_text().contains("treemap · ") && frame_at(s, 120, 40))
                .unwrap();
            // The breadcrumbs end in the cursor, the map's frame names the
            // zoom's root: both under `big`.
            let screen = terminal.screen();
            assert!(
                screen.row_text(1).contains("zoomed › big"),
                "{clicks} click(s) on {text:?}: the cursor left the zoom's root:\n{}",
                screen.logical_text()
            );
            assert!(
                screen.row_text(2).contains("/zoomed/big"),
                "{clicks} click(s) on {text:?}:\n{}",
                screen.logical_text()
            );
        }
    }
    terminal.send(Key::Char('q')).unwrap();
    assert_eq!(exited(&mut terminal), 0);
    assert_restored(&terminal);
}
