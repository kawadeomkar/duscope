//! A saved index reads back as the scan that wrote it (P5-TEST-11; the
//! verify-index-roundtrip skill, `.claude/skills/verify-index-roundtrip/`).
//!
//! The property: for every generated tree, the index a scan saves, opened
//! again, holds that scan. Every entry the arena held is there with the same
//! name bytes, parent, kind, sizes, counts, times, link and share facts,
//! flags and reasons; so are the roll-up's totals, the scan's metadata, its
//! volumes, what it excluded and what it could not read. A fact lost or
//! changed on the way would be a wrong answer, with exit 0, from every verb
//! that reads a saved scan: `top --scan`, `diff`, `explain`, `scans`, the
//! viewer and the MCP tools.
//!
//! Real code end to end: a tree ([`tree::Tree`]) read by the walk, the arena
//! and roll-up the scan builds from its events, [`IndexWriter::write`] under
//! the test environment's directory, [`Index::open`]. Two comparisons
//! follow, each against the scan's own values ([`want`]), never through the
//! writer's or the reader's conversions: [`tables`] reads every column of
//! every table and holds it to `docs/index-format.md`; [`reads`] reads the
//! scan back through each way the verbs read one. An import is the tree as
//! an importer reads it: the scan exported as ncdu's JSON or a `.gpscan`
//! and read back by the importer ([`Source::Import`]).
//!
//! One answer is held out until its fix lands, only where it shows, and
//! pinned by a test that fails once it is fixed: whether a saved import
//! entered a mount its file says the tool left unentered, until an import
//! saves the mounts its file left unentered
//! (`reads::held_out_import_unentered_mount`).
//!
//! `just check` runs a bounded part, in a few seconds; `just verify-index`
//! runs the deeper part, the ignored tests named `p5_test_11_deeper_*`.

mod reads;
mod tables;
mod tree;
mod want;

use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use duscope_testkit::TestEnv;
use duscope_walk::{Attrs, DirId, Kind, Share, walk_with};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;
use rusqlite::Connection;

use self::tree::{Pick, Scene, Tree};
use self::want::Want;
use crate::CoreError;
use crate::arena::{Arena, EntryIdx, EntryView};
use crate::index::{Index, IndexWriter, SCHEMA, ScanId, ScanMeta, index_path};
use crate::interchange::gpscan::{self, GpscanOpts};
use crate::interchange::import::{ImportFormat, Imported, SizeMeasure, import};
use crate::interchange::ncdu::{self, NcduOpts};
use crate::query::{self, ArenaView, ByTypeQuery, SizeKind, TopQuery, TreeView};
use crate::rollup::{RollUp, roll_up};
use crate::rules::Classes;

/// Where the arena came from: a walk, or an import of the walk's tree
/// ([`imported`]).
#[derive(Debug, Clone, Copy)]
pub(crate) enum Source {
    /// A scan.
    Scan,
    /// An import: of a `.gpscan`, which holds one size, where `gpscan`, else
    /// of ncdu's JSON, which gives no hard link's count where `no_links` and
    /// leaves out modification times where `times_absent`.
    Import {
        gpscan: bool,
        no_links: bool,
        times_absent: bool,
    },
}

/// The scan's own facts that `scan_meta` records beside the walk's, as
/// proptest draws them: the start and end, the scanning user, the threads,
/// the root volume's sizes, the unaccounted bytes, three flags, the texts,
/// and the size kind.
pub(crate) type MetaPicks = (
    i64,
    i64,
    u32,
    u64,
    u64,
    u64,
    Option<u64>,
    bool,
    bool,
    bool,
    u8,
    bool,
);

/// A scan, saved.
pub(crate) struct Scanned {
    pub(crate) arena: Arena,
    pub(crate) rollup: RollUp,
    pub(crate) meta: ScanMeta,
    pub(crate) file: PathBuf,
}

impl Scanned {
    /// The entries, the root included.
    pub(crate) fn len(&self) -> u32 {
        u32::try_from(self.rollup.len()).unwrap_or(u32::MAX)
    }

    /// The arena's index of entry `id`.
    pub(crate) fn idx(&self, id: u32) -> EntryIdx {
        self.rollup.entry_at(id)
    }

