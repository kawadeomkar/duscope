//! P0-DOC-01: `docs/README.md`, the documentation index, links every document
//! in `docs/` and its subdirectories. The docs job's link check proves the
//! links resolve; only this test sees one missing.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::Path;

/// Each Markdown file under `dir`, as its path below `docs/` (`man/README.md`).
fn documents(dir: &Path, below: &str, out: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        let path = format!("{below}{name}");
        if entry.file_type().unwrap().is_dir() {
            documents(&entry.path(), &format!("{path}/"), out);
        } else if Path::new(&name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            out.push(path);
        }
    }
}

#[test]
fn p0_doc_01_docs_index_links_every_document() {
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs");
    let index = fs::read_to_string(docs.join("README.md")).unwrap();
    let mut all = Vec::new();
    documents(&docs, "", &mut all);
    let mut unlinked: Vec<String> = all
        .into_iter()
        .filter(|path| path != "README.md")
        .filter(|path| !index.contains(&format!("]({path})")))
        .collect();
    unlinked.sort();
    assert!(
        unlinked.is_empty(),
        "docs/README.md does not link {unlinked:?}"
    );
}
