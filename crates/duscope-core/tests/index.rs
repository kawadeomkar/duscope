//! P2-IDX-03: indexes written by earlier versions open under this reader,
//! or are refused as another major.
//!
//! `tests/fixtures/index/` holds one file per index minor version, written
//! by the release that introduced it, never regenerated afterwards: each
//! opened and answered `top` under the readers of its major, and a reader of
//! another major (3, from 3.0) refuses it. `p2_idx_03_write_the_v2_0_fixture`
//! wrote `v2.0.db`, and `p5_sec_11_write_the_v2_1_fixture` wrote `v2.1.db`
//! from v0.3.0's source; each is kept, ignored, as the record of what its
//! file holds.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::io;
use std::path::{Path, PathBuf};

use duscope_core::CoreError;
use duscope_core::arena::Arena;
use duscope_core::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use duscope_core::rescan::ScanOptions;
use duscope_core::rollup::roll_up;
use duscope_testkit::TestEnv;
use duscope_walk::{
    Attrs, Boundary, DirHandle, Entry, Flags, MemProvider, Provider, ScanError, VolumeInfo,
    WalkOptions, walk_with,
};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/index")
}

/// The tree `v2.0.db` holds.
fn tree() -> MemProvider {
    let mut tree = MemProvider::new("/fixture");
    tree.file("photos/2034/beach.jpg", 3_000_000)
        .file("photos/2034/notes.txt", 900)
        .file("photos/cover.png", 400_000)
        .file("code/src/main.rs", 12_000)
        .file("code/target/debug/app", 5_000_000)
        .file("readme.md", 2_000)
        .symlink("latest", 13);
    tree
}

#[test]
#[ignore = "wrote tests/fixtures/index/v2.0.db once; run only to see how"]
fn p2_idx_03_write_the_v2_0_fixture() {
    let tree = tree();
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, tree.root_path(), &WalkOptions::default(), |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let id = ScanId::parse("f17ed0000200").unwrap();
    let meta = ScanMeta {
        scan_id: id.clone(),
        root: b"/fixture".to_vec(),
        root_as_given: b"/fixture".to_vec(),
        started_at: 2_000_000_000_000_000_000,
        finished_at: 2_000_000_001_000_000_000,
        options: r#"{"clones":true,"one_file_system":false,"include_network":false,"follow_symlinks":false,"excludes":[],"exclude_files":[],"ignore_files":[],"exclude_caches":false,"threads":0,"size_kind":"allocated"}"#.to_owned(),
        platform: "Linux 6.8.0".to_owned(),
        scanning_uid: 1000,
        thread_count: 4,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: 0,
        clones_unavailable: false,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.2.0".to_owned(),
    };
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    std::fs::copy(index_path(&dir, &id), fixtures().join("v2.0.db")).unwrap();
}

/// `v2.0.db` is of another major than this reader's: refused before a
/// table of it is read.
#[test]
fn p2_idx_03_the_v2_0_fixture_is_another_major() {
    let _env = TestEnv::new();
    match Index::open(&fixtures().join("v2.0.db")) {
        Err(CoreError::IndexVersion { found, .. }) => assert_eq!(found, "2.0"),
        other => panic!("{other:?}"),
    }
}

/// The tree `v2.1.db` holds: `v2.0.db`'s, beside a container directory
/// `--skip-containers` leaves out (bit 13) and an automount point the walk
/// did not enter (bit 14), the two flags index 2.1 added.
fn tree_2_1() -> MemProvider {
    let mut tree = tree();
    tree.file("Library/Containers/com.app/data", 8_192)
        .file("Library/Logs/app.log", 4_096)
        .file("mnt/auto/inside", 4_096);
    tree
}

/// A tree whose directories named `auto` read as Linux reads an automount
/// point not yet triggered: a mount boundary in the mount around it, no
/// mount root.
struct Points<'a>(&'a MemProvider);

impl Provider for Points<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        let start = out.len();
        self.0.read_dir(dir, opts, out, errs)?;
        for entry in &mut out[start..] {
            if entry.name.as_bytes() == b"auto" {
                entry.boundary = Boundary::Mount;
            }
        }
        Ok(())
    }

    fn untriggered_automount(&self, entry: &Entry) -> bool {
        entry.boundary == Boundary::Mount && !entry.flags.contains(Flags::MOUNT_ROOT)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.0.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.0.root(path, opts)
    }
}

/// Wrote `v2.1.db` with v0.3.0's writer, the release that introduced
/// index 2.1, from the tag's source (P5-SEC-11).
#[test]
#[ignore = "wrote tests/fixtures/index/v2.1.db once, with v0.3.0; run only to see how"]
fn p5_sec_11_write_the_v2_1_fixture() {
    let tree = tree_2_1();
    let opts = WalkOptions {
        skip_containers: Some(PathBuf::from("/fixture")),
        ..WalkOptions::default()
    };
    let mut arena = Arena::new(Attrs::Basic);
    let summary = walk_with(&Points(&tree), tree.root_path(), &opts, |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let id = ScanId::parse("f17ed0000210").unwrap();
    let options = ScanOptions {
        clones: true,
        one_file_system: false,
        include_network: false,
        follow_symlinks: false,
        excludes: Vec::new(),
        exclude_files: Vec::new(),
        ignore_files: Vec::new(),
        exclude_caches: false,
        caches_extra: None,
        skip_containers: true,
        threads: 0,
        size_kind: "allocated".to_owned(),
    };
    let meta = ScanMeta {
        scan_id: id.clone(),
        root: b"/fixture".to_vec(),
        root_as_given: b"/fixture".to_vec(),
        started_at: 1_700_000_000_000_000_000,
        finished_at: 1_700_000_001_000_000_000,
        options: options.to_json(),
        platform: "Darwin 25.1.0".to_owned(),
        scanning_uid: 501,
        thread_count: 4,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: summary.excluded,
        clones_unavailable: false,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    assert_eq!(meta.tool_version, "0.3.0", "written by v0.3.0's writer");
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    std::fs::copy(index_path(&dir, &id), fixtures().join("v2.1.db")).unwrap();
}

/// `v2.1.db`, which v0.3.0 wrote, is of another major than this reader's:
/// refused before a table of it is read, as `v2.0.db` is.
#[test]
fn p5_sec_11_the_v2_1_fixture_is_another_major() {
    let _env = TestEnv::new();
    match Index::open(&fixtures().join("v2.1.db")) {
        Err(CoreError::IndexVersion { found, .. }) => assert_eq!(found, "2.1"),
        other => panic!("{other:?}"),
    }
}
