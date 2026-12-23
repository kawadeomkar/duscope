//! The command lines that show an entry in the desktop's file manager: the
//! entry selected in the folder that holds it, never opened. A path handed
//! to the system's opener (`open`, `xdg-open`) is opened with its default
//! handler, so an application, a script or an installer would run; these
//! reveal it instead, a folder as much as a file.
//!
//! - macOS: Finder's reveal, `open -R`, alone: it reveals what is at the
//!   path, or fails, whatever the folder holding it has become.
//! - Elsewhere: the freedesktop file manager interface's `ShowItems`
//!   (`org.freedesktop.FileManager1`, which Nautilus, Dolphin, Nemo and
//!   Thunar own), called through `dbus-send`; then, when that cannot
//!   start or the call fails (no session bus, or no file manager owns or can
//!   start the name), `xdg-open` on the `file://` URI of the folder that
//!   holds the entry, which opens that folder, never the entry. Only a
//!   folder that is a directory when the key is pressed, named without `..`
//!   and spelled, as is the path its links lead to, so that `xdg-open` and
//!   the program it hands the URI to read it back as that folder, is handed
//!   to `xdg-open`: the folder is the scan's, and may be a file by now.
//!
//! Both are built on every platform, and `super::reveal_commands` picks one
//! with `cfg!`, so the command lines of either are built and tested on the
//! other too.
//!
//! A path that is not absolute gets no command line: the path comes from a
//! scan's root, which a saved scan names for itself and any file may claim,
//! and `open` would read `-a/X.app` as its `-a` option, `xdg-open` a
//! `https://` path as a URL, and a relative one names whatever the working
//! directory holds.

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};

/// Finder's reveal: `open -R <path>`; none for a path that is not
/// absolute.
pub(super) fn finder(path: &Path) -> Vec<Vec<OsString>> {
    if !path.is_absolute() {
        return Vec::new();
    }
    vec![vec!["open".into(), "-R".into(), path.into()]]
}

/// The freedesktop file manager interface's `ShowItems`, through
/// `dbus-send`, then `xdg-open` on the `file://` URI of the folder holding
/// `path` (`path` itself when nothing holds it: the root) where
/// [`is_folder`] says it is one; none for a path that is not absolute.
///
/// `--print-reply` makes `dbus-send` wait for the answer, so a call that
/// fails exits with a failure and the folder is opened instead. The startup
/// id is empty: a terminal program has none to pass on.
pub(super) fn freedesktop(path: &Path) -> Vec<Vec<OsString>> {
    if !path.is_absolute() {
        return Vec::new();
    }
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(path);
    let mut lines = vec![vec![
        "dbus-send".into(),
        "--session".into(),
        "--print-reply".into(),
        "--type=method_call".into(),
        "--dest=org.freedesktop.FileManager1".into(),
        "/org/freedesktop/FileManager1".into(),
        "org.freedesktop.FileManager1.ShowItems".into(),
        format!("array:string:{}", file_uri(path)).into(),
        "string:".into(),
    ]];
    if is_folder(folder) {
        lines.push(vec!["xdg-open".into(), file_uri(folder).into()]);
    }
    lines
}

