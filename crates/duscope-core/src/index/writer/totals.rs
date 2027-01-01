//! P5-CORE-18: a written index held to its own rows, the stored half of the
//! totals' property (a directory's total is the sum of what lies under it).
//! Every directory's `cum_apparent`, `cum_allocated`, `cum_du_compatible`,
//! counts, `max_mtime` and `last_id`, the scan's `type_stats` and the side
//! tables' first ids are read back from the file with SQL and worked out
//! again here from the rows alone, in 128 bits, for random trees: hard links
//! met in any order (some on an overlay, which deduplicates none; some with
//! links outside the scan), clone groups with synthetic clone ids (so that
//! Linux runs them too), members that share every block and members that
//! no longer do, files that may share blocks without a group, unreadable
//! and excluded directories, and sizes whose sums pass 2^63 and 2^64. Then
//! `summary` and `by-type` of every directory from the saved scan answer as
//! they do from the scan, `cum_du_compatible` included.
//!
//! A total the roll-up adds past 2^64 - 1 stays there (it saturates), and
//! the bytes it then takes away for later links and clones come off that:
//! the rule worked out here is `max(min(sum, 2^64 - 1) - taken, 0)`, which
//! is the exact sum wherever no total saturates. A directory the excludes
//! kept the scan out of counts none of its own bytes, as this release
//! writes it ([`written_as_before`] writes a scan as earlier releases did).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;
use duscope_walk::{
    Attrs, Boundary, DirId, Entry, Flags, Kind, NameRef, Normalization, ScanEvent, Share, Skip,
    VolumeClass, VolumeInfo,
};
use proptest::prelude::*;
use rusqlite::{Connection, OpenFlags, params};

use super::{IndexWriter, ScanMeta, index_path};
use crate::arena::{Arena, DirRec};
use crate::index::{Index, ScanId};
use crate::query::{self, ArenaView, ByTypeQuery, Subtree, TreeView};
use crate::rollup::{RollUp, roll_up};
use crate::rules::Classes;

/// `files.flags`' later-link bit.
const LATER_LINK: i64 = 4096;

/// `dirs.flags`' bits of a directory the excludes kept the scan out of
/// (bit 13, a container, is always set beside bit 10).
const EXCLUDED_ROW: i64 = 3072;

/// The device of the tree, and of an overlay mounted in it, whose links
/// the scan does not deduplicate.
const DEV: u64 = 7;
const OVERLAY: u64 = 9;

/// What a node of a random tree is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closed {
    /// A directory read whole.
    Read,
    /// A directory the walk could not read: listed with no children.
    Unreadable,
    /// A directory an exclude kept the walk out of.
    Excluded,
    /// Not a directory.
    File,
}

/// A node of a random tree: what the walk would report for it.
#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub(crate) path: Vec<Vec<u8>>,
    pub(crate) closed: Closed,
    kind: Kind,
    apparent: u64,
    allocated: u64,
    mtime: i64,
    dev: u64,
    ino: u64,
    nlink: u32,
    share: Share,
    flags: Flags,
}

/// The largest size a file reports (`st_size` and `st_blocks` are signed):
/// a few of them pass 2^63 together, and a few more 2^64.
const HUGE: u64 = i64::MAX as u64;

