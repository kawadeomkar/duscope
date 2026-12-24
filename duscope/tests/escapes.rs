//! P5-CLI-13: what people are shown of a file name, in a pipe or a file:
//! the table, `clean`'s plan and the messages on stderr show the characters
//! that would drive a terminal, or reorder, hide or break the text around
//! them, as escapes (`\x1b`, `\x202e`), and so does an SVG's title.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Output;

use duscope_testkit::TestEnv;

/// A name holding a CSI, an OSC title ended by BEL, U+009B (C1's CSI, as
/// UTF-8), DEL, a right-to-left override, a zero-width space, a zero-width
/// joiner, a byte order mark, a line separator, a paragraph separator, a
/// tab and a newline. Only UTF-8, which every filesystem takes.
const NAME: &[u8] = b"evil-\x1b[31mRED\x1b]0;T\x07-\xc2\x9b2J-\x7f-\xe2\x80\xaecod.exe-\xe2\x80\x8b\xe2\x80\x8d\xef\xbb\xbf-\xe2\x80\xa8\xe2\x80\xa9-\t-\n-end";

/// `NAME` as people are shown it.
const SHOWN: &str = "evil-\\x1b[31mRED\\x1b]0;T\\x07-\\x9b2J-\\x7f-\\x202ecod.exe-\\x200b\\x200d\\xfeff-\\x2028\\x2029-\\x09-\\x0a-end";

/// Whether `c` as it is would drive a terminal, or reorder, hide or break
/// the text around it.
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

/// `bytes` as UTF-8, checked to hold no character [`raw`] names but its
/// newlines.
fn shown(bytes: &[u8], which: &str) -> String {
    let text = String::from_utf8(bytes.to_vec()).unwrap_or_else(|e| panic!("{which}: {e}"));
    let drawn: Vec<char> = text.chars().filter(|&c| c != '\n' && raw(c)).collect();
    assert!(drawn.is_empty(), "{which}: raw {drawn:?} in {text:?}");
    text
}

/// `root/NAME/file` under the test's work directory: `root`, canonical.
fn tree(env: &TestEnv) -> PathBuf {
    let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    let dir = root.join(OsStr::from_bytes(NAME));
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("file"), "x").unwrap();
    root
}

/// `duscope <args>` in the table format, into a pipe.
fn table(env: &TestEnv, args: &[&OsStr]) -> Output {
    env.cmd()
        .args(args)
        .env("DUSCOPE_FORMAT", "table")
        .output()
        .unwrap()
}

#[test]
fn p5_cli_13_a_table_shows_a_names_escapes() {
    let env = TestEnv::new();
    let root = tree(&env);
    let out = table(&env, &["top".as_ref(), root.as_os_str()]);
    assert!(out.status.success());
    let stdout = shown(&out.stdout, "stdout");
    shown(&out.stderr, "stderr");
    let path = format!("{}/{SHOWN}", root.display());
    assert!(
        stdout.lines().any(|line| line.ends_with(&path)),
        "no row ends with {path:?}:\n{stdout}"
    );
}

#[test]
fn p5_cli_13_cleans_plan_shows_a_names_escapes() {
    let env = TestEnv::new();
    let root = tree(&env);
    let item = root.join(OsStr::from_bytes(NAME));
    let saved = env
        .cmd()
        .arg("scan")
        .arg(&root)
        .arg("--save")
        .output()
        .unwrap();
    assert!(saved.status.success());
    // A dry run: the plan, and nothing moved.
    let out = table(&env, &["clean".as_ref(), item.as_os_str()]);
    let stdout = shown(&out.stdout, "stdout");
    let stderr = shown(&out.stderr, "stderr");
    let path = format!("{}/{SHOWN}", root.display());
    assert!(
        stdout
            .lines()
            .any(|line| line.trim_start().starts_with("trash ") && line.ends_with(&path)),
        "no line of the plan names {path:?}:\n{stdout}{stderr}"
    );
    assert!(item.join("file").exists());
}

#[test]
fn p5_cli_13_a_message_on_stderr_shows_a_names_escapes() {
    let env = TestEnv::new();
    let root = tree(&env);
    let missing = root.join(OsStr::from_bytes(NAME)).join("missing");
    for format in ["table", "plain"] {
        let out = env
            .cmd()
            .arg("top")
            .arg(&missing)
            .env("DUSCOPE_FORMAT", format)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert!(out.stdout.is_empty());
        let stderr = shown(&out.stderr, "stderr");
        let message = format!("{}/{SHOWN}/missing does not exist", root.display());
        assert!(stderr.contains(&message), "{format}: {stderr}");
    }
}

#[test]
fn p5_cli_13_the_svgs_title_shows_a_paths_escapes() {
    let env = TestEnv::new();
    let root = tree(&env).join(OsStr::from_bytes(NAME));
    let svg = env.work_dir().join("tree.svg");
    let out = env
        .cmd()
        .arg("render")
        .arg(&root)
        .arg("-o")
        .arg(&svg)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let picture = fs::read_to_string(&svg).unwrap();
    let title = format!(
        "<title>{}/{SHOWN}</title>",
        root.parent().unwrap().display()
    );
    assert!(
        picture.lines().any(|line| line == title),
        "no {title:?} in:\n{picture}"
    );
}
