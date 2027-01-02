//! P5-SEC-20: the viewer after a read of its saved scan fails. A damaged
//! page of the size index (`files_allocated`) passes the open and the first
//! frames; the largest tab reads it, and from then on every entry reads as
//! empty, so a path built from the rows names the viewer's root. `D` plans
//! nothing then and says why, nor do `y` and `o` copy or show that path;
//! the key line says the read failed (after the word the last key left, a
//! failed rescan's included), `i` calls no figure exact, and the session
//! ends with the read's error, after `r` too. So does a read that returns
//! its error rather than leaving the entries empty: `i`'s own, of a page
//! only it reads, the plan's own open and reads of the saved scan (also
//! once its pane has gone), and those of the rescan `r` runs; and a read of
//! the copy a scan run for the viewer saved. A rescan that fails to write
//! its new scan read nothing that failed. Nothing here types `yes`, and
//! everything lives in the test's own tree.

use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use duscope_testkit::{TestEnv, duscope_bin};
use rusqlite::{Connection, OpenFlags};
use termlens::{Key, Terminal};

/// What the viewer says of a failed read, before the read's own error.
const UNREADABLE: &str = "cannot read the saved scan: ";

/// `duscope view <path>` in a `cols`×40 pseudo-terminal with `envs` set,
/// run by the shell, which prints its exit status after it.
fn viewer(env: &TestEnv, path: &Path, cols: u16, envs: &[(&str, &str)]) -> Terminal {
    viewer_with(env, &[path], cols, envs)
}

