//! P5-CLI-13: on a terminal, what people are shown of a file name (the
//! table, `clean`'s plan, a message on stderr) shows the characters that
//! would drive the terminal, or reorder, hide or break the text around them,
//! as escapes: no title is set, no bell rung, nothing sent that the terminal
//! cannot draw, and none of those characters drawn as it is.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::time::Duration;

use duscope_testkit::{TestEnv, duscope_bin};
use termlens::{Key, Terminal};

/// A name holding a CSI (a colour), an operating system command (the
/// window's title, ended by BEL), U+009B (C1's CSI, as UTF-8) with an
/// erase, DEL, a right-to-left override (U+202E: `cod.exe` reads `exe.doc`),
/// a zero-width space, a line separator, a tab, a newline, and a byte that is
/// not UTF-8.
const NAME: &[u8] = b"evil-\x1b[31mRED\x1b]0;PWNED\x07-\xc2\x9b2J-\x7f-\xe2\x80\xaecod.exe-\xe2\x80\x8b-\xe2\x80\xa8-\t-\n-\xff-end";

/// `NAME` as people are shown it.
const SHOWN: &str = "evil-\\x1b[31mRED\\x1b]0;PWNED\\x07-\\x9b2J-\\x7f-\\x202ecod.exe-\\x200b-\\x2028-\\x09-\\x0a-\u{fffd}-end";

/// `NAME` without the byte that is not UTF-8, for a filesystem that takes
/// only UTF-8 names (APFS), and how people are shown it.
const UTF8_NAME: &[u8] = b"evil-\x1b[31mRED\x1b]0;PWNED\x07-\xc2\x9b2J-\x7f-\xe2\x80\xaecod.exe-\xe2\x80\x8b-\xe2\x80\xa8-\t-\n-end";
const UTF8_SHOWN: &str = "evil-\\x1b[31mRED\\x1b]0;PWNED\\x07-\\x9b2J-\\x7f-\\x202ecod.exe-\\x200b-\\x2028-\\x09-\\x0a-end";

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

/// `duscope <args>` on a terminal, `reply` typed at its prompt if given:
/// its exit code and the text it showed, soft-wrapped lines joined. No title
/// is set, no bell rung, nothing sent that the terminal cannot draw, and no
/// character [`raw`] names drawn.
fn on_a_terminal(
    env: &TestEnv,
    args: &[&dyn AsRef<OsStr>],
    reply: Option<&str>,
) -> (Option<i32>, String) {
    let args: Vec<OsString> = args.iter().map(|a| a.as_ref().to_owned()).collect();
    let mut terminal = Terminal::builder()
        .size(400, 40)
        .timeout(Duration::from_secs(60))
        .env_clear()
        .envs(env.vars())
        .current_dir(env.work_dir())
        .args(&args)
        .spawn(duscope_bin())
        .unwrap();
    if let Some(reply) = reply {
        terminal
            .wait_until(|screen| screen.full_text().contains("Type yes"))
            .unwrap();
        terminal.send_str(reply).unwrap();
        terminal.send(Key::Enter).unwrap();
    }
    let status = terminal.wait_exit().unwrap();
    let screen = terminal.screen();
    let shown = screen.logical_text();
    assert_eq!(screen.title(), "", "a title was set:\n{shown}");
    assert_eq!(screen.bells(), 0, "a bell rang:\n{shown}");
    assert!(
        screen.unsupported().is_empty(),
        "{:?}:\n{shown}",
        screen.unsupported()
    );
    let drawn: Vec<char> = shown.chars().filter(|&c| c != '\n' && raw(c)).collect();
    assert!(drawn.is_empty(), "drawn {drawn:?}:\n{shown}");
    (status.code().and_then(|c| i32::try_from(c).ok()), shown)
}

#[test]
fn p5_cli_13_the_table_on_a_terminal_shows_a_names_escapes() {
    let env = TestEnv::new();
    let tree = Tree::new(&env);
    let (code, shown) = on_a_terminal(&env, &[&"top", &tree.root], None);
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
    let (_, shown) = on_a_terminal(&env, &[&"clean", &tree.item], Some("no"));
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
    let (code, shown) = on_a_terminal(&env, &[&"top", &missing], None);
    assert_eq!(code, Some(3), "{shown}");
    let message = format!("{}/missing does not exist", tree.shown);
    assert!(shown.contains(&message), "no {message:?}:\n{shown}");
}
