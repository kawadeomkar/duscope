//! P5-PKG-02: THIRD-PARTY-NOTICES, the licence texts of the crates the binary
//! ships, and the channels that carry it.
//!
//! `scripts/notices.py` writes the file from `cargo tree -p duscope -e normal
//! --target all` and the licence files of the crates' packages in the local
//! cargo registry; `--check` fails when the file is not what it would write.
//! The first test runs that check on the repository, with the cargo that runs
//! the tests and in the test process's own environment, as the tests that call
//! `cargo metadata` do: cargo reads its registry, offline. The others run the
//! script on made-up crates, with a stand-in for cargo that answers from files
//! and logs each call. None runs the duscope binary.
//!
//! The interpreter is `$PYTHON` when it is set, else `/usr/bin/python3` when it
//! exists (the system Python on macOS and Linux), else `python3` from `PATH`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use duscope_testkit::TestEnv;
use serde_json::json;

const NOTICES: &str = "THIRD-PARTY-NOTICES";
/// Where the .deb installs the file, beside README.md and copyright.
const DEB_PATH: &str = "usr/share/doc/duscope/THIRD-PARTY-NOTICES";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_owned()
}

fn read(relative: &str) -> String {
    fs::read_to_string(root().join(relative)).unwrap_or_else(|e| panic!("{relative}: {e}"))
}

fn python() -> OsString {
    if let Some(python) = std::env::var_os("PYTHON").filter(|p| !p.is_empty()) {
        return python;
    }
    let system = Path::new("/usr/bin/python3");
    if system.is_file() {
        system.into()
    } else {
        "python3".into()
    }
}

/// `python -I scripts/notices.py --root <workspace> <args>`, through `command`.
fn notices_py(mut command: Command, workspace: &Path, args: &[&str]) -> Output {
    let python = python();
    command
        .arg("-I")
        .arg(root().join("scripts/notices.py"))
        .arg("--root")
        .arg(workspace)
        .args(args);
    command.output().unwrap_or_else(|e| {
        panic!(
            "cannot run {}: {e}; set PYTHON to a Python 3.9 or later interpreter",
            python.to_string_lossy()
        )
    })
}

fn describe(out: &Output) -> String {
    format!(
        "exit status {:?}\n--- stdout\n{}--- stderr\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn p5_pkg_02_the_notices_file_holds_every_crate_the_binary_ships() {
    // The test process's environment, `CARGO` (set by cargo for its tests) and
    // `CARGO_HOME` included, so that the script runs the cargo of the build.
    let out = notices_py(Command::new(python()), &root(), &["--check"]);
    assert!(
        out.status.success(),
        "THIRD-PARTY-NOTICES is behind the shipped crates; run scripts/notices.py\n{}",
        describe(&out)
    );
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(said.contains("lists the "), "{}", describe(&out));
}

/// A made-up crate: its name, version, licence expression, files (path in the
/// package, contents), authors, repository (by default its own), the crates
/// it depends on (name, and the target a dependency is limited to) and
/// whether this machine's target builds it.
#[derive(Debug, Clone)]
struct Crate {
    name: &'static str,
    version: &'static str,
    licence: &'static str,
    files: Vec<(&'static str, String)>,
    authors: Vec<&'static str>,
    repository: Option<&'static str>,
    depends: Vec<(&'static str, Option<&'static str>)>,
    host: bool,
}

impl Crate {
    fn new(name: &'static str, version: &'static str, licence: &'static str) -> Self {
        Crate {
            name,
            version,
            licence,
            files: Vec::new(),
            authors: Vec::new(),
            repository: None,
            depends: Vec::new(),
            host: true,
        }
    }

    fn file(mut self, path: &'static str, text: &str) -> Self {
        self.files.push((path, text.to_owned()));
        self
    }
}

/// A workspace of made-up crates, and a stand-in for cargo that answers
/// `tree`, `metadata` and `-vV` for it from the files it writes, and logs
/// every call to `calls`. With `missing`, the calls that need every target's
/// packages fail as cargo does offline when one is not downloaded.
#[derive(Debug)]
struct Workspace {
    env: TestEnv,
    crates: Vec<Crate>,
    missing: bool,
}

const FAKE_CARGO: &str = r#"#!/bin/sh
# A stand-in for cargo: answers from the files beside it, and logs each call.
d=$(dirname "$0")
printf '%s\n' "$*" >> "$d/calls"
offline() {
  if [ -e "$d/missing" ]; then
    echo 'error: failed to download `objc2 v0.6.5`' >&2
    echo 'Caused by:' >&2
    echo '  attempting to make an HTTP request, but --offline was specified' >&2
    exit 101
  fi
}
case " $* " in
  *" -vV "*) printf 'cargo 1.89.0\nrelease: 1.89.0\nhost: x86_64-unknown-linux-gnu\n' ;;
  *" tree "*" --target all "*) offline; cat "$d/tree-all" ;;
  *" tree "*) cat "$d/tree-host" ;;
  *" metadata "*" --filter-platform x86_64-unknown-linux-gnu "*) cat "$d/metadata-host.json" ;;
  *" metadata "*) offline; cat "$d/metadata-all.json" ;;
  *) echo "the stand-in for cargo does not know: $*" >&2; exit 2 ;;
