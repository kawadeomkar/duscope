//! P5-CLI-14: an export of a saved scan whose file is damaged where its
//! rows are fails `index_corrupt` (exit 5) in every format, wherever the
//! damage lies: the rows before it written as they read, the failure last,
//! and no line for people that counts rows the export did not write. The
//! damage is done to a real save, at a page of rows the test finds in it.
//! An honest scan of a single file still exports its one row, and the line
//! for people counts the rows written, whatever a damaged count says.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use duscope_testkit::TestEnv;
use rusqlite::{Connection, OpenFlags};

/// The verb's line for people on success: `exported N entries as …`.
const SUMMARY: &str = "exported ";

/// A saved scan of a tree whose `files` rows take many pages: twelve
/// directories of sixty files, each with a long name, taken with `--attrs
/// full` for the owners a `qdirstat` export writes. The tree's root, the
/// scan's id and its file.
fn saved(env: &TestEnv) -> (PathBuf, String, PathBuf) {
    let root = env.tmp_dir().join("tree");
    for d in 0..12 {
        let dir = root.join(format!("d{d:02}"));
        fs::create_dir_all(&dir).unwrap();
        for f in 0..60 {
            let name = format!("a-file-with-a-long-name-{f:04}.bin");
            fs::write(dir.join(name), vec![b'x'; f % 7]).unwrap();
        }
    }
    let root = fs::canonicalize(root).unwrap();
    let out = env
        .cmd()
        .args(["scan", root.to_str().unwrap(), "--save", "--json"])
        .args(["--attrs", "full"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let scan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = scan["scan"]["id"].as_str().unwrap().to_owned();
    let file = env.index_dir().join("scans").join(format!("{id}.db"));
    assert!(file.is_file(), "{}", file.display());
    (root, id, file)
}

/// The pages of the saved scan `file` that hold rows of `table`, in key
/// order, and the file's bytes and page size: the leaves of the table's
/// b-tree, read from its root page down as `SQLite`'s file format lays them
/// out (an interior page: its type 0x05, its cells' count at 3, its
/// rightmost child at 8, then its cells' offsets, each cell a child's page
/// number first; a leaf: its type 0x0d).
fn leaves(file: &Path, table: &str) -> (Vec<usize>, Vec<u8>, usize) {
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let size: i64 = db
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .unwrap();
    let root: i64 = db
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )
        .unwrap();
    drop(db);
    let bytes = fs::read(file).unwrap();
    let size = usize::try_from(size).unwrap();
    let mut pages = Vec::new();
    let mut todo = vec![usize::try_from(root).unwrap()];
    let number = |at: &[u8]| usize::try_from(u32::from_be_bytes(at[..4].try_into().unwrap()));
    while let Some(page) = todo.pop() {
        let at = (page - 1) * size;
        let head = &bytes[at + usize::from(page == 1) * 100..at + size];
        match head[0] {
            0x0d => pages.push(page),
            0x05 => {
                let cells = usize::from(u16::from_be_bytes([head[3], head[4]]));
                // Children in key order, pushed last first.
                todo.push(number(&head[8..]).unwrap());
                for cell in (0..cells).rev() {
                    let offset = 12 + 2 * cell;
                    let cell = usize::from(u16::from_be_bytes([head[offset], head[offset + 1]]));
                    todo.push(number(&bytes[at + cell..]).unwrap());
                }
            }
            kind => panic!("page {page} of {table} is of type {kind:#x}"),
        }
    }
    (pages, bytes, size)
}

/// How a page of rows is damaged: 0xa5 over every cell, its header and its
/// cell pointers left whole, so that its first row's key reads as a huge
/// id, past every id the export reads, and `SQLite` ends the read there
/// without an error; 0xa5 over its type, the first byte of its header,
/// which `SQLite` fails to read; or 4096 bytes of 0xa5 from the middle of
/// the page on, into the next, over the cells that hold its first rows.
#[derive(Debug, Clone, Copy)]
enum Damage {
    Cells,
    Header,
    Run,
}

/// `bytes`, a saved scan's, with `damage` done to page `page` (from 1) of
/// `size` bytes, a leaf of a table.
fn damaged(bytes: &[u8], page: usize, size: usize, damage: Damage) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    let at = (page - 1) * size;
    let (start, stop) = match damage {
        Damage::Cells => {
            let cells = usize::from(u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]));
            (at + cells, at + size)
        }
        Damage::Header => (at, at + 1),
        Damage::Run => (at + size / 2, (at + size / 2 + 4096).min(bytes.len())),
    };
    bytes[start..stop].fill(0xa5);
    bytes
}

/// `export` of the scan `id` of `root` in `format`, and any more `args`.
fn export(env: &TestEnv, root: &Path, id: &str, format: &str, args: &[&str]) -> Output {
    env.cmd()
        .args(["export", root.to_str().unwrap(), "--scan", id])
        .args(["--format", format])
        .args(args)
        .output()
        .unwrap()
}