    /// Entry `id` as the arena holds it.
    pub(crate) fn view(&self, id: u32) -> EntryView<'_> {
        self.arena.entry(self.idx(id))
    }

    /// The pre-order id of directory `dir`.
    pub(crate) fn dir_id(&self, dir: DirId) -> u32 {
        self.rollup
            .id_of(EntryIdx::from_raw(self.arena.dir(dir).entry))
    }

    /// The pre-order id of entry `id`'s parent.
    pub(crate) fn parent_id(&self, id: u32) -> u32 {
        self.dir_id(self.view(id).parent)
    }

    /// The root's path, as the scan was saved with it.
    pub(crate) fn root(&self) -> PathBuf {
        PathBuf::from(OsStr::from_bytes(&self.meta.root))
    }
}

/// The scan of the tree `picks` make under `scene`, from `source`, saved
/// under `dir` with `meta`'s facts. An import's tree has a directory at its
/// root and sizes that add up to less than 8 EiB, as the formats and the
/// importers hold one: its root is a directory and its huge files are
/// plain files.
pub(crate) fn scan(
    scene: Scene,
    picks: &[Pick],
    meta: MetaPicks,
    source: Source,
    dir: &Path,
) -> Scanned {
    let (scene, picks) = match source {
        Source::Scan => (scene, picks.to_vec()),
        Source::Import { .. } => (
            Scene {
                file_root: false,
                ..scene
            },
            picks
                .iter()
                .map(|&(at, what, end, size, time)| {
                    let huge = tree::What::of(what) == tree::What::Huge;
                    (at, if huge { what - 14 } else { what }, end, size, time)
                })
                .collect(),
        ),
    };
    let tree = Tree::new(scene, &picks);
    let attrs = if scene.full {
        Attrs::Full
    } else {
        Attrs::Basic
    };
    let opts = Tree::options(attrs);
    let mut events = Vec::new();
    let summary = walk_with(&tree, &tree.root, &opts, |event| events.push(event))
        .unwrap_or_else(|e| panic!("the walk of {}: {e}", tree.root.display()));
    let mut arena = Arena::new(attrs);
    for event in events {
        arena.push(event).unwrap();
    }
    let rollup = roll_up(&mut arena);
    let (
        started,
        finished,
        uid,
        threads,
        total,
        free,
        unaccounted,
        gone,
        incremental,
        parent,
        texts,
        apparent,
    ) = meta;
    let root = tree.root.as_os_str().as_encoded_bytes().to_vec();
    let random = started.to_ne_bytes();
    let meta = ScanMeta {
        scan_id: ScanId::new(&root, started, random),
        root_as_given: if texts & 1 == 0 {
            root.clone()
        } else {
            b"./r\xff/../given".to_vec()
        },
        root,
        started_at: started,
        finished_at: finished,
        options: [
            "{}",
            "",
            r#"{"excludes":["caf\u00e9","\u{1F600}/*"],"threads":0}"#,
            "x\ty\n",
        ][usize::from(texts >> 1 & 3)]
        .to_owned(),
        platform: ["Linux 6.8.0", "Darwin 25.2.0", "Linux 6.1.0-\u{fc}"]
            [usize::from(texts >> 3 & 1)]
        .to_owned(),
        scanning_uid: uid,
        thread_count: threads,
        size_kind: if apparent { "apparent" } else { "allocated" },
        volume_total: total,
        volume_free: free,
        unaccounted_bytes: unaccounted,
        error_count: summary.unreadable_dirs + summary.entry_errors,
        vanished_count: arena.vanished(),
        excluded_count: summary.excluded,
        clones_unavailable: gone,
        incremental,
        parent_scan_id: parent.then(|| ScanId::new(b"/p", finished, [7; 8]).to_string()),
        source: "scan".to_owned(),
        tool_version: ["0.0.0", env!("CARGO_PKG_VERSION"), "1.2.3-rc.1+build"]
            [usize::from(texts >> 4 & 1)]
        .to_owned(),
    };
    let (arena, rollup, meta) = match source {
        Source::Scan => (arena, rollup, meta),
        Source::Import {
            gpscan,
            no_links,
            times_absent,
        } => {
            let from = imported(
                (&arena, &rollup, &meta),
                gpscan,
                (no_links, times_absent),
                &dir.join("exported"),
            );
            let mut arena = from.arena;
            let rollup = roll_up(&mut arena);
            // What `import` saves of what the importer read.
            let meta = ScanMeta {
                root: from.root.clone(),
                root_as_given: from.root,
                size_kind: from
                    .size_measure
                    .map_or(meta.size_kind, SizeMeasure::as_str),
                error_count: from.unreadable_dirs + from.entry_errors,
                vanished_count: arena.vanished(),
                excluded_count: from.excluded,
                source: from.format.source().to_owned(),
                ..meta
            };
            (arena, rollup, meta)
        }
    };
    let id = IndexWriter::write(&arena, &rollup, &meta, dir)
        .unwrap_or_else(|e| panic!("the save of {}: {e}", tree.root.display()));
    let file = index_path(dir, &id);
    let meta = ScanMeta {
        scan_id: id,
        ..meta
    };
    Scanned {
        arena,
        rollup,
        meta,
        file,
    }
}