esac
"#;

impl Workspace {
    fn new(crates: Vec<Crate>) -> Self {
        let workspace = Workspace {
            env: TestEnv::new(),
            crates,
            missing: false,
        };
        fs::create_dir_all(workspace.dir()).unwrap();
        fs::create_dir_all(workspace.bin()).unwrap();
        let cargo = workspace.bin().join("cargo");
        fs::write(&cargo, FAKE_CARGO).unwrap();
        fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
        workspace.lay_out();
        workspace
    }

    /// The workspace root: the notices file and cargo's working directory.
    fn dir(&self) -> PathBuf {
        self.env.tmp_dir().join("workspace")
    }

    fn bin(&self) -> PathBuf {
        self.env.tmp_dir().join("bin")
    }

    fn package_dir(&self, krate: &Crate) -> PathBuf {
        self.env
            .tmp_dir()
            .join("registry")
            .join(format!("{}-{}", krate.name, krate.version))
    }

    fn notices(&self) -> String {
        fs::read_to_string(self.dir().join(NOTICES)).unwrap()
    }

    fn set_notices(&self, text: &str) {
        fs::write(self.dir().join(NOTICES), text).unwrap();
    }

    fn calls(&self) -> String {
        fs::read_to_string(self.bin().join("calls")).unwrap_or_default()
    }