/// `duscope view` with `args` (paths, flags) in a `cols`×40
/// pseudo-terminal with `envs` set, run by the shell, which prints its exit
/// status after it.
fn viewer_with(env: &TestEnv, args: &[&Path], cols: u16, envs: &[(&str, &str)]) -> Terminal {
    let args: Vec<String> = args
        .iter()
        .map(|arg| format!("'{}'", arg.display()))
        .collect();
    let script = format!(
        "'{}' view {}; echo \"exit=$?\"",
        duscope_bin().display(),
        args.join(" ")
    );
    Terminal::builder()
        .size(cols, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .envs(envs.iter().copied())
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap()
}

fn wait(terminal: &mut Terminal, what: &str) {
    terminal
        .wait_until(|screen| screen.logical_text().contains(what))
        .unwrap_or_else(|e| panic!("{what}: {e}:\n{}", terminal.screen().logical_text()));
}

/// Waits for any of `what` on the screen, and returns the screen.
fn wait_any(terminal: &mut Terminal, what: &[&str]) -> String {
    terminal
        .wait_until(|screen| what.iter().any(|w| screen.logical_text().contains(w)))
        .unwrap_or_else(|e| panic!("{what:?}: {e}:\n{}", terminal.screen().logical_text()));
    terminal.screen().logical_text()
}

fn wait_gone(terminal: &mut Terminal, what: &str) {
    terminal
        .wait_until(|screen| !screen.logical_text().contains(what))
        .unwrap_or_else(|e| panic!("still {what}: {e}:\n{}", terminal.screen().logical_text()));
}

/// `tree` in the work directory, saved as a scan of `tree`, whose size
/// index then has 8 bytes of its first page overwritten. The largest tab
/// reads that index for a folder holding at least three times the square
/// root of the scan's files (`Plan::choose`), as `proj` does with 13 of 14,
/// and the scan's root.
fn damaged_scan(env: &TestEnv) -> PathBuf {
    let (root, file) = saved_scan(env);
    damage_root_page(&file, "files_allocated");
    root
}

/// `tree` in the work directory: `proj/big.bin` (1 MiB), `proj/assets/`
/// with twelve files of 8 KiB, and `other.bin` beside `proj`; saved as a
/// scan of `tree`. Returns the tree's root and the saved scan's file.
fn saved_scan(env: &TestEnv) -> (PathBuf, PathBuf) {
    let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    let proj = root.join("proj");
    fs::create_dir_all(proj.join("assets")).unwrap();
    fs::write(proj.join("big.bin"), vec![1u8; 1024 * 1024]).unwrap();
    for i in 0..12 {
        fs::write(proj.join(format!("assets/{i}.bin")), vec![2u8; 8 * 1024]).unwrap();
    }
    fs::write(root.join("other.bin"), vec![4u8; 64 * 1024]).unwrap();
    let out = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .args(["--save", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut saved: Vec<PathBuf> = fs::read_dir(env.index_dir().join("scans"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "db"))
        .collect();
    assert_eq!(saved.len(), 1, "{saved:?}");
    (root, saved.swap_remove(0))
}

/// Overwrites the first 8 bytes of the root page of the table or index
/// `name` of `file` with `0xFF`: its page header, which no read of it then
/// gets past.
fn damage_root_page(file: &Path, name: &str) {
    let (page_size, page) = {
        let uri = format!("file:{}?immutable=1", file.display());
        let db = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .unwrap();
        let page_size: i64 = db
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .unwrap();
        let page: i64 = db
            .query_row(
                "SELECT rootpage FROM sqlite_schema WHERE name = ?1",
                [name],
                |row| row.get(0),
            )
            .unwrap();
        (
            u64::try_from(page_size).unwrap(),
            u64::try_from(page).unwrap(),
        )
    };
    assert!(page > 1, "{page}");
    let mut out = OpenOptions::new().write(true).open(file).unwrap();
    out.seek(SeekFrom::Start((page - 1) * page_size)).unwrap();
    out.write_all(&[0xFF; 8]).unwrap();
}

/// `d` on the entry the viewer starts on, `3` (the largest tab, which reads
/// the damaged page), `1`, then `D`: the pane plans nothing and says why.
/// Returns the pane's screen.
fn mark_fail_and_plan(terminal: &mut Terminal) -> String {
    wait(terminal, "treemap · ");
    terminal.send(Key::Char('d')).unwrap();
    wait(terminal, "1 marked");
    terminal.send(Key::Char('3')).unwrap();
    wait(terminal, "largest · ");
    terminal.send(Key::Char('1')).unwrap();
    wait(terminal, "treemap · ");
    terminal.send(Key::Char('D')).unwrap();
    wait(terminal, "mark pane · 1 marked");
    // The pane's last line, whatever it plans; then the frames' end.
    wait_any(terminal, &["nothing was moved", "Type yes", "refused"]);
    let screen = settled(terminal);
    assert!(screen.contains(UNREADABLE), "{screen}");
    assert!(screen.contains("nothing was moved"), "{screen}");
    assert!(!screen.contains("Type yes"), "{screen}");
    assert!(!screen.contains("to move to the Trash"), "{screen}");
    assert!(!screen.contains("refused"), "{screen}");
    assert!(!screen.contains("measuring"), "{screen}");
    screen
}

/// Closes the pane and quits: the failed read is the session's error.
fn close_and_quit(mut terminal: Terminal) {
    terminal.send(Key::Esc).unwrap();
    wait_gone(&mut terminal, "mark pane");
    terminal.send(Key::Char('q')).unwrap();
    wait(&mut terminal, "exit=5");
}

#[test]
fn p5_sec_20_a_damaged_page_then_d_3_cap_d_plans_nothing_below_the_scans_root() {
    let env = TestEnv::new();
    let root = damaged_scan(&env);
    let proj = root.join("proj");
    // `view proj` over the scan of `tree`: the viewer is rooted below the
    // scan's root, where `clean` would not refuse the viewer's root.
    let mut terminal = viewer(&env, &proj, 120, &[]);
    let screen = mark_fail_and_plan(&mut terminal);
    assert!(
        !screen.contains(&format!("{}\n", proj.display())),
        "{screen}"
    );
    close_and_quit(terminal);
    assert!(proj.join("big.bin").exists());
    assert!(proj.join("assets/0.bin").exists());
}

#[test]
fn p5_sec_20_a_damaged_page_then_d_3_cap_d_plans_nothing_at_the_scans_root() {
    let env = TestEnv::new();
    let root = damaged_scan(&env);
    let mut terminal = viewer(&env, &root, 120, &[]);
    mark_fail_and_plan(&mut terminal);
    close_and_quit(terminal);
    assert!(root.join("proj/big.bin").exists());
}

#[test]
fn p5_sec_20_y_and_o_refuse_after_a_damaged_page() {
    let env = TestEnv::new();
    let root = damaged_scan(&env);
    let proj = root.join("proj");
    let opened = fs::canonicalize(env.work_dir()).unwrap().join("opened");
    let knob = opened.display().to_string();
    let mut terminal = viewer(&env, &proj, 200, &[("DUSCOPE_TEST_OPENER", &knob)]);
    wait(&mut terminal, "treemap · ");
    terminal.send(Key::Char('3')).unwrap();
    wait(&mut terminal, "largest · ");
    terminal.send(Key::Char('1')).unwrap();
    wait(&mut terminal, "treemap · ");
    // `o` shows nothing in the file manager: the knob that writes down
    // the command lines it would start is never called.
    terminal.send(Key::Char('o')).unwrap();
    terminal
        .wait_until(|screen| screen.logical_text().contains(UNREADABLE) || opened.exists())
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    let screen = settled(&mut terminal);
    assert!(
        !opened.exists(),
        "{:?}\n{screen}",
        fs::read_to_string(&opened)
    );
    assert!(screen.contains(UNREADABLE), "{screen}");
    // `y` copies nothing and shows no path, which would stay on the key
    // line until the next key.
    terminal.send(Key::Char('y')).unwrap();
    let screen = settled(&mut terminal);
    assert!(screen.contains(UNREADABLE), "{screen}");
    assert!(!screen.contains("copied /"), "{screen}");
    assert!(!screen.contains("path /"), "{screen}");
    terminal.send(Key::Char('q')).unwrap();
    wait(&mut terminal, "exit=5");
    assert!(!opened.exists());
}

/// The screen once nothing has changed on it for half a second.
fn settled(terminal: &mut Terminal) -> String {
    terminal
        .wait_stable(Duration::from_millis(500))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()))
        .logical_text()
}

/// The key line of `screen`: the row that ends the keys with `q quit`.
fn key_line(screen: &str) -> &str {
    screen
        .lines()
        .rfind(|line| line.contains("q quit"))
        .unwrap_or_default()
}

#[test]
fn p5_sec_20_the_key_line_names_a_damaged_page_before_any_key_that_plans() {
    let env = TestEnv::new();
    let root = damaged_scan(&env);
    // At 80 columns, where the keys leave the message a few words.
    let mut terminal = viewer(&env, &root.join("proj"), 80, &[]);
    wait(&mut terminal, "treemap · ");
    assert!(!terminal.screen().logical_text().contains("cannot read"));
    // The largest tab reads the damaged page: from that frame on, with no
    // key that marks, plans, copies or shows a path, the key line says the
    // read failed, on that tab, back on the map, and after a move.
    terminal.send(Key::Char('3')).unwrap();
    wait(&mut terminal, "largest · ");
    let tabs = [
        (None, "largest · "),
        (Some('1'), "treemap · "),
        (Some('j'), "treemap · "),
    ];
    for (key, tab) in tabs {
        if let Some(key) = key {
            terminal.send(Key::Char(key)).unwrap();
        }
        wait(&mut terminal, tab);
        terminal
            .wait_until(|screen| key_line(&screen.logical_text()).contains("cannot read"))
            .unwrap_or_else(|e| panic!("{key:?}: {e}:\n{}", terminal.screen().logical_text()));
    }
    // Read once the frames have stopped, not in the middle of one.
    let screen = settled(&mut terminal);
    assert!(
        key_line(&screen).contains("cannot read the saved"),
        "{screen}"
    );
    terminal.send(Key::Char('q')).unwrap();
    wait(&mut terminal, "exit=5");
}

#[test]
fn p5_sec_20_i_claims_nothing_exact_after_a_damaged_page() {
    let env = TestEnv::new();
    let root = damaged_scan(&env);
    let mut terminal = viewer(&env, &root.join("proj"), 200, &[]);
    wait(&mut terminal, "treemap · ");
    // Read before the damaged page, `i` says how exact the freeable figure
    // of the selection is.
    terminal.send(Key::Char('i')).unwrap();
    wait(&mut terminal, "freeable");
    wait(&mut terminal, "· exact");
    terminal.send(Key::Esc).unwrap();
    wait_gone(&mut terminal, "freeable");
    terminal.send(Key::Char('3')).unwrap();
    wait(&mut terminal, "largest · ");
    terminal.send(Key::Char('1')).unwrap();
    wait(&mut terminal, "treemap · ");
    // After it, `i` gives no figure as exact for an entry it cannot read.
    terminal.send(Key::Char('i')).unwrap();
    wait(&mut terminal, "freeable");
    let screen = settled(&mut terminal);
    assert!(!screen.contains("exact"), "{screen}");
    assert!(screen.contains(UNREADABLE), "{screen}");
    // `q` only once `Esc` has landed: sent at once, the two read as Alt-q.
    terminal.send(Key::Esc).unwrap();
    wait_gone(&mut terminal, "freeable");
    terminal.send(Key::Char('q')).unwrap();
    wait(&mut terminal, "exit=5");
}

#[test]
fn p5_sec_20_a_reload_after_a_damaged_page_still_exits_non_zero() {
    let env = TestEnv::new();
    let root = damaged_scan(&env);
    let proj = root.join("proj");
    let mut terminal = viewer(&env, &proj, 120, &[]);
    wait(&mut terminal, "treemap · ");
    terminal.send(Key::Char('3')).unwrap();
    wait(&mut terminal, "largest · ");
    // `r` lands a new scan, which reads well: the session still ends with
    // the failed read of the first, its status and its error.
    terminal.send(Key::Char('r')).unwrap();
    wait(&mut terminal, "rescanned");
    wait(&mut terminal, "big.bin");
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=5"), "{screen}");
    assert!(screen.contains("cannot read the index"), "{screen}");
}

#[test]
fn p5_sec_20_a_failed_read_only_i_meets_ends_the_session_5() {
    let env = TestEnv::new();
    let (root, file) = saved_scan(&env);
    // A damaged page only `i`'s own statements read: `explain`'s table of
    // shared blocks, which no entry, map or pane reads. Its read returns
    // its error rather than leaving the entries empty.
    damage_root_page(&file, "shared_members");
    let mut terminal = viewer(&env, &root.join("proj"), 200, &[]);
    wait(&mut terminal, "treemap · ");
    let screen = settled(&mut terminal);
    assert!(!screen.contains("cannot read"), "{screen}");
    terminal.send(Key::Char('i')).unwrap();
    wait(&mut terminal, "freeable");
    let screen = settled(&mut terminal);
    assert!(screen.contains(UNREADABLE), "{screen}");
    assert!(!screen.contains("exact"), "{screen}");
    // `q` only once `Esc` has landed: sent at once, the two read as Alt-q.
    terminal.send(Key::Esc).unwrap();
    wait_gone(&mut terminal, "freeable");
    // From then on as after any failed read: the key line says it, and
    // `d` marks nothing.
    let screen = settled(&mut terminal);
    assert!(key_line(&screen).contains("cannot read"), "{screen}");
    terminal.send(Key::Char('d')).unwrap();
    let screen = settled(&mut terminal);
    assert!(key_line(&screen).contains("cannot read"), "{screen}");
    assert!(!screen.contains("1 marked"), "{screen}");
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=5"), "{screen}");
    assert!(screen.contains("cannot read the index"), "{screen}");
}

#[test]
fn p5_sec_20_a_saved_scan_gone_before_cap_d_ends_the_session_5() {
    let env = TestEnv::new();
    let (root, file) = saved_scan(&env);
    let proj = root.join("proj");
    let mut terminal = viewer(&env, &proj, 120, &[]);
    wait(&mut terminal, "treemap · ");
    terminal.send(Key::Char('d')).unwrap();
    wait(&mut terminal, "1 marked");
    // The saved scan leaves its path: the viewer's open file reads on, and
    // the plan's own open of the path fails, returning its error.
    fs::remove_file(&file).unwrap();
    terminal.send(Key::Char('D')).unwrap();
    wait(&mut terminal, "mark pane · 1 marked");
    wait_any(&mut terminal, &["nothing was moved", "Type yes", "refused"]);
    let screen = settled(&mut terminal);
    assert!(screen.contains("nothing was moved"), "{screen}");
    assert!(!screen.contains("Type yes"), "{screen}");
    terminal.send(Key::Esc).unwrap();
    wait_gone(&mut terminal, "mark pane");
    // From then on as after any failed read: the key line says it, in place
    // of the marks' count, and the session ends with it.
    let screen = settled(&mut terminal);
    assert!(key_line(&screen).contains("cannot read"), "{screen}");
    assert!(!key_line(&screen).contains("1 marked"), "{screen}");
    terminal.send(Key::Char('q')).unwrap();
    wait_any(&mut terminal, &["exit="]);
    // The error names the saved scan's file, whose path is longer on one
    // system than on another, so the terminal may wrap the phrase after it:
    // read the lines as the viewer wrote them, the rows a wrap split joined.
    let screen = terminal.screen().logical_text();
    assert!(screen.contains("exit=5"), "{screen}");
    assert!(screen.contains("not a saved scan's file"), "{screen}");
    assert!(proj.join("big.bin").exists());
}

#[test]
fn p5_sec_20_a_failed_rescan_after_a_failed_read_says_so() {
    let env = TestEnv::new();
    let root = damaged_scan(&env);
    let mut terminal = viewer(&env, &root.join("proj"), 200, &[]);
    wait(&mut terminal, "treemap · ");
    terminal.send(Key::Char('3')).unwrap();
    wait(&mut terminal, "largest · ");
    terminal
        .wait_until(|screen| key_line(&screen.logical_text()).contains("cannot read"))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    // The tree goes, so the rescan `r` starts, the remedy for a damaged
    // scan, fails: the key line says so, as it does where no read failed,
    // until the next key.
    fs::remove_dir_all(&root).unwrap();
    terminal.send(Key::Char('r')).unwrap();
    terminal
        .wait_until(|screen| key_line(&screen.logical_text()).contains("rescan failed"))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    terminal.send(Key::Char('1')).unwrap();
    wait(&mut terminal, "treemap · ");
    terminal
        .wait_until(|screen| key_line(&screen.logical_text()).contains("cannot read"))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    let screen = settled(&mut terminal);
    assert!(!key_line(&screen).contains("rescan failed"), "{screen}");
    terminal.send(Key::Char('q')).unwrap();
    wait(&mut terminal, "exit=5");
}

/// Overwrites the first 8 bytes of every page of `file` from the second on
/// with `0xFF`: whatever the open connection has not read yet fails, and
/// what it has read stays in its cache.
fn damage_every_page(file: &Path) {
    let page_size = {
        let uri = format!("file:{}?immutable=1", file.display());
        let db = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
        .unwrap();
        let page_size: i64 = db
            .query_row("PRAGMA page_size", [], |row| row.get(0))
            .unwrap();
        u64::try_from(page_size).unwrap()
    };
    let pages = fs::metadata(file).unwrap().len() / page_size;
    let mut out = OpenOptions::new().write(true).open(file).unwrap();
    for page in 2..=pages {
        out.seek(SeekFrom::Start((page - 1) * page_size)).unwrap();
        out.write_all(&[0xFF; 8]).unwrap();
    }
}

#[test]
fn p5_sec_20_a_scan_run_for_the_viewer_ends_5_when_its_saved_copy_fails() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    let proj = root.join("proj");
    fs::create_dir_all(proj.join("assets")).unwrap();
    fs::write(proj.join("big.bin"), vec![1u8; 1024 * 1024]).unwrap();
    for i in 0..12 {
        fs::write(proj.join(format!("assets/{i}.bin")), vec![2u8; 8 * 1024]).unwrap();
    }
    // 400 empty files with long names: the copy's `files` table spans many
    // leaves, so the row of the file `i` reads first is on a leaf the copy's
    // open never read (an open reads the last one), which the damage reaches.
    fs::create_dir_all(proj.join("zempty")).unwrap();
    for i in 0..400 {
        fs::write(proj.join(format!("zempty/{}{i:03}", "z".repeat(56))), b"").unwrap();
    }
    // No saved scan holds the tree: the viewer scans it, saves it before
    // it takes the terminal, and reads `i`'s facts from that copy.
    let mut terminal = viewer(&env, &root, 200, &[]);
    wait(&mut terminal, "treemap · ");
    let saved: Vec<PathBuf> = fs::read_dir(env.index_dir().join("scans"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "db"))
        .collect();
    assert_eq!(saved.len(), 1, "{saved:?}");
    damage_every_page(&saved[0]);
    terminal.send(Key::Char('i')).unwrap();
    wait(&mut terminal, "freeable");
    let screen = settled(&mut terminal);
    assert!(screen.contains(UNREADABLE), "{screen}");
    terminal.send(Key::Esc).unwrap();
    wait_gone(&mut terminal, "freeable");
    // The map read nothing of the copy and is right; the session still
    // ends with the copy's failed read, as `D` and `i` met it.
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=5"), "{screen}");
}