/// The scan's tree as `duscope import` reads it from a file: the scan,
/// saved under `dir`, exported as a `.gpscan` in the scan's size where
/// `gpscan`, else as ncdu's JSON (with `-e`'s owners and modes where the
/// scan collected them), and read back by the importer. Where `no_links`
/// the JSON gives no link counts, as ncdu 1 writes it; where
/// `times_absent`, no modification times, as an export without `-e`.
fn imported(
    (arena, rollup, meta): (&Arena, &RollUp, &ScanMeta),
    gpscan: bool,
    (no_links, times_absent): (bool, bool),
    dir: &Path,
) -> Imported {
    let id = IndexWriter::write(arena, rollup, meta, dir)
        .unwrap_or_else(|e| panic!("the save of the scan to export: {e}"));
    let index = Index::open(&index_path(dir, &id))
        .unwrap_or_else(|e| panic!("the scan to export does not open: {e}"));
    let mut file = Vec::new();
    let format = if gpscan {
        let opts = GpscanOpts {
            apparent: meta.size_kind == "apparent",
            volume_path: b"/".to_vec(),
            volume_size: meta.volume_total,
            free_space: meta.volume_free,
            scan_time_ns: meta.started_at,
            app_version: "0.0.0",
        };
        gpscan::write(&index, 0, &opts, &mut file)
            .unwrap_or_else(|e| panic!("the .gpscan export: {e}"));
        ImportFormat::Gpscan
    } else {
        let opts = NcduOpts {
            progver: "0.0.0",
            timestamp: meta.started_at.div_euclid(1_000_000_000).max(0),
        };
        ncdu::write(&index, 0, &opts, &mut file).unwrap_or_else(|e| panic!("the ncdu export: {e}"));
        for (left_out, field) in [
            (no_links, &b",\"nlink\":"[..]),
            (times_absent, b",\"mtime\":"),
        ] {
            if left_out {
                file = without(&file, field);
            }
        }
        ImportFormat::Ncdu
    };
    import(&file[..], Some(format)).unwrap_or_else(|e| panic!("the import of the export: {e}"))
}

/// The JSON `file` without each of its fields that starts with `field`
/// and holds an integer. A generated name holds no `"`, so no name holds
/// the field's text.
fn without(file: &[u8], field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(file.len());
    let mut at = 0;
    while let Some(&byte) = file.get(at) {
        if file[at..].starts_with(field) {
            at += field.len();
            while file
                .get(at)
                .is_some_and(|b| b.is_ascii_digit() || *b == b'-')
            {
                at += 1;
            }
        } else {
            out.push(byte);
            at += 1;
        }
    }
    out
}

/// What differs between the saved scan and the scan, in its tables and in
/// what the reader reads back; empty when it holds the scan.
pub(crate) fn differences(s: &Scanned) -> Vec<String> {
    let w = Want::new(s);
    let db = Connection::open(&s.file).unwrap_or_else(|e| panic!("{}: {e}", s.file.display()));
    let mut out = tables::differences(&w, &db);
    out.extend(reads::differences(&w));
    out
}

/// Scans, saves and compares one tree in a test environment of its own.
fn round_trip(scene: Scene, picks: &[Pick], meta: MetaPicks, source: Source) -> Vec<String> {
    let env = TestEnv::new();
    let s = scan(scene, picks, meta, source, &env.index_dir());
    differences(&s)
}

/// A scene: `--attrs full` or not, a file root now and then, the root
/// path, and the volumes' entropy.
fn scenes() -> impl Strategy<Value = Scene> {
    (any::<bool>(), 0u8..16, any::<u8>(), any::<u64>()).prop_map(|(full, file, root, volumes)| {
        Scene {
            full,
            file_root: file == 0,
            root,
            volumes,
        }
    })
}

