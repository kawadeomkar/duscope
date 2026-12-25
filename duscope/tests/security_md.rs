//! What SECURITY.md says of the process reads that are not the scan's: the
//! page follows the code that makes them.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn read(relative: &str) -> String {
    let path = root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The text with every run of whitespace made one space, so a sentence is
/// found however the page wraps it.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// macOS's Full Disk Access warning names the app that holds the grant,
/// found by reading the process's ancestors through libproc, other users'
/// included: SECURITY.md names the call, the flavor and the cap the code
/// uses, and says that another user's process is asked.
#[test]
fn p5_sec_22b_security_md_names_the_process_reads_of_the_full_disk_access_warning() {
    let source = read("crates/duscope-walk/src/platform/macos/volume.rs");
    let code = source.split("#[cfg(test)]").next().unwrap();
    assert!(
        code.contains("libc::proc_pidpath("),
        "host_app no longer asks proc_pidpath: say what it asks in SECURITY.md"
    );
    let flavors: Vec<&str> = code
        .match_indices("libc::PROC_PIDT")
        .map(|(at, _)| {
            let name = &code[at + "libc::".len()..];
            &name[..name
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap()]
        })
        .collect();
    assert!(!flavors.is_empty(), "no proc_pidinfo flavor in volume.rs");
    let cap = code
        .split("const MAX_ANCESTORS: usize = ")
        .nth(1)
        .and_then(|rest| rest.split(';').next())
        .unwrap();
    let page = one_line(&read("SECURITY.md"));
    let warning = page
        .split("the `full_disk_access_missing` warning names the app the grant belongs to")
        .nth(1)
        .expect("SECURITY.md does not say how the Full Disk Access warning finds its app");
    let paragraph = &warning[..warning.find("`explain`, and so").unwrap_or(warning.len())];
    for named in flavors.iter().map(|flavor| format!("`{flavor}`")).chain([
        "`proc_pidpath`".to_owned(),
        format!("at most {cap} levels up"),
        "another user's process".to_owned(),
    ]) {
        assert!(
            paragraph.contains(&named),
            "SECURITY.md's account of the warning's process reads lacks {named}: {paragraph}"
        );
    }
}

/// SECURITY.md's "No network" says which binaries the symbol test checks in
/// CI: the debug binary in the test jobs, the release binary in the platform
/// job (`just platform-tests`) and the `pixels` build in its job (`just
/// pixels`). Each recipe runs it.
#[test]
fn p5_sec_22b_security_md_says_which_binaries_the_symbol_test_checks() {
    let page = one_line(&read("SECURITY.md"));
    let section = page
        .split("### No network")
        .nth(1)
        .and_then(|rest| rest.split(" ### ").next())
        .expect("SECURITY.md has no \"No network\" section");
    for named in [
        "`duscope/tests/symbols.rs`",
        "the debug binary in its test jobs",
        "the release binary in its platform job",
        "the `pixels` build in its own",
        "A socket the process is given",
    ] {
        assert!(
            section.contains(named),
            "SECURITY.md's \"No network\" lacks {named:?}"
        );
    }
    let justfile = read("justfile");
    let recipe = |name: &str| -> String {
        justfile
            .lines()
            .skip_while(|line| *line != format!("{name}:"))
            .skip(1)
            .take_while(|line| line.starts_with(' ') || line.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        recipe("platform-tests")
            .contains("p5_sec_22b_the_release_binary_imports_no_network_socket_or_resolver_call"),
        "just platform-tests does not run the symbol test on the release binary"
    );
    let pixels = recipe("pixels");
    assert!(
        pixels.contains("--test symbols") && pixels.contains("p5_sec_22a_the_binary_imports_"),
        "just pixels does not run the symbol test on the pixels build"
    );
}

/// SECURITY.md puts a deep chain's time where it is spent: on macOS in the
/// kernel's opens; on Linux, where an open takes about as long at any
/// depth, in the walk's own test for a bind mount's cycle (`decide`,
/// through `DirHandle::on_path`), which compares a directory one by one
/// only with those nearest the root and finds a deeper one by its device,
/// inode and depth, so that a chain's time grows with its depth. A walk
/// whose test changes fails here, so that the page changes with it.
#[test]
fn p5_sec_22b_security_md_says_where_a_deep_chains_time_goes() {
    let walk = read("crates/duscope-walk/src/lib.rs");
    let body = |head: &str| {
        walk.split(head)
            .nth(1)
            .and_then(|rest| rest.split("\n    }\n").next())
            .unwrap_or_else(|| panic!("the walk has no {head:?}"))
            .to_owned()
    };
    let change = "say what a deep chain costs on Linux in SECURITY.md";
    assert!(
        body("    fn decide(").contains("dir.on_path(entry.dev, entry.ino)"),
        "decide no longer tests the entry with on_path: {change}"
    );
    let search = body("    fn search(");
    for step in [
        "deep.anchor.ancestors().any(",
        "deep.held.any_depth(",
        "self.deep_at(",
    ] {
        assert!(
            search.contains(step),
            "the cycle test no longer takes {step:?}: {change}"
        );
    }
    let page = one_line(&read("SECURITY.md"));
    let scan = page
        .split("- **A scan** takes memory and time that grow with the tree")
        .nth(1)
        .and_then(|rest| rest.split(" - **").next())
        .expect("SECURITY.md has no account of a scan's cost");
    for said in [
        "so on macOS that time is the kernel's for each open of a deep directory",
        "On Linux such an open takes about as long at any depth",
        "compares the directory one by one with those nearest the root",
        "grows with the logarithm of the depth",
        "as `du -s`'s does",
    ] {
        assert!(
            scan.contains(said),
            "SECURITY.md's account of a scan's cost lacks {said:?}"
        );
    }
}
