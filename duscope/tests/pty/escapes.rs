//! P5-CLI-13: on a terminal, what people are shown of a file name (the
//! table, `clean`'s plan, a message on stderr) shows the characters that
//! would drive the terminal, or reorder, hide or break the text around them,
//! as escapes: no title is set, no bell rung, nothing sent that the terminal
//! cannot draw, and none of those characters drawn as it is. `--plain`
//! writes there what it writes into a pipe, by every route that chooses it:
//! the flag, `-o /dev/tty`, `-o /dev/stdout`, `CI`, `DUSCOPE_FORMAT` and the
//! configuration file. A PNG is refused at `-o /dev/tty` as on stdout.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::time::Duration;

use duscope_testkit::{TestEnv, duscope_bin};
use termlens::{Key, Terminal};

use crate::printed;

/// A name holding a CSI (a colour), an operating system command (the
/// window's title, ended by BEL), U+009B (C1's CSI, as UTF-8) with an
/// erase, DEL, a right-to-left override (U+202E: `cod.exe` reads `exe.doc`),
/// a zero-width space, a line separator, a tab, a newline, a backslash
/// before what reads as an escape, and a byte that is not UTF-8.
const NAME: &[u8] = b"evil-\x1b[31mRED\x1b]0;PWNED\x07-\xc2\x9b2J-\x7f-\xe2\x80\xaecod.exe-\xe2\x80\x8b-\xe2\x80\xa8-\t-\n-\\x1b-\xff-end";

/// `NAME` as people are shown it.
const SHOWN: &str = "evil-\\x1b[31mRED\\x1b]0;PWNED\\x07-\\x9b2J-\\x7f-\\x202ecod.exe-\\x200b-\\x2028-\\x09-\\x0a-\\\\x1b-\u{fffd}-end";

/// `NAME` without the byte that is not UTF-8, for a filesystem that takes
/// only UTF-8 names (APFS), and how people are shown it.
const UTF8_NAME: &[u8] = b"evil-\x1b[31mRED\x1b]0;PWNED\x07-\xc2\x9b2J-\x7f-\xe2\x80\xaecod.exe-\xe2\x80\x8b-\xe2\x80\xa8-\t-\n-\\x1b-end";
const UTF8_SHOWN: &str = "evil-\\x1b[31mRED\\x1b]0;PWNED\\x07-\\x9b2J-\\x7f-\\x202ecod.exe-\\x200b-\\x2028-\\x09-\\x0a-\\\\x1b-end";

/// The test's tree, `root/N/file`, N the name: `root/N`, and how people
/// are shown it.
struct Tree {
    root: PathBuf,
    item: PathBuf,
    shown: String,
}

impl Tree {
    fn new(env: &TestEnv) -> Tree {
        let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
        fs::create_dir_all(&root).unwrap();
        let (name, shown) = match fs::create_dir(root.join(OsStr::from_bytes(NAME))) {
            Ok(()) => (NAME, SHOWN),
            Err(e) => {
                eprintln!("note: {e}: the name holds only UTF-8 here");
                fs::create_dir(root.join(OsStr::from_bytes(UTF8_NAME))).unwrap();
                (UTF8_NAME, UTF8_SHOWN)
            }
        };
        let item = root.join(OsStr::from_bytes(name));
        fs::write(item.join("file"), "x").unwrap();
        Tree {
            shown: format!("{}/{shown}", root.display()),
            item,
            root,
        }
    }
}

