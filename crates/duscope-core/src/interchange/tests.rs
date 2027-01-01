//! The exports' paths: what the formats that write each row's path hold
//! for it as the depth grows, and the paths they write for a name that is
//! not UTF-8 and for a scan of the root. P5-CORE-31: an export whose read
//! of the hard links a damaged key ends early fails.

use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use duscope_testkit::TestEnv;
use duscope_walk::MemProvider;

use super::flat::{self, Flat};
use super::{Paths, gpscan, ncdu, qdirstat};
use crate::CoreError;
use crate::index::Index;
use crate::index::reader::range::tests::{rekey, scanned};
use crate::index::reader::tests::small_index;
use crate::query::TreeView;

/// The root of [`chain`]'s scan.
const ROOT: &str = "/t";

/// The formats that write each row's path: CSV, NDJSON and `QDirStat`'s.
const FORMATS: [&str; 3] = ["csv", "ndjson", "qdirstat"];

/// A saved scan under `dir`, taken with `--attrs full`, that is a chain of
/// `d` directories: [`ROOT`] and below it, each the only entry of the one
/// before, a directory named `name`, with no file. Its rows are in the
/// writer's layout, as a scan that deep writes them (the reader's tests
/// build the same chain).
fn chain(dir: &Path, d: u32, name: &[u8]) -> PathBuf {
    let mut tree = MemProvider::new(ROOT);
    tree.dir("x");
    let file = small_index(dir, &tree, "abcdef012345", 1);
    let name = name.iter().fold(String::new(), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    });
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute_batch(&format!(
        "DELETE FROM files; DELETE FROM type_stats; \
         CREATE TEMP TABLE r AS SELECT * FROM dirs WHERE id = 0; \
         DELETE FROM dirs; \
         WITH RECURSIVE k(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM k WHERE i < {d} - 1) \
         INSERT INTO dirs (id, last_id, files_end, parent_id, depth, name, apparent, allocated, \
         cum_apparent, cum_allocated, cum_du_compatible, n_files, n_dirs, mtime, ctime, \
         max_mtime, dev, flags, errors) \
         SELECT i, {d} - 1, i, CASE WHEN i = 0 THEN NULL ELSE i - 1 END, i, \
         CASE WHEN i = 0 THEN (SELECT name FROM r) ELSE x'{name}' END, \
         0, 0, 0, ({d} - i) * 4096, ({d} - i) * 4096, 0, {d} - 1 - i, 0, 0, 0, \
         (SELECT dev FROM r), 0, NULL FROM k; \
         UPDATE scan_meta SET value = {d} WHERE key = 'n_entries'; \
         UPDATE scan_meta SET value = 'full' WHERE key = 'attrs'; \
         VACUUM;"
    ))
    .unwrap();
    drop(db);
    file
}

/// The bytes of all the paths of a chain of `d` directories with names of
/// `name` bytes: [`ROOT`]'s, then a slash and a name for each level below
/// it; and the deepest of them.
fn paths_of(d: u32, name: usize) -> (usize, usize) {
    let path = |level: usize| ROOT.len() + level * (1 + name);
    let levels = usize::try_from(d).unwrap();
    ((0..levels).map(path).sum(), path(levels - 1))
}

/// A writer that keeps only how many bytes it was given.
#[derive(Default)]
struct Count(usize);

impl Write for Count {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// `index` from its root, written in `format` to `out`, the rows' paths
/// built in `paths`.
fn export(
    index: &Index,
    format: &str,
    out: &mut dyn Write,
    paths: &mut Paths,
) -> Result<(), CoreError> {
    match format {
        "csv" => flat::write_with(index, 0, Flat::Csv, out, paths),
        "ndjson" => flat::write_with(index, 0, Flat::Ndjson, out, paths),
        _ => qdirstat::write_with(index, 0, "0.0.0", out, paths),
    }
}

/// The CSV, NDJSON and `QDirStat` exports of a chain of directories hold one
/// path for the rows they write, at two depths four times apart. What the
/// rows' paths hold ([`Paths::held`]) is counted as allocated, so the most
/// they held at once: at least the deepest path, which the export built,
/// and at most twice that path and an entry for each level, as the vectors
/// double when they grow; four times the depth holds at most eight times as
/// much. A path kept for each directory open holds the sum of the chain's
/// paths at its bottom, which grows with the square of the depth: 530 KB at
/// 250 levels, 32 times the bound, and 8.5 MB at 1,000, 129 times.
#[test]
fn p5_sec_18_an_exports_paths_grow_with_the_depth_not_its_square() {
    const NAME: usize = 16;
    let env = TestEnv::new();
    let mut held = Vec::new();
    for d in [250u32, 1_000] {
        let index =
            Index::open(&chain(&env.tmp_dir().join(d.to_string()), d, &[b'd'; NAME])).unwrap();
        let (all, deepest) = paths_of(d, NAME);
        let levels = usize::try_from(d).unwrap();
        let bound = 2 * (deepest + levels * std::mem::size_of::<(u32, usize)>());
        for format in FORMATS {
            let mut paths = Paths::default();
            let mut out = Count::default();
            export(&index, format, &mut out, &mut paths).unwrap();
            // Every row was written, with its whole path.
            assert!(out.0 > all, "{format}, {d} levels: {} bytes written", out.0);
            let most = paths.held();
            assert!(most >= deepest, "{format}, {d} levels: {most} bytes held");
            assert!(
                most <= bound,
                "{format}, {d} levels: {most} bytes held, more than {bound}"
            );
            held.push(most);
        }
    }
    let (shallow, deep) = held.split_at(FORMATS.len());
    for ((format, shallow), deep) in FORMATS.iter().zip(shallow).zip(deep) {
        assert!(
            *deep <= 8 * shallow,
            "{format}: {shallow} bytes held at 250 levels, {deep} at 1,000"
        );
    }
}

/// The index the exports' child process reads.
const EXPORT_INDEX: &str = "DUSCOPE_TEST_EXPORT_INDEX";

/// The chain the child process exports: its depth, and its names' bytes.
const DEEP: (u32, usize) = (2_000, 32);

/// The exports of a chain of 2,000 directories of 32-byte names, measured
/// from outside the code they measure, where the test above takes the
/// paths' own count: in a child process that does nothing else, the most
/// it holds resident grows by less than 16 MiB across the three, through
/// the writers the binary calls, where a path for each directory open,
/// 66 MB here, would raise it by four times that.
#[test]
fn p5_sec_18_a_deep_chains_exports_are_measured_from_outside() {
    if duscope_walk::peak_resident().is_none() {
        duscope_testkit::skip("this platform does not say how much memory a process held");
        return;
    }
    let env = TestEnv::new();
    let file = chain(&env.tmp_dir(), DEEP.0, &[b'd'; DEEP.1]);
    let child = "interchange::tests::p5_sec_18_the_exports_in_a_child_process";
    let out = env
        .command(std::env::current_exe().unwrap())
        .args(["--exact", child, "--ignored", "--test-threads", "1"])
        .env(EXPORT_INDEX, &file)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("1 passed"),
        "the child did not run: {stdout}"
    );
}

