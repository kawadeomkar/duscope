//! P4-CORE-01: `clean` on a terminal shows the plan and asks once; only
//! `yes` typed in full moves anything.
//!
//! P5-CORE-04: a folder holding a mounted volume stays out of the Trash,
//! one mounted between the plan and `yes` included (a platform test, on
//! disk images).
//!
//! P5-CORE-19: the plan is made again after `yes`, and what arrived while the
//! question waited stops it, past 1% of the plan shown or past
//! `--expect-bytes`; within, it acts, and counts what it moved.

use std::fs;
#[cfg(target_os = "macos")]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use duscope_testkit::{TestEnv, duscope_bin};
use termlens::{Key, Terminal};

use crate::printed;

/// `duscope clean <path>` in a pseudo-terminal, run by `/bin/sh`, which
/// prints its exit status.
fn clean(env: &TestEnv, path: &Path) -> Terminal {
    let script = format!(
        "'{}' clean '{}'; echo \"exit=$?\"",
        duscope_bin().display(),
        path.display()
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

/// A file of 3,000 bytes in a tree with a saved scan, which clean plans
/// from.
fn saved_file(env: &TestEnv) -> PathBuf {
    let tree = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    fs::create_dir_all(&tree).unwrap();
    let file = tree.join("a.bin");
    fs::write(&file, vec![7u8; 3000]).unwrap();
    let out = env
        .cmd()
        .arg("scan")
        .arg(&tree)
        .args(["--save", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    file
}

/// Answers the prompt with `answer` and returns the exit status and what
/// the terminal shows.
fn answer(terminal: &mut Terminal, answer: &str) -> (i32, String) {
    terminal
        .wait_until(|screen| printed(screen).contains("Type yes"))
        .unwrap();
    terminal.send_str(answer).unwrap();
    terminal.send(Key::Enter).unwrap();
    terminal.wait_exit().unwrap();
    let text = printed(&terminal.screen());
    let status = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("exit="))
        .unwrap_or_else(|| panic!("no exit status:\n{text}"));
    (status.trim().parse().unwrap(), text)
}

#[test]
fn p4_core_01_anything_but_yes_at_the_prompt_moves_nothing() {
    let env = TestEnv::new();
    let file = saved_file(&env);
    for typed in ["no", "y", "YES"] {
        let mut terminal = clean(&env, &file);
        let (status, text) = answer(&mut terminal, typed);
        assert_eq!(status, 1, "{text}");
        assert!(text.contains("1 item to move to the Trash"), "{text}");
        assert!(text.contains("the answer was not yes"), "{text}");
        assert!(file.exists());
    }
}

#[cfg(target_os = "linux")]
#[test]
fn p4_core_01_linux_yes_at_the_prompt_moves_the_plan() {
    let env = TestEnv::new();
    let file = saved_file(&env);
    let mut terminal = clean(&env, &file);
    let (status, text) = answer(&mut terminal, "yes");
    assert_eq!(status, 0, "{text}");
    assert!(text.contains("moved 1 item to the Trash"), "{text}");
    assert!(!file.exists());
    let trashed = env.xdg_data_home().join("Trash/files/a.bin");
    assert_eq!(fs::read(trashed).unwrap(), vec![7u8; 3000]);
}

/// The disk images a test attached, by their whole disks, which name them
/// however their mount points move; detached when dropped.
#[cfg(target_os = "macos")]
struct Images<'a> {
    env: &'a TestEnv,
    disks: Vec<String>,
}

#[cfg(target_os = "macos")]
impl Images<'_> {
    /// Makes an 8 MB HFS+ image at `image` and attaches it at `point`,
    /// owners honoured, as a person without root can.
    fn attach(&mut self, image: &Path, point: &Path) {
        self.env.hdiutil(&[
            &"create",
            &"-ov",
            &"-size",
            &"8m",
            &"-fs",
            &"HFS+",
            &"-volname",
            &"DUSCOPE",
            &image,
        ]);
        let mut tries = Vec::new();
        for _ in 0..3 {
            let out = self
                .env
                .command("hdiutil")
                .args(["attach", "-owners", "on", "-nobrowse", "-mountpoint"])
                .arg(point)
                .arg(image)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            if out.status.success()
                && let Some(disk) = text
                    .split_whitespace()
                    .next()
                    .filter(|d| d.starts_with("/dev/"))
            {
                self.disks.push(disk.to_owned());
                return;
            }
            tries.push(format!("{text}{}", String::from_utf8_lossy(&out.stderr)));
            std::thread::sleep(Duration::from_secs(2));
        }
        panic!("hdiutil attach {}: {tries:?}", image.display());
    }

    /// Detaches them, the last attached first, as the test environment's
    /// `hdiutil` retries a detach.
    fn detach(mut self) {
        while let Some(disk) = self.disks.pop() {
            self.env.hdiutil(&[&"detach", &disk]);
        }
    }

    /// Whether `hdiutil info` still lists `disk`.
    fn listed(&self, disk: &str) -> bool {
        self.env
            .command("hdiutil")
            .arg("info")
            .output()
            .map(|out| {
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .any(|line| line.split_whitespace().next() == Some(disk))
            })
            .unwrap_or(true)
    }
}

/// A test that fails on the way leaves no image attached: a detach can
/// unmount a volume and fail to eject its disk (one mounted inside another
/// image is let go when that one goes), so each pass tries every disk
/// still listed, the last attached first.
#[cfg(target_os = "macos")]
impl Drop for Images<'_> {
    fn drop(&mut self) {
        for _ in 0..3 {
            for disk in self.disks.iter().rev() {
                let _ = self
                    .env
                    .command("hdiutil")
                    .args(["detach", "-force", disk])
                    .output();
            }
            let left: Vec<String> = self
                .disks
                .iter()
                .filter(|disk| self.listed(disk))
                .cloned()
                .collect();
            if left.is_empty() {
                return;
            }
            self.disks = left;
            std::thread::sleep(Duration::from_secs(2));
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "attaches disk images; DUSCOPE_TEST_PLATFORM=1"]
fn p5_core_04_macos_a_folder_holding_a_mounted_image_stays_out_of_the_trash() {
    let env = TestEnv::new();
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let work = fs::canonicalize(env.tmp_dir()).unwrap().join("images");
    let outer = work.join("outer");
    fs::create_dir_all(&outer).unwrap();
    let mut images = Images {
        env: &env,
        disks: Vec::new(),
    };
    images.attach(&work.join("outer.dmg"), &outer);
    // On the outer image, whose Trash takes what is moved: a folder with an
    // image mounted two levels down, and one an image is mounted in later.
    let (held, late) = (outer.join("a"), outer.join("b"));
    for dir in [held.join("sub/m"), late.join("m")] {
        fs::create_dir_all(dir).unwrap();
    }
    fs::write(held.join("f.bin"), vec![1u8; 2000]).unwrap();
    fs::write(late.join("g.bin"), vec![2u8; 2000]).unwrap();
    images.attach(&work.join("inner.dmg"), &held.join("sub/m"));
    fs::write(held.join("sub/m/on-inner.bin"), vec![3u8; 1000]).unwrap();
    let out = env
        .cmd()
        .arg("scan")
        .arg(&outer)
        .args(["--save", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Planned, and with --yes: refused, so nothing moves. By the mount
    // table; by the walk where the path is spelled otherwise than the table
    // has it (the image's volume ignores case); and by the table where the
    // walk cannot reach the mount, under a folder it cannot read.
    let refused = |folder: &Path| {
        for yes in [false, true] {
            let mut cmd = env.cmd();
            cmd.arg("clean").arg(folder).arg("--json");
            if yes {
                cmd.arg("--yes");
            }
            let out = cmd.output().unwrap();
            let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(out.status.code(), Some(1), "{value}");
            assert_eq!(value["error"]["code"], "refused_path", "{value}");
            let item = &value["result"]["plan"]["items"][0];
            assert_eq!(
                (&item["action"], &item["reason"]),
                (&"refused".into(), &"mount_point".into()),
                "{value}"
            );
            assert_eq!(value["result"]["trashed_count"], 0, "{value}");
        }
    };
    refused(&held);
    refused(&outer.join("A"));
    let mode = |bits| fs::set_permissions(held.join("sub"), fs::Permissions::from_mode(bits));
    mode(0o000).unwrap();
    refused(&held);
    mode(0o755).unwrap();
    // A volume mounted after the plan is shown and before `yes`: the mount
    // table, read again before the move, stops it.
    let mut terminal = clean(&env, &late);
    terminal
        .wait_until(|screen| printed(screen).contains("Type yes"))
        .unwrap();
    images.attach(&work.join("late.dmg"), &late.join("m"));
    fs::write(late.join("m/on-late.bin"), vec![4u8; 1000]).unwrap();
    terminal.send_str("yes").unwrap();
    terminal.send(Key::Enter).unwrap();
    terminal.wait_exit().unwrap();
    let text = printed(&terminal.screen());
    assert!(text.contains("exit=1"), "{text}");
    assert!(text.contains("1 not moved"), "{text}");
    // Nothing went to the outer image's Trash; the folders, the mounts and
    // what is on them are where they were.
    let uid = std::process::Command::new("id").arg("-u").output().unwrap();
    let trash = outer
        .join(".Trashes")
        .join(String::from_utf8_lossy(&uid.stdout).trim());
    for name in ["a", "b"] {
        assert!(!trash.join(name).exists(), "{name} is in the Trash");
    }
    for (file, bytes) in [
        (held.join("f.bin"), vec![1u8; 2000]),
        (held.join("sub/m/on-inner.bin"), vec![3u8; 1000]),
        (late.join("g.bin"), vec![2u8; 2000]),
        (late.join("m/on-late.bin"), vec![4u8; 1000]),
    ] {
        assert_eq!(fs::read(&file).unwrap(), bytes, "{}", file.display());
    }
    images.detach();
}

/// `duscope clean` with `args` in a pseudo-terminal wide enough for a
/// message on one line, run by `/bin/sh`, which prints its exit status.
fn clean_with(env: &TestEnv, args: &[&str]) -> Terminal {
    let quoted: Vec<String> = args.iter().map(|arg| format!("'{arg}'")).collect();
    let script = format!(
        "'{}' clean {}; echo \"exit=$?\"",
        duscope_bin().display(),
        quoted.join(" ")
    );
    Terminal::builder()
        .size(300, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap()
}

/// Folders `names` in a tree with a saved scan, each holding `a.bin` of
/// `bytes` bytes: the tree.
fn saved_folders(env: &TestEnv, names: &[&str], bytes: usize) -> PathBuf {
    let tree = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    for name in names {
        fs::create_dir_all(tree.join(name)).unwrap();
        fs::write(tree.join(name).join("a.bin"), vec![7u8; bytes]).unwrap();
    }
    let out = env
        .cmd()
        .arg("scan")
        .arg(&tree)
        .args(["--save", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    tree
}

/// What `clean --permanent` plans `dir` to free, read from its dry run.
fn frees(env: &TestEnv, dir: &Path) -> u64 {
    let out = env
        .cmd()
        .args(["clean", "--permanent", "--json"])
        .arg(dir)
        .output()
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    value["result"]["plan"]["total_frees_bytes"]
        .as_u64()
        .unwrap_or_else(|| panic!("{value}"))
}

/// The exit status a terminal's `/bin/sh` printed, once it has exited.
fn exited(terminal: &mut Terminal) -> (i32, String) {
    terminal.wait_exit().unwrap();
    let text = printed(&terminal.screen());
    let status = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("exit="))
        .unwrap_or_else(|| panic!("no exit status:\n{text}"));
    (status.trim().parse().unwrap(), text)
}

/// Waits for the question, runs `change`, then answers `yes`.
fn yes_after(terminal: &mut Terminal, change: impl FnOnce()) -> (i32, String) {
    terminal
        .wait_until(|screen| printed(screen).contains("Type yes"))
        .unwrap();
    change();
    terminal.send_str("yes").unwrap();
    terminal.send(Key::Enter).unwrap();
    exited(terminal)
}

#[test]
fn p5_core_19_what_arrives_while_the_question_waits_moves_nothing() {
    let env = TestEnv::new();
    let tree = saved_folders(&env, &["dl", "held"], 20_000);
    let (dl, held) = (tree.join("dl"), tree.join("held"));
    let expected = frees(&env, &held).to_string();
    // Without --expect-bytes, the plan shown is the figure; with it, the
    // figure typed. 500 kB written into the folder while the question
    // waits: `yes` deletes nothing, and says what changed.
    for (dir, args) in [
        (&dl, vec!["--permanent", dl.to_str().unwrap()]),
        (
            &held,
            vec![
                "--permanent",
                held.to_str().unwrap(),
                "--expect-bytes",
                &expected,
            ],
        ),
    ] {
        let mut terminal = clean_with(&env, &args);
        let (status, text) = yes_after(&mut terminal, || {
            fs::write(dir.join("b.bin"), vec![8u8; 500_000]).unwrap();
        });
        assert_eq!(status, 1, "{text}");
        assert!(
            text.contains("duscope: while the question waited, what the plan frees went from "),
            "{text}"
        );
        let held_to = if args.len() == 2 {
            "more than 1%, so nothing was deleted: "
        } else {
            "not within 1% of --expect-bytes "
        };
        assert!(text.contains(held_to), "{text}");
        assert!(!text.contains("deleted 1 item"), "{text}");
        assert_eq!(fs::read(dir.join("a.bin")).unwrap(), vec![7u8; 20_000]);
        assert_eq!(fs::read(dir.join("b.bin")).unwrap(), vec![8u8; 500_000]);
    }
}

#[test]
fn p5_core_19_a_plan_within_one_percent_of_the_one_shown_acts() {
    let env = TestEnv::new();
    let tree = saved_folders(&env, &["dl"], 2_000_000);
    let dl = tree.join("dl");
    // One byte arrives, a block on disk: well within 1% of 2 MB.
    let mut terminal = clean_with(&env, &["--permanent", dl.to_str().unwrap()]);
    let (status, text) = yes_after(&mut terminal, || {
        fs::write(dl.join("c.bin"), b"c").unwrap();
    });
    assert_eq!(status, 0, "{text}");
    assert!(text.contains("deleted 1 item, "), "{text}");
    assert!(fs::symlink_metadata(&dl).is_err());
}

#[test]
fn p5_core_19_a_plan_that_still_meets_expect_bytes_acts() {
    let env = TestEnv::new();
    let tree = saved_folders(&env, &["dl"], 30_000);
    let dl = tree.join("dl");
    let expected = frees(&env, &dl).to_string();
    let mut terminal = clean_with(
        &env,
        &[
            "--permanent",
            dl.to_str().unwrap(),
            "--expect-bytes",
            &expected,
        ],
    );
    let (status, text) = yes_after(&mut terminal, || {});
    assert_eq!(status, 0, "{text}");
    assert!(text.contains("deleted 1 item, "), "{text}");
    assert!(fs::symlink_metadata(&dl).is_err());
}

/// What a folder holds on disk now, itself and every entry under it, as
/// the plan's walk counts it.
#[cfg(target_os = "linux")]
fn on_disk(dir: &Path) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let mut bytes = fs::symlink_metadata(dir).unwrap().blocks() * 512;
    for entry in fs::read_dir(dir).unwrap() {
        bytes += entry.unwrap().metadata().unwrap().blocks() * 512;
    }
    bytes
}

#[cfg(target_os = "linux")]
#[test]
fn p5_core_19_linux_the_trash_counts_what_it_moved_not_the_plan_shown() {
    let env = TestEnv::new();
    let tree = saved_folders(&env, &["dl"], 2_000_000);
    let dl = tree.join("dl");
    let mut terminal = clean_with(&env, &["--bytes", dl.to_str().unwrap()]);
    let mut now = 0;
    let (status, text) = yes_after(&mut terminal, || {
        fs::write(dl.join("c.bin"), vec![9u8; 5000]).unwrap();
        now = on_disk(&dl);
    });
    assert_eq!(status, 0, "{text}");
    // What moved, measured after the answer: the plan shown had less.
    assert!(
        text.contains(&format!("moved 1 item to the Trash, {now} (not yet freed)")),
        "{text}"
    );
    let trashed = env.xdg_data_home().join("Trash/files/dl");
    assert_eq!(fs::read(trashed.join("c.bin")).unwrap(), vec![9u8; 5000]);
}

/// `duscope clean --permanent <dir>` in a pseudo-terminal, started once the
/// file returned exists, the shell before it ready.
fn waiting(env: &TestEnv, dir: &Path) -> (Terminal, PathBuf) {
    let go = env.work_dir().join("go");
    let _ = fs::remove_file(&go);
    let script = format!(
        "echo ready; while [ ! -e '{}' ]; do sleep 0.05; done; '{}' clean --permanent '{}'; \
         echo \"exit=$?\"",
        go.display(),
        duscope_bin().display(),
        dir.display()
    );
    let mut terminal = Terminal::builder()
        .size(300, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .current_dir(env.work_dir())
        .args(["-c", &script])
        .spawn("/bin/sh")
        .unwrap();
    terminal
        .wait_until(|screen| screen.logical_text().contains("ready"))
        .unwrap();
    (terminal, go)
}

/// [`waiting`], started only once `typed` has reached the terminal and the
/// terminal has echoed it: typed ahead of the question, before the plan is
/// shown.
fn typed_ahead(env: &TestEnv, dir: &Path, typed: &str) -> Terminal {
    let (mut terminal, go) = waiting(env, dir);
    terminal.send_str(typed).unwrap();
    let echoed = typed.trim_end().to_owned();
    terminal
        .wait_until(move |screen| {
            let text = screen.logical_text();
            text.lines().any(|line| line.trim() == echoed)
        })
        .unwrap();
    fs::write(&go, b"").unwrap();
    terminal
}

/// What was typed before the question answers something else: a whole
/// `yes`, or the start of one, left waiting in the terminal when the plan is
/// shown, deletes nothing. The question waits for an answer of its own.
#[test]
fn p5_core_28a_a_yes_typed_before_the_question_answers_nothing() {
    let env = TestEnv::new();
    let tree = saved_folders(&env, &["whole", "start", "then"], 20_000);
    for (name, typed, answer, acts) in [
        ("whole", "yes\n", "no", false),
        // Joined to what was typed ahead, the answer would read `yes`.
        ("start", "ye", "s", false),
        // An answer to the question is still one.
        ("then", "no\n", "yes", true),
    ] {
        let dir = tree.join(name);
        let mut terminal = typed_ahead(&env, &dir, typed);
        terminal
            .wait_until(|screen| screen.logical_text().contains("Type yes"))
            .unwrap();
        // It waits: nothing typed before it ends the run.
        assert!(
            terminal.wait_exit_for(Duration::from_secs(1)).is_err(),
            "{name}: answered by what was typed before it:\n{}",
            terminal.screen().logical_text()
        );
        assert!(dir.join("a.bin").exists(), "{name}");
        terminal.send_str(answer).unwrap();
        terminal.send(Key::Enter).unwrap();
        terminal.wait_exit().unwrap();
        let text = terminal.screen().logical_text();
        if acts {
            assert!(text.contains("exit=0"), "{name}: {text}");
            assert!(text.contains("deleted 1 item, "), "{name}: {text}");
            assert!(fs::symlink_metadata(&dir).is_err(), "{name}");
        } else {
            assert!(text.contains("exit=1"), "{name}: {text}");
            assert!(text.contains("the answer was not yes"), "{name}: {text}");
            assert_eq!(fs::read(dir.join("a.bin")).unwrap(), vec![7u8; 20_000]);
        }
    }
}

/// A paste longer than the terminal holds comes on as what came is
/// discarded: none of it answers the question, which waits for an answer of
/// its own. Every line of it is a `yes`.
#[test]
fn p5_core_28a_a_paste_longer_than_the_terminal_holds_answers_nothing() {
    let env = TestEnv::new();
    let tree = saved_folders(&env, &["no", "yes"], 20_000);
    for (answer, acts) in [("no", false), ("yes", true)] {
        let dir = tree.join(answer);
        let (mut terminal, go) = waiting(&env, &dir);
        // Once the terminal is full, whoever pastes waits for room in it.
        let start = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            fs::write(&go, b"").unwrap();
        });
        terminal.send_str(&"yes\n".repeat(25_000)).unwrap();
        start.join().unwrap();
        terminal
            .wait_until(|screen| screen.logical_text().contains("Type yes"))
            .unwrap();
        assert!(
            terminal.wait_exit_for(Duration::from_secs(1)).is_err(),
            "answered by the paste:\n{}",
            terminal.screen().logical_text()
        );
        assert!(dir.join("a.bin").exists());
        terminal.send_str(answer).unwrap();
        terminal.send(Key::Enter).unwrap();
        terminal.wait_exit().unwrap();
        let text = terminal.screen().logical_text();
        assert_eq!(text.contains("deleted 1 item, "), acts, "{text}");
        assert_eq!(dir.exists(), !acts, "{text}");
    }
}

/// Input that goes on and on is never taken for an answer: the question is
/// not asked, and nothing moves.
#[test]
fn p5_core_28a_a_terminal_that_is_never_quiet_is_not_asked() {
    let env = TestEnv::new();
    let dir = saved_folders(&env, &["dl"], 20_000).join("dl");
    let (mut terminal, go) = waiting(&env, &dir);
    fs::write(&go, b"").unwrap();
    while terminal.wait_exit_for(Duration::from_millis(40)).is_err() {
        // The child may have ended since.
        let _ = terminal.send_str("yes\n");
    }
    let text = terminal.screen().logical_text();
    assert!(text.contains("the question is not asked"), "{text}");
    assert!(!text.contains("Type yes"), "{text}");
    assert!(text.contains("exit=1"), "{text}");
    assert_eq!(fs::read(dir.join("a.bin")).unwrap(), vec![7u8; 20_000]);
}

/// A `yes` with another line right behind it is part of a paste, not an
/// answer.
#[test]
fn p5_core_28a_a_yes_with_a_line_right_behind_it_is_no_answer() {
    let env = TestEnv::new();
    let dir = saved_folders(&env, &["dl"], 20_000).join("dl");
    let mut terminal = clean_with(&env, &["--permanent", dir.to_str().unwrap()]);
    terminal
        .wait_until(|screen| screen.logical_text().contains("Type yes"))
        .unwrap();
    terminal.send_str("yes\nmore\n").unwrap();
    terminal.wait_exit().unwrap();
    let text = terminal.screen().logical_text();
    assert!(text.contains("exit=1"), "{text}");
    assert!(text.contains("the answer was not yes"), "{text}");
    assert_eq!(fs::read(dir.join("a.bin")).unwrap(), vec![7u8; 20_000]);
}

/// The viewer's plan keeps the command's index directory, as `clean`'s does,
/// whatever names it: `--index-dir`, and the configuration.
#[test]
fn p5_core_28a_the_viewers_plan_keeps_the_index_directory() {
    let env = TestEnv::new();
    let config = env.xdg_config_home().join("duscope/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    for named_by in ["flag", "config"] {
        let tree = fs::canonicalize(env.tmp_dir()).unwrap().join(named_by);
        let index = tree.join("holds/index");
        fs::create_dir_all(&index).unwrap();
        fs::write(tree.join("holds/a.bin"), vec![7u8; 50_000]).unwrap();
        let (flag, set) = match named_by {
            "flag" => (format!("--index-dir '{}'", index.display()), String::new()),
            _ => (
                String::new(),
                format!("[defaults]\nindex_dir = \"{}\"\n", index.display()),
            ),
        };
        fs::write(&config, set).unwrap();
        // A copy of the scan, so that nothing but the command's own setting
        // names the index directory: one that holds the plan's scan is kept
        // for that.
        let copy = env.work_dir().join(format!("{named_by}.db"));
        let script = format!(
            "'{0}' scan '{1}' --save {flag} >/dev/null; cp '{2}'/scans/*.db '{3}'; \
             '{0}' view --scan '{3}' --trust '{3}' {flag}; echo \"exit=$?\"",
            duscope_bin().display(),
            tree.display(),
            index.display(),
            copy.display()
        );
        // The variable would name another, before the configuration.
        let vars = env.vars().into_iter();
        let mut terminal = Terminal::builder()
            .size(120, 40)
            .timeout(Duration::from_secs(60))
            .env_clear()
            .envs(vars.filter(|(name, _)| name != "DUSCOPE_INDEX_DIR"))
            .current_dir(env.work_dir())
            .args(["-c", &script])
            .spawn("/bin/sh")
            .unwrap();
        let shows = |terminal: &mut Terminal, what: &str, shown: bool| {
            terminal
                .wait_until(|screen| screen.logical_text().contains(what) == shown)
                .unwrap_or_else(|e| panic!("{named_by}: {what}, {shown}: {e}"));
        };
        // From the largest file to the folder that holds it and the index
        // directory.
        shows(&mut terminal, "holds › a.bin", true);
        terminal.send(Key::Backspace).unwrap();
        shows(&mut terminal, "› a.bin", false);
        terminal.send(Key::Char('d')).unwrap();
        shows(&mut terminal, "1 marked", true);
        terminal.send(Key::Char('D')).unwrap();
        shows(&mut terminal, "refused: index dir", true);
        terminal.send(Key::Esc).unwrap();
        shows(&mut terminal, "refused: index dir", false);
        terminal.send(Key::Char('q')).unwrap();
        terminal.wait_exit().unwrap();
        assert!(index.join("scans").exists(), "{named_by}");
    }
}