/// Whether `c` reaching a terminal as it is would drive it, or reorder,
/// hide or break the text around it: what duscope shows as an escape.
fn raw(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// `duscope <args>` on a terminal, with `extra` added to the test
/// environment and `reply` typed at its prompt if given: its exit code and
/// the text it showed, soft-wrapped lines joined. No title is set, no bell
/// rung, nothing sent that the terminal cannot draw, and no character
/// [`raw`] names drawn.
fn on_a_terminal(
    env: &TestEnv,
    args: &[&dyn AsRef<OsStr>],
    extra: &[(&str, &str)],
    reply: Option<&str>,
) -> (Option<i32>, String) {
    let args: Vec<OsString> = args.iter().map(|a| a.as_ref().to_owned()).collect();
    let mut terminal = Terminal::builder()
        .size(400, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .envs(extra.iter().copied())
        .current_dir(env.work_dir())
        .args(&args)
        .spawn(duscope_bin())
        .unwrap();
    if let Some(reply) = reply {
        terminal
            .wait_until(|screen| printed(screen).contains("Type yes"))
            .unwrap();
        terminal.send_str(reply).unwrap();
        terminal.send(Key::Enter).unwrap();
    }
    let status = terminal.wait_exit().unwrap();
    let screen = terminal.screen();
    let shown = screen.logical_text();
    let what = format!("{args:?} {extra:?}");
    assert_eq!(screen.title(), "", "{what}: a title was set:\n{shown}");
    assert_eq!(screen.bells(), 0, "{what}: a bell rang:\n{shown}");
    assert!(
        screen.unsupported().is_empty(),
        "{what}: {:?}:\n{shown}",
        screen.unsupported()
    );
    let drawn: Vec<char> = shown.chars().filter(|&c| c != '\n' && raw(c)).collect();
    assert!(drawn.is_empty(), "{what}: drawn {drawn:?}:\n{shown}");
    (status.code().and_then(|c| i32::try_from(c).ok()), shown)
}

#[test]
fn p5_cli_13_the_table_on_a_terminal_shows_a_names_escapes() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let (code, shown) = on_a_terminal(&env, &[&"top", &tree.root], &[], None);
    assert_eq!(code, Some(0), "{shown}");
    assert!(
        shown.lines().any(|line| line.ends_with(&tree.shown)),
        "no row ends with {:?}:\n{shown}",
        tree.shown
    );
}

#[test]
fn p5_cli_13_cleans_plan_on_a_terminal_shows_a_names_escapes() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let out = env
        .cmd()
        .arg("scan")
        .arg(&tree.root)
        .args(["--save", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The plan, then the prompt, answered no: nothing moved.
    let (_, shown) = on_a_terminal(&env, &[&"clean", &tree.item], &[], Some("no"));
    assert!(
        shown
            .lines()
            .any(|line| line.trim_start().starts_with("trash ") && line.ends_with(&tree.shown)),
        "no line of the plan names {:?}:\n{shown}",
        tree.shown
    );
    assert!(tree.item.join("file").exists());
}

#[test]
fn p5_cli_13_a_message_on_a_terminal_shows_a_names_escapes() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let missing = tree.item.join("missing");
    let (code, shown) = on_a_terminal(&env, &[&"top", &missing], &[], None);
    assert_eq!(code, Some(3), "{shown}");
    let message = format!("{}/missing does not exist", tree.shown);
    assert!(shown.contains(&message), "no {message:?}:\n{shown}");
}

/// A command line and the variables added to the test environment for it.
type Case<'a> = (&'a [&'a dyn AsRef<OsStr>], &'a [(&'a str, &'a str)]);

/// Whether `shown` holds the `--plain` record of the directory whose path
/// people are shown as `path`: the terminal moves to the next tab stop for
/// each tab between the fields, and the name's own tab and newline are
/// escapes.
fn has_record(shown: &str, path: &str) -> bool {
    shown.lines().any(|line| {
        line.strip_suffix(path)
            .is_some_and(|fields| fields.trim_end().ends_with(" dir"))
    })
}

#[test]
fn p5_cli_13_plain_on_a_terminal_writes_a_names_escapes_by_every_route() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let root = &tree.root;
    let cases: [Case<'_>; 5] = [
        (&[&"top", root, &"--plain"], &[]),
        // -o chooses plain, and the file is the terminal.
        (&[&"top", root, &"-o", &"/dev/tty"], &[]),
        (&[&"top", root, &"--plain", &"-o", &"/dev/stdout"], &[]),
        (&[&"top", root], &[("CI", "1")]),
        (&[&"top", root], &[("DUSCOPE_FORMAT", "plain")]),
    ];
    for (args, extra) in cases {
        let (code, shown) = on_a_terminal(&env, args, extra, None);
        assert_eq!(code, Some(0), "{shown}");
        assert!(
            has_record(&shown, &tree.shown),
            "{extra:?}: no record of {:?}:\n{shown}",
            tree.shown
        );
    }
    // The configuration's format.
    let config = env.xdg_config_home().join("duscope/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[defaults]\nformat = \"plain\"\n").unwrap();
    let (code, shown) = on_a_terminal(&env, &[&"top", root], &[], None);
    assert_eq!(code, Some(0), "{shown}");
    assert!(
        has_record(&shown, &tree.shown),
        "no record of {:?}:\n{shown}",
        tree.shown
    );
}

#[test]
fn p5_cli_13_a_png_is_refused_at_dev_tty_as_on_stdout() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let root = &tree.root;
    let cases: [&[&dyn AsRef<OsStr>]; 3] = [
        &[&"render", root, &"--format", &"png"],
        &[&"render", root, &"--format", &"png", &"-o", &"/dev/tty"],
        &[&"render", root, &"-o", &"/dev/stdout", &"--format", &"png"],
    ];
    for args in cases {
        let (code, shown) = on_a_terminal(&env, args, &[], None);
        assert_eq!(code, Some(2), "{shown}");
        assert!(shown.contains("a PNG is binary"), "{shown}");
    }
    // A character device that is no terminal takes it.
    let out = env
        .cmd()
        .arg("render")
        .arg(root)
        .args(["--format", "png", "-o", "/dev/null"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