#[test]
fn p5_sec_20_a_failed_read_the_rescan_meets_stands_as_the_viewers() {
    let env = TestEnv::new();
    let (root, file) = saved_scan(&env);
    let proj = root.join("proj");
    let opened = fs::canonicalize(env.work_dir()).unwrap().join("opened");
    let knob = opened.display().to_string();
    let mut terminal = viewer(&env, &proj, 200, &[("DUSCOPE_TEST_OPENER", &knob)]);
    wait(&mut terminal, "treemap · ");
    terminal.send(Key::Char('d')).unwrap();
    wait(&mut terminal, "1 marked");
    // The scan's own table is damaged once the viewer has read it: the
    // viewer reads on, and the rescan `r` starts fails to open the saved
    // scan, returning its error.
    damage_root_page(&file, "scan_meta");
    terminal.send(Key::Char('r')).unwrap();
    terminal
        .wait_until(|screen| key_line(&screen.logical_text()).contains("rescan failed"))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    let screen = settled(&mut terminal);
    assert!(
        key_line(&screen).contains("rescan failed: cannot read the index"),
        "{screen}"
    );
    // From the next key on as after any failed read: the key line says it,
    // and `y` and `o` copy and show nothing.
    terminal.send(Key::Char('j')).unwrap();
    gone_from_key_line(&mut terminal, "rescan failed");
    let screen = settled(&mut terminal);
    assert!(key_line(&screen).contains(UNREADABLE), "{screen}");
    terminal.send(Key::Char('y')).unwrap();
    terminal.send(Key::Char('o')).unwrap();
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=5"), "{screen}");
    assert!(screen.contains("cannot read the index"), "{screen}");
    nothing_copied_or_shown(&terminal, &opened);
    assert!(proj.join("big.bin").exists());
}