#[test]
#[ignore = "run in a child process by p5_sec_18_a_deep_chains_exports_are_measured_from_outside"]
fn p5_sec_18_the_exports_in_a_child_process() {
    // `--ignored` runs (the platform job) reach it without its parent.
    let Some(file) = std::env::var_os(EXPORT_INDEX).map(PathBuf::from) else {
        return;
    };
    let index = Index::open(&file).unwrap();
    let (all, _) = paths_of(DEEP.0, DEEP.1);
    let before = duscope_walk::peak_resident().unwrap();
    for format in FORMATS {
        let mut out = Count::default();
        match format {
            "csv" => flat::write(&index, 0, Flat::Csv, &mut out),
            "ndjson" => flat::write(&index, 0, Flat::Ndjson, &mut out),
            _ => qdirstat::write(&index, 0, "0.0.0", &mut out),
        }
        .unwrap();
        assert!(out.0 > all, "{format}: {} bytes written", out.0);
    }
    let grew = duscope_walk::peak_resident()
        .unwrap()
        .saturating_sub(before);
    assert!(
        grew < 16 << 20,
        "the exports raised the peak by {grew} bytes"
    );
}

/// The format the child process of
/// [`p5_sec_18_rows_not_utf_8_build_their_text_in_buffers_they_reuse`]
/// exports.
const EXPORT_FORMAT: &str = "DUSCOPE_TEST_EXPORT_FORMAT";

/// The chain whose rows' text the child processes export: its depth, and
/// its names' bytes, each 0xff, which is not UTF-8. Its deepest path is
/// 615 KB, 1.8 MB as text.
const NOT_UTF_8: (u32, usize) = (600, 1_024);

/// The most one export of [`NOT_UTF_8`] may raise its child's peak by.
const TEXT_PEAK: u64 = 24 << 20;