/// Whether `xdg-open`, given `folder`'s `file://` URI, would open `folder`
/// as a folder: a directory now (a link to one followed, as `xdg-open`
/// follows it), named without `..`, and spelled, as is the path its links
/// lead to, so that each program on the way reads it back as itself
/// ([`reads_back`]).
///
/// `xdg-open` opens anything else with its default handler, and the folder
/// is the scan's: the tree may have changed since, and a saved or imported
/// scan may name a file as a folder. A `..` is refused because a handler of
/// `xdg-open`'s may drop it with the name before it, as GIO does, where the
/// system goes up from wherever a link at that name leads, so the folder
/// checked need not be the one opened. A root duscope scans is resolved
/// first, so only a scan from elsewhere names one.
///
/// The path the folder's links lead to is held to the same rules: with no
/// desktop it knows, `xdg-open` asks `xdg-mime` for the folder's type, and
/// `xdg-mime` resolves the links in a command substitution, which drops
/// newlines at the end, then gives the type of the path left, a file's
/// perhaps, whose handler `xdg-open` would start on the folder.
///
/// The check is made as the key is pressed, and `xdg-open` and the program
/// it starts find the folder again later, after `dbus-send`'s call has
/// failed: a folder that someone else can replace may be opened as what
/// they put there, at any press, with no timing needed. The resolution and
/// the stat run on the thread that asks for the lines, the viewer's: on a
/// mount that does not answer, `o` waits for it.
fn is_folder(folder: &Path) -> bool {
    reads_back(folder)
        && !folder.components().any(|part| part == Component::ParentDir)
        && std::fs::canonicalize(folder).is_ok_and(|resolved| reads_back(&resolved))
        && std::fs::metadata(folder).is_ok_and(|meta| meta.is_dir())
}

/// Whether the programs that read `path` after `xdg-open` is handed its
/// `file://` URI read it back as `path`: UTF-8 with no Unicode
/// noncharacter, and with no backslash and no newline at the end.
///
/// The URI is one line, every byte but `/` and the unreserved encoded: with
/// no desktop it knows (i3, sway, SSH), `xdg-open` reads a bare path line
/// by line, and a second line that starts `file://` made it a URI to decode
/// into another path. Its own decoding of a URI, in the shell, keeps every
/// byte but two: a backslash, which `echo` in dash (Debian's and Ubuntu's
/// `sh`) reads as an escape (`\c` ends the path there), and newlines at the
/// end, which a command substitution drops. Elsewhere it hands the URI to
/// another program, which reads it itself: GIO's reader (GNOME, XFCE) keeps
/// every byte, but Qt's (KDE's `kde-open`, `qtxdg-mat`) and Python's (a
/// handler such as kitty's) read each byte that is not UTF-8, and Qt a
/// noncharacter, as U+FFFD, which names another path.
fn reads_back(path: &Path) -> bool {
    let spelling = path.as_os_str().as_bytes();
    !spelling.contains(&b'\\')
        && !spelling.ends_with(b"\n")
        && path
            .to_str()
            .is_some_and(|text| !text.chars().any(is_noncharacter))
}

/// One of Unicode's 66 noncharacters: U+FDD0 to U+FDEF, and the last two
/// code points of each plane (U+FFFE, U+FFFF, U+1FFFE, … U+10FFFF).
fn is_noncharacter(c: char) -> bool {
    let c = u32::from(c);
    (0xFDD0..=0xFDEF).contains(&c) || c & 0xFFFE == 0xFFFE
}