/// A scan most of the time, an import of each shape now and then.
fn sources() -> impl Strategy<Value = Source> {
    prop_oneof![
        6 => Just(Source::Scan),
        1 => (any::<bool>(), any::<bool>(), any::<bool>()).prop_map(
            |(gpscan, no_links, times_absent)| Source::Import {
                gpscan,
                no_links,
                times_absent,
            }
        ),
    ]
}

/// The facts `scan_meta` records beside the walk's.
fn metas() -> impl Strategy<Value = MetaPicks> {
    (
        any::<i64>(),
        any::<i64>(),
        any::<u32>(),
        any::<u64>(),
        any::<u64>(),
        any::<u64>(),
        any::<Option<u64>>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<u8>(),
        any::<bool>(),
    )
}

/// A plain scene and metadata, for the deterministic cases.
const PLAIN: (Scene, MetaPicks) = (
    Scene {
        full: true,
        file_root: false,
        root: 0,
        volumes: 0x5eed,
    },
    (
        1,
        2,
        501,
        4,
        1 << 40,
        1 << 39,
        None,
        false,
        false,
        false,
        0,
        false,
    ),
);

/// Asserts that the saved scan of `picks` holds it.
fn holds(scene: Scene, picks: &[Pick], meta: MetaPicks, source: Source) {
    let wrong = round_trip(scene, picks, meta, source);
    assert!(
        wrong.is_empty(),
        "the saved scan differs from the scan:\n{}",
        wrong.join("\n")
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 40, max_shrink_iters: 4096, ..ProptestConfig::default() })]

    /// The property, on trees of up to 40 entries besides the root.
    #[test]
    fn p5_test_11_a_saved_index_reads_back_as_the_scan_that_wrote_it(
        scene in scenes(),
        picks in prop::collection::vec(any::<Pick>(), 0..40),
        meta in metas(),
        source in sources(),
    ) {
        let wrong = round_trip(scene, &picks, meta, source);
        prop_assert!(wrong.is_empty(), "the saved scan differs from the scan:\n{}", wrong.join("\n"));
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 1500, max_shrink_iters: 4096, ..ProptestConfig::default() })]

    /// The property on many more trees, of up to 120 entries besides the
    /// root (`just verify-index`).
    #[test]
    #[ignore = "the deeper run: just verify-index"]
    fn p5_test_11_deeper_a_saved_index_reads_back_as_the_scan_that_wrote_it(
        scene in scenes(),
        picks in prop::collection::vec(any::<Pick>(), 0..120),
        meta in metas(),
        source in sources(),
    ) {
        let wrong = round_trip(scene, &picks, meta, source);
        prop_assert!(wrong.is_empty(), "the saved scan differs from the scan:\n{}", wrong.join("\n"));
    }
}

/// The entries of the bounded pass: a directory, a file, a link of a
/// hard-linked inode, a directory that cannot be read, an excluded one.
const SMALL: [u8; 5] = [0, 12, 20, 4, 6];

/// Every tree of `n` entries below the root whose entries are of `kinds`
/// (picks' `what`), each tree once: entry `i` is a child of a directory on
/// the path from the root to the entry before it, the one way to build each
/// ordered tree in pre-order. The picks address the directories the tree
/// has opened so far, in the order opened, as [`Tree::new`] reads them.
fn every_tree(n: usize, kinds: &[u8]) -> Vec<Vec<Pick>> {
    fn grow(
        n: usize,
        kinds: &[u8],
        picks: &mut Vec<Pick>,
        path: &[u16],
        opened: u16,
        out: &mut Vec<Vec<Pick>>,
    ) {
        if picks.len() == n {
            out.push(picks.clone());
            return;
        }
        for depth in 0..path.len() {
            for &what in kinds {
                let opens = tree::What::of(what).opens();
                let i = u8::try_from(picks.len()).unwrap_or(u8::MAX);
                picks.push((path[depth], what, i, 4096 * u64::from(i), i64::from(i)));
                let mut next = path[..=depth].to_vec();
                if opens {
                    next.push(opened);
                }
                grow(n, kinds, picks, &next, opened + u16::from(opens), out);
                picks.pop();
            }
        }
    }
    let mut out = Vec::new();
    grow(n, kinds, &mut Vec::new(), &[0], 1, &mut out);
    out
}