/// Waits for the key line to stop showing `what`: the key sent since has
/// been read.
fn gone_from_key_line(terminal: &mut Terminal, what: &str) {
    terminal
        .wait_until(|screen| !key_line(&screen.logical_text()).contains(what))
        .unwrap_or_else(|e| panic!("still {what}: {e}:\n{}", terminal.screen().logical_text()));
}

/// After the session: `y` wrote nothing to the clipboard, and `o` started
/// nothing (the knob's file, `opened`, was never written).
fn nothing_copied_or_shown(terminal: &Terminal, opened: &Path) {
    let screen = terminal.screen();
    let copied = screen.clipboard().map(|c| c.text().map(str::to_owned));
    assert!(copied.is_none(), "{copied:?}");
    assert!(!opened.exists(), "{:?}", fs::read_to_string(opened));
}

#[test]
fn p5_sec_20_a_rescan_that_cannot_save_its_scan_keeps_no_failed_read() {
    let env = TestEnv::new();
    let (root, file) = saved_scan(&env);
    let proj = root.join("proj");
    // The saved scan is read where it lies, named and trusted; the rescan
    // saves under an index directory whose `scans` is a regular file, where
    // nothing can be saved, as root too.
    let unwritable = env.tmp_dir().join("unwritable");
    fs::create_dir_all(&unwritable).unwrap();
    fs::write(unwritable.join("scans"), b"").unwrap();
    let dir = unwritable.display().to_string();
    let (scan, trust) = (Path::new("--scan"), Path::new("--trust"));
    let mut terminal = viewer_with(
        &env,
        &[&proj, scan, &file, trust, &file],
        200,
        &[("DUSCOPE_INDEX_DIR", &dir)],
    );
    wait(&mut terminal, "treemap · ");
    terminal.send(Key::Char('r')).unwrap();
    terminal
        .wait_until(|screen| key_line(&screen.logical_text()).contains("rescan failed"))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    let screen = settled(&mut terminal);
    assert!(
        key_line(&screen).contains("rescan failed: cannot write the index"),
        "{screen}"
    );
    assert!(!screen.contains("cannot read"), "{screen}");
    // A failed write is no failed read: the next key's line names none, `y`
    // copies, and the session ends 0.
    terminal.send(Key::Char('j')).unwrap();
    gone_from_key_line(&mut terminal, "rescan failed");
    let screen = settled(&mut terminal);
    assert!(!screen.contains("cannot read"), "{screen}");
    terminal.send(Key::Char('y')).unwrap();
    wait(&mut terminal, "copied /");
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=0"), "{screen}");
}