/// A random tree. Node `i` hangs below one of the directories read whole
/// before it; `what` makes it a directory (read, unreadable or excluded), a
/// file, a symbolic link or a socket, one of the links of four inodes on
/// the tree's device or two on the overlay (every inode has more links
/// than the tree holds), a member of one of three clone groups that shares
/// every block or no longer does, a link of one of two cloned inodes, a
/// file that may share blocks with no group, or a sparse file whose
/// apparent size (and sometimes its allocated one) is near 2^63.
#[allow(clippy::too_many_lines)] // one arm for each kind of entry
pub(crate) fn tree(picks: &[(u16, u8, u16, u8)]) -> Vec<Node> {
    let mut nodes = vec![Node {
        path: Vec::new(),
        closed: Closed::Read,
        kind: Kind::Dir,
        apparent: 64,
        allocated: 4096,
        mtime: 1,
        dev: DEV,
        ino: 1,
        nlink: 1,
        share: Share::None,
        flags: Flags::empty(),
    }];
    let mut dirs = vec![0usize];
    for (i, &(pick, what, size, group)) in picks.iter().enumerate() {
        let parent = dirs[usize::from(pick) % dirs.len()];
        let mut path = nodes[parent].path.clone();
        let ext = [".txt", ".bin", "", ".tar.gz"][usize::from(group % 4)];
        // Names sort by their first letter, unique by their index.
        let mut name = vec![b'a' + u8::try_from(size % 5).unwrap()];
        name.extend(format!("-{i}{ext}").bytes());
        path.push(name);
        let size = u64::from(size);
        let g = u64::from(group % 4);
        let plain = Node {
            path,
            closed: Closed::File,
            kind: Kind::File,
            apparent: size,
            allocated: size.div_ceil(512) * 512,
            mtime: i64::try_from(size).unwrap() - 300,
            dev: DEV,
            ino: 100 + i as u64,
            nlink: 1,
            share: Share::None,
            flags: Flags::empty(),
        };
        let dir = Node {
            closed: Closed::Read,
            kind: Kind::Dir,
            apparent: 64,
            allocated: 4096,
            ..plain.clone()
        };
        let node = match what % 16 {
            0..=2 => dir,
            3 => Node {
                closed: Closed::Unreadable,
                ..dir
            },
            4 => Node {
                closed: Closed::Excluded,
                ..dir
            },
            5 | 6 => plain,
            7 => Node {
                kind: if g % 2 == 0 {
                    Kind::Symlink
                } else {
                    Kind::Socket
                },
                allocated: 0,
                ..plain
            },
            8 => Node {
                dev: if g < 2 { DEV } else { OVERLAY },
                ino: 1_000_000 + g % 2,
                nlink: 9,
                share: Share::Hardlink,
                apparent: 1000 * (g + 1),
                allocated: 4096 * (g + 1),
                ..plain
            },
            9 => Node {
                share: Share::Clone(1 + g % 3),
                flags: Flags::MAY_SHARE | Flags::SHARES_ALL,
                ..plain
            },
            10 => Node {
                share: Share::Clone(1 + g % 3),
                flags: Flags::MAY_SHARE,
                ..plain
            },
            11 => {
                // One inode per clone group 1 and 2; every link of an inode
                // has its sizes and flags.
                let c = g % 2;
                Node {
                    ino: 2_000_000 + c,
                    nlink: 9,
                    share: Share::Clone(1 + c),
                    flags: if c == 0 {
                        Flags::MAY_SHARE | Flags::SHARES_ALL
                    } else {
                        Flags::MAY_SHARE
                    },
                    apparent: 7000,
                    allocated: 8192 * (c + 1),
                    ..plain
                }
            }
            12 => Node {
                share: Share::MayShare,
                flags: Flags::MAY_SHARE,
                ..plain
            },
            13 => Node {
                apparent: HUGE - size,
                allocated: if g == 0 { HUGE - 4095 } else { 4096 },
                flags: Flags::SPARSE,
                ..plain
            },
            // A huge sparse file with links: a later link's bytes come off
            // a saturated total.
            14 => Node {
                ino: 3_000_000,
                nlink: 9,
                share: Share::Hardlink,
                apparent: HUGE,
                allocated: HUGE - 4095,
                flags: Flags::SPARSE,
                ..plain
            },
            _ => Node {
                kind: Kind::Fifo,
                allocated: 0,
                apparent: 0,
                ..plain
            },
        };
        if node.closed == Closed::Read {
            dirs.push(nodes.len());
        }
        nodes.push(node);
    }
    nodes
}

fn entry(node: &Node, parent: DirId, dir: Option<DirId>) -> Entry {
    Entry {
        name: NameRef::new(node.path.last().map_or(b"root".as_slice(), Vec::as_slice)),
        parent,
        dir,
        kind: node.kind,
        apparent: node.apparent,
        allocated: node.allocated,
        mtime_ns: node.mtime,
        ctime_ns: node.mtime,
        nlink: node.nlink,
        dev: node.dev,
        ino: node.ino,
        mnt_id: node.dev,
        share: node.share,
        boundary: Boundary::None,
        flags: node.flags,
        full: None,
    }
}

/// The overlay, as the walk reports the volume.
fn overlay() -> VolumeInfo {
    VolumeInfo {
        dev: OVERLAY,
        mnt_id: OVERLAY,
        mount_point: PathBuf::from("/r"),
        fs_type: "overlay".to_owned(),
        class: VolumeClass::Overlay,
        read_only: false,
        case_sensitive: Some(true),
        normalization: Normalization::None,
        options: Vec::new(),
        atime_updates: None,
        total_bytes: 0,
        free_bytes: 0,
        used_bytes: None,
        space: None,
        reason: None,
        fsevents: None,
    }
}