/// `path` as a `file://` URI, every byte but `/` and RFC 3986's unreserved
/// characters percent-encoded: a name need not be UTF-8, which a D-Bus
/// string must be, a comma would split `dbus-send`'s array in two, and
/// `xdg-open` reads a newline, `%`, `#` or `?` left raw as more than a name.
fn file_uri(path: &Path) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            uri.push('%');
            uri.push(char::from(HEX[usize::from(byte >> 4)]));
            uri.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    //! P4-TUI-05: `o` reveals the selection and never opens it, on both
    //! platforms' command lines, each built here whatever the platform.

    use std::ffi::{OsStr, OsString};
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    use duscope_testkit::TestEnv;

    use super::{file_uri, finder, freedesktop};

    /// The command lines as strings, for comparison.
    fn lines(commands: &[Vec<OsString>]) -> Vec<Vec<String>> {
        commands
            .iter()
            .map(|line| {
                line.iter()
                    .map(|arg| arg.to_string_lossy().into_owned())
                    .collect()
            })
            .collect()
    }

    /// The `dbus-send` call that shows the item `uri`.
    fn show_items(uri: &str) -> Vec<String> {
        [
            "dbus-send",
            "--session",
            "--print-reply",
            "--type=method_call",
            "--dest=org.freedesktop.FileManager1",
            "/org/freedesktop/FileManager1",
            "org.freedesktop.FileManager1.ShowItems",
            &format!("array:string:{uri}"),
            "string:",
        ]
        .map(String::from)
        .to_vec()
    }

    /// `rel`, made as folders under the test environment's temporary
    /// directory.
    fn folders(env: &TestEnv, rel: &str) -> PathBuf {
        let dir = env.tmp_dir().join(rel);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The command lines for `path` when its folder, `folder`, is opened
    /// should the file manager not show it: `xdg-open` with the folder's
    /// `file://` URI.
    fn shown_else_opened(path: &Path, folder: &Path) -> Vec<Vec<String>> {
        vec![
            show_items(&file_uri(path)),
            vec!["xdg-open".to_owned(), file_uri(folder)],
        ]
    }

    /// The path `uri` names, read back as RFC 3986 reads it: what follows
    /// `file://`, each `%XX` the byte it stands for. Fails on any byte left
    /// raw but `/` and the unreserved characters, and on lowercase hex.
    fn uri_path(uri: &str) -> Vec<u8> {
        let rest = uri.strip_prefix("file://").unwrap().as_bytes();
        let mut path = Vec::new();
        let mut at = 0;
        while let Some(&byte) = rest.get(at) {
            if byte == b'%' {
                let hex = std::str::from_utf8(&rest[at + 1..at + 3]).unwrap();
                assert!(
                    hex.bytes().all(|h| matches!(h, b'0'..=b'9' | b'A'..=b'F')),
                    "{uri}"
                );
                path.push(u8::from_str_radix(hex, 16).unwrap());
                at += 3;
            } else {
                assert!(
                    byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte),
                    "{uri}"
                );
                path.push(byte);
                at += 1;
            }
        }
        path
    }

    /// The command lines for `path` when its folder is never opened: the
    /// file manager asked to show it, and nothing after.
    fn shown_only(path: &Path) -> Vec<Vec<String>> {
        vec![show_items(&file_uri(path))]
    }

    #[test]
    fn p4_tui_05_macos_reveals_the_selection_with_open_r() {
        for path in [
            "/Users/alex/Downloads/Installer.pkg",
            "/Users/alex/Downloads/Tool.app",
            "/Users/alex/Downloads/run.command",
        ] {
            assert_eq!(
                lines(&finder(Path::new(path))),
                [["open", "-R", path].map(String::from).to_vec()]
            );
        }
    }

    #[test]
    fn p4_tui_05_linux_shows_the_item_then_falls_back_to_its_folder() {
        // The folders are made: only a folder that is one is opened
        // (P5-WALK-10's tests).
        let env = TestEnv::new();
        let downloads = folders(&env, "home/alex/Downloads");
        let alex = env.tmp_dir().join("home/alex");
        // A file: selected in its folder, else the folder opened.
        let setup = downloads.join("setup.sh");
        assert_eq!(
            lines(&freedesktop(&setup)),
            shown_else_opened(&setup, &downloads)
        );
        // A folder is revealed the same way, in the folder holding it.
        assert_eq!(
            lines(&freedesktop(&downloads)),
            shown_else_opened(&downloads, &alex)
        );
        // The root has no folder above it: the root itself.
        assert_eq!(
            lines(&freedesktop(Path::new("/"))),
            [
                show_items("file:///"),
                ["xdg-open", "file:///"].map(String::from).to_vec(),
            ]
        );
    }

    #[test]
    fn p4_tui_05_no_command_line_hands_the_entry_to_an_opener() {
        // The folder is made, so there is an `xdg-open` line to check: only
        // a folder that is one is opened (P5-WALK-10's tests). That line
        // takes a `file://` URI, so the entry's URI counts as the entry.
        let env = TestEnv::new();
        let entry = folders(&env, "home/alex/Downloads").join("Tool.AppImage");
        let entry_uri = file_uri(&entry);
        let mut opener_met = false;
        for commands in [finder(&entry), freedesktop(&entry)] {
            for line in &commands {
                let (program, args) = line.split_first().unwrap();
                opener_met |= program == "xdg-open";
                let opens_entry = args
                    .iter()
                    .any(|arg| arg == entry.as_os_str() || arg == entry_uri.as_str());
                let reveals = args.first().is_some_and(|arg| arg == "-R");
                assert!(!opens_entry || (program == "open" && reveals), "{line:?}");
            }
        }
        assert!(opener_met);
    }

    #[test]
    fn p4_tui_05_the_file_uri_keeps_any_name_in_one_array_element() {
        // Spaces, a comma (dbus-send's separator), `%`, `#`, `?` and bytes
        // that are not UTF-8 are encoded; `/` and the unreserved stay.
        let name = OsStr::from_bytes(b"/tmp/a b,c%d#e?f\xff\xc3\xa9~g-h_i.j");
        assert_eq!(
            file_uri(Path::new(name)),
            "file:///tmp/a%20b%2Cc%25d%23e%3Ff%FF%C3%A9~g-h_i.j"
        );
        let shown = &freedesktop(Path::new(name))[0][7];
        assert!(shown.to_str().is_some_and(|arg| !arg[13..].contains(',')));
    }

    #[test]
    fn p4_tui_05_a_path_that_is_not_absolute_gets_no_command_line() {
        // An option to `open` (`-a` names the application to open with,
        // `-R` would reveal its argument), a URL to `xdg-open`, or a name
        // the working directory resolves: none reaches a command line.
        for path in ["-a/X.app", "-R", "https://host/x", "Downloads/x", "x", ""] {
            let path = Path::new(path);
            assert_eq!(finder(path), Vec::<Vec<OsString>>::new(), "{path:?}");
            assert_eq!(freedesktop(path), Vec::<Vec<OsString>>::new(), "{path:?}");
            assert!(crate::reveal_commands(path).is_empty(), "{path:?}");
        }
    }

    #[test]
    fn p5_walk_10_a_folder_that_is_a_file_is_never_handed_to_xdg_open() {
        // The scan saw a folder that is a file now (the tree changed since),
        // or a saved or imported scan names a file as a folder: `xdg-open`
        // would open it with its default handler, a jar run, a page loaded.
        // A link to the file is followed by `xdg-open` as by the check.
        let env = TestEnv::new();
        let downloads = folders(&env, "Downloads");
        let jar = downloads.join("report.jar");
        fs::write(&jar, b"PK\x03\x04").unwrap();
        let link = downloads.join("to-report");
        symlink(&jar, &link).unwrap();
        for folder in [&jar, &link] {
            let path = folder.join("x");
            assert_eq!(lines(&freedesktop(&path)), shown_only(&path), "{path:?}");
        }
        // The file itself, the entry, is shown in its folder as before.
        assert_eq!(
            lines(&freedesktop(&jar)),
            shown_else_opened(&jar, &downloads)
        );
    }

    #[test]
    fn p5_walk_10_a_folder_that_is_not_there_is_never_handed_to_xdg_open() {
        // Gone since the scan, never there, or a link that leads nowhere:
        // what is put there before `xdg-open` starts would be opened.
        let env = TestEnv::new();
        let tmp = env.tmp_dir();
        let dangling = tmp.join("dangling");
        symlink(tmp.join("nowhere"), &dangling).unwrap();
        for folder in [tmp.join("gone"), tmp.join("gone/deeper"), dangling] {
            let path = folder.join("x");
            assert_eq!(lines(&freedesktop(&path)), shown_only(&path), "{path:?}");
        }
    }

    #[test]
    fn p5_walk_10_a_folder_named_through_dot_dot_is_never_handed_to_xdg_open() {
        // GIO, which `xdg-open` runs on GNOME, drops a `..` with the name
        // before it; the system goes up from where a link at that name
        // leads. So through `link/..` the folder the system finds, a
        // directory here, is not the one GIO would open, a file.
        let env = TestEnv::new();
        let top = folders(&env, "top");
        let deeper = folders(&env, "top/sub/deeper");
        folders(&env, "top/sub/report.jar");
        fs::write(top.join("report.jar"), b"PK\x03\x04").unwrap();
        symlink(&deeper, top.join("link")).unwrap();
        let folder = top.join("link/../report.jar");
        assert!(fs::metadata(&folder).unwrap().is_dir());
        let path = folder.join("x");
        assert_eq!(lines(&freedesktop(&path)), shown_only(&path));
        // Any `..`, one that both read alike included.
        let path = top.join("sub/../sub/x");
        assert_eq!(lines(&freedesktop(&path)), shown_only(&path));
    }

    #[test]
    fn p5_walk_10_a_folder_that_is_one_is_still_opened() {
        // A directory, and a link to one, which `xdg-open` follows too.
        let env = TestEnv::new();
        let downloads = folders(&env, "Downloads");
        let link = env.tmp_dir().join("dl");
        symlink(&downloads, &link).unwrap();
        for folder in [&downloads, &link] {
            let path = folder.join("setup.sh");
            assert_eq!(
                lines(&freedesktop(&path)),
                shown_else_opened(&path, folder),
                "{path:?}"
            );
        }
    }

    #[test]
    fn p5_walk_10_xdg_open_gets_the_folder_as_a_file_uri_that_reads_back_as_it() {
        // With no desktop it knows (i3, sway, SSH), `xdg-open` reads a path
        // line by line: one whose second line starts `file://` is a URI to
        // it, `%2E` a `.`, so the directory `q⏎file:///payload%2Ejar` was
        // opened as the jar `q⏎file:///payload.jar` beside it, and
        // `a⏎https:` was handed to the `https` handler. The folder's URI is
        // one line, every byte but `/` and the unreserved encoded, and names
        // it alone.
        let env = TestEnv::new();
        let att = folders(&env, "att");
        folders(&env, "att/q\nfile:/payload%2Ejar");
        fs::write(att.join("q\nfile:/payload.jar"), b"PK\x03\x04").unwrap();
        folders(&env, "att/a\nhttps:");
        // Every ASCII byte but `/` and `\`, a newline among them, and one
        // that is not ASCII.
        let every: String = (1..=0x7f_u8)
            .filter(|byte| !b"/\\".contains(byte))
            .map(char::from)
            .chain(['é'])
            .collect();
        folders(&env, &format!("att/{every}"));
        for (folder, spelled) in [
            (
                att.join("q\nfile:///payload%2Ejar"),
                "/q%0Afile%3A///payload%252Ejar",
            ),
            (att.join("a\nhttps:"), "/a%0Ahttps%3A"),
            (att.join(&every), "%7B%7C%7D~%7F%C3%A9"),
        ] {
            let path = folder.join("x");
            let commands = lines(&freedesktop(&path));
            assert_eq!(commands.len(), 2, "{commands:?}");
            assert_eq!(commands[0], show_items(&file_uri(&path)));
            let [program, uri] = &commands[1][..] else {
                panic!("{commands:?}")
            };
            assert_eq!(program, "xdg-open");
            assert!(
                uri.starts_with("file:///") && uri.ends_with(spelled),
                "{uri}"
            );
            assert_eq!(uri_path(uri), folder.as_os_str().as_bytes(), "{uri}");
        }
    }

    #[test]
    fn p5_walk_10_a_folder_xdg_open_would_read_as_another_is_never_handed_to_it() {
        // `xdg-open` with no desktop it knows turns a `file://` URI back
        // into a path in the shell, which keeps every byte but two: `echo`
        // in dash, Debian's and Ubuntu's `sh`, reads a backslash as an
        // escape (`\c` ends the path there), and a command substitution
        // drops newlines at the end. Beside the jar, each of these
        // directories would be opened as the jar, or as another path.
        let env = TestEnv::new();
        let att = folders(&env, "att");
        fs::write(att.join("payload.jar"), b"PK\x03\x04").unwrap();
        for name in [
            "payload.jar\\cZ",
            "payload.jar\n",
            "payload.jar\n\n",
            "a\\\\b",
        ] {
            let folder = folders(&env, &format!("att/{name}"));
            assert!(fs::metadata(&folder).unwrap().is_dir());
            let path = folder.join("x");
            assert_eq!(lines(&freedesktop(&path)), shown_only(&path), "{path:?}");
        }
        // A newline that is not at the end reads back as itself.
        let folder = folders(&env, "att/payload.jar\nZ");
        let path = folder.join("x");
        assert_eq!(
            lines(&freedesktop(&path)),
            shown_else_opened(&path, &folder)
        );
    }

    #[test]
    fn p5_walk_10_a_folder_qt_or_python_would_read_as_another_is_never_handed_to_xdg_open() {
        // Outside the shell `xdg-open` hands the URI on, and the program it
        // hands it to reads it: Qt's (`kde-open` in KDE, `qtxdg-mat` in
        // LXQt) and Python's readers (a handler such as kitty's) read each
        // byte that is not UTF-8, and Qt a Unicode noncharacter, as U+FFFD.
        // Beside the script `a<U+FFFD>`, each of these directories would be
        // opened as the script, and so would a link to one. APFS refuses
        // such names, so they are made on Linux alone.
        let env = TestEnv::new();
        let att = folders(&env, "att");
        if cfg!(target_os = "linux") {
            fs::write(att.join("a\u{FFFD}"), b"#!/bin/sh\n").unwrap();
            let mut refused: Vec<PathBuf> = [
                b"a\xff".as_slice(),
                b"a\xc3",
                b"a\xed\xa0\x80",
                b"a\xc0\xaf",
                "a\u{FFFE}".as_bytes(),
                "a\u{FFFF}".as_bytes(),
                "a\u{FDD0}".as_bytes(),
                "a\u{FDEF}".as_bytes(),
                "a\u{1FFFE}".as_bytes(),
                "a\u{10FFFF}".as_bytes(),
            ]
            .into_iter()
            .map(|name| att.join(OsStr::from_bytes(name)))
            .collect();
            for folder in &refused {
                fs::create_dir(folder).unwrap();
            }
            // A folder below one, its own name plain; a plain link to one,
            // which `xdg-mime` resolves; and links so named to a plain
            // folder, whose URI is what the readers read.
            let below = refused[0].join("sub");
            fs::create_dir(&below).unwrap();
            let link = att.join("plain-link");
            symlink(&refused[4], &link).unwrap();
            let plain = folders(&env, "att/plain");
            let named = [b"l\xff".as_slice(), "l\u{FFFE}".as_bytes()]
                .map(|name| att.join(OsStr::from_bytes(name)));
            for link in &named {
                symlink(&plain, link).unwrap();
            }
            refused.extend([below, link]);
            refused.extend(named);
            for folder in refused {
                assert!(fs::metadata(&folder).unwrap().is_dir());
                let path = folder.join("x");
                assert_eq!(lines(&freedesktop(&path)), shown_only(&path), "{path:?}");
            }
        }
        // The characters beside those, which every reader reads back as
        // themselves, are still opened.
        for name in [
            "b\u{FFFD}",
            "a\u{FDCF}",
            "a\u{FDF0}",
            "a\u{FFFC}",
            "a\u{10FFFD}",
        ] {
            let folder = folders(&env, &format!("att/{name}"));
            let path = folder.join("x");
            assert_eq!(
                lines(&freedesktop(&path)),
                shown_else_opened(&path, &folder),
                "{path:?}"
            );
        }
    }

    #[test]
    fn p5_walk_10_a_link_to_a_folder_xdg_open_would_read_as_another_is_never_handed_to_it() {
        // With no desktop it knows, `xdg-open` asks `xdg-mime` for the
        // folder's type, and `xdg-mime` resolves links in a command
        // substitution, which drops newlines at the end, then gives the
        // type of what is left: through a link spelled plainly to the
        // directory `tool.sh⏎` beside the script `tool.sh`, the script's
        // handler would be started on the folder. The path a link leads to
        // is held to the folder's own rules.
        let env = TestEnv::new();
        let att = folders(&env, "att");
        fs::write(att.join("tool.sh"), b"#!/bin/sh\n").unwrap();
        folders(&env, "att/tool.sh\n");
        folders(&env, "att/tool.sh\\cZ");
        symlink("tool.sh\n", att.join("clean-link")).unwrap();
        symlink(att.join("tool.sh\n"), att.join("absolute-link")).unwrap();
        symlink("clean-link", att.join("link-to-link")).unwrap();
        symlink("tool.sh\\cZ", att.join("backslash-link")).unwrap();
        // A link is held to them by its own name too: its URI is what
        // `xdg-open` decodes.
        let plain = folders(&env, "att/plain");
        symlink(&plain, att.join("named-link\n")).unwrap();
        symlink(&plain, att.join("named-link\\cZ")).unwrap();
        for link in [
            "clean-link",
            "absolute-link",
            "link-to-link",
            "backslash-link",
            "named-link\n",
            "named-link\\cZ",
        ] {
            let folder = att.join(link);
            assert!(fs::metadata(&folder).unwrap().is_dir());
            let path = folder.join("x");
            assert_eq!(lines(&freedesktop(&path)), shown_only(&path), "{path:?}");
        }
        // A newline at the end of a name the path goes through, and not at
        // the end of the path, reads back as itself.
        folders(&env, "att/tool.sh\n/sub");
        let folder = att.join("clean-link/sub");
        let path = folder.join("x");
        assert_eq!(
            lines(&freedesktop(&path)),
            shown_else_opened(&path, &folder)
        );
    }

    #[test]
    fn p5_walk_10_the_file_manager_is_asked_alone_whatever_the_folder_is() {
        // Nothing follows `ShowItems`: an opener would open the folder with
        // the default handler of folders, and the folder is the scan's, a
        // file by now perhaps, or spelled so that a program reads another
        // path. A directory, a link to one, a file, a folder gone, one named
        // through `..`, one spelled with a newline and `file:`, one with a
        // backslash: the one line each, as for the root.
        let env = TestEnv::new();
        let downloads = folders(&env, "Downloads");
        let jar = downloads.join("report.jar");
        fs::write(&jar, b"PK\x03\x04").unwrap();
        let link = env.tmp_dir().join("dl");
        symlink(&downloads, &link).unwrap();
        for folder in [
            downloads.clone(),
            link,
            jar,
            env.tmp_dir().join("gone"),
            downloads.join("../Downloads"),
            folders(&env, "att/q\nfile:/payload%2Ejar"),
            folders(&env, "att/payload.jar\\cZ"),
        ] {
            let path = folder.join("setup.sh");
            assert_eq!(lines(&freedesktop(&path)), shown_only(&path), "{path:?}");
        }
        for path in [Path::new("/"), &downloads] {
            assert_eq!(lines(&freedesktop(path)), shown_only(path), "{path:?}");
        }
    }

    #[test]
    fn p5_walk_10_finder_reveals_whatever_the_folder_is() {
        // macOS has no fallback that opens: `open -R` reveals its argument
        // and never opens it, so its line is the same whatever the folder
        // is now.
        let env = TestEnv::new();
        let tmp = env.tmp_dir();
        let jar = tmp.join("report.jar");
        fs::write(&jar, b"PK\x03\x04").unwrap();
        for path in [
            jar.join("x"),
            tmp.join("gone/x"),
            tmp.join("dir/../report.jar/x"),
        ] {
            assert_eq!(
                lines(&finder(&path)),
                [vec![
                    "open".to_owned(),
                    "-R".to_owned(),
                    path.to_str().unwrap().to_owned(),
                ]],
                "{path:?}"
            );
        }
    }

    #[test]
    fn p4_tui_05_this_platform_reveals_with_its_own_command_lines() {
        let path = Path::new("/srv/data/report.pdf");
        let expected = if cfg!(target_os = "macos") {
            finder(path)
        } else {
            freedesktop(path)
        };
        assert_eq!(crate::reveal_commands(path), expected);
    }
}