#[test]
fn p5_sec_20_a_read_only_the_plan_makes_fails_the_plan_and_stands() {
    let env = TestEnv::new();
    let (root, file) = saved_scan(&env);
    let proj = root.join("proj");
    let mut terminal = viewer(&env, &proj, 120, &[]);
    wait(&mut terminal, "treemap · ");
    terminal.send(Key::Char('d')).unwrap();
    wait(&mut terminal, "1 marked");
    // The index of folders by name is damaged once the viewer has read what
    // it shows: the plan's own connection opens the file, then meets the
    // damage finding the mark's folder, a read that leaves the entry empty
    // rather than return its error. The plan fails rather than price the
    // mark from nothing.
    damage_root_page(&file, "dirs_parent_name");
    terminal.send(Key::Char('D')).unwrap();
    wait(&mut terminal, "mark pane · 1 marked");
    wait_any(&mut terminal, &["nothing was moved", "Type yes", "refused"]);
    let screen = settled(&mut terminal);
    assert!(screen.contains(UNREADABLE), "{screen}");
    assert!(screen.contains("nothing was moved"), "{screen}");
    assert!(!screen.contains("Type yes"), "{screen}");
    terminal.send(Key::Esc).unwrap();
    wait_gone(&mut terminal, "mark pane");
    // From then on as after any failed read.
    let screen = settled(&mut terminal);
    assert!(key_line(&screen).contains(UNREADABLE), "{screen}");
    terminal.send(Key::Char('y')).unwrap();
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=5"), "{screen}");
    let copied = terminal.screen().clipboard().is_some();
    assert!(!copied, "{screen}");
    assert!(proj.join("big.bin").exists());
}