/// Every tree of up to `n` entries below the root, of [`SMALL`]'s kinds,
/// saved and compared.
fn every_tree_holds(n: usize) -> usize {
    let mut count = 0;
    for size in 0..=n {
        for picks in every_tree(size, &SMALL) {
            let (scene, meta) = PLAIN;
            let wrong = round_trip(scene, &picks, meta, Source::Scan);
            assert!(
                wrong.is_empty(),
                "the tree {picks:?} differs from its saved scan:\n{}",
                wrong.join("\n")
            );
            count += 1;
        }
    }
    count
}

/// The trees of up to three entries: 1 + 5 + 30 + 205, counted apart from
/// [`every_tree`] (each entry goes below one of the directories on the path
/// to the entry before it, as one of five kinds, of which one, a directory,
/// opens a level), so that a change to the enumeration shows.
#[test]
fn p5_test_11_every_tree_of_up_to_three_entries_reads_back() {
    assert_eq!(every_tree_holds(3), 241);
}

/// The trees of up to five entries: 241 + 1,530 + 12,130.
#[test]
#[ignore = "the deeper run: just verify-index"]
fn p5_test_11_deeper_every_tree_of_up_to_five_entries_reads_back() {
    assert_eq!(every_tree_holds(5), 13_901);
}

/// A chain of directories past the reader's block of 256 ids, with a
/// directory of 600 files at its end: entries read alone, in blocks whose
/// files' parents lie in an earlier block, and joined.
#[test]
#[ignore = "the deeper run: just verify-index"]
fn p5_test_11_deeper_deep_and_wide_trees_read_back() {
    let mut picks: Vec<Pick> = Vec::new();
    for i in 0..300u16 {
        // Each directory under the one made last.
        picks.push((i, 0, 0, 64, i64::from(i)));
    }
    for i in 0..600u16 {
        let i8 = u8::try_from(i % 256).unwrap_or(0);
        picks.push((
            300,
            [12, 13, 18, 19, 20, 23, 25, 26][usize::from(i % 8)],
            i8,
            u64::from(i) * 1000,
            -i64::from(i),
        ));
    }
    let (scene, meta) = PLAIN;
    holds(scene, &picks, meta, Source::Scan);
}

/// A saved import that holds modes (ncdu's `-e`) puts an executable file
/// without an extension in `binaries` wherever `by-type` reads it: from
/// the tables, for allocated bytes, as from the nodes, for apparent ones,
/// and as the import itself does. The tree is the round trip's shrunk
/// counterexample: one file, `f0.`, mode 0o614.
#[test]
fn p5_core_24a_a_saved_imports_by_type_puts_an_executable_without_an_extension_in_binaries() {
    let env = TestEnv::new();
    let (mut scene, meta) = PLAIN;
    scene.volumes = 0;
    let source = Source::Import {
        gpscan: false,
        no_links: false,
        times_absent: false,
    };
    let s = scan(
        scene,
        &[(0, 108, 140, 0, 0)],
        meta,
        source,
        &env.index_dir(),
    );
    let mode = s.arena.full(s.idx(1)).map(|f| f.mode & 0o777);
    assert_eq!((s.view(1).name, mode), (&b"f0."[..], Some(0o614)));
    let index = Index::open(&s.file).unwrap();
    let live = ArenaView::new(&s.arena, &s.rollup, s.root());
    let classes = Classes::vendored();
    let classes_of = |view: &dyn TreeView, size| {
        let page = query::by_type(view, &by_type_query(&classes, size));
        let names: Vec<&str> = page.entries.iter().map(|e| e.class).collect();
        names.join(",")
    };
    assert_eq!(
        [
            classes_of(&index, SizeKind::Allocated),
            classes_of(&index, SizeKind::Apparent),
            classes_of(&live, SizeKind::Allocated),
            classes_of(&live, SizeKind::Apparent),
        ],
        ["binaries", "binaries", "binaries", "binaries"],
    );
}