/// The walk's events for `nodes`: any directory whose entry is out may be
/// read next, its children delivered in any order (by `seed`, a xorshift
/// state), with directory ids handed out in delivery order, as workers
/// would; an unreadable directory closes with its error and no children,
/// an excluded one is skipped.
pub(crate) fn events(nodes: &[Node], seed: u64) -> Vec<ScanEvent> {
    let mut children: BTreeMap<&[Vec<u8>], Vec<usize>> = BTreeMap::new();
    for (i, node) in nodes.iter().enumerate().skip(1) {
        children
            .entry(&node.path[..node.path.len() - 1])
            .or_default()
            .push(i);
    }
    let mut rng = seed | 1;
    let mut next = |n: usize| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        usize::try_from(rng % n as u64).unwrap()
    };
    let mut out = vec![
        ScanEvent::Entry(entry(&nodes[0], DirId::ROOT, Some(DirId::ROOT))),
        ScanEvent::Volume(overlay()),
    ];
    let mut ids = 1u32;
    let mut pending = vec![(0usize, DirId::ROOT)];
    while !pending.is_empty() {
        let (node, dir) = pending.remove(next(pending.len()));
        match nodes[node].closed {
            Closed::Unreadable => {
                out.push(ScanEvent::DirClosed {
                    dir,
                    errno: Some(13),
                });
                continue;
            }
            Closed::Excluded => {
                out.push(ScanEvent::Skipped {
                    dir,
                    reason: Skip::Excluded,
                    automount: false,
                });
                out.push(ScanEvent::DirClosed { dir, errno: None });
                continue;
            }
            Closed::Read | Closed::File => {}
        }
        let mut kids = children
            .get(&nodes[node].path[..])
            .cloned()
            .unwrap_or_default();
        for i in (1..kids.len()).rev() {
            kids.swap(i, next(i + 1));
        }
        for kid in kids {
            let id = (nodes[kid].kind == Kind::Dir).then(|| {
                let id = DirId::new(ids);
                ids += 1;
                pending.push((kid, id));
                id
            });
            out.push(ScanEvent::Entry(entry(&nodes[kid], dir, id)));
        }
        out.push(ScanEvent::DirClosed { dir, errno: None });
    }
    out
}

