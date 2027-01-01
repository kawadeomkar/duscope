//! P5-DOC-03A: what the published texts say the code does, held to the code:
//! the exact pins of the library crates.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use cargo_metadata::MetadataCommand;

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