    /// The packages on disk, and the answers of the stand-in for cargo.
    fn lay_out(&self) {
        let registry = self.env.tmp_dir().join("registry");
        let _ = fs::remove_dir_all(&registry);
        let member = self.dir().join("duscope");
        fs::create_dir_all(&member).unwrap();
        fs::write(member.join("Cargo.toml"), "").unwrap();
        let member_id = "path+file:///workspace/duscope#0.4.0";
        let mut all = vec![json!({
            "name": "duscope", "version": "0.4.0", "id": member_id, "source": null,
            "license": "MIT OR Apache-2.0", "license_file": null, "links": null, "authors": [],
            "repository": null, "manifest_path": member.join("Cargo.toml"),
        })];
        let mut host = all.clone();
        let mut tree_all = String::from("duscope v0.4.0 (/workspace/duscope)\n");
        let mut tree_host = tree_all.clone();
        for krate in &self.crates {
            let dir = self.package_dir(krate);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("Cargo.toml"), "").unwrap();
            for (path, text) in &krate.files {
                let file = dir.join(path);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                fs::write(file, text).unwrap();
            }
            let repository = krate.repository.map_or_else(
                || format!("https://example.com/{}", krate.name),
                str::to_owned,
            );
            let dependencies: Vec<serde_json::Value> = krate
                .depends
                .iter()
                .map(|(name, target)| {
                    json!({ "name": name, "req": "*", "kind": null, "target": target, "optional": false })
                })
                .collect();
            let package = json!({
                "name": krate.name, "version": krate.version,
                "id": format!("registry+https://github.com/rust-lang/crates.io-index#{}@{}", krate.name, krate.version),
                "source": "registry+https://github.com/rust-lang/crates.io-index",
                "license": krate.licence, "license_file": null, "links": null,
                "authors": krate.authors, "repository": repository,
                "dependencies": dependencies, "manifest_path": dir.join("Cargo.toml"),
            });
            // A proc-macro and a crate seen twice, as cargo tree prints them.
            let line = format!(
                "{} v{}\n{} v{} (*)\n",
                krate.name, krate.version, krate.name, krate.version
            );
            tree_all.push_str(&line);
            all.push(package.clone());
            if krate.host {
                tree_host.push_str(&line);
                host.push(package);
            }
        }
        let metadata = |packages: Vec<serde_json::Value>| {
            json!({ "packages": packages, "workspace_members": [member_id], "version": 1 })
                .to_string()
        };
        let bin = self.bin();
        fs::write(bin.join("tree-all"), tree_all).unwrap();
        fs::write(bin.join("tree-host"), tree_host).unwrap();
        fs::write(bin.join("metadata-all.json"), metadata(all)).unwrap();
        fs::write(bin.join("metadata-host.json"), metadata(host)).unwrap();
        let marker = bin.join("missing");
        if self.missing {
            fs::write(marker, "").unwrap();
        } else {
            let _ = fs::remove_file(marker);
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut command = self.env.command(python());
        command.env("CARGO", self.bin().join("cargo"));
        notices_py(command, &self.dir(), args)
    }

    fn write(&self) {
        let out = self.run(&[]);
        assert!(out.status.success(), "{}", describe(&out));
    }

    fn check(&self) -> Output {
        self.run(&["--check"])
    }
}

fn mit(holder: &str) -> String {
    format!(
        "MIT License\r\n\r\nCopyright (c) {holder}\r\n\r\nPermission is hereby granted, free of charge.   \r\n"
    )
}

const APACHE: &str = "\n\n                              Apache License\n\
                      Version 2.0, January 2004\n\n\tTERMS AND CONDITIONS\n\n";

#[test]
fn p5_pkg_02_a_crate_the_file_lacks_fails_the_check() {
    let alpha = Crate::new("alpha", "1.0.0", "MIT").file("LICENSE", &mit("Alpha"));
    let mut workspace = Workspace::new(vec![alpha.clone()]);
    workspace.write();
    let out = workspace.check();
    assert!(out.status.success(), "{}", describe(&out));

    // The shipped tree gains a crate.
    let beta = Crate::new("beta", "2.0.0", "Zlib")
        .file("LICENSE.md", "Copyright (c) Beta\n\nzlib terms\n");
    workspace.crates.push(beta);
    workspace.lay_out();
    let out = workspace.check();
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(
        stderr(&out).contains("missing: beta 2.0.0"),
        "{}",
        describe(&out)
    );
    assert!(
        stderr(&out).contains("run scripts/notices.py"),
        "{}",
        describe(&out)
    );

    // Rewritten, the file lists it; a crate gone from the tree fails too.
    workspace.write();
    assert!(
        workspace
            .notices()
            .contains("\nbeta 2.0.0 (Zlib)\n  LICENSE.md: text ")
    );
    workspace.crates = vec![alpha];
    workspace.lay_out();
    let out = workspace.check();
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(
        stderr(&out).contains("not shipped: beta 2.0.0"),
        "{}",
        describe(&out)
    );
}