/// A saved scan starts a volume where the scan does, at a mount root on
/// its parent's device too, so that `summary` of a subvolume that holds a
/// bind mount counts the mount out of the subvolume's share, as the scan
/// does. The tree: `/r/d0`, a subvolume mounted on its own, and
/// `/r/d0/d1`, a bind mount on the same device.
#[test]
fn p5_core_21_a_saved_scans_subvolume_share_counts_a_bind_mount_out() {
    let env = TestEnv::new();
    let (mut scene, meta) = PLAIN;
    scene.volumes = 0;
    let s = scan(
        scene,
        &[(0, 234, 0, 0, 0), (1, 200, 0, 0, 0)],
        meta,
        Source::Scan,
        &env.index_dir(),
    );
    let index = Index::open(&s.file).unwrap();
    let live = ArenaView::new(&s.arena, &s.rollup, s.root());
    let shares = |view: &dyn TreeView| {
        let bytes = query::summary(view, &[]);
        let starts: Vec<u32> = view.volume_roots(0).iter().map(|r| r.id).collect();
        let subvolumes: Vec<(u32, u64)> = bytes
            .subvolumes
            .iter()
            .map(|v| (v.id, v.allocated))
            .collect();
        (starts, subvolumes)
    };
    let (d0, d1) = (live.node(1).allocated, live.node(2).allocated);
    assert!(d1 > 0 && d0 > d1, "{d0} {d1}");
    assert!(
        index
            .node(2)
            .flags
            .contains(duscope_walk::Flags::MOUNT_ROOT),
        "the bind mount is a mount root"
    );
    assert_eq!(index.dir_dev(2), index.dir_dev(1), "on its parent's device");
    assert_eq!(shares(&live), (vec![0, 1, 2], vec![(1, d0 - d1)]));
    assert_eq!(shares(&index), shares(&live));
}

/// A file's allocated size, which only FUSE or a damaged filesystem
/// reports past 2^63 - 1, is bounded below 2^63 as the scan takes it in, so
/// that the scan and its saved index hold the same size and rank the file
/// first alike. The tree: a file of 2^64 - 4,096 allocated bytes, as the
/// provider reports it, and one of 4,096.
#[test]
fn p5_core_21_a_files_allocated_size_is_bounded_below_2_63() {
    let env = TestEnv::new();
    let (mut scene, meta) = PLAIN;
    scene.volumes = 0;
    let s = scan(
        scene,
        &[(0, 26, 0, 0, 0), (0, 12, 1, 4096, 0)],
        meta,
        Source::Scan,
        &env.index_dir(),
    );
    let index = Index::open(&s.file).unwrap();
    let live = ArenaView::new(&s.arena, &s.rollup, s.root());
    let max = crate::arena::ALLOCATED_MAX;
    assert_eq!(max, (1 << 63) - 512);
    for view in [&index as &dyn TreeView, &live] {
        let sizes: Vec<u64> = [1, 2].map(|id| view.node(id).allocated).to_vec();
        assert_eq!(sizes, [max, 4096]);
        let q = TopQuery {
            files: true,
            limit: Some(2),
            ..TopQuery::default()
        };
        assert_eq!(query::top_rows(view, &q).ids, [1, 2]);
    }
}

/// Files of equal sizes in nested directories, where their order by path
/// is not their order by id, nor their names' order that of their numbers:
/// `top --files` at each limit that cuts through the run, page by page to
/// the last, and each plan, rank them by path in the saved scan as in the
/// scan.
#[test]
fn p5_test_11_equal_files_rank_by_path_on_every_page() {
    // The root, d0 and d0/d2 (`d` entries, which open), and d5; the files
    // take turns among them, most of one size.
    let mut picks: Vec<Pick> = vec![
        (0, 0, 0, 0, 0),
        (0, 12, 0, 4096, 0),
        (1, 0, 0, 0, 0),
        (0, 12, 0, 4096, 0),
        (2, 12, 0, 8192, 0),
        (0, 0, 0, 0, 0),
    ];
    for i in 0..16u16 {
        let size = if i % 7 == 3 { 0 } else { 4096 };
        picks.push((i % 4, 12, 0, size, i64::from(i)));
    }
    let (scene, meta) = PLAIN;
    let env = TestEnv::new();
    let s = scan(scene, &picks, meta, Source::Scan, &env.index_dir());
    let live = ArenaView::new(&s.arena, &s.rollup, s.root());
    let all = query::top_rows(
        &live,
        &TopQuery {
            files: true,
            ..TopQuery::default()
        },
    );
    // The run of 4,096-byte files, ranked: not in id order.
    let run: Vec<u32> = all
        .ids
        .iter()
        .copied()
        .filter(|&id| live.node(id).allocated == 4096)
        .collect();
    assert!(run.len() > 12, "{run:?}");
    assert!(!run.is_sorted(), "{run:?}");
    let wrong = differences(&s);
    assert!(
        wrong.is_empty(),
        "the saved scan differs from the scan:\n{}",
        wrong.join("\n")
    );
}