#[test]
fn p5_sec_20_a_plan_given_up_on_still_keeps_the_read_it_failed() {
    let env = TestEnv::new();
    let (root, file) = saved_scan(&env);
    let proj = root.join("proj");
    let work = fs::canonicalize(env.work_dir()).unwrap();
    let (gate, opened) = (work.join("gate"), work.join("opened"));
    let knobs = [gate.display().to_string(), opened.display().to_string()];
    let mut terminal = viewer(
        &env,
        &proj,
        200,
        &[
            ("DUSCOPE_TEST_PLAN_GATE", &knobs[0]),
            ("DUSCOPE_TEST_OPENER", &knobs[1]),
        ],
    );
    wait(&mut terminal, "treemap · ");
    terminal.send(Key::Char('d')).unwrap();
    wait(&mut terminal, "1 marked");
    damage_root_page(&file, "scan_meta");
    // `D`: the plan waits at a gate that never opens, the pane measuring.
    terminal.send(Key::Char('D')).unwrap();
    wait(&mut terminal, "mark pane · 1 marked");
    wait(&mut terminal, "measuring");
    // `Esc` gives the plan up, which lets it run: its open of the saved
    // scan fails once its pane has gone, and the viewer keeps that read.
    terminal.send(Key::Esc).unwrap();
    wait_gone(&mut terminal, "mark pane");
    terminal
        .wait_until(|screen| key_line(&screen.logical_text()).contains(UNREADABLE))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    terminal.send(Key::Char('y')).unwrap();
    terminal.send(Key::Char('o')).unwrap();
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=5"), "{screen}");
    nothing_copied_or_shown(&terminal, &opened);
}