#[test]
fn p5_pkg_02_a_changed_licence_text_fails_the_check() {
    let alpha = Crate::new("alpha", "1.0.0", "MIT OR Apache-2.0")
        .file("LICENSE-MIT", &mit("Alpha"))
        .file("LICENSE-APACHE", APACHE);
    let mut workspace = Workspace::new(vec![alpha]);
    workspace.write();
    let written = workspace.notices();

    // The package's text changes: its tag changes with it.
    workspace.crates[0].files[0].1 = mit("Alpha and Others");
    workspace.lay_out();
    let out = workspace.check();
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(
        stderr(&out).contains("differs: alpha 1.0.0 (MIT OR Apache-2.0)"),
        "{}",
        describe(&out)
    );

    // The file's copy changes under the same tag.
    workspace.crates[0].files[0].1 = mit("Alpha");
    workspace.lay_out();
    assert!(workspace.check().status.success());
    workspace.set_notices(&written.replace("Copyright (c) Alpha", "Copyright (c) Alph"));
    let out = workspace.check();
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(
        stderr(&out).contains("differs: alpha 1.0.0, the text of LICENSE-MIT"),
        "{}",
        describe(&out)
    );

    // Any other edit fails as well.
    workspace.set_notices(&written.replace("THIRD-PARTY NOTICES", "Third-party notices"));
    let out = workspace.check();
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(
        stderr(&out).contains("the text around the list differs"),
        "{}",
        describe(&out)
    );
}

#[test]
fn p5_pkg_02_each_licence_file_is_listed_and_each_text_held_once() {
    let sys = Crate::new("native-sys", "0.1.0", "MIT")
        .file("LICENSE.txt", &mit("Binding Authors"))
        .file("c_src/lib/v2/LICENSE", &mit("C Authors"))
        .file("c_src/lib/v3/LICENSE", &mit("C Authors"))
        .file("c_src/lib/license.c", "int licence;\n")
        .file("c_src/lib/.git/LICENSE", "not shipped\n");
    let crates = vec![
        Crate::new("alpha", "1.0.0", "MIT OR Apache-2.0")
            .file("LICENSE-MIT", &mit("Alpha"))
            .file("LICENSE-APACHE", APACHE)
            .file("README.md", "not a licence\n"),
        Crate::new("beta", "2.0.0", "Apache-2.0 OR MIT")
            .file("COPYRIGHT", "Copyright (c) Beta.\rAll rights reserved.\r")
            .file("LICENSE-APACHE", APACHE)
            .file("license.rs", "fn main() {}\n"),
        sys,
    ];
    let workspace = Workspace::new(crates);
    workspace.write();
    let notices = workspace.notices();

    // The workspace's own crate is not a third party.
    assert!(notices.contains("\nCRATES (3)\n"), "{notices}");
    assert!(!notices.contains("\nduscope 0.4.0"), "{notices}");
    // Every licence file of a package, at its top or below it; no source file
    // so named, nothing in a hidden directory, nothing else.
    for entry in [
        "alpha 1.0.0 (MIT OR Apache-2.0)\n  LICENSE-APACHE: text ",
        "beta 2.0.0 (Apache-2.0 OR MIT)\n  COPYRIGHT: text ",
        "native-sys 0.1.0 (MIT)\n  LICENSE.txt: text ",
        "  c_src/lib/v2/LICENSE: text ",
        "  c_src/lib/v3/LICENSE: text ",
    ] {
        assert!(notices.contains(entry), "no `{entry}` in\n{notices}");
    }
    for absent in [
        "README.md",
        "license.rs",
        "license.c",
        ".git",
        "not shipped",
    ] {
        assert!(!notices.contains(absent), "`{absent}` in\n{notices}");
    }
    // One block per distinct text, line endings (CRLF and lone CR) made LF and
    // trailing blanks removed: alpha's and beta's Apache text, and the C
    // library's two copies, are one each; musl's is the MIT text of a package
    // without a file.
    assert_eq!(notices.matches("\n==== text ").count(), 6, "{notices}");
    assert_eq!(notices.matches("Apache License\n").count(), 1, "{notices}");
    assert_eq!(
        notices.matches("Copyright (c) C Authors\n").count(),
        1,
        "{notices}"
    );
    assert!(!notices.contains('\r'), "{notices}");
    assert!(notices.contains("\nPermission is hereby granted, free of charge.\n"));
    assert!(
        notices.contains("\nCopyright (c) Beta.\nAll rights reserved.\n"),
        "lone CRs too"
    );
    assert!(notices.contains("\n\tTERMS AND CONDITIONS\n"), "tabs stay");
    // Each tag names the text that follows it.
    for line in notices.lines().filter(|l| l.contains(": text ")) {
        let key = line.rsplit(' ').next().unwrap();
        assert!(
            notices.contains(&format!("\n==== text {key} ====\n\n")),
            "no text {key}"
        );
    }
    // musl's C code, which no crate carries, is named after the crates.
    let musl = notices.find("\nmusl libc (MIT)").expect("musl");
    assert!(notices.find("\nC CODE THAT IS NOT A CRATE\n").unwrap() < musl);
    assert!(musl < notices.find("\nLICENCE TEXTS\n").unwrap());
    assert!(notices.contains("  Copyright © 2005-2020 Rich Felker, et al.\n"));
}