/// The scan of `nodes`, its events delivered as `seed` orders them.
pub(crate) fn scanned(nodes: &[Node], seed: u64) -> (Arena, RollUp) {
    let mut arena = Arena::new(Attrs::Basic);
    for event in events(nodes, seed) {
        arena.push(event).unwrap();
    }
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

/// The scan's description in the index.
pub(crate) fn meta() -> ScanMeta {
    ScanMeta {
        scan_id: ScanId::new(b"/r", 1, [0; 8]),
        root: b"/r".to_vec(),
        root_as_given: b"/r".to_vec(),
        started_at: 1_000,
        finished_at: 2_000,
        options: "{}".to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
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
        tool_version: "0.0.0".to_owned(),
    }
}

/// The scan of `nodes` written under `dir`: its file.
pub(crate) fn written(nodes: &[Node], seed: u64, dir: &Path) -> (Arena, RollUp, PathBuf) {
    let (arena, rollup) = scanned(nodes, seed);
    let id = IndexWriter::write(&arena, &rollup, &meta(), dir).unwrap();
    (arena, rollup, index_path(dir, &id))
}

/// The scan of `nodes` written under `dir` as v0.4.0 and every earlier
/// release wrote it: rolled up with each excluded directory counting its
/// own size (the mark the roll-up reads cleared; the rows keep their
/// flags), every other row as now, and `index_version` 2.1, as v0.4.0
/// marked it. Its file.
pub(crate) fn written_as_before(nodes: &[Node], seed: u64, dir: &Path) -> PathBuf {
    let mut arena = Arena::new(Attrs::Basic);
    for event in events(nodes, seed) {
        arena.push(event).unwrap();
    }
    let excluded: Vec<DirId> = arena.skipped().keys().copied().collect();
    for dir in excluded {
        arena.dir_mut(dir).flags &= !DirRec::EXCLUDED;
    }
    let rollup = roll_up(&mut arena);
    let id = IndexWriter::write(&arena, &rollup, &meta(), dir).unwrap();
    let file = index_path(dir, &id);
    marked(&file, "2.1");
    file
}

/// The index at `file` marked `index_version` `version`, as a release that
/// writes that version marks it.
pub(crate) fn marked(file: &Path, version: &str) {
    let changed = Connection::open(file)
        .unwrap()
        .execute(
            "UPDATE scan_meta SET value = ?1 WHERE key = 'index_version'",
            [version],
        )
        .unwrap();
    assert_eq!(changed, 1, "{}", file.display());
}

/// A value of the file as the index stores a size: the unsigned 64-bit
/// value with the same bits.
fn bits(value: i64) -> u64 {
    value.cast_unsigned()
}

/// A directory's row.
struct DirRow {
    id: u32,
    parent: Option<u32>,
    last_id: u32,
    apparent: u64,
    allocated: u64,
    mtime: i64,
    stored: [u64; 5],
    max_mtime: i64,
    /// The excludes kept the scan out of it: it counts none of its own
    /// bytes in any total.
    excluded: bool,
}

/// What lies in a directory's subtree, itself included, summed in 128 bits:
/// every row's sizes, the later links' (which count in no total), and the
/// uncharged clone members' allocated bytes (which count in
/// `cum_du_compatible` alone).
#[derive(Default)]
struct Sums {
    apparent: u128,
    allocated: u128,
    later_apparent: u128,
    later_allocated: u128,
    cloned_away: u128,
    files: u64,
    dirs: u64,
    newest: i64,
}

/// `sum` as the roll-up keeps it, past 2^64 - 1 at 2^64 - 1, less `taken`
/// (bytes the charging took away from it), at least 0.
fn kept(sum: u128, taken: &[u128]) -> u64 {
    let mut left = sum.min(u128::from(u64::MAX));
    for &t in taken {
        left = left.saturating_sub(t);
    }
    u64::try_from(left).unwrap()
}

/// Where the file at `path` disagrees with its own rows: each directory's
/// stored totals, counts, newest mtime and last id against its subtree's
/// rows, `type_stats` against the files, and the side tables' first ids
/// against their members. Empty when it holds.
#[allow(clippy::too_many_lines)] // one check for each stored column and table
pub(crate) fn disagreements(path: &Path) -> Vec<String> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let mut out = Vec::new();
    let dirs: Vec<DirRow> = db
        .prepare(
            "SELECT id, parent_id, last_id, apparent, allocated, mtime, cum_apparent, \
             cum_allocated, cum_du_compatible, n_files, n_dirs, max_mtime, flags FROM dirs ORDER BY id",
        )
        .unwrap()
        .query_map([], |row| {
            Ok(DirRow {
                id: row.get(0)?,
                parent: row.get(1)?,
                last_id: row.get(2)?,
                apparent: bits(row.get(3)?),
                allocated: bits(row.get(4)?),
                mtime: row.get(5)?,
                stored: [
                    bits(row.get(6)?),
                    bits(row.get(7)?),
                    bits(row.get(8)?),
                    bits(row.get(9)?),
                    bits(row.get(10)?),
                ],
                max_mtime: row.get(11)?,
                excluded: row.get::<_, i64>(12)? & EXCLUDED_ROW != 0,
            })
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let parents: BTreeMap<u32, Option<u32>> = dirs.iter().map(|d| (d.id, d.parent)).collect();
    let mut sums: BTreeMap<u32, Sums> = dirs
        .iter()
        .map(|d| {
            (
                d.id,
                Sums {
                    newest: i64::MIN,
                    ..Sums::default()
                },
            )
        })
        .collect();
    // Adds to `dir` and every directory above it.
    let mut up = |dir: u32, add: &dyn Fn(&mut Sums)| {
        let mut at = Some(dir);
        while let Some(d) = at {
            add(sums.get_mut(&d).unwrap());
            at = parents[&d];
        }
    };
    for d in &dirs {
        let (apparent, allocated, mtime) = (d.apparent, d.allocated, d.mtime);
        let (apparent, allocated) = if d.excluded {
            (0, 0)
        } else {
            (apparent, allocated)
        };
        up(d.id, &|s: &mut Sums| {
            s.apparent += u128::from(apparent);
            s.allocated += u128::from(allocated);
            s.newest = s.newest.max(mtime);
        });
        if let Some(parent) = d.parent {
            up(parent, &|s: &mut Sums| s.dirs += 1);
        }
    }
    let mut types: BTreeMap<String, (u64, u128, u128)> = BTreeMap::new();
    let mut files = db
        .prepare("SELECT parent_id, apparent, allocated, charged, mtime, flags, ext FROM files")
        .unwrap();
    let mut rows = files.query([]).unwrap();
    while let Some(row) = rows.next().unwrap() {
        let parent: u32 = row.get(0).unwrap();
        let apparent = u128::from(bits(row.get(1).unwrap()));
        let allocated = u128::from(bits(row.get(2).unwrap()));
        let charged: bool = row.get(3).unwrap();
        let mtime: i64 = row.get(4).unwrap();
        let later = row.get::<_, i64>(5).unwrap() & LATER_LINK != 0;
        let ext: String = row.get(6).unwrap();
        up(parent, &|s: &mut Sums| {
            s.apparent += apparent;
            s.allocated += allocated;
            if later {
                s.later_apparent += apparent;
                s.later_allocated += allocated;
            } else if !charged {
                s.cloned_away += allocated;
            }
            s.files += 1;
            s.newest = s.newest.max(mtime);
        });
        if !later {
            let t = types.entry(ext).or_default();
            t.0 += 1;
            t.1 += if charged { allocated } else { 0 };
            t.2 += apparent;
        }
    }
    for d in &dirs {
        let s = &sums[&d.id];
        let want = [
            kept(s.apparent, &[s.later_apparent]),
            kept(s.allocated, &[s.later_allocated, s.cloned_away]),
            kept(s.allocated, &[s.later_allocated]),
            s.files,
            s.dirs,
        ];
        let names = [
            "cum_apparent",
            "cum_allocated",
            "cum_du_compatible",
            "n_files",
            "n_dirs",
        ];
        for ((name, stored), want) in names.iter().zip(d.stored).zip(want) {
            if stored != want {
                out.push(format!(
                    "dirs row {}: {name} {stored}, its rows {want}",
                    d.id
                ));
            }
        }
        if d.max_mtime != s.newest {
            out.push(format!(
                "dirs row {}: max_mtime {}, its rows {}",
                d.id, d.max_mtime, s.newest
            ));
        }
        if u64::from(d.last_id) != u64::from(d.id) + s.files + s.dirs {
            out.push(format!("dirs row {}: last_id {}", d.id, d.last_id));
        }
    }
    let stored: BTreeMap<String, (u64, u64, u64)> = db
        .prepare("SELECT ext, n, allocated, apparent FROM type_stats")
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                (bits(row.get(1)?), bits(row.get(2)?), bits(row.get(3)?)),
            ))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let want: BTreeMap<String, (u64, u64, u64)> = types
        .into_iter()
        .map(|(ext, (n, allocated, apparent))| {
            (ext, (n, kept(allocated, &[]), kept(apparent, &[])))
        })
        .collect();
    if stored != want {
        out.push(format!("type_stats {stored:?}, its files {want:?}"));
    }
    for (table, column, extra) in [
        ("hardlinks", "link_first", ", seen"),
        ("clones", "clone_first", ", 0"),
    ] {
        let wrong: Vec<(i64, Option<i64>, i64, i64)> = db
            .prepare(&format!(
                "SELECT t.first_id, m.lowest, t.n, coalesce(m.n, 0) FROM \
                 (SELECT first_id{extra} AS n FROM {table}) AS t \
                 LEFT JOIN (SELECT {column} AS first, min(id) AS lowest, count(*) AS n \
                   FROM shared_members WHERE {column} IS NOT NULL GROUP BY 1) AS m \
                 ON m.first = t.first_id \
                 WHERE m.lowest IS NOT t.first_id OR (t.n != 0 AND t.n != m.n)"
            ))
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        if !wrong.is_empty() {
            out.push(format!("{table}: {wrong:?}"));
        }
    }
    out
}

