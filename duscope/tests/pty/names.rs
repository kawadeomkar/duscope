//! P5-SEC-15: the line under a table and `clean`'s line for each item that
//! failed show the control characters of a file name as escapes (`\x1b`),
//! as the table's rows do. On a terminal such a name sets no title, rings no
//! bell, colours nothing and clears nothing. Each case runs twice: on a
//! terminal in the format people get there, and in the table format chosen
//! by `DUSCOPE_FORMAT=table` into a pipe, where the bytes themselves are
//! checked (`import` reads `--format` as its file's).

use std::ffi::OsStr;
use std::fs::{self, Permissions};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use duscope_testkit::{TestEnv, duscope_bin};
use termlens::Terminal;

use crate::printed;

/// A name holding ESC (a colour), an operating system command (the
/// window's title, ended by BEL), U+009B (CSI, as UTF-8) with an erase, and
/// a byte that is not UTF-8.
const NAME: &[u8] = b"evil-\x1b[31mRED\x1b]0;PWNED\x07-\xc2\x9b2J-\xff-end";

/// `NAME` as people are shown it: the byte that is not UTF-8 as U+FFFD.
const SHOWN: &str = "evil-\\x1b[31mRED\\x1b]0;PWNED\\x07-\\x9b2J-\u{fffd}-end";

/// `NAME` without the byte that is not UTF-8, for a filesystem that takes
/// only UTF-8 names (APFS).
const UTF8_NAME: &[u8] = b"evil-\x1b[31mRED\x1b]0;PWNED\x07-\xc2\x9b2J-end";

/// `UTF8_NAME` as people are shown it.
const UTF8_SHOWN: &str = "evil-\\x1b[31mRED\\x1b]0;PWNED\\x07-\\x9b2J-end";

/// The test's tree, its path as duscope names it, and the name an entry in
/// it can take, with how people are shown that name: `NAME`, or
/// `UTF8_NAME` where the filesystem takes only UTF-8 names.
struct Tree {
    root: PathBuf,
    name: &'static OsStr,
    shown: &'static str,
}

impl Tree {
    fn new(env: &TestEnv) -> Tree {
        let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
        fs::create_dir_all(&root).unwrap();
        let probe = root.join(OsStr::from_bytes(NAME));
        let (name, shown) = match fs::create_dir(&probe) {
            Ok(()) => {
                fs::remove_dir(&probe).unwrap();
                (NAME, SHOWN)
            }
            Err(e) => {
                eprintln!("note: {e}: the name holds only UTF-8 here");
                (UTF8_NAME, UTF8_SHOWN)
            }
        };
        Tree {
            root,
            name: OsStr::from_bytes(name),
            shown,
        }
    }

    /// `rel` under the tree, `N` standing for the name.
    fn path(&self, rel: &str) -> PathBuf {
        rel.split('/')
            .fold(self.root.clone(), |path, part| match part {
                "N" => path.join(self.name),
                part => path.join(part),
            })
    }

    /// `rel` under the tree as people are shown it, `N` standing for the
    /// name.
    fn shown(&self, rel: &str) -> String {
        let rel = rel
            .split('/')
            .map(|part| if part == "N" { self.shown } else { part })
            .collect::<Vec<_>>()
            .join("/");
        format!("{}/{rel}", self.root.display())
    }
}

