//! P5-SEC-09: `-o FILE` and a terminal. A link at FILE in a shared folder
//! (sticky, and its group or every user may write it, as `/tmp` is) is
//! refused when it leads to a terminal or another device, the person's own
//! link included: anyone who may make names there could have made it, and a
//! terminal of theirs would get the output. In a folder that is not shared,
//! the terminal gets it.

use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use duscope_testkit::TestEnv;
use termlens::{Key, Terminal};

/// A link in a new folder `name` of `env`'s, of mode `mode`, to `to`.
fn link_in(env: &TestEnv, name: &str, mode: u32, to: &Path) -> PathBuf {
    let folder = env.tmp_dir().join(name);
    fs::create_dir(&folder).unwrap();
    fs::set_permissions(&folder, Permissions::from_mode(mode)).unwrap();
    let link = folder.join("out.json");
    symlink(to, &link).unwrap();
    link
}

/// `duscope top TREE --json -o FILE`, run outside the terminal.
fn top_to(env: &TestEnv, tree: &Path, file: &Path) -> Output {
    env.cmd()
        .arg("top")
        .arg(tree)
        .arg("--json")
        .arg("-o")
        .arg(file)
        .output()
        .unwrap()
}

#[test]
fn p5_sec_09_a_link_in_a_shared_folder_to_a_terminal_gets_nothing() {
    let env = TestEnv::new();
    let tree = env.fixtures().case_root("empty");
    // A shell on a terminal the test opened: it says the terminal's name,
    // then `after` once a line comes, and ends at the next line.
    let mut terminal = Terminal::builder()
        .size(200, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .current_dir(env.work_dir())
        .args(["-c", "tty; echo ready; read line; echo after; read line"])
        .spawn("/bin/sh")
        .unwrap();
    terminal
        .wait_until(|screen| screen.logical_text().contains("ready"))
        .unwrap();
    let shown = terminal.screen().logical_text();
    let name = PathBuf::from(shown.lines().next().unwrap().trim());
    assert!(name.starts_with("/dev"), "{shown}");
    // The person's own link to the person's own terminal, in a shared
    // folder: refused, and the terminal gets nothing.
    let shared = link_in(&env, "shared", 0o1777, &name);
    let out = top_to(&env, &tree, &shared);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{stdout}");
    let why = format!(
        "cannot write {}: it is a link to a device, in a shared folder",
        shared.display()
    );
    assert!(stdout.contains(&why), "{stdout}");
    assert!(fs::symlink_metadata(&shared).unwrap().is_symlink());
    terminal.send(Key::Enter).unwrap();
    terminal
        .wait_until(|screen| screen.logical_text().contains("after"))
        .unwrap();
    let shown = terminal.screen().logical_text();
    let lines: Vec<&str> = shown.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(
        lines,
        [name.to_str().unwrap(), "ready", "after"],
        "the terminal got some of the output:\n{shown}"
    );
    // The same through a link in a folder that is not shared: the terminal
    // gets the output.
    let own = link_in(&env, "own", 0o755, &name);
    let out = top_to(&env, &tree, &own);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    terminal
        .wait_until(|screen| screen.logical_text().contains("{\"ok\":true"))
        .unwrap();
    terminal.send(Key::Enter).unwrap();
    let status = terminal.wait_exit().unwrap();
    assert!(status.success(), "{}", terminal.screen().logical_text());
}