#[test]
fn p5_sec_20_a_failed_read_i_met_ends_the_session_5_after_r_lands() {
    let env = TestEnv::new();
    let (root, file) = saved_scan(&env);
    // A page only `i`'s own statements read: its read returns its error,
    // which the viewer keeps.
    damage_root_page(&file, "shared_members");
    let mut terminal = viewer(&env, &root.join("proj"), 200, &[]);
    wait(&mut terminal, "treemap · ");
    terminal.send(Key::Char('i')).unwrap();
    wait(&mut terminal, "freeable");
    let screen = settled(&mut terminal);
    assert!(screen.contains(UNREADABLE), "{screen}");
    // `r` only once `Esc` has landed: sent at once, the two read as Alt-r.
    terminal.send(Key::Esc).unwrap();
    wait_gone(&mut terminal, "freeable");
    // `r` lands a new scan of `proj` alone, which reads well: the session
    // still ends with the read `i` met.
    terminal.send(Key::Char('r')).unwrap();
    wait(&mut terminal, "rescanned");
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=5"), "{screen}");
    assert!(screen.contains("cannot read the index"), "{screen}");
}

#[test]
fn p5_sec_20_a_read_the_rescan_meets_finding_its_folder_stands_as_the_viewers() {
    let env = TestEnv::new();
    let (root, file) = saved_scan(&env);
    let mut terminal = viewer(&env, &root.join("proj"), 200, &[]);
    wait(&mut terminal, "treemap · ");
    // The index of folders by name is damaged once the viewer has read what
    // it shows. The rescan `r` starts opens the saved scan, then meets the
    // damage finding the folder the viewer shows below its root, a read
    // that leaves the entry empty rather than return its error: the rescan
    // fails rather than go on, and the viewer keeps the read.
    damage_root_page(&file, "dirs_parent_name");
    terminal.send(Key::Char('r')).unwrap();
    let screen = wait_any(&mut terminal, &["rescan failed", "rescanned"]);
    assert!(
        key_line(&screen).contains("rescan failed: cannot read the index"),
        "{screen}"
    );
    terminal.send(Key::Char('j')).unwrap();
    gone_from_key_line(&mut terminal, "rescan failed");
    let screen = settled(&mut terminal);
    assert!(key_line(&screen).contains(UNREADABLE), "{screen}");
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=5"), "{screen}");
}