/// The start of regex-syntax's `src/unicode_tables/LICENSE-UNICODE`: the
/// licence of the Unicode data its tables hold.
const UNICODE_DATA: &str = "UNICODE, INC. LICENSE AGREEMENT - DATA FILES AND SOFTWARE\n\n\
                            COPYRIGHT AND PERMISSION NOTICE\n\n\
                            Copyright \u{a9} 1991-2018 Unicode, Inc. All rights reserved.\n";

#[test]
fn p5_pkg_02_a_licence_file_below_the_top_of_any_package_is_listed() {
    // A crate that compiles no native code, whose data tables carry their own
    // licence beside its code, below the top of its package.
    let tables = Crate::new("tables", "1.0.0", "MIT OR Apache-2.0")
        .file("LICENSE-MIT", &mit("Tables"))
        .file("LICENSE-APACHE", APACHE)
        .file("src/unicode_tables/LICENSE-UNICODE", UNICODE_DATA)
        .file("src/unicode_tables/age.rs", "pub const AGE: &[u8] = &[];\n");
    let mut workspace = Workspace::new(vec![tables]);
    workspace.write();
    let notices = workspace.notices();
    let entry = notices
        .split("\n\n")
        .find(|p| p.starts_with("tables 1.0.0 "))
        .unwrap_or_else(|| panic!("no tables entry in\n{notices}"));
    let files: Vec<&str> = entry.lines().skip(1).collect();
    assert_eq!(files.len(), 3, "{entry}");
    assert!(files[0].starts_with("  LICENSE-APACHE: text "), "{entry}");
    assert!(files[1].starts_with("  LICENSE-MIT: text "), "{entry}");
    let unicode = files[2]
        .strip_prefix("  src/unicode_tables/LICENSE-UNICODE: text ")
        .unwrap_or_else(|| panic!("{entry}"));
    let block = &notices[notices
        .find(&format!("==== text {unicode} ====\n"))
        .unwrap()..];
    assert!(
        block.contains("UNICODE, INC. LICENSE AGREEMENT - DATA FILES AND SOFTWARE\n"),
        "{block}"
    );
    assert!(
        block.contains("Copyright \u{a9} 1991-2018 Unicode, Inc."),
        "{block}"
    );
    assert!(!notices.contains("age.rs"), "{notices}");
    assert!(workspace.check().status.success());

    // Its text changing fails the check.
    workspace.crates[0].files[2].1 = UNICODE_DATA.replace("1991-2018", "1991-2024");
    workspace.lay_out();
    let out = workspace.check();
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(
        stderr(&out).contains("differs: tables 1.0.0 (MIT OR Apache-2.0)"),
        "{}",
        describe(&out)
    );
}