/// What an export wrote: its stdout's lines, as text (a `.gpscan` is
/// gzip).
fn lines(out: &Output) -> Vec<String> {
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The export `out` in `format` failed as a damaged index does: exit 5;
/// under NDJSON, which writes its failure as JSON, its last line the
/// error, `index_corrupt`, and in the other formats the failure on stderr,
/// worded as `index_corrupt` words it; and no line for people. Its lines
/// before the failure, which it returns, are fewer than `rows`.
fn failed(out: &Output, format: &str, rows: usize, what: &str) -> Vec<String> {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(5), "{what}: {stderr}");
    assert!(!stderr.contains(SUMMARY), "{what}: {stderr}");
    let mut lines = lines(out);
    if format == "ndjson" {
        let last = lines.pop().unwrap_or_default();
        let error: serde_json::Value = serde_json::from_str(&last).unwrap();
        assert_eq!(error["ok"], false, "{what}: {last}");
        assert_eq!(error["error"]["code"], "index_corrupt", "{what}: {last}");
    } else {
        assert!(
            stderr.starts_with("duscope: cannot read the index "),
            "{what}: {stderr}"
        );
    }
    assert!(lines.len() < rows, "{what}: {} lines", lines.len());
    lines
}

/// Where a page of rows in the middle of `files` is damaged, the export
/// fails `index_corrupt` in every format: where the page's first key reads
/// past every id the export reads (`Cells`, `Run`), which `SQLite` takes as
/// the end of the rows, as where `SQLite` fails to read the page (`Header`).
/// What NDJSON and CSV wrote before the failure is the scan's first rows,
/// as the export of the whole file writes them, and nothing after them.
#[test]
fn p5_cli_14_an_export_cut_short_by_a_damaged_page_fails_index_corrupt() {
    let env = TestEnv::new();
    let (root, id, file) = saved(&env);
    let formats = ["ndjson", "csv", "ncdu", "gpscan", "qdirstat"];
    let whole: Vec<Vec<String>> = formats
        .iter()
        .map(|format| {
            let out = export(&env, &root, &id, format, &[]);
            assert!(out.status.success(), "{format}");
            lines(&out)
        })
        .collect();
    let (pages, bytes, size) = leaves(&file, "files");
    assert!(
        pages.len() >= 4,
        "the files rows take {} pages",
        pages.len()
    );
    let page = pages[pages.len() / 2];
    for damage in [Damage::Cells, Damage::Header, Damage::Run] {
        fs::write(&file, damaged(&bytes, page, size, damage)).unwrap();
        for (format, whole) in formats.iter().zip(&whole) {
            let what = format!("{damage:?} {format}");
            let out = export(&env, &root, &id, format, &[]);
            if matches!(*format, "ndjson" | "csv") {
                let written = failed(&out, format, whole.len(), &what);
                assert_eq!(written, whole[..written.len()], "{what}");
            } else {
                failed(&out, format, usize::MAX, &what);
            }
        }
    }
    fs::write(&file, &bytes).unwrap();
}

/// An export to an `-o` file that a damaged page cuts short leaves no
/// file: the file is written whole or not at all, and the error is the
/// one line on stdout.
#[test]
fn p5_cli_14_an_export_to_a_file_cut_short_leaves_no_file() {
    let env = TestEnv::new();
    let (root, id, file) = saved(&env);
    let (pages, bytes, size) = leaves(&file, "files");
    let page = pages[pages.len() / 2];
    fs::write(&file, damaged(&bytes, page, size, Damage::Cells)).unwrap();
    let to = env.tmp_dir().join("out.ndjson");
    let out = export(&env, &root, &id, "ndjson", &["-o", to.to_str().unwrap()]);
    let written = failed(&out, "ndjson", usize::MAX, "-o");
    assert!(written.is_empty(), "{written:?}");
    assert!(!to.exists(), "{} was written", to.display());
    fs::write(&file, &bytes).unwrap();
}