/// An import that holds modes (ncdu's `-e`), on every run: files without an
/// extension, with an execute bit (`binaries`) and without, and files of
/// other classes beside them, at the root and below it.
#[test]
fn p5_test_11_a_saved_import_with_modes_reads_back() {
    let picks: [Pick; 7] = [
        (0, 0, 0, 0, 5),
        // f1, mode 0o614.
        (0, 12, 12, 3000, 1),
        (0, 12, 1, 5000, 2),
        (1, 12, 6, 7000, 3),
        // f4, mode 0o600.
        (1, 12, 0, 9000, 4),
        (1, 12, 3, 11000, 5),
        // f6, mode 0o630.
        (1, 12, 24, 13000, 6),
    ];
    let (scene, meta) = PLAIN;
    let source = Source::Import {
        gpscan: false,
        no_links: false,
        times_absent: false,
    };
    let env = TestEnv::new();
    let s = scan(scene, &picks, meta, source, &env.index_dir());
    let live = ArenaView::new(&s.arena, &s.rollup, s.root());
    let classes = Classes::vendored();
    let page = query::by_type(&live, &by_type_query(&classes, SizeKind::Allocated));
    let mut names: Vec<&str> = page.entries.iter().map(|e| e.class).collect();
    names.sort_unstable();
    assert_eq!(names, ["archives", "binaries", "code", "docs", "other"]);
    assert!(Index::open(&s.file).unwrap().holds_modes());
    let wrong = differences(&s);
    assert!(
        wrong.is_empty(),
        "the saved scan differs from the scan:\n{}",
        wrong.join("\n")
    );
}

/// Pinned until an import saves the mounts its file left unentered, when
/// this test fails: then delete it and
/// `reads::held_out_import_unentered_mount`, which holds it out of the
/// round trip, from `Index::entered` and from the export. ncdu's file marks `/r/d0`, a kernel filesystem's mount the
/// scan did not enter, `excluded` `kernfs`; the importer reads it so, and
/// the saved import reads it as a directory the tool entered and found
/// empty, and exports it without the mark.
#[test]
fn p5_test_11_a_saved_import_reads_a_mount_its_file_left_unentered_as_entered() {
    let env = TestEnv::new();
    let (scene, meta) = PLAIN;
    let source = Source::Import {
        gpscan: false,
        no_links: false,
        times_absent: false,
    };
    let s = scan(scene, &[(0, 199, 0, 0, 0)], meta, source, &env.index_dir());
    let dir = s.view(1).dir.unwrap();
    assert_eq!(
        s.arena.skipped().get(&dir),
        Some(&duscope_walk::Skip::Kernel)
    );
    let index = Index::open(&s.file).unwrap();
    let mut file = Vec::new();
    let opts = NcduOpts {
        progver: "0.0.0",
        timestamp: 0,
    };
    ncdu::write(&index, 0, &opts, &mut file).unwrap();
    let file = String::from_utf8_lossy(&file);
    assert_eq!(
        (index.entered(1), file.contains("kernfs")),
        (true, false),
        "{file}"
    );
}

/// `by-type`'s default query in `size` bytes.
fn by_type_query(classes: &Classes, size: SizeKind) -> ByTypeQuery<'_> {
    ByTypeQuery {
        classes,
        examples: 3,
        filters: query::Filters::default(),
        limit: None,
        size,
        sort: query::SortKey::Size,
        reverse: false,
    }
}

/// Folders with more than one hard link (HFS+): one with two links in the
/// tree, read through the first in the scan's order, `d1` in `d0`, and
/// listed at the later one, `d3`, though each holds a file of its own; and
/// one whose other link lies outside the root, read once the rest is. Each
/// reads back, from the scan and from each importer.
#[test]
fn p5_test_08c_folders_with_more_than_one_hard_link_read_back() {
    let (scene, meta) = PLAIN;
    let picks: [Pick; 6] = [
        (0, 0, 0, 100, 1),
        (1, 29, 0, 200, 2),
        (2, 12, 0, 300, 3),
        (0, 29, 0, 400, 4),
        (3, 12, 0, 500, 5),
        (0, 29, 5, 600, 6),
    ];
    let env = TestEnv::new();
    let s = scan(scene, &picks, meta, Source::Scan, &env.index_dir());
    let names = |ids: &[u32]| -> Vec<&[u8]> { ids.iter().map(|&id| s.view(id).name).collect() };
    let later: Vec<u32> = s
        .arena
        .skipped()
        .iter()
        .filter(|&(_, &skip)| skip == duscope_walk::Skip::LaterLink)
        .map(|(&dir, _)| s.dir_id(dir))
        .collect();
    assert_eq!(names(&later), [&b"d3"[..]], "the links listed");
    let files: Vec<u32> = (0..s.len())
        .filter(|&id| s.view(id).dir.is_none())
        .collect();
    assert_eq!(names(&files), [&b"f2"[..]], "the files read");
    for source in [
        Source::Scan,
        Source::Import {
            gpscan: false,
            no_links: false,
            times_absent: false,
        },
        Source::Import {
            gpscan: true,
            no_links: false,
            times_absent: false,
        },
    ] {
        holds(scene, &picks, meta, source);
    }
}