#[test]
fn p5_pkg_02_a_package_without_a_licence_file_takes_the_mit_text_it_allows() {
    let mut gamma = Crate::new("gamma", "0.4.0", "MIT/Apache-2.0");
    gamma.authors = vec!["Gamma Author <gamma@example.com>", "Second"];
    let workspace = Workspace::new(vec![gamma]);
    workspace.write();
    let notices = workspace.notices();
    let entry = "gamma 0.4.0 (MIT/Apache-2.0)\n  \
                 The package carries no licence file: the text given is the MIT licence's, which its\n  \
                 licence allows.\n  \
                 Copyright notice made from its manifest's authors (its licence files and sources hold none):\n    \
                 Copyright (c) Gamma Author, Second\n  \
                 Source: https://example.com/gamma\n  \
                 MIT, the licence's text: text ";
    assert!(notices.contains(entry), "{notices}");
    assert!(!notices.contains("gamma@example.com"), "{notices}");
    assert!(
        notices.contains("\nTHE SOFTWARE IS PROVIDED \"AS IS\""),
        "{notices}"
    );

    // A licence that cannot be read as MIT stops the script, file unwritten.
    for licence in [
        "Apache-2.0",
        "(MIT OR Apache-2.0) AND Unicode-3.0",
        "MIT WITH x",
    ] {
        let workspace = Workspace::new(vec![Crate::new("delta", "1.0.0", licence)]);
        let out = workspace.run(&[]);
        assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
        assert!(
            stderr(&out).contains("choose its text by hand"),
            "{}",
            describe(&out)
        );
        assert!(!workspace.dir().join(NOTICES).exists());
    }
}

/// An MIT text without a copyright line, as some crates ship theirs.
const MIT_NO_HOLDER: &str = "MIT License\n\nPermission is hereby granted, free of charge.\n";

/// The entry of a crate in a notices file: its paragraph.
fn entry_of<'a>(notices: &'a str, head: &str) -> &'a str {
    notices
        .split("\n\n")
        .find(|p| p.starts_with(head))
        .unwrap_or_else(|| panic!("no entry `{head}` in\n{notices}"))
}