/// 4096 bytes of 0xa5 at each twentieth of the file, as the damage was
/// first found: each export either writes every row of the scan and says
/// so, its line counting the rows it wrote, or fails `index_corrupt` with
/// no such line. A row whose values the damage changed and that still
/// reads is written as it reads: the file holds no checksum.
#[test]
fn p5_cli_14_an_export_of_a_damaged_scan_counts_only_rows_it_wrote() {
    let env = TestEnv::new();
    let (root, id, file) = saved(&env);
    let bytes = fs::read(&file).unwrap();
    let rows = {
        let out = export(&env, &root, &id, "ndjson", &[]);
        assert!(out.status.success());
        lines(&out).len()
    };
    let mut failures = 0;
    for twentieth in 1..20 {
        let at = bytes.len() * twentieth / 20;
        let mut copy = bytes.clone();
        let stop = (at + 4096).min(copy.len());
        copy[at..stop].fill(0xa5);
        fs::write(&file, &copy).unwrap();
        for format in ["ndjson", "csv"] {
            let what = format!("{twentieth}/20 {format}");
            let heading = usize::from(format == "csv");
            let out = export(&env, &root, &id, format, &[]);
            if !out.status.success() {
                failed(&out, format, rows + heading, &what);
                failures += 1;
                continue;
            }
            assert_eq!(lines(&out).len(), rows + heading, "{what}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            let count = stderr
                .lines()
                .find_map(|line| line.strip_prefix(SUMMARY))
                .and_then(|rest| rest.split(' ').next())
                .map(|n| n.replace(',', ""));
            assert_eq!(count, Some(rows.to_string()), "{what}: {stderr}");
        }
    }
    // The damage lands on rows at most of the twentieths.
    assert!(failures >= 10, "{failures} exports failed");
    fs::write(&file, &bytes).unwrap();
}

/// A scan of a single file stores the file as the root, with no directory
/// row above it: its export writes the one row, under NDJSON and CSV,
/// and says so, from a saved scan and from the scan the verb runs where no
/// saved one holds the file; the formats that write a directory's tree
/// refuse a file as before, a usage error.
#[test]
fn p5_cli_14_an_export_of_a_single_file_scan_writes_its_row() {
    let env = TestEnv::new();
    let dir = env.tmp_dir().join("single");
    fs::create_dir_all(&dir).unwrap();
    let dir = fs::canonicalize(dir).unwrap();
    let one = dir.join("one.txt");
    fs::write(&one, b"twelve bytes").unwrap();
    let out = env
        .cmd()
        .args(["scan", one.to_str().unwrap(), "--save", "--json"])
        .args(["--attrs", "full"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let scan: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = scan["scan"]["id"].as_str().unwrap().to_owned();
    for format in ["ndjson", "csv", "ncdu", "gpscan", "qdirstat"] {
        // A file no saved scan holds, which the verb scans and saves first.
        let alone = dir.join(format!("alone.{format}.txt"));
        fs::write(&alone, b"twelve bytes").unwrap();
        let unsaved = env
            .cmd()
            .args(["export", alone.to_str().unwrap(), "--format", format])
            .output()
            .unwrap();
        for (path, out) in [
            (&one, export(&env, &one, &id, format, &[])),
            (&alone, unsaved),
        ] {
            let what = format!("{format} {}", path.display());
            let stderr = String::from_utf8_lossy(&out.stderr);
            if !matches!(format, "ndjson" | "csv") {
                assert_eq!(out.status.code(), Some(2), "{what}: {stderr}");
                assert!(stderr.contains("is a file"), "{what}: {stderr}");
                continue;
            }
            assert!(out.status.success(), "{what}: {stderr}");
            assert!(
                stderr
                    .lines()
                    .any(|line| line.starts_with("exported 1 entries as ")),
                "{what}: {stderr}"
            );
            let mut lines = lines(&out);
            let row = lines.pop().unwrap_or_default();
            if format == "ndjson" {
                assert!(lines.is_empty(), "{what}: {lines:?}");
                let row: serde_json::Value = serde_json::from_str(&row).unwrap();
                assert_eq!(row["path"], path.to_str().unwrap(), "{what}: {row}");
                assert_eq!(row["kind"], "file", "{what}: {row}");
            } else {
                assert_eq!(lines.len(), 1, "{what}: the heading, {lines:?}");
                assert!(row.starts_with(path.to_str().unwrap()), "{what}: {row}");
            }
        }
    }
}

/// The line for people counts the rows the export wrote, not the counts
/// the entry's row stores: a root whose stored file count reads 999, its
/// rows whole, exports and says how many rows it wrote, in every format.
/// Those are every id from the entry's to its `last_id`, but in a
/// `.gpscan`, which leaves out files of no bytes: it writes fewer.
#[test]
fn p5_cli_14_the_exported_line_counts_the_rows_written() {
    let env = TestEnv::new();
    let (root, id, file) = saved(&env);
    let rows = lines(&export(&env, &root, &id, "ndjson", &[])).len();
    assert!(rows < 999, "{rows} rows");
    let db = Connection::open(&file).unwrap();
    db.execute("UPDATE dirs SET n_files = 999 WHERE id = 0", [])
        .unwrap();
    drop(db);
    for format in ["ndjson", "csv", "ncdu", "gpscan", "qdirstat"] {
        let out = export(&env, &root, &id, format, &[]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{format}: {stderr}");
        // Fewer than a thousand: no comma in the count. A .gpscan holds
        // the folders and files of some bytes alone.
        let written = if format == "gpscan" {
            let mut xml = String::new();
            std::io::Read::read_to_string(
                &mut flate2::read::GzDecoder::new(out.stdout.as_slice()),
                &mut xml,
            )
            .unwrap();
            xml.matches("<File ").count() + xml.matches("<Folder ").count()
        } else {
            rows
        };
        let said = format!("exported {written} entries as {format} ");
        assert!(
            stderr.lines().any(|line| line.starts_with(&said)),
            "{format}: {stderr}"
        );
        if matches!(format, "ndjson" | "csv") {
            let heading = usize::from(format == "csv");
            assert_eq!(lines(&out).len(), rows + heading, "{format}");
        }
    }
}