/// What `summary` and `by-type` answer for directory `dir` (an id of
/// `view`), and its node read back.
fn answers(view: &(impl TreeView + ?Sized), dir: u32) -> (String, String) {
    let classes = Classes::vendored();
    let sub = Subtree::new(view, dir);
    let summary = query::summary(&sub, &[]);
    let by_type = query::by_type(
        &sub,
        &ByTypeQuery {
            classes: &classes,
            examples: 3,
            filters: query::Filters::default(),
            limit: None,
            size: query::SizeKind::Allocated,
            sort: query::SortKey::Size,
            reverse: false,
        },
    );
    (
        format!("{summary:?}"),
        serde_json::to_string(&by_type.entries).unwrap(),
    )
}

/// Every directory of the scan of `nodes` answers `summary` and `by-type`
/// from its saved scan at `file` as it does from the scan.
fn answers_alike(arena: &Arena, rollup: &RollUp, file: &Path) {
    let index = Index::open(file).unwrap();
    let view = ArenaView::new(arena, rollup, PathBuf::from("/r"));
    for dir in 0..view.len() {
        if !view.node(dir).is_dir() {
            continue;
        }
        assert_eq!(answers(&index, dir), answers(&view, dir), "directory {dir}");
    }
    assert!(index.failure().is_none(), "{:?}", index.failure());
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn p5_core_18_a_written_index_holds_its_totals_to_its_own_rows(
        picks in prop::collection::vec(
            (any::<u16>(), any::<u8>(), 1u16..5000, any::<u8>()),
            0..120,
        ),
        seed in any::<u64>(),
    ) {
        let env = TestEnv::new();
        let nodes = tree(&picks);
        let (arena, rollup, file) = written(&nodes, seed, &env.tmp_dir());
        let wrong = disagreements(&file);
        prop_assert!(wrong.is_empty(), "{wrong:#?}");
        answers_alike(&arena, &rollup, &file);
    }
}