/// Saves a scan of `root`: its id.
fn save(env: &TestEnv, root: &Path) -> String {
    let out = env
        .cmd()
        .arg("scan")
        .arg(root)
        .args(["--save", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let envelope: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    // A change after the save gets a later time than the tree's own, on a
    // clock that moves once a tick.
    std::thread::sleep(Duration::from_millis(25));
    envelope["scan"]["id"].as_str().unwrap().to_owned()
}

/// `duscope <args>` on a terminal, then in the table format into a pipe:
/// for each, the exit code and what it showed. On the terminal no title is
/// set, no bell rung, and nothing sent that the terminal cannot draw; in the
/// pipe stdout and stderr are UTF-8 with no control character but their
/// line ends.
fn run(env: &TestEnv, args: &[&dyn AsRef<OsStr>]) -> [(Option<i32>, String); 2] {
    let args: Vec<&OsStr> = args.iter().map(AsRef::as_ref).collect();
    let mut terminal = Terminal::builder()
        .size(400, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .current_dir(env.work_dir())
        .args(&args)
        .spawn(duscope_bin())
        .unwrap();
    let status = terminal.wait_exit().unwrap();
    let screen = terminal.screen();
    // A line naming a path as long as TMPDIR makes it may be wider than the
    // terminal: read the lines as duscope wrote them, the rows a wrap split
    // joined, so a name is found whole.
    let shown = printed(&screen);
    assert_eq!(screen.title(), "", "a title was set:\n{shown}");
    assert_eq!(screen.bells(), 0, "a bell rang:\n{shown}");
    assert!(
        screen.unsupported().is_empty(),
        "{:?}:\n{shown}",
        screen.unsupported()
    );
    let on_a_terminal = (status.code().and_then(|c| i32::try_from(c).ok()), shown);

    let out = env
        .cmd()
        .args(&args)
        .env("DUSCOPE_FORMAT", "table")
        .output()
        .unwrap();
    let text = |bytes: Vec<u8>, which: &str| {
        let text = String::from_utf8(bytes).unwrap_or_else(|e| panic!("{which}: {e}"));
        let raw: Vec<char> = text
            .chars()
            .filter(|c| c.is_control() && *c != '\n')
            .collect();
        assert!(raw.is_empty(), "{which}: raw {raw:?} in {text:?}");
        text
    };
    text(out.stderr, "stderr");
    let in_a_pipe = (out.status.code(), text(out.stdout, "stdout"));
    [on_a_terminal, in_a_pipe]
}

/// The line of `shown` that starts with `start`.
fn line<'a>(shown: &'a str, start: &str) -> &'a str {
    shown
        .lines()
        .map(str::trim_end)
        .find(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("no line starts with {start:?}:\n{shown}"))
}

#[test]
fn p5_sec_15_scans_check_shows_the_changed_directorys_name_escaped() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    for dir in ["plain", "N"] {
        fs::create_dir(tree.path(dir)).unwrap();
        fs::write(tree.path(dir).join("f"), "x").unwrap();
    }
    let id = save(&env, &tree.root);
    fs::write(tree.path("N/new"), "z").unwrap();
    let expected = format!(
        "1 of 3 directories changed since the scan, {} first",
        tree.shown("N")
    );
    for (code, shown) in run(&env, &[&"scans", &"--check", &id]) {
        assert_eq!(code, Some(1), "{shown}");
        assert_eq!(line(&shown, "1 of 3 directories"), expected, "{shown}");
    }
}

#[test]
fn p5_sec_15_import_shows_the_files_name_escaped() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    fs::create_dir(tree.path("plain")).unwrap();
    fs::write(tree.path("plain/f"), "x").unwrap();
    let id = save(&env, &tree.root);
    let export = env.work_dir().join("export.json");
    let out = env
        .cmd()
        .args(["export", "--scan", &id, "--format", "ncdu", "-o"])
        .arg(&export)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The file to import, named `N.json`, beside the tree.
    let mut name = tree.name.to_owned();
    name.push(".json");
    let file = tree.root.with_file_name(&name);
    fs::rename(&export, &file).unwrap();
    let expected = format!(
        "imported from {}/{}.json (ncdu)",
        tree.root.parent().unwrap().display(),
        tree.shown
    );
    for (code, shown) in run(&env, &[&"import", &file]) {
        assert_eq!(code, Some(0), "{shown}");
        let footer = shown
            .lines()
            .map(str::trim_end)
            .find(|line| line.contains(" · imported from "))
            .unwrap_or_else(|| panic!("no footer:\n{shown}"));
        assert!(footer.ends_with(&expected), "{footer}\n{shown}");
    }
}

#[test]
fn p5_sec_15_scans_shows_the_index_directorys_name_escaped() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let dir = tree.path("N");
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
    let expected = format!("0 saved scans · 0 B in {}", tree.shown("N"));
    for (code, shown) in run(&env, &[&"scans", &"--index-dir", &dir]) {
        assert_eq!(code, Some(0), "{shown}");
        assert_eq!(line(&shown, "0 saved scans"), expected, "{shown}");
    }
}

