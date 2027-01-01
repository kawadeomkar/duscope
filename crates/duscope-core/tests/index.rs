//! P2-IDX-03: indexes written by earlier versions open under this reader,
//! or are refused as another major.
//!
//! `tests/fixtures/index/` holds one file per index minor version, written
//! by the build that introduced it, never regenerated afterwards: each
//! opened and answered `top` under the readers of its major, and a reader of
//! another major (3, from 3.0) refuses it. `p2_idx_03_write_the_v2_0_fixture`
//! wrote `v2.0.db`, and `p5_sec_11_write_the_v2_1_fixture` wrote `v2.1.db`
//! from v0.3.0's source; each is kept, ignored, as the record of what its
//! file holds. `v3.0.sql` is the text of a 3.0 file, which
//! `p5_walk_14_write_the_v3_0_fixture` wrote and dumped with `sqlite3`'s
//! `.dump`; a test makes the file from it again ([`v3_0`]) and opens it.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::io;
use std::path::{Path, PathBuf};

use duscope_core::CoreError;
use duscope_core::arena::Arena;
use duscope_core::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use duscope_core::query::{self, TopQuery, TreeView};
use duscope_core::rescan::ScanOptions;
use duscope_core::rollup::roll_up;
use duscope_testkit::TestEnv;
use duscope_walk::{
    Attrs, Boundary, DirHandle, DirId, Entry, Flags, MemProvider, Provider, ScanError, VolumeInfo,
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
        exclude_files_raw: Vec::new(),
        ignore_files: Vec::new(),
        ignore_files_raw: Vec::new(),
        exclude_caches: false,
        caches_extra: None,
        caches_extra_raw: None,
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

/// [`Points`], whose volume says how many of its bytes are used, as a 3.0
/// writer records them (`scan_volumes.used_bytes`).
struct Used<'a>(Points<'a>);

impl Provider for Used<'_> {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.0.read_dir(dir, opts, out, errs)
    }

    fn untriggered_automount(&self, entry: &Entry) -> bool {
        self.0.untriggered_automount(entry)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.0.volume(path).map(|volume| VolumeInfo {
            used_bytes: Some(USED),
            ..volume
        })
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.0.root(path, opts)
    }
}

/// The used bytes `v3.0.sql`'s volume records: half of its 1 TiB.
const USED: u64 = 1 << 39;