#[test]
fn p5_sec_20_a_read_of_the_options_the_rescan_meets_stands_as_the_viewers() {
    let env = TestEnv::new();
    let (root, file) = saved_scan(&env);
    let proj = root.join("proj");
    // The scan's options are text no reader parses. The viewer, given the
    // file with `--scan`, shows it without them; the rescan `r` starts reads
    // them, and that read returns its error.
    let db = Connection::open(&file).unwrap();
    db.execute("UPDATE scan_meta SET value = '{' WHERE key = 'options'", [])
        .unwrap();
    drop(db);
    let opened = fs::canonicalize(env.work_dir()).unwrap().join("opened");
    let knob = opened.display().to_string();
    let (scan, trust) = (Path::new("--scan"), Path::new("--trust"));
    let mut terminal = viewer_with(
        &env,
        &[&proj, scan, &file, trust, &file],
        200,
        &[("DUSCOPE_TEST_OPENER", &knob)],
    );
    wait(&mut terminal, "treemap · ");
    terminal.send(Key::Char('r')).unwrap();
    terminal
        .wait_until(|screen| key_line(&screen.logical_text()).contains("rescan failed"))
        .unwrap_or_else(|e| panic!("{e}:\n{}", terminal.screen().logical_text()));
    let screen = settled(&mut terminal);
    assert!(
        key_line(&screen).contains("rescan failed: cannot read the index"),
        "{screen}"
    );
    // From the next key on as after any failed read.
    terminal.send(Key::Char('j')).unwrap();
    gone_from_key_line(&mut terminal, "rescan failed");
    let screen = settled(&mut terminal);
    assert!(key_line(&screen).contains(UNREADABLE), "{screen}");
    terminal.send(Key::Char('y')).unwrap();
    terminal.send(Key::Char('o')).unwrap();
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=5"), "{screen}");
    nothing_copied_or_shown(&terminal, &opened);
}

/// Only where the platform keeps a change history does a rescan read what
/// changed from the saved scan (elsewhere it walks the whole tree and reads
/// nothing of it): the read of its volumes there returns its error.
#[cfg(target_os = "macos")]
#[test]
fn p5_sec_20_macos_a_read_the_rescan_of_what_changed_meets_stands_as_the_viewers() {
    let env = TestEnv::new();
    let (root, file) = saved_scan(&env);
    // At the scan's own root the rescan finds no folder below it, and reads
    // what changed from the saved scan: its volumes, damaged once the viewer
    // has read what it shows.
    let mut terminal = viewer(&env, &root, 200, &[]);
    wait(&mut terminal, "treemap · ");
    damage_root_page(&file, "scan_volumes");
    terminal.send(Key::Char('r')).unwrap();
    let screen = wait_any(&mut terminal, &["rescan failed", "rescanned"]);
    assert!(
        key_line(&screen).contains("rescan failed: cannot read the index"),
        "{screen}"
    );
    terminal.send(Key::Char('j')).unwrap();
    gone_from_key_line(&mut terminal, "rescan failed");
    let screen = settled(&mut terminal);
    assert!(key_line(&screen).contains(UNREADABLE), "{screen}");
    terminal.send(Key::Char('q')).unwrap();
    let screen = wait_any(&mut terminal, &["exit="]);
    assert!(screen.contains("exit=5"), "{screen}");
}
