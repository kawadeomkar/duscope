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
//!   Thunar own), called through `dbus-send`, alone. Where no file manager
//!   answers (no session bus, no owner of the name, an error reply), or
//!   `dbus-send` cannot start, nothing else is started: the viewer shows
//!   the path of the folder that holds the entry instead.
//!
//! Both are built on every platform, and `super::reveal_commands` picks one
//! with `cfg!`, so the command lines of either are built and tested on the
//! other too.
//!
//! A path that is not absolute gets no command line: the path comes from a
//! scan's root, which a saved scan names for itself and any file may claim,
//! and `open` would read `-a/X.app` as its `-a` option, and a relative one
//! names whatever the working directory holds.

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

/// Finder's reveal: `open -R <path>`; none for a path that is not
/// absolute.
pub(super) fn finder(path: &Path) -> Vec<Vec<OsString>> {
    if !path.is_absolute() {
        return Vec::new();
    }
    vec![vec!["open".into(), "-R".into(), path.into()]]
}

/// The freedesktop file manager interface's `ShowItems`, through
/// `dbus-send`, alone; none for a path that is not absolute.
///
/// `--print-reply` makes `dbus-send` wait for the answer, so a call that
/// fails exits with a failure, which the viewer answers with the folder's
/// path. The startup id is empty: a terminal program has none to pass on.
pub(super) fn freedesktop(path: &Path) -> Vec<Vec<OsString>> {
    if !path.is_absolute() {
        return Vec::new();
    }
    vec![vec![
        "dbus-send".into(),
        "--session".into(),
        "--print-reply".into(),
        "--type=method_call".into(),
        "--dest=org.freedesktop.FileManager1".into(),
        "/org/freedesktop/FileManager1".into(),
        "org.freedesktop.FileManager1.ShowItems".into(),
        format!("array:string:{}", file_uri(path)).into(),
        "string:".into(),
    ]]
}

/// `path` as a `file://` URI, every byte but `/` and RFC 3986's unreserved
/// characters percent-encoded: a name need not be UTF-8, which a D-Bus
/// string must be, and a comma would split `dbus-send`'s array in two.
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

    /// The command lines for `path`: the file manager asked to show it, and
    /// nothing after.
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
    fn p4_tui_05_linux_shows_the_item_in_its_folder() {
        // A file, and a folder, selected in the folder holding it; the root,
        // which nothing holds, itself. Nothing follows: where no file
        // manager answers, nothing is opened (P5-WALK-10).
        for (path, uri) in [
            (
                "/home/alex/Downloads/setup.sh",
                "file:///home/alex/Downloads/setup.sh",
            ),
            ("/home/alex/Downloads", "file:///home/alex/Downloads"),
            ("/", "file:///"),
        ] {
            assert_eq!(lines(&freedesktop(Path::new(path))), [show_items(uri)]);
        }
    }

    #[test]
    fn p4_tui_05_no_command_line_hands_the_entry_to_an_opener() {
        let entry = Path::new("/home/alex/Downloads/Tool.AppImage");
        for commands in [finder(entry), freedesktop(entry)] {
            for line in &commands {
                let (program, args) = line.split_first().unwrap();
                let opens_entry = args.iter().any(|arg| arg == entry.as_os_str());
                let reveals = args.first().is_some_and(|arg| arg == "-R");
                assert!(!opens_entry || (program == "open" && reveals), "{line:?}");
            }
        }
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