/// Wrote `v3.0.sql`: `v2.1.db`'s tree, scanned with the same options and
/// saved by the writer of the build that introduced index 3.0, its volume's
/// used bytes recorded, and the file dumped as SQL text, so that a change
/// to it reads in a diff (`sqlite3 FILE .dump`, under a comment naming this
/// test).
#[test]
#[ignore = "wrote tests/fixtures/index/v3.0.sql once; run only to see how (needs sqlite3)"]
fn p5_walk_14_write_the_v3_0_fixture() {
    let tree = tree_2_1();
    let opts = WalkOptions {
        skip_containers: Some(PathBuf::from("/fixture")),
        ..WalkOptions::default()
    };
    let mut arena = Arena::new(Attrs::Basic);
    let summary = walk_with(&Used(Points(&tree)), tree.root_path(), &opts, |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let found = arena.dir(DirId::ROOT).cum_allocated;
    let id = ScanId::parse("f17ed0000300").unwrap();
    let options = ScanOptions {
        clones: true,
        one_file_system: false,
        include_network: false,
        follow_symlinks: false,
        excludes: Vec::new(),
        exclude_files: Vec::new(),
        exclude_files_raw: Vec::new(),
        ignore_files: Vec::new(),
        ignore_files_raw: Vec::new(),
        exclude_caches: false,
        caches_extra: None,
        caches_extra_raw: None,
        skip_containers: true,
        threads: 0,
        size_kind: "allocated".to_owned(),
    };
    let meta = ScanMeta {
        scan_id: id.clone(),
        root: b"/fixture".to_vec(),
        root_as_given: b"/fixture".to_vec(),
        started_at: 1_800_000_000_000_000_000,
        finished_at: 1_800_000_001_000_000_000,
        options: options.to_json(),
        platform: "Linux 6.8.0".to_owned(),
        scanning_uid: 1000,
        thread_count: 4,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: Some(USED - found),
        error_count: 0,
        vanished_count: 0,
        excluded_count: summary.excluded,
        clones_unavailable: false,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: env!("CARGO_PKG_VERSION").to_owned(),
    };
    let env = TestEnv::new();
    let dir = env.tmp_dir();
    IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap();
    let dump = std::process::Command::new("sqlite3")
        .arg(index_path(&dir, &id))
        .arg(".dump")
        .output()
        .unwrap();
    assert!(dump.status.success(), "{dump:?}");
    let mut text = String::from(
        "-- index_version 3.0: crates/duscope-core/tests/index.rs, \
         p5_walk_14_write_the_v3_0_fixture, wrote this file and dumped it with sqlite3's .dump\n",
    );
    text.push_str(std::str::from_utf8(&dump.stdout).unwrap());
    std::fs::write(fixtures().join("v3.0.sql"), text).unwrap();
}

/// The index file `v3.0.sql` holds, made again in `dir`.
fn v3_0(dir: &Path) -> PathBuf {
    let file = dir.join("v3.0.db");
    let sql = std::fs::read_to_string(fixtures().join("v3.0.sql")).unwrap();
    rusqlite::Connection::open(&file)
        .unwrap()
        .execute_batch(&sql)
        .unwrap();
    file
}

/// The 3.0 file `v3.0.sql` holds opens under this reader and answers as
/// `v2.1.db` answered its readers: the same tree, options, flags and
/// excluded container, beside the volume's used bytes and the bytes not
/// found that 3.0 records.
#[test]
fn p5_walk_14_the_v3_0_fixture_opens_and_answers_top() {
    let env = TestEnv::new();
    let index = Index::open(&v3_0(&env.tmp_dir())).unwrap();
    assert_eq!(index.version(), "3.0");
    assert_eq!(index.meta().scan_id.as_str(), "f17ed0000300");
    assert_eq!(index.root_path(), Path::new("/fixture"));
    let options: ScanOptions = serde_json::from_str(&index.meta().options).unwrap();
    assert!(options.skip_containers);
    let page = query::top(&index, &TopQuery::default());
    let rows: Vec<(&str, u64)> = page
        .entries
        .iter()
        .map(|e| (e.path.as_str(), e.allocated_bytes))
        .collect();
    assert_eq!(
        rows,
        [
            ("/fixture/code", 5_013_504),
            ("/fixture/photos", 3_407_872),
            ("/fixture/Library", 4_096),
            ("/fixture/mnt", 0),
        ]
    );
    let files = query::top(
        &index,
        &TopQuery {
            files: true,
            ..TopQuery::default()
        },
    );
    assert_eq!(files.entries[0].path, "/fixture/code/target/debug/app");
    assert_eq!(files.total_count, 8);
    let id = |path: &str| {
        (0..index.len())
            .find(|&id| index.path(id) == path.as_bytes())
            .unwrap_or_else(|| panic!("no {path}"))
    };
    let excluded: Vec<(Vec<u8>, &str)> = index
        .excluded()
        .into_iter()
        .map(|(id, reason)| (index.path(id), reason))
        .collect();
    assert_eq!(
        excluded,
        [(b"Library/Containers".to_vec(), "skipped_containers")]
    );
    assert!(!index.entered(id("Library/Containers")));
    assert_eq!(index.automount_points(0), 1);
    assert_eq!(index.automount_points(id("mnt")), 1);
    assert!(!index.entered(id("mnt/auto")));
    let found = index.node(0).allocated;
    let volumes = index.volumes();
    assert_eq!(volumes.len(), 1);
    assert_eq!(volumes[0].used_bytes, Some(USED));
    assert_eq!(index.meta().unaccounted_bytes, Some(USED - found));
    assert!(index.failure().is_none());
    assert!(index.quick_check().unwrap().is_empty());
}

/// A 3.0 file saved before `scan_volumes.atime_updates` was added, as
/// `v3.0.sql` was, opens under this reader: its volume reads no access-time
/// fact, and everything else it holds as before.
#[test]
fn p5_core_21_a_3_0_file_without_the_new_columns_opens_and_reads_null() {
    let env = TestEnv::new();
    let file = v3_0(&env.tmp_dir());
    let columns: Vec<String> = rusqlite::Connection::open(&file)
        .unwrap()
        .prepare("SELECT name FROM pragma_table_info('scan_volumes')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!columns.iter().any(|c| c == "atime_updates"), "{columns:?}");
    let index = Index::open(&file).unwrap();
    assert_eq!(index.version(), "3.0");
    let volumes = index.volumes();
    assert_eq!(volumes.len(), 1);
    assert_eq!(volumes[0].atime_updates, None);
    assert_eq!(volumes[0].used_bytes, Some(USED));
    assert_eq!(query::summary(&index, &[]).volumes.len(), 1);
    assert!(index.failure().is_none());
    assert!(index.quick_check().unwrap().is_empty());
}

/// The 3.0 file `v3.0.sql` holds, saved before `dirs.vanished`, opens and
/// keeps no folder's count of the entries that vanished: a read falls back
/// to the scan's own `vanished_count`.
#[test]
fn p5_core_34_a_3_0_file_without_the_folder_column_opens_and_falls_back() {
    let env = TestEnv::new();
    let file = v3_0(&env.tmp_dir());
    // The file has no such column.
    let db = rusqlite::Connection::open(&file).unwrap();
    let columns: Vec<String> = db
        .prepare("SELECT name FROM pragma_table_info('dirs')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert!(!columns.iter().any(|c| c == "vanished"), "{columns:?}");
    drop(db);
    let index = Index::open(&file).unwrap();
    let last = index.node(0).last_id;
    assert_eq!(index.vanished_under(0, last), None);
    assert_eq!(index.meta().vanished_count, 0);
    assert!(index.failure().is_none());
}