/// The generator puts a link of a folder only where HFS+ makes one: below
/// no other link of a folder, in no volume's root directory (the scan's
/// root at `/`, or a mount's), and beside no other link of its folder.
#[test]
fn p5_test_08c_the_links_of_folders_lie_where_hfs_plus_makes_them() {
    let mut runner = TestRunner::deterministic();
    let trees = (scenes(), prop::collection::vec(any::<Pick>(), 0..40));
    let mut links = 0;
    for _ in 0..1_000 {
        let (scene, picks) = trees.new_tree(&mut runner).unwrap().current();
        let tree = Tree::new(scene, &picks);
        let folder = |at: usize| {
            let entry = &tree.nodes[at].entry;
            (entry.kind == Kind::Dir && entry.share == Share::Hardlink)
                .then_some((entry.dev, entry.ino))
        };
        // A directory's entries come after it, so what lies at or below a
        // link is known by the time the directory is reached.
        let mut below = vec![false; tree.nodes.len()];
        for (at, node) in tree.nodes.iter().enumerate() {
            below[at] |= folder(at).is_some();
            let volume_root = tree.volumes.iter().any(|v| v.mount_point == node.path);
            let mut held = HashSet::new();
            for &child in &node.children {
                below[child] = below[at];
                let Some(link) = folder(child) else { continue };
                links += 1;
                let path = tree.nodes[child].path.display();
                assert!(!below[at], "{path} is below another link: {picks:?}");
                assert!(
                    !volume_root,
                    "{path} is in a volume's root: {scene:?} {picks:?}"
                );
                assert!(
                    held.insert(link),
                    "{path} is beside another link of its folder: {picks:?}"
                );
            }
        }
    }
    assert!(links > 200, "{links} links of folders in 1,000 trees");
}

/// A save stopped before it starts leaves no index, and none is read.
#[test]
fn p5_test_11_a_stopped_save_leaves_no_index() {
    let env = TestEnv::new();
    let (scene, meta) = PLAIN;
    let picks: Vec<Pick> = (0..20u8).map(|i| (0, i, i, 100, 1)).collect();
    let saved = scan(scene, &picks, meta, Source::Scan, &env.index_dir());
    let dir = env.tmp_dir().join("stopped");
    let stop = Arc::new(AtomicBool::new(true));
    let result = IndexWriter::write_until(&saved.arena, &saved.rollup, &saved.meta, &dir, &stop);
    assert!(
        matches!(result, Err(CoreError::IndexWriteStopped)),
        "{result:?}"
    );
    let left: Vec<PathBuf> = std::fs::read_dir(dir.join("scans"))
        .map(|d| d.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default();
    assert!(
        !left
            .iter()
            .any(|p| p.extension().is_some_and(|e| e == "db")),
        "{left:?}"
    );
}

/// The round trip names every table and column the schema creates: a new
/// one does not pass unread.
#[test]
fn p5_test_11_the_round_trip_names_every_column_of_the_schema() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(SCHEMA).unwrap();
    let mut tables: Vec<(String, Vec<String>)> = db
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|name| {
            let name = name.unwrap();
            let columns = db
                .prepare(&format!(
                    "SELECT name FROM pragma_table_info('{name}') ORDER BY cid"
                ))
                .unwrap()
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<String>, _>>()
                .unwrap();
            (name, columns)
        })
        .collect();
    tables.sort();
    let mut named: Vec<(String, Vec<String>)> = tables::TABLES
        .iter()
        .map(|(t, c, _)| ((*t).to_owned(), c.iter().map(|&c| c.to_owned()).collect()))
        .collect();
    named.sort();
    assert_eq!(tables, named);
}
