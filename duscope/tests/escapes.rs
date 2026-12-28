//! P5-CLI-13: what people are shown of a file name, in a pipe or a file:
//! the table, `clean`'s plan, the messages on stderr and the treemap show
//! the characters that would drive a terminal, or reorder, hide or break the
//! text around them, as escapes (`\x1b`, `\x202e`), and a backslash
//! doubled; so does an SVG's title. `--plain` writes every field by the same
//! rule, whichever route chose it and wherever it goes; JSON carries the
//! name.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Output;

use duscope_testkit::TestEnv;

/// A name holding a CSI, an OSC title ended by BEL, U+009B (C1's CSI, as
/// UTF-8), DEL, a right-to-left override, a zero-width space, a zero-width
/// joiner, a byte order mark, a line separator, a paragraph separator, a
/// tab, a newline, and a backslash before what reads as an escape. Only
/// UTF-8, which every filesystem takes.
const NAME: &[u8] = b"evil-\x1b[31mRED\x1b]0;T\x07-\xc2\x9b2J-\x7f-\xe2\x80\xaecod.exe-\xe2\x80\x8b\xe2\x80\x8d\xef\xbb\xbf-\xe2\x80\xa8\xe2\x80\xa9-\t-\n-\\x1b-end";

/// `NAME` as people are shown it.
const SHOWN: &str = "evil-\\x1b[31mRED\\x1b]0;T\\x07-\\x9b2J-\\x7f-\\x202ecod.exe-\\x200b\\x200d\\xfeff-\\x2028\\x2029-\\x09-\\x0a-\\\\x1b-end";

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

/// `--plain`'s `bytes` as UTF-8, checked to hold no character [`raw`]
/// names but the tabs between its fields and the newlines after its
/// records.
fn records(bytes: &[u8], which: &str) -> String {
    let text = String::from_utf8(bytes.to_vec()).unwrap_or_else(|e| panic!("{which}: {e}"));
    let drawn: Vec<char> = text
        .chars()
        .filter(|&c| !matches!(c, '\t' | '\n') && raw(c))
        .collect();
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

/// `duscope <args>` with `vars` added to the test environment, into a pipe:
/// its stdout, once it has succeeded.
fn stdout_of(env: &TestEnv, args: &[impl AsRef<OsStr>], vars: &[(&str, &str)]) -> Vec<u8> {
    let out = env
        .cmd()
        .args(args)
        .envs(vars.iter().copied())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{:?} {vars:?}: {}",
        args.iter().map(AsRef::as_ref).collect::<Vec<&OsStr>>(),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

#[test]
fn p5_cli_13_plain_writes_a_names_escapes_by_every_route_to_every_destination() {
    let env = TestEnv::new();
    let root = tree(&env);
    let record = format!("\tdir\t{}/{SHOWN}", root.display());
    let top: [&OsStr; 2] = ["top".as_ref(), root.as_os_str()];
    let with = |more: &[&str]| -> Vec<OsString> {
        top.iter()
            .copied()
            .chain(more.iter().map(OsStr::new))
            .map(OsStr::to_owned)
            .collect()
    };
    let typed = stdout_of(&env, &with(&["--plain"]), &[]);
    let text = records(&typed, "--plain");
    assert!(
        text.lines().any(|line| line.ends_with(&record)),
        "no record ends with {record:?}:\n{text}"
    );
    // Plain as a pipe's default, and as CI and DUSCOPE_FORMAT choose it:
    // the same bytes.
    for vars in [&[][..], &[("CI", "1")], &[("DUSCOPE_FORMAT", "plain")]] {
        assert_eq!(stdout_of(&env, &top, vars), typed, "{vars:?}");
    }
    // To a file, plain as -o chooses it and as typed, and to /dev/stdout.
    let file = env.work_dir().join("top.tsv");
    let file = file.to_str().unwrap();
    for more in [&["-o", file][..], &["--plain", "-o", file]] {
        assert!(stdout_of(&env, &with(more), &[]).is_empty());
        assert_eq!(fs::read(file).unwrap(), typed, "{more:?}");
    }
    assert_eq!(
        stdout_of(&env, &with(&["--plain", "-o", "/dev/stdout"]), &[]),
        typed
    );
    // As the configuration's format chooses it.
    let config = env.xdg_config_home().join("duscope/config.toml");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "[defaults]\nformat = \"plain\"\n").unwrap();
    assert_eq!(stdout_of(&env, &top, &[]), typed);
    // JSON carries the name.
    let json = stdout_of(&env, &with(&["--json"]), &[]);
    let envelope: serde_json::Value = serde_json::from_slice(&json).unwrap();
    let path = [root.as_os_str().as_bytes(), b"/", NAME].concat();
    let path = String::from_utf8(path).unwrap();
    assert!(
        envelope["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == path.as_str()),
        "{envelope}"
    );
}

#[test]
fn p5_cli_13_every_plain_field_shows_a_names_escapes() {
    let env = TestEnv::new();
    let root = tree(&env);
    let item = root.join(OsStr::from_bytes(NAME));
    let path = format!("{}/{SHOWN}", root.display());
    let os = OsStr::new;
    // The path first, under --fields, with a heading and -0: one record
    // for each row, each of two fields.
    let out = stdout_of(
        &env,
        &[
            os("top"),
            root.as_os_str(),
            os("--plain"),
            os("-0"),
            os("--header"),
            os("--fields"),
            os("path,allocated_bytes"),
        ],
        &[],
    );
    // NUL ends each record; no newline is left in a field.
    assert!(!out.contains(&b'\n'));
    let ended: Vec<u8> = out
        .iter()
        .map(|&b| if b == 0 { b'\n' } else { b })
        .collect();
    let text = records(&ended, "top");
    let rows: Vec<&str> = text.lines().collect();
    assert_eq!(rows[0], "path\tallocated_bytes", "{text:?}");
    assert!(rows.iter().all(|r| r.split('\t').count() == 2), "{text:?}");
    assert!(
        rows.iter().any(|r| r.starts_with(&format!("{path}\t"))),
        "{text:?}"
    );
    // explain's name and value on each line.
    let out = stdout_of(&env, &[os("explain"), item.as_os_str(), os("--plain")], &[]);
    let text = records(&out, "explain");
    assert!(
        text.lines().any(|line| line == format!("path\t{path}")),
        "{text}"
    );
    // query's: a column's name, a text value and a BLOB.
    stdout_of(&env, &[os("scan"), root.as_os_str(), os("--save")], &[]);
    let sql = "SELECT CAST(name AS TEXT) AS \"a\tb\\\", name AS raw FROM dirs \
               WHERE CAST(name AS TEXT) LIKE 'evil-%'";
    let out = stdout_of(
        &env,
        &[
            os("query"),
            root.as_os_str(),
            os("--sql"),
            os(sql),
            os("--plain"),
            os("--header"),
        ],
        &[],
    );
    assert_eq!(
        records(&out, "query"),
        format!("a\\x09b\\\\\traw\n{SHOWN}\t{SHOWN}\n")
    );
}

#[test]
fn p5_cli_13_the_treemap_shows_zero_width_characters_and_a_backslash_as_escapes() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    let name = "zw-a\u{200b}b\u{200c}c\u{200d}d\u{2060}e\u{feff}f\\g";
    fs::create_dir_all(root.join(name)).unwrap();
    fs::write(root.join(name).join("file"), vec![0u8; 1 << 20]).unwrap();
    let out = env
        .cmd()
        .args(["scan", "--treemap", "always", "--threads", "2"])
        .arg(&root)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = shown(&out.stdout, "stdout");
    let label = "─ zw-a\\x200bb\\x200cc\\x200dd\\x2060e\\xfefff\\\\g · ";
    assert!(text.contains(label), "no {label:?} in:\n{text}");
}

/// Long names that hold, near their start, ESC, the text `\x1b`, and a
/// zero-width space, so that every place that cuts a name to its room
/// shows the start of each: the name, and its start as people are shown it.
const CUT: [(&str, &str); 3] = [
    ("c0-\u{1b}[31mRED-", "c0-\\x1b[31m"),
    ("bs-\\x1b-", "bs-\\\\x1b-"),
    ("zw-a\u{200b}b-", "zw-a\\x200bb-"),
];

/// What a cut name would show had it been escaped twice.
const TWICE: [&str; 3] = ["c0-\\\\x1b", "bs-\\\\\\\\x1b", "zw-a\\\\x200b"];

/// `root/NAME…/NAME…` for each of [`CUT`], each name 120 characters, the
/// files of sizes near enough that each box has room for a name's start.
fn cut_tree(env: &TestEnv) -> PathBuf {
    let long = |start: &str| format!("{start}{}", "x".repeat(120 - start.chars().count()));
    let root = fs::canonicalize(env.work_dir()).unwrap().join("cut");
    for (n, (start, _)) in CUT.iter().enumerate() {
        let dir = root.join(long(start));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(long(start)), vec![0u8; (8 - n) << 19]).unwrap();
    }
    root
}