/// A tree that holds every case of [`tree`] at once.
pub(crate) fn every_case() -> Vec<Node> {
    let picks: Vec<(u16, u8, u16, u8)> = (0..64u8)
        .map(|i| (u16::from(i) * 7, i, 100 + u16::from(i) * 37, i / 16))
        .collect();
    tree(&picks)
}

/// The rules above, against files the writer did not write as they stand:
/// each column or table changed alone, as a writer that got it wrong would
/// leave it, is reported. `cum_du_compatible` stored as `cum_allocated`
/// (clones deduplicated as links are) is one of them: it passed every test
/// before these.
#[test]
fn p5_core_18_the_check_of_a_written_index_reports_each_wrong_column() {
    let env = TestEnv::new();
    let nodes = every_case();
    let (_, _, file) = written(&nodes, 1, &env.tmp_dir());
    assert_eq!(disagreements(&file), Vec::<String>::new());
    let db = Connection::open(&file).unwrap();
    let clone_dirs: i64 = db
        .query_row(
            "SELECT count(*) FROM dirs WHERE cum_du_compatible != cum_allocated",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(clone_dirs > 0, "the tree has no uncharged clone");
    drop(db);
    for (what, change) in [
        (
            "cum_du_compatible",
            "UPDATE dirs SET cum_du_compatible = cum_allocated",
        ),
        (
            "cum_apparent",
            "UPDATE dirs SET cum_apparent = cum_apparent + 1 WHERE id = (SELECT max(id) FROM dirs)",
        ),
        (
            "cum_allocated",
            "UPDATE dirs SET cum_allocated = 1 << 40 WHERE id = 0",
        ),
        (
            "n_files",
            "UPDATE dirs SET n_files = n_files + 1 WHERE id = 0",
        ),
        (
            "max_mtime",
            "UPDATE dirs SET max_mtime = max_mtime - 1 WHERE id = 0",
        ),
        (
            "type_stats",
            "UPDATE type_stats SET n = n + 1 WHERE ext = 'bin'",
        ),
        (
            "type_stats",
            &format!("UPDATE files SET flags = flags & ~{LATER_LINK} WHERE flags & {LATER_LINK}"),
        ),
        ("hardlinks", "UPDATE hardlinks SET first_id = first_id + 1"),
    ] {
        let copy = env.tmp_dir().join("changed.db");
        std::fs::copy(&file, &copy).unwrap();
        Connection::open(&copy)
            .unwrap()
            .execute_batch(change)
            .unwrap();
        let wrong = disagreements(&copy);
        assert!(
            wrong.iter().any(|w| w.contains(what)),
            "{change}: {wrong:#?}"
        );
    }
}

/// Totals past 2^63 and 2^64: five sparse files of 2^63 - 1 apparent bytes,
/// with a later link of one of them. The directory's totals saturate at
/// 2^64 - 1 less the later link, `type_stats` saturates alike instead of
/// wrapping (or, in a debug build, panicking), every size reads back from
/// the index as the scan held it, and `by-type` answers alike from both.
#[test]
fn p5_core_18_totals_past_2_to_the_64_saturate_alike_in_rows_tables_and_answers() {
    let env = TestEnv::new();
    let mut picks: Vec<(u16, u8, u16, u8)> = (0..5).map(|_| (0, 13, 1, 1)).collect();
    // Two links of one huge inode, and a plain file.
    picks.extend([(0, 14, 2, 1), (0, 14, 3, 1), (0, 5, 4, 0)]);
    let nodes = tree(&picks);
    let (arena, rollup, file) = written(&nodes, 3, &env.tmp_dir());
    assert_eq!(disagreements(&file), Vec::<String>::new());
    let db = Connection::open(&file).unwrap();
    let (apparent, n): (i64, i64) = db
        .query_row(
            "SELECT apparent, n FROM type_stats WHERE ext = 'bin'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((bits(apparent), n), (u64::MAX, 6));
    let root: i64 = db
        .query_row("SELECT cum_apparent FROM dirs WHERE id = 0", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(bits(root), u64::MAX - HUGE);
    drop(db);
    let index = Index::open(&file).unwrap();
    assert_eq!(index.node(0).apparent, u64::MAX - HUGE);
    answers_alike(&arena, &rollup, &file);
}

/// A hard-linked inode that is also a member of a clone group is charged
/// at the clone group's first member, not at its own lowest link, as
/// docs/index-format.md says: `hardlinks.first_id` is the lowest link,
/// `clones.first_id` the member charged; `shared_members` names both groups
/// of the inode's lowest link, and only the link group of a later link.
#[test]
fn p5_core_18_a_link_group_inside_a_clone_group_is_charged_at_the_groups_first_member() {
    // Each file's name, `charged`, `link_first` and `clone_first`.
    type Row = (Vec<u8>, bool, Option<i64>, Option<i64>);
    let env = TestEnv::new();
    // `a-0` a clone of group 1 alone; `b-1` and `c-2` two links of the
    // cloned inode of group 1 (sharing every block).
    let picks = [(0, 9, 5, 0), (0, 11, 1, 0), (0, 11, 2, 0)];
    let nodes = tree(&picks);
    let (_, _, file) = written(&nodes, 5, &env.tmp_dir());
    assert_eq!(disagreements(&file), Vec::<String>::new());
    let db = Connection::open(&file).unwrap();
    let rows: Vec<Row> = db
        .prepare(
            "SELECT f.name, f.charged, m.link_first, m.clone_first FROM files AS f \
             LEFT JOIN shared_members AS m ON m.id = f.id ORDER BY f.id",
        )
        .unwrap()
        .query_map(params![], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            (b"a-0.txt".to_vec(), true, None, Some(1)),
            (b"b-1.txt".to_vec(), false, Some(2), Some(1)),
            (b"c-2.txt".to_vec(), false, Some(2), None),
        ]
    );
    let firsts: (i64, i64) = db
        .query_row(
            "SELECT (SELECT first_id FROM hardlinks), (SELECT first_id FROM clones)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(firsts, (2, 1));
}

/// An export writes a directory's totals past 2^63 - 1 as the index holds
/// them, the signed value's bits read as unsigned, where it wrote 0: two
/// sparse files of nearly 2^63 bytes, apparent and allocated.
#[test]
fn p5_core_18_export_writes_totals_past_2_to_the_63_as_stored() {
    use crate::interchange::flat::{self, Flat};
    let env = TestEnv::new();
    let nodes = tree(&[(0, 13, 1, 0), (0, 13, 2, 0)]);
    let (_, _, file) = written(&nodes, 3, &env.tmp_dir());
    assert_eq!(disagreements(&file), Vec::<String>::new());
    let index = Index::open(&file).unwrap();
    let root = index.node(0);
    assert!(root.allocated > HUGE && root.apparent > HUGE, "{root:?}");
    let mut out = Vec::new();
    flat::write(&index, 0, Flat::Ndjson, &mut out).unwrap();
    let line = out.split(|&b| b == b'\n').next().unwrap();
    let row: serde_json::Value = serde_json::from_slice(line).unwrap();
    assert_eq!(
        (
            row["subtree_allocated_bytes"].as_u64(),
            row["subtree_apparent_bytes"].as_u64()
        ),
        (Some(root.allocated), Some(root.apparent)),
        "{row}"
    );
}