#[test]
fn p5_pkg_02_a_crate_whose_texts_hold_no_copyright_notice_gets_one_and_says_whence() {
    let mut delta = Crate::new("delta", "1.0.0", "MIT")
        .file("LICENSE", MIT_NO_HOLDER)
        .file(
            "src/lib.rs",
            "// Copyright \u{a9} 2019 Delta Developers\n\
             //! The above copyright notice and this permission notice apply.\n\
             pub const KEY: &str = \"NSMetadataItemCopyrightKey\";\n\
             // Copyright notice: see LICENSE\n\
             /* Copyright (c) 2020 Delta Two */\n",
        )
        .file("src/more.rs", "// Copyright \u{a9} 2019 Delta Developers\n");
    delta.authors = vec!["Delta Author"];
    let mut epsilon = Crate::new("epsilon", "1.0.0", "MIT OR Apache-2.0")
        .file("LICENSE-MIT", MIT_NO_HOLDER)
        .file("LICENSE-APACHE", APACHE)
        .file("src/lib.rs", "fn f() {}\n");
    epsilon.authors = vec!["Eps Author <eps@example.com>", "Second Author"];
    // zeta names no authors, nor do its files; it depends on two crates of its
    // repository: mu only on Windows, eta on every target.
    let mut eta = Crate::new("eta", "1.0.0", "MIT").file("LICENSE", MIT_NO_HOLDER);
    eta.authors = vec!["Eta Author"];
    eta.repository = Some("https://example.com/shared");
    let mut mu = Crate::new("mu", "1.0.0", "MIT").file("LICENSE", MIT_NO_HOLDER);
    mu.authors = vec!["Mu Author"];
    mu.repository = Some("https://example.com/shared.git");
    let mut zeta = Crate::new("zeta", "1.0.0", "MIT");
    zeta.repository = Some("https://example.com/shared/");
    zeta.depends = vec![("mu", Some("cfg(windows)")), ("eta", None)];
    // theta names none either, and its one dependency is of another repository.
    let mut theta = Crate::new("theta", "1.0.0", "MIT").file("LICENSE", MIT_NO_HOLDER);
    theta.depends = vec![("iota", None)];
    let mut iota = Crate::new("iota", "1.0.0", "MIT").file("LICENSE", &mit("Iota"));
    iota.authors = vec!["Iota Author"];
    let mut workspace = Workspace::new(vec![delta, epsilon, eta, mu, zeta, theta, iota]);
    workspace.write();
    let notices = workspace.notices();

    // The notices its files hold, each once, with where it first appears.
    let entry = entry_of(&notices, "delta 1.0.0 ");
    assert!(
        entry.starts_with(
            "delta 1.0.0 (MIT)\n  \
             Copyright notices from its sources (its licence files hold none):\n    \
             Copyright \u{a9} 2019 Delta Developers (src/lib.rs:1)\n    \
             Copyright (c) 2020 Delta Two (src/lib.rs:5)\n  \
             LICENSE: text "
        ),
        "{entry}"
    );
    // Else one made from its manifest's authors, without their emails.
    let entry = entry_of(&notices, "epsilon 1.0.0 ");
    assert!(
        entry.starts_with(
            "epsilon 1.0.0 (MIT OR Apache-2.0)\n  \
             Copyright notice made from its manifest's authors (its licence files and sources hold none):\n    \
             Copyright (c) Eps Author, Second Author\n  \
             LICENSE-APACHE: text "
        ),
        "{entry}"
    );
    assert!(!notices.contains("eps@example.com"), "{notices}");
    // Else one made from the authors of a crate of its repository that it
    // depends on wherever it is built.
    let entry = entry_of(&notices, "zeta 1.0.0 ");
    assert!(
        entry.contains(
            "\n  Copyright notice made from the authors of eta 1.0.0, a dependency from the same\n  \
             repository (its licence files and sources hold none, and its manifest names no authors):\n    \
             Copyright (c) Eta Author\n  \
             Source: https://example.com/shared/\n"
        ),
        "{entry}"
    );
    // Else it says there is none.
    let entry = entry_of(&notices, "theta 1.0.0 ");
    assert!(
        entry.starts_with(
            "theta 1.0.0 (MIT)\n  \
             No copyright notice: its licence files and sources hold none, and neither its manifest nor a\n  \
             dependency from the same repository names authors.\n  \
             LICENSE: text "
        ),
        "{entry}"
    );
    // A crate whose text holds one gets nothing more.
    let entry = entry_of(&notices, "iota 1.0.0 ");
    assert!(
        entry.starts_with("iota 1.0.0 (MIT)\n  LICENSE: text "),
        "{entry}"
    );
    assert_eq!(entry.lines().count(), 2, "{entry}");
    assert!(workspace.check().status.success());

    // The check holds the entry to the sources it was made from.
    workspace.crates[0].files[1].1 = workspace.crates[0].files[1]
        .1
        .replace("2020 Delta Two", "2020 Delta Three");
    workspace.lay_out();
    let out = workspace.check();
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(
        stderr(&out).contains("differs: delta 1.0.0 (MIT)"),
        "{}",
        describe(&out)
    );
}

#[test]
fn p5_pkg_02_without_the_other_targets_packages_the_hosts_crates_are_checked() {
    let mut objc = Crate::new("objc", "0.6.5", "MIT").file("LICENSE", &mit("Objc"));
    objc.host = false;
    let alpha = Crate::new("alpha", "1.0.0", "MIT").file("LICENSE", &mit("Alpha"));
    let mut workspace = Workspace::new(vec![alpha, objc]);
    workspace.write();

    // The packages of another target are not on this machine.
    workspace.missing = true;
    workspace.lay_out();
    let out = workspace.check();
    assert!(out.status.success(), "{}", describe(&out));
    assert!(
        stderr(&out).contains("checked only the 1 crates of this machine's target"),
        "{}",
        describe(&out)
    );
    assert!(
        stderr(&out).contains("cargo fetch --locked"),
        "{}",
        describe(&out)
    );

    // The host's crates are still held to their texts.
    workspace.crates[0].files[0].1 = mit("Alpha and Others");
    workspace.lay_out();
    let out = workspace.check();
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(
        stderr(&out).contains("differs: alpha 1.0.0 (MIT)"),
        "{}",
        describe(&out)
    );

    // Writing needs every target's packages.
    let before = workspace.notices();
    let out = workspace.run(&[]);
    assert_eq!(out.status.code(), Some(1), "{}", describe(&out));
    assert!(
        stderr(&out).contains("run `cargo fetch --locked`"),
        "{}",
        describe(&out)
    );
    assert_eq!(workspace.notices(), before);
}