#[test]
fn p5_cli_13_a_cut_name_shows_its_escapes_once_in_the_treemap_and_the_svgs_labels() {
    let env = TestEnv::new();
    let root = cut_tree(&env);
    // The treemap in the terminal: each box's title and tile's label.
    let out = env
        .cmd()
        .args(["scan", "--treemap", "always", "--threads", "2"])
        .arg(&root)
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let frame = shown(&out.stdout, "stdout");
    // The picture: each tile's label.
    let svg = env.work_dir().join("cut.svg");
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
    let labels = picture
        .lines()
        .filter(|line| line.contains("<text "))
        .collect::<Vec<_>>()
        .join("\n");
    for (which, text) in [("treemap", frame.as_str()), ("picture", labels.as_str())] {
        for (_, start) in CUT {
            assert!(text.contains(start), "{which}: no {start:?} in:\n{text}");
        }
        for twice in TWICE {
            assert!(!text.contains(twice), "{which}: {twice:?} in:\n{text}");
        }
    }
}

#[test]
fn p5_cli_13_a_plain_field_with_a_backslash_and_nothing_else_to_escape_shows_it_doubled() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    // A name that is only a backslash, and one with a backslash between
    // printable ASCII: no other character sends the field to the escape.
    for name in ["\\", "a\\b"] {
        fs::create_dir_all(root.join(name)).unwrap();
        fs::write(root.join(name).join("f"), "x").unwrap();
    }
    let out = stdout_of(
        &env,
        &[
            OsStr::new("top"),
            root.as_os_str(),
            OsStr::new("--plain"),
            OsStr::new("--fields"),
            OsStr::new("name,path"),
        ],
        &[],
    );
    let text = records(&out, "stdout");
    let root = root.display();
    for (name, shown) in [("\\", "\\\\"), ("a\\b", "a\\\\b")] {
        let record = format!("{shown}\t{root}/{shown}\n");
        assert!(
            text.contains(&record),
            "{name:?}: no {record:?} in:\n{text}"
        );
    }
}
