//! P5-DOC-03A: what the published texts say the code does, held to the code:
//! the exact pins of the library crates, the help of `--plain` and `-0`, and
//! the two limits `[defaults] max_age` sets.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Output;

use cargo_metadata::MetadataCommand;
use duscope_core::query::timegrammar;
use duscope_testkit::TestEnv;
use serde_json::Value;

/// The library crates promise no API at any version, so a build of the binary
/// from crates.io must take the libraries released with it: every dependency
/// of a workspace package on a published workspace crate asks for exactly the
/// workspace's version (`=X.Y.Z`), never a caret range a later library meets.
#[test]
fn p5_doc_03a_the_binary_pins_its_libraries_exactly() {
    let metadata = MetadataCommand::new()
        .manifest_path(concat!(env!("CARGO_MANIFEST_DIR"), "/../Cargo.toml"))
        .no_deps()
        .exec()
        .unwrap();
    let packages = metadata.workspace_packages();
    let libraries: BTreeSet<&str> = packages
        .iter()
        .filter(|p| p.name.as_str() != "duscope")
        .filter(|p| p.publish.as_ref().is_none_or(|r| !r.is_empty()))
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(libraries.len(), 5, "{libraries:?}");
    let binary = packages
        .iter()
        .find(|p| p.name.as_str() == "duscope")
        .unwrap();
    let exact = format!("={}", binary.version);
    let mut pins = 0;
    let mut loose = Vec::new();
    for package in &packages {
        for dep in &package.dependencies {
            if !libraries.contains(dep.name.as_str()) {
                continue;
            }
            pins += 1;
            if dep.req.to_string() != exact {
                loose.push(format!("{} -> {} {}", package.name, dep.name, dep.req));
            }
        }
    }
    assert!(
        loose.is_empty(),
        "these take a library at a range, not {exact}: {loose:?}"
    );
    // The binary depends on all five.
    let binary_deps: BTreeSet<&str> = binary
        .dependencies
        .iter()
        .map(|d| d.name.as_str())
        .filter(|name| libraries.contains(name))
        .collect();
    assert_eq!(binary_deps, libraries);
    assert!(pins >= libraries.len());
    // And each crate root says so.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for library in &libraries {
        let lib = root.join("crates").join(library).join("src/lib.rs");
        let text = fs::read_to_string(&lib).unwrap();
        let words = text
            .lines()
            .filter_map(|line| line.strip_prefix("//!"))
            .collect::<Vec<_>>()
            .join(" ");
        let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            words.contains("promises no API stability at any version"),
            "{}",
            lib.display()
        );
    }
}

/// `--plain` and `-0` say that each field is escaped as names are shown, and
/// that `--json` gives the exact bytes: `-0` is no `find -print0`.
#[test]
fn p5_doc_03a_plain_and_null_help_say_fields_are_escaped() {
    let env = TestEnv::new();
    let out = env.cmd().arg("--help").output().unwrap();
    assert!(out.status.success());
    let help = String::from_utf8(out.stdout).unwrap();
    // The paragraphs of a flag's long help, up to the next flag.
    let flag = |name: &str| -> String {
        let start = help
            .lines()
            .position(|line| line.trim() == name)
            .unwrap_or_else(|| panic!("no {name} in the help"));
        help.lines()
            .skip(start + 1)
            .take_while(|line| !line.trim_start().starts_with('-'))
            .collect::<Vec<_>>()
            .join(" ")
    };
    for (name, help) in [
        ("--plain", flag("--plain")),
        ("-0, --null", flag("-0, --null")),
    ] {
        let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for words in ["escaped as names are shown", r"\\", r"\x09", "--json gives"] {
            assert!(
                help.contains(words),
                "{name}'s help lacks {words:?}: {help}"
            );
        }
    }
}

fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// `args`, `hours` after the environment's clock.
fn at(env: &TestEnv, hours: i64, args: &[&str]) -> Output {
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    env.cmd()
        .env(
            "DUSCOPE_TEST_NOW",
            timegrammar::iso8601(now + hours * 3_600_000_000_000),
        )
        .args(args)
        .output()
        .unwrap()
}

/// `[defaults] max_age` is how old a saved scan may be before a verb warns
/// (`stale_index`), and how old it may be for `rescan` to read only what
/// changed: an older one is read again whole (`index_too_old`).
#[test]
fn p5_doc_03a_defaults_max_age_sets_the_warning_and_the_rescan_limit() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    for dir in ["a", "b/c"] {
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("f"), b"bytes").unwrap();
    }
    let config = env.xdg_config_home().join("duscope");
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join("config.toml"), "[defaults]\nmax_age = \"2h\"\n").unwrap();
    let path = root.to_str().unwrap();
    ok(&at(&env, 0, &["scan", path, "--save", "--json"]));
    let warned = |hours: i64| -> bool {
        ok(&at(&env, hours, &["top", path, "--no-save", "--json"]))["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "stale_index")
    };
    // Within the configured 2 h, no warning; past it, one, where the default
    // of 7 days would give none.
    assert!(!warned(1));
    assert!(warned(3));
    // The flag still wins over the file.
    let flagged = ok(&at(
        &env,
        3,
        &["top", path, "--no-save", "--max-age", "1d", "--json"],
    ));
    assert!(
        !flagged["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["code"] == "stale_index"),
        "{flagged}"
    );
    // An incremental rescan needs the file system's change history, which
    // only macOS keeps; elsewhere `rescan` reads the whole tree for that
    // reason first, whatever the scan's age.
    if duscope_walk::fsevents::current_event_id().is_some() {
        let old = ok(&at(&env, 3, &["rescan", path, "--json"]));
        assert_eq!(old["scan"]["incremental"], false, "{old}");
        assert_eq!(old["scan"]["fallback_reason"], "index_too_old", "{old}");
        // The rescan just saved is the newest, and young enough: it may
        // still be read whole for another reason (a tree this new is often
        // in the history's newest chunk), never for its age.
        let young = ok(&at(&env, 4, &["rescan", path, "--json"]));
        assert_ne!(young["scan"]["fallback_reason"], "index_too_old", "{young}");
    }
}