/// Gives the directories back their write permission when dropped, so the
/// test's tree can be removed.
struct Locked(Vec<PathBuf>);

impl Locked {
    fn new(dirs: Vec<PathBuf>) -> Locked {
        for dir in &dirs {
            fs::set_permissions(dir, Permissions::from_mode(0o555)).unwrap();
        }
        Locked(dirs)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        for dir in &self.0 {
            let _ = fs::set_permissions(dir, Permissions::from_mode(0o755));
        }
    }
}

#[test]
fn p5_sec_15_clean_permanent_shows_a_name_it_could_not_delete_escaped() {
    let env = TestEnv::new();
    if !env.fixtures().unreadable_effective() {
        eprintln!("skipped: running as root, a mode-555 directory takes deletions");
        return;
    }
    let tree = Tree::new(&env);
    // An item with a plain name that holds the name, and an item of that
    // name, each in a directory that cannot be written.
    fs::create_dir_all(tree.path("victim/locked")).unwrap();
    fs::write(tree.path("victim/locked/N"), "a").unwrap();
    fs::create_dir_all(tree.path("N/locked")).unwrap();
    fs::write(tree.path("N/locked/f"), "b").unwrap();
    let _locked = Locked::new(vec![tree.path("victim/locked"), tree.path("N/locked")]);
    save(&env, &tree.root);
    let (victim, named) = (tree.path("victim"), tree.path("N"));
    for (code, shown) in run(&env, &[&"clean", &"--permanent", &"--yes", &victim, &named]) {
        assert_eq!(code, Some(1), "{shown}");
        for (item, under) in [("victim", "victim/locked/N"), ("N", "N/locked/f")] {
            let start = format!("failed: {}: ", tree.shown(item));
            let failed = line(&shown, &start);
            assert!(
                failed.starts_with(&format!("{start}cannot delete {}: ", tree.shown(under))),
                "{failed}\n{shown}"
            );
        }
    }
    assert!(tree.path("victim/locked/N").exists());
    assert!(tree.path("N/locked/f").exists());
}

#[test]
fn p5_sec_15_clean_to_the_trash_shows_a_name_it_could_not_move_escaped() {
    // On macOS only the test environment's refusal (`DUSCOPE_TEST_TRASH`,
    // honoured in debug builds alone) keeps the item out of the account's
    // own Trash. The test and the binary it runs share their profile.
    if cfg!(target_os = "macos") && !cfg!(debug_assertions) {
        eprintln!(
            "skipped: a release build would move the item into the account's own Trash on macOS"
        );
        return;
    }
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    fs::create_dir(tree.path("N")).unwrap();
    fs::write(tree.path("N/f"), "t").unwrap();
    save(&env, &tree.root);
    // The move fails: on macOS the test environment moves nothing on the
    // startup volume; on Linux the test's own Trash cannot be made, a file
    // standing at its name, in every build.
    let data = env.xdg_data_home();
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("Trash"), "").unwrap();
    let item = tree.path("N");
    for (code, shown) in run(&env, &[&"clean", &"--yes", &item]) {
        assert_eq!(code, Some(1), "{shown}");
        let start = format!("failed: {}: ", tree.shown("N"));
        let failed = line(&shown, &start);
        // The message names the item again.
        assert!(
            failed[start.len()..].contains(&tree.shown("N")),
            "{failed}\n{shown}"
        );
    }
    assert!(tree.path("N/f").exists());
}

#[test]
fn p5_sec_15_agent_skill_lists_the_files_it_wrote_escaped() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let dir = tree.path("N");
    fs::create_dir(&dir).unwrap();
    let expected = format!("{}/.claude/skills/duscope/SKILL.md", tree.shown("N"));
    for (code, shown) in run(&env, &[&"agent", &"--skill", &"--force", &"--dir", &dir]) {
        assert_eq!(code, Some(0), "{shown}");
        assert_eq!(line(&shown, &expected), expected, "{shown}");
    }
    assert!(dir.join(".claude/skills/duscope/SKILL.md").is_file());
}