#[test]
fn p5_pkg_02_every_cargo_call_is_locked_and_offline() {
    let alpha = Crate::new("alpha", "1.0.0", "MIT").file("LICENSE", &mit("Alpha"));
    let mut workspace = Workspace::new(vec![alpha]);
    workspace.write();
    assert!(workspace.check().status.success());
    workspace.missing = true;
    workspace.lay_out();
    assert!(workspace.check().status.success());
    let calls = workspace.calls();
    assert!(calls.contains("tree "), "{calls}");
    assert!(calls.contains("metadata "), "{calls}");
    for call in calls.lines().filter(|c| *c != "-vV") {
        let args: Vec<&str> = call.split(' ').collect();
        assert!(
            args.contains(&"--locked") && args.contains(&"--offline"),
            "a cargo call that may reach the network or change Cargo.lock: {call}"
        );
    }
}

#[test]
fn p5_pkg_02_every_archive_deb_and_formula_carries_the_notices() {
    assert!(root().join(NOTICES).is_file(), "no {NOTICES} at the root");

    // The cargo-dist archives: `include`, relative to dist-workspace.toml.
    let dist: toml::Value = toml::from_str(&read("dist-workspace.toml")).unwrap();
    let include = dist
        .get("dist")
        .and_then(|d| d.get("include"))
        .and_then(toml::Value::as_array)
        .expect("dist-workspace.toml has no [dist] include");
    assert!(
        include.iter().any(|path| path.as_str() == Some(NOTICES)),
        "dist-workspace.toml's include: {include:?}"
    );

    // The .deb packages: an asset beside the copyright file.
    let manifest: toml::Value = toml::from_str(&read("duscope/Cargo.toml")).unwrap();
    let assets = ["package", "metadata", "deb", "assets"]
        .iter()
        .try_fold(&manifest, |value, key| value.get(key))
        .and_then(toml::Value::as_array)
        .expect("duscope/Cargo.toml has no [package.metadata.deb] assets");
    let asset = |source: &str| {
        assets.iter().find_map(|asset| {
            let asset = asset.as_array()?;
            (asset[0].as_str() == Some(source)).then(|| {
                asset
                    .iter()
                    .map(|v| v.as_str().unwrap().to_owned())
                    .collect::<Vec<_>>()
            })
        })
    };
    assert_eq!(
        asset(&format!("../{NOTICES}")),
        Some(vec![
            format!("../{NOTICES}"),
            DEB_PATH.to_owned(),
            "644".to_owned()
        ]),
        "{assets:?}"
    );
    assert_eq!(
        asset("../debian/copyright").map(|a| a[1].clone()),
        Some("usr/share/doc/duscope/copyright".to_owned())
    );

    // debian/copyright points to it, and names the C code no crate list holds.
    let copyright = read("debian/copyright");
    let comment: String = copyright
        .split("\n\n")
        .next()
        .unwrap()
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ");
    for needle in [
        &format!("/{DEB_PATH}"),
        "musl libc (MIT, Copyright 2005-2020 Rich Felker, et al.)",
        "the mimalloc allocator's C code (MIT, Copyright 2018-2025 Microsoft Corporation, Daan Leijen)",
    ] {
        assert!(
            comment.contains(needle),
            "debian/copyright's header lacks `{needle}`:\n{comment}"
        );
    }

    // The Homebrew formula installs it into the keg, beside the licence files
    // Homebrew copies there itself.
    let formula = read("packaging/homebrew/duscope.rb");
    let install = &formula[formula.find("def install").unwrap()..formula.find("test do").unwrap()];
    assert!(
        install.contains(&format!("prefix.install \"{NOTICES}\"")),
        "the formula's install does not ship {NOTICES}:\n{install}"
    );
}
