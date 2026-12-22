//! The exports' paths: what the formats that write each row's path hold
//! for it as the depth grows.

use std::io::Write;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::MemProvider;

use super::flat::{self, Flat};
use super::{Paths, qdirstat};
use crate::CoreError;
use crate::index::Index;
use crate::index::reader::tests::small_index;

/// The root of [`chain`]'s scan.
const ROOT: &str = "/t";

/// The formats that write each row's path: CSV, NDJSON and `QDirStat`'s.
const FORMATS: [&str; 3] = ["csv", "ndjson", "qdirstat"];

/// A saved scan under `dir`, taken with `--attrs full`, that is a chain of
/// `d` directories: [`ROOT`] and below it, each the only entry of the one
/// before, a directory named `name` bytes of `d`, with no file. Its rows
/// are in the writer's layout, as a scan that deep writes them (the
/// reader's tests build the same chain).
fn chain(dir: &Path, d: u32, name: usize) -> PathBuf {
    let mut tree = MemProvider::new(ROOT);
    tree.dir("x");
    let file = small_index(dir, &tree, "abcdef012345", 1);
    let name = "d".repeat(name);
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
         CASE WHEN i = 0 THEN (SELECT name FROM r) ELSE CAST('{name}' AS BLOB) END, \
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
        let index = Index::open(&chain(&env.tmp_dir().join(d.to_string()), d, NAME)).unwrap();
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
    let file = chain(&env.tmp_dir(), DEEP.0, DEEP.1);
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