/// Each format's export of a chain of 600 directories whose names are 1 KiB
/// of the byte 0xff, each in a child process of its own, measured from
/// outside: what a row writes beside its path (the path as text, its
/// `path_raw`, the CSV record, the `QDirStat` line) is built in buffers
/// every row reuses, so that no export raises its peak by 24 MiB. A row of
/// this chain needs megabytes of text, a little more than the row before;
/// built anew for each row, the copies the rows freed stay resident with
/// macOS's allocator, and raised the peaks of a debug build by 51 to 60 MiB
/// (CSV), 40 to 48 (NDJSON) and 110 to 116 (`QDirStat`'s) in every run
/// measured, where the buffers reused raise them by 12 at most. No count of
/// the bytes the code holds sees those copies; only the child's peak does,
/// and on Linux it cannot: a test binary there allocates with glibc, under
/// which the copies raised the peaks by 3.3 MiB at most (none in NDJSON)
/// and the buffers reused by 0.5, in three debug runs of this test each
/// with the `cfg!` below removed, too close for any limit. So the check runs
/// on macOS only. glibc is the test binaries' allocator, not the release
/// builds': those for Linux allocate with mimalloc, which this test does
/// not measure. The three run at once: the test takes as long as the
/// slowest, 24 to 36 s in a debug build on a loaded Mac.
#[test]
fn p5_sec_18_rows_not_utf_8_build_their_text_in_buffers_they_reuse() {
    if !cfg!(target_os = "macos") {
        eprintln!("not run: with glibc the rows' copies barely raise a test binary's peak");
        return;
    }
    if duscope_walk::peak_resident().is_none() {
        duscope_testkit::skip("this platform does not say how much memory a process held");
        return;
    }
    let env = TestEnv::new();
    let file = chain(&env.tmp_dir(), NOT_UTF_8.0, &[0xff; NOT_UTF_8.1]);
    let child = "interchange::tests::p5_sec_18_an_export_in_a_child_process";
    let children: Vec<_> = FORMATS
        .into_iter()
        .map(|format| {
            let child = env
                .command(std::env::current_exe().unwrap())
                .args(["--exact", child, "--ignored", "--test-threads", "1"])
                .arg("--nocapture")
                .env(EXPORT_INDEX, &file)
                .env(EXPORT_FORMAT, format)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            (format, child)
        })
        .collect();
    let outs: Vec<_> = children
        .into_iter()
        .map(|(format, child)| (format, child.wait_with_output().unwrap()))
        .collect();
    // Every format's result, so that a failure shows them all.
    let mut failed = Vec::new();
    for (format, out) in outs {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        eprint!("{stderr}");
        if !out.status.success() || !stdout.contains("1 passed") {
            failed.push(format!("{format}: {stdout}{stderr}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
#[ignore = "run in a child process by p5_sec_18_rows_not_utf_8_build_their_text_in_buffers_they_reuse"]
fn p5_sec_18_an_export_in_a_child_process() {
    // `--ignored` runs (the platform job) reach it without its parent.
    let (Some(file), Ok(format)) = (
        std::env::var_os(EXPORT_INDEX).map(PathBuf::from),
        std::env::var(EXPORT_FORMAT),
    ) else {
        return;
    };
    let index = Index::open(&file).unwrap();
    let (all, _) = paths_of(NOT_UTF_8.0, NOT_UTF_8.1);
    let before = duscope_walk::peak_resident().unwrap();
    let mut out = Count::default();
    match format.as_str() {
        "csv" => flat::write(&index, 0, Flat::Csv, &mut out),
        "ndjson" => flat::write(&index, 0, Flat::Ndjson, &mut out),
        _ => qdirstat::write(&index, 0, "0.0.0", &mut out),
    }
    .unwrap();
    assert!(out.0 > all, "{format}: {} bytes written", out.0);
    let grew = duscope_walk::peak_resident()
        .unwrap()
        .saturating_sub(before);
    eprintln!("{format}: the export raised the peak by {grew} bytes");
    assert!(
        grew < TEXT_PEAK,
        "{format}: the export raised the peak by {grew} bytes"
    );
}

/// A saved scan of `/`, taken with `--attrs full`, holding a directory
/// whose name is not UTF-8, `ab` and the byte 0xff, a file in it whose name
/// a CSV field quotes, `x,"y"` and a line break, and a directory `c`.
fn odd_names(dir: &Path) -> Index {
    let mut tree = MemProvider::new("/");
    tree.dir(OsStr::from_bytes(b"ab\xff"));
    tree.file(OsStr::from_bytes(b"ab\xff/x,\"y\"\n"), 1);
    tree.dir("c");
    let file = small_index(dir, &tree, "abcdef012345", 1);
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute(
        "UPDATE scan_meta SET value = 'full' WHERE key = 'attrs'",
        [],
    )
    .unwrap();
    drop(db);
    Index::open(&file).unwrap()
}

/// `index` from its root in `format`, through the writers the binary calls.
fn exported(index: &Index, format: &str) -> String {
    let mut out = Vec::new();
    match format {
        "csv" => flat::write(index, 0, Flat::Csv, &mut out),
        "ndjson" => flat::write(index, 0, Flat::Ndjson, &mut out),
        _ => qdirstat::write(index, 0, "0.0.0", &mut out),
    }
    .unwrap();
    String::from_utf8(out).unwrap()
}

/// The rows of `text` among `rows`, each found by its start: those an
/// export wrote, in its format.
fn written<'a>(text: &str, rows: &[&'a str]) -> Vec<&'a str> {
    rows.iter()
        .copied()
        .filter(|row| text.contains(row))
        .collect()
}

/// Each NDJSON row's `path` and `path_raw`.
fn paths_and_raw(ndjson: &str) -> Vec<(String, Option<String>)> {
    ndjson
        .lines()
        .map(|line| {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            let text = |field: &str| row.get(field).and_then(|v| v.as_str()).map(str::to_owned);
            (text("path").unwrap(), text("path_raw"))
        })
        .collect()
}

/// A path that is not UTF-8 is written as text, one U+FFFD for each byte
/// that is not UTF-8 or character cut short, in CSV (quoted when the text
/// needs it) and in NDJSON, which adds its bytes in base64 as `path_raw`;
/// a path that is UTF-8 has no `path_raw`. `QDirStat`'s format writes the
/// byte as `%FF`. Every format is compared at once, so that a failure shows
/// them all.
#[test]
fn p5_sec_18_a_path_not_utf_8_exports_as_text_and_its_path_raw() {
    let env = TestEnv::new();
    let index = odd_names(&env.tmp_dir());
    let csv_rows = [
        "\n/ab\u{fffd},dir,1,",
        "\n\"/ab\u{fffd}/x,\"\"y\"\"\n\",file,2,",
        "\n/c,dir,1,",
    ];
    let qdirstat_lines = ["\nD\t/ab%FF\t", "\nF\tx,\"y\"%0A\t"];
    let row = |path: &str, raw: Option<&str>| (path.to_owned(), raw.map(str::to_owned));
    assert_eq!(
        (
            written(&exported(&index, "csv"), &csv_rows),
            paths_and_raw(&exported(&index, "ndjson")),
            written(&exported(&index, "qdirstat"), &qdirstat_lines),
        ),
        (
            csv_rows.to_vec(),
            vec![
                row("/", None),
                row("/ab\u{fffd}", Some("L2Fi/w==")),
                row("/ab\u{fffd}/x,\"y\"\n", Some("L2Fi/y94LCJ5Igo=")),
                row("/c", None),
            ],
            qdirstat_lines.to_vec(),
        )
    );
}

/// A scan of `/` writes its rows' paths with one `/` between the root and
/// a name, as below it, in every format that names a row by its path:
/// `/ab…` and `/c`, never `//ab…`. Every format is compared at once.
#[test]
fn p5_sec_18_a_scan_of_the_root_exports_one_slash_after_it() {
    let env = TestEnv::new();
    let index = odd_names(&env.tmp_dir());
    let csv = exported(&index, "csv");
    // The directories' records; the file's, quoted, holds a line break.
    let csv_dirs: Vec<&str> = csv
        .lines()
        .filter_map(|line| line.split_once(",dir,").map(|(path, _)| path))
        .collect();
    let ndjson: Vec<String> = paths_and_raw(&exported(&index, "ndjson"))
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let qdirstat = exported(&index, "qdirstat");
    let qdirstat_dirs: Vec<&str> = qdirstat
        .lines()
        .filter_map(|line| line.strip_prefix("D\t"))
        .filter_map(|line| line.split('\t').next())
        .collect();
    assert_eq!(
        (
            csv_dirs,
            written(&csv, &["\n\"/ab\u{fffd}/x,"]),
            ndjson,
            qdirstat_dirs
        ),
        (
            vec!["/", "/ab\u{fffd}", "/c"],
            vec!["\n\"/ab\u{fffd}/x,"],
            vec![
                "/".to_owned(),
                "/ab\u{fffd}".to_owned(),
                "/ab\u{fffd}/x,\"y\"\n".to_owned(),
                "/c".to_owned(),
            ],
            vec!["/", "/ab%FF", "/c"],
        )
    );
}

/// A saved scan under `dir` whose `files` rows take many pages: twelve
/// directories of sixty files, each with a long name.
fn many_pages(dir: &Path) -> PathBuf {
    let mut tree = MemProvider::new(ROOT);
    for d in 0..12 {
        tree.dir(format!("d{d:02}"));
        for f in 0..60 {
            tree.file(
                format!("d{d:02}/a-file-with-a-long-name-{f:04}.bin"),
                100 + f,
            );
        }
    }
    small_index(dir, &tree, "abcdef012345", 1)
}

/// `index` from entry `base` in `format`, any of the five, through the
/// writers the binary calls: what it wrote, or its error.
fn written_or(index: &Index, base: u32, format: &str) -> Result<Vec<u8>, CoreError> {
    let mut out = Vec::new();
    match format {
        "ncdu" => {
            let opts = ncdu::NcduOpts {
                progver: "0.0.0",
                timestamp: 0,
            };
            ncdu::write(index, base, &opts, &mut out)
        }
        "gpscan" => {
            let opts = gpscan::GpscanOpts {
                apparent: false,
                volume_path: b"/".to_vec(),
                volume_size: 0,
                free_space: 0,
                scan_time_ns: 0,
                app_version: "0.0.0",
            };
            gpscan::write(index, base, &opts, &mut out)
        }
        "qdirstat" => qdirstat::write(index, base, "0.0.0", &mut out),
        "csv" => flat::write(index, base, Flat::Csv, &mut out),
        _ => flat::write(index, base, Flat::Ndjson, &mut out),
    }
    .map(|()| out)
}

/// The root's `last_id` short of the scan's last id, at the end of a
/// directory's subtree, would have an export of the root read the rows up
/// to it and stop, every row after it left out: it fails instead, in
/// every format.
#[test]
fn p5_cli_14_an_export_of_the_root_reads_to_the_scans_last_id() {
    let env = TestEnv::new();
    let file = many_pages(&env.tmp_dir().join("saved"));
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute(
        "UPDATE dirs SET last_id = (SELECT last_id FROM dirs WHERE name = x'643035') WHERE id = 0",
        [],
    )
    .unwrap();
    // The owners a `qdirstat` export needs.
    db.execute(
        "UPDATE scan_meta SET value = 'full' WHERE key = 'attrs'",
        [],
    )
    .unwrap();
    drop(db);
    let index = Index::open(&file).unwrap();
    for format in ["ncdu", "gpscan", "qdirstat", "csv", "ndjson"] {
        let Err(CoreError::IndexCorrupt { message, .. }) = written_or(&index, 0, format) else {
            panic!("{format}: no IndexCorrupt");
        };
        assert!(message.contains("last_id"), "{format}: {message}");
    }
}

/// Damage anywhere in a saved scan, up to a page and a half of 0xa5: its
/// NDJSON export either writes every entry of the scan, or fails
/// `IndexCorrupt`, never Ok with fewer. (A row whose values the damage
/// changed and that still reads is written as it reads: the file holds no
/// checksum.) A file that fails to open fails every verb before it writes.
#[test]
fn p5_cli_14_an_export_of_a_damaged_scan_writes_every_row_or_fails() {
    use proptest::prelude::*;
    use proptest::test_runner::{RngSeed, TestRunner};

    let env = TestEnv::new();
    let file = many_pages(&env.tmp_dir().join("saved"));
    let bytes = std::fs::read(&file).unwrap();
    let rows = usize::try_from(Index::open(&file).unwrap().len()).unwrap();
    let copy = env.tmp_dir().join("damaged.db");
    let config = ProptestConfig {
        failure_persistence: None,
        rng_seed: RngSeed::Fixed(0x5c1_1400),
        ..ProptestConfig::with_cases(128)
    };
    TestRunner::new(config)
        .run(&(0..bytes.len(), 1usize..6144), |(start, len)| {
            let stop = (start + len).min(bytes.len());
            let mut damaged = bytes.clone();
            damaged[start..stop].fill(0xa5);
            std::fs::write(&copy, &damaged).unwrap();
            let Ok(index) = Index::open(&copy) else {
                return Ok(());
            };
            match written_or(&index, 0, "ndjson") {
                Ok(out) => prop_assert_eq!(
                    String::from_utf8_lossy(&out).lines().count(),
                    rows,
                    "damage at {}..{}",
                    start,
                    stop
                ),
                Err(e) => prop_assert!(
                    matches!(e, CoreError::IndexCorrupt { .. }),
                    "damage at {}..{}: {}",
                    start,
                    stop,
                    e
                ),
            }
            Ok(())
        })
        .unwrap();
}

/// A saved scan under `dir` with directories inside directories: [`ROOT`]
/// holds `a` and then `z`; `a` holds three files and then `b` and `c`, of
/// three files each; `z` holds one. Taken as if with `--attrs full`, for
/// the owners a `qdirstat` export needs. Each directory's id and `last_id`
/// by its name.
fn nested(dir: &Path) -> (PathBuf, std::collections::HashMap<String, (u32, u32)>) {
    let mut tree = MemProvider::new(ROOT);
    tree.dir("a");
    for f in 0..3 {
        tree.file(format!("a/f{f}"), 100);
    }
    for d in ["b", "c"] {
        tree.dir(format!("a/{d}"));
        for f in 0..3 {
            tree.file(format!("a/{d}/f{f}"), 100);
        }
    }
    tree.dir("z");
    tree.file("z/f0", 100);
    let file = small_index(dir, &tree, "abcdef012345", 1);
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute(
        "UPDATE scan_meta SET value = 'full' WHERE key = 'attrs'",
        [],
    )
    .unwrap();
    let mut stmt = db
        .prepare("SELECT name, id, last_id FROM dirs WHERE id > 0")
        .unwrap();
    let dirs = stmt
        .query_map([], |row| {
            let name: Vec<u8> = row.get(0)?;
            Ok((String::from_utf8(name).unwrap(), (row.get(1)?, row.get(2)?)))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    drop(stmt);
    drop(db);
    (file, dirs)
}

/// A directory's `last_id` short of the end of its subtree, at the end of
/// its first directory's, would have an export of it read the rows up to
/// that one's and stop, its later directories left out, with no error: the
/// row after the subtree it names is one of the directory's own. It fails
/// instead, in every format, as the root's `last_id` does (above). The
/// row after an honest subtree is a later directory of the one above it,
/// or there is none: the exports of `b`, `c` and `z` hold each.
#[test]
fn p5_cli_14_an_export_of_a_directory_reads_to_the_end_of_its_subtree() {
    let env = TestEnv::new();
    let (file, dirs) = nested(&env.tmp_dir().join("saved"));
    let formats = ["ncdu", "gpscan", "qdirstat", "csv", "ndjson"];
    {
        let index = Index::open(&file).unwrap();
        for (name, rows) in [("a", 12), ("b", 4), ("c", 4), ("z", 2)] {
            let (id, _) = dirs[name];
            for format in formats {
                let out = written_or(&index, id, format)
                    .unwrap_or_else(|e| panic!("{name} {format}: {e}"));
                if format == "ndjson" {
                    let lines = String::from_utf8_lossy(&out).lines().count();
                    assert_eq!(lines, rows, "{name}");
                }
            }
        }
    }
    let ((a, _), (_, b_last)) = (dirs["a"], dirs["b"]);
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute("UPDATE dirs SET last_id = ?1 WHERE id = ?2", [b_last, a])
        .unwrap();
    drop(db);
    let index = Index::open(&file).unwrap();
    for format in formats {
        let Err(CoreError::IndexCorrupt { message, .. }) = written_or(&index, a, format) else {
            panic!("{format}: no IndexCorrupt");
        };
        assert!(message.contains("parent_id"), "{format}: {message}");
    }
}

/// A file's row is read with its parent's, looked up by the parent's id,
/// which `SQLite` finds through the `dirs` table's interior pages, where a
/// range of rows is read through their child pointers alone. A damaged
/// divider key there, read as 0, has every lookup of a directory in the
/// first leaf miss while a range still reads it: each file under one of
/// them is read with no parent's depth. Only the root of a scan of a single
/// file has no parent row; any other file with none fails `IndexCorrupt`,
/// where giving it depth 0 would export every row with exit 0, the files
/// at the wrong depth.
#[test]
fn p5_cli_14_a_file_whose_parent_row_is_not_found_fails() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new(ROOT);
    for d in 0..300 {
        let dir = format!("a-directory-with-a-long-name-{d:04}");
        tree.dir(dir.clone());
        tree.file(format!("{dir}/f"), 100);
    }
    let file = small_index(&env.tmp_dir().join("saved"), &tree, "abcdef012345", 1);
    let whole = written_or(&Index::open(&file).unwrap(), 0, "ndjson").unwrap();
    assert_eq!(String::from_utf8_lossy(&whole).lines().count(), 601);
    let db = rusqlite::Connection::open(&file).unwrap();
    let size: usize = db
        .query_row("PRAGMA page_size", [], |row| row.get::<_, i64>(0))
        .map(|n| usize::try_from(n).unwrap())
        .unwrap();
    let root: usize = db
        .query_row(
            "SELECT rootpage FROM sqlite_schema WHERE type = 'table' AND name = 'dirs'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .map(|n| usize::try_from(n).unwrap())
        .unwrap();
    drop(db);
    let mut bytes = std::fs::read(&file).unwrap();
    // A table's interior page: its type 0x05, its cells' offsets from 12,
    // each cell a child's page number and then its divider key, a varint.
    let at = (root - 1) * size;
    let head = at + usize::from(root == 1) * 100;
    assert_eq!(bytes[head], 0x05, "the dirs table's root page is a leaf");
    let cell = at + usize::from(u16::from_be_bytes([bytes[head + 12], bytes[head + 13]]));
    bytes[cell + 4] = 0;
    std::fs::write(&file, &bytes).unwrap();
    let index = Index::open(&file).unwrap();
    let Err(CoreError::IndexCorrupt { message, .. }) = written_or(&index, 0, "ndjson") else {
        panic!("no IndexCorrupt");
    };
    assert!(message.contains("is the id of no directory"), "{message}");
}

/// P5-CORE-31: a saved scan under `dir` of a tree on disk whose hard links
/// take many pages of `shared_members`: `a/` holds 700 files, and `b/` a
/// second link of each.
fn linked(dir: &Path) -> PathBuf {
    let root = fs::canonicalize(dir.parent().unwrap())
        .unwrap()
        .join("linked");
    for side in ["a", "b"] {
        fs::create_dir_all(root.join(side)).unwrap();
    }
    for f in 0..700 {
        let name = format!("f{f:04}");
        fs::write(root.join("a").join(&name), b"x").unwrap();
        fs::hard_link(root.join("a").join(&name), root.join("b").join(&name)).unwrap();
    }
    scanned(&root, dir)
}

/// An export of a scan whose read of `shared_members` a damaged key ends
/// early fails `IndexCorrupt` at the first file of two links it read no
/// inode for, in every format, where ncdu's wrote those files without
/// their inode and link count; the honest scan writes each file's.
#[test]
fn p5_core_31_an_export_whose_read_of_the_links_is_cut_short_fails() {
    let env = TestEnv::new();
    let file = linked(&env.tmp_dir().join("saved"));
    let index = Index::open(&file).unwrap();
    let ncdu = String::from_utf8(written_or(&index, 0, "ncdu").unwrap()).unwrap();
    assert_eq!(ncdu.matches("\"hlnkc\":true").count(), 1_400, "{ncdu}");
    drop(index);
    let first = rekey(&file, "shared_members", 300, 1_300);
    // The owners a `qdirstat` export needs.
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute(
        "UPDATE scan_meta SET value = 'full' WHERE key = 'attrs'",
        [],
    )
    .unwrap();
    drop(db);
    let index = Index::open(&file).unwrap();
    for format in ["ncdu", "gpscan", "qdirstat", "csv", "ndjson"] {
        match written_or(&index, 0, format) {
            Err(CoreError::IndexCorrupt { message, .. }) => assert!(
                message.contains(&format!(
                    "files row {first}: it has 2 links, but shared_members and hardlinks \
                     give it no inode"
                )),
                "{format}: {message}"
            ),
            Err(e) => panic!("{format}: {e}"),
            Ok(_) => panic!("{format}: written"),
        }
    }
}

/// Scans whose hard-linked files lie on an overlay, which the scan's
/// accounting leaves out of `hardlinks` and `shared_members` on purpose:
/// the root on the overlay (a container's root, where two links of an
/// inode on another device sit beside them, as an overlay whose layers lie
/// on another filesystem reports its files), an overlay mounted on a
/// directory below the root, and a scan of a single file of an overlay.
/// Each is written by the crate's writer and held to its rows, then
/// exported in every format: each answers, the overlay's files with their
/// count of links and no inode, the others with theirs. Where the overlay
/// is mounted below the root, the links in the root, their rows of the
/// groups gone, are still refused.
#[test]
fn p5_core_31_an_export_of_hard_links_on_an_overlay_answers() {
    use duscope_walk::{Attrs, Boundary, DirId, ScanEvent};

    use crate::arena::Arena;
    use crate::index::writer::totals::{disagreements, events, meta, tree};
    use crate::index::{IndexWriter, index_path};
    use crate::rollup::roll_up;
    let env = TestEnv::new();
    // `b-0.txt`, a directory, holds two links of an overlay's inode (group
    // 2); the root holds two links of an inode on the tree's own device
    // (group 0).
    let nodes = tree(&[
        (0, 0, 1, 0),
        (1, 8, 1, 2),
        (1, 8, 2, 2),
        (0, 8, 1, 0),
        (0, 8, 2, 0),
    ]);
    for case in ["root", "mount", "single"] {
        let mut events = events(&nodes, 3);
        let overlay = events
            .iter()
            .find_map(|e| match e {
                ScanEvent::Volume(v) => Some(v.dev),
                _ => None,
            })
            .unwrap();
        match case {
            "root" => {
                let ScanEvent::Entry(root) = &mut events[0] else {
                    panic!("{:?}", events[0]);
                };
                (root.dev, root.mnt_id) = (overlay, overlay);
            }
            "mount" => {
                for event in &mut events {
                    match event {
                        ScanEvent::Entry(e)
                            if e.dir.is_some_and(|dir| dir != DirId::ROOT)
                                && e.parent == DirId::ROOT =>
                        {
                            (e.dev, e.mnt_id, e.boundary) = (overlay, overlay, Boundary::Mount);
                        }
                        ScanEvent::Volume(v) => v.mount_point = PathBuf::from("/r/b-0.txt"),
                        _ => {}
                    }
                }
            }
            _ => {
                let mut file = events
                    .iter()
                    .find_map(|e| match e {
                        ScanEvent::Entry(e) if e.dev == overlay => Some(e.clone()),
                        _ => None,
                    })
                    .unwrap();
                file.parent = DirId::ROOT;
                let volume = events.remove(1);
                events = vec![ScanEvent::Entry(file), volume];
            }
        }
        let mut arena = Arena::new(Attrs::Full);
        for event in events {
            arena.push(event).unwrap();
        }
        let rollup = roll_up(&mut arena);
        let dir = env.tmp_dir().join(case);
        fs::create_dir_all(&dir).unwrap();
        let id = IndexWriter::write(&arena, &rollup, &meta(), &dir).unwrap();
        let file = index_path(&dir, &id);
        // The totals of a tree's rows; a scan of a single file has none.
        if case != "single" {
            assert_eq!(disagreements(&file), Vec::<String>::new(), "{case}");
        }
        let index = Index::open(&file).unwrap();
        for format in ["ncdu", "gpscan", "qdirstat", "csv", "ndjson"] {
            written_or(&index, 0, format).unwrap_or_else(|e| panic!("{case}, {format}: {e}"));
        }
        // Every link with its count; ncdu's export gives an inode (`ino`,
        // `hlnkc`) to the grouped ones alone.
        let ndjson = String::from_utf8(written_or(&index, 0, "ndjson").unwrap()).unwrap();
        let links = ndjson
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .filter(|row| row["nlink"].as_u64() == Some(9))
            .count();
        let ncdu = String::from_utf8(written_or(&index, 0, "ncdu").unwrap()).unwrap();
        let grouped = ncdu.matches("\"hlnkc\":true").count();
        let expected = if case == "single" { (1, 0) } else { (4, 2) };
        assert_eq!((links, grouped), expected, "{case}: {ndjson}{ncdu}");
        assert_eq!(index.failure(), None, "{case}");
        drop(index);
        if case != "mount" {
            continue;
        }
        // The links in a directory on the tree's own device, their rows of
        // the groups gone, as a read a damaged page ends early leaves them
        // out: the overlay below them does not let them through.
        let db = rusqlite::Connection::open(&file).unwrap();
        assert_eq!(db.execute("DELETE FROM shared_members", []).unwrap(), 2);
        drop(db);
        let index = Index::open(&file).unwrap();
        for format in ["ncdu", "gpscan", "qdirstat", "csv", "ndjson"] {
            match written_or(&index, 0, format) {
                Err(CoreError::IndexCorrupt { message, .. }) => assert!(
                    message.contains(
                        "it has 9 links, but shared_members and hardlinks give it no inode"
                    ),
                    "{case}, {format}: {message}"
                ),
                other => panic!("{case}, {format}: {:?}", other.map(|_| ())),
            }
        }
    }
}

/// Whether `c` is a character of XML 1.0's `Char` production: `#x9 | #xA
/// | #xD | [#x20-#xD7FF] | [#xE000-#xFFFD] | [#x10000-#x10FFFF]`.
fn xml_char(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)
}

/// A `.gpscan` is well-formed XML whatever the names: a character outside
/// XML 1.0's `Char` production (U+FFFE, U+FFFF) is written as a control
/// character is, `?`, as `GrandPerspective` writes a character it cannot;
/// U+0085, U+FFFD and U+10FFFF are characters and stay. A strict reader
/// (libxml2, Foundation's) stops at the first character outside the
/// production, which the import's reader does not check.
#[test]
fn p5_core_26a_a_gpscan_name_holds_only_xml_characters() {
    let env = TestEnv::new();
    let names: [(&str, &str); 7] = [
        ("a\u{fffe}b", "a?b"),
        ("c\u{ffff}", "c?"),
        ("d\u{1}e", "d?e"),
        ("f\u{7f}", "f?"),
        ("g\u{85}h", "g\u{85}h"),
        ("i\u{10ffff}", "i\u{10ffff}"),
        ("j\u{fffd}\u{fffe}\u{ffff}", "j\u{fffd}??"),
    ];
    let mut tree = MemProvider::new("/t");
    for (name, _) in names {
        tree.file(name, 100);
    }
    tree.dir("k\u{fffe}").file("k\u{fffe}/l", 10);
    let index = Index::open(&small_index(&env.tmp_dir(), &tree, "abcdef012345", 1)).unwrap();
    let gz = written_or(&index, 0, "gpscan").unwrap();
    let mut xml = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(gz.as_slice()), &mut xml)
        .unwrap();
    let outside: Vec<char> = xml.chars().filter(|&c| !xml_char(c)).collect();
    assert!(outside.is_empty(), "{outside:?} in {xml}");
    for (_, written) in names {
        assert!(
            xml.contains(&format!("<File name=\"{written}\" size=")),
            "{written}: {xml}"
        );
    }
    assert!(xml.contains("<Folder name=\"k?\""), "{xml}");
    // The import reads each name as written.
    let imported = super::import::import(gz.as_slice(), None).unwrap();
    let read: Vec<String> = imported
        .arena
        .entries()
        .map(|e| String::from_utf8_lossy(e.name).into_owned())
        .collect();
    assert!(read.iter().any(|n| n == "a?b"), "{read:?}");
    assert!(!read.iter().any(|n| n.contains('\u{fffe}')), "{read:?}");
}

/// ncdu spells a firmlink it left out `frmlnk`: the export writes that
/// for the volume a macOS scan reaches through its firmlinks, and the
/// import reads it, and still reads `frmlink`, which duscope 0.4's exports
/// wrote, as a mount left out, not as a pattern's exclude.
#[test]
fn p5_core_26a_frmlnk_is_read_and_written_as_ncdu_spells_it() {
    use duscope_walk::Skip;

    let env = TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.dir("Data").file("f", 10);
    let file = small_index(&env.tmp_dir(), &tree, "abcdef012345", 1);
    let db = rusqlite::Connection::open(&file).unwrap();
    // The Data volume, mounted at /t/Data and not entered: a firmlink
    // reaches it.
    let added = db
        .execute(
            "INSERT INTO scan_volumes SELECT dev + 1, mnt_id + 1, CAST(?1 AS BLOB), fs_type, \
             read_only, 0, 'firmlinked', case_sensitive, normalization, NULL, NULL, os_build, \
             total_bytes, free_bytes, options, used_bytes, atime_updates FROM scan_volumes \
             WHERE entered = 1",
            ["/t/Data"],
        )
        .unwrap();
    assert_eq!(added, 1);
    drop(db);
    let index = Index::open(&file).unwrap();
    let export = String::from_utf8(written_or(&index, 0, "ncdu").unwrap()).unwrap();
    assert!(
        export.contains(r#"{"name":"Data","asize":0,"dsize":0,"excluded":"frmlnk""#),
        "{export}"
    );
    assert!(!export.contains("frmlink"), "{export}");
    // ncdu's spelling, and duscope 0.4's, are a mount left out.
    for spelled in ["frmlnk", "frmlink"] {
        let file = export.replace("frmlnk", spelled);
        let imported = super::import::import(file.as_bytes(), None).unwrap();
        assert_eq!(
            (
                imported.skipped_dirs,
                imported.mounts_excluded,
                imported.excluded
            ),
            (1, 1, 0),
            "{spelled}"
        );
        let skipped: Vec<Skip> = imported.arena.skipped().values().copied().collect();
        assert_eq!(skipped, [Skip::Firmlinked], "{spelled}");
        assert!(
            imported.arena.entries().any(|e| e.name == b"Data"),
            "{spelled}"
        );
    }
}

/// P5-WALK-19: a folder with more than one hard link exports once, under
/// the link the scan read; a later link, which the scan listed without
/// entering, exports as a folder that holds nothing (a row's bytes are its
/// own).
#[test]
fn p5_walk_19_a_linked_folder_exports_once() {
    let env = TestEnv::new();
    let mut tree = MemProvider::new(ROOT);
    tree.file("a/data/f", 100)
        .file("a/data/sub/g", 200)
        .dir_link("b/data", "a/data");
    let file = small_index(&env.tmp_dir(), &tree, "abcdef012345", 1);
    let index = Index::open(&file).unwrap();
    let rows: Vec<(String, String, u64)> = exported(&index, "ndjson")
        .lines()
        .map(|line| {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            (
                row["path"].as_str().unwrap().to_owned(),
                row["kind"].as_str().unwrap().to_owned(),
                row["apparent_bytes"].as_u64().unwrap(),
            )
        })
        .collect();
    let row = |path: &str, kind: &str, bytes: u64| (path.to_owned(), kind.to_owned(), bytes);
    assert_eq!(
        rows,
        [
            row("/t", "dir", 0),
            row("/t/a", "dir", 0),
            row("/t/a/data", "dir", 0),
            row("/t/a/data/f", "file", 100),
            row("/t/a/data/sub", "dir", 0),
            row("/t/a/data/sub/g", "file", 200),
            row("/t/b", "dir", 0),
            row("/t/b/data", "dir", 0),
        ]
    );
    // The subtrees' bytes: the folder's under its first link alone.
    let csv = exported(&index, "csv");
    let subtree = |path: &str| {
        let line = csv
            .lines()
            .find(|line| line.starts_with(&format!("{path},")))
            .unwrap_or_else(|| panic!("{path}: {csv}"));
        line.rsplitn(3, ',').take(2).collect::<Vec<_>>().join(",")
    };
    assert_eq!(subtree("/t"), "300,8192");
    assert_eq!(subtree("/t/a/data"), "300,8192");
    assert_eq!(subtree("/t/b"), "0,0");
    assert_eq!(subtree("/t/b/data"), "0,0");
}
