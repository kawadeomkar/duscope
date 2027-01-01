//! P5-CORE-01: the incremental rescan's checks and merge on trees on disk,
//! with the history scripted as `FSEvents` reports such changes, so they
//! run on every platform: a merged index equals a full scan's, and every
//! fallback reason is reached. P5-CORE-11: each source of the volatile set
//! reads again a file the history does not report. The real history's
//! replay of the fixture tree is `duscope/tests/incremental.rs`, in the
//! platform tests. P5-CORE-31: a graft from a saved scan whose rows break
//! the layout fails.

use std::cell::Cell;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use duscope_testkit::TestEnv;
use duscope_walk::fsevents::Replay;
use duscope_walk::{
    Attrs, DirHandle, Entry, FsEventsError, FsEventsMark, Provider, ScanError, ScanEvent,
    VolumeInfo, WalkOptions, WalkSummary, provider, walk_with,
};
use rusqlite::types::Value;

use super::{
    Changes, Checks, Costs, Fallback, History, MAX_AGE_NS, Merged, Pruning, REPLAY_TIMEOUT, Saved,
    SavedDir, SavedVolume, Stop, VOLATILE_WINDOW_NS, by_dev, merge, plan, replay, sample,
};
use crate::CoreError;
use crate::arena::Arena;
use crate::index::reader::range::tests::rekey;
use crate::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use crate::query::TreeView;
use crate::rollup::roll_up;

/// The mark every volume of a test's scans carries, on every platform.
fn scan_mark() -> FsEventsMark {
    FsEventsMark {
        uuid: "5A1E0000-0000-0000-0000-000000000000".to_owned(),
        event_id: 100,
        os_build: "25G332".to_owned(),
    }
}

/// A replay's answer, given the directory it is limited to.
type Answer<'a> = &'a dyn Fn(&Path) -> Result<Replay, FsEventsError>;

/// A history that answers every replay with `replay`, at event id 200.
struct Script<'a> {
    now: Option<u64>,
    replay: Answer<'a>,
    replays: Cell<usize>,
    /// Whether the volumes' histories may stand in for a read.
    reusable: bool,
    /// How long a replay takes on the history's own clock: one given less
    /// time stops before the history's end, as a real one does.
    took: Duration,
    /// The time the last replay was given.
    limit: Cell<Option<Duration>>,
}

impl History for Script<'_> {
    fn now(&self) -> Option<u64> {
        self.now
    }

    fn replay(
        &self,
        _dev: u64,
        mark: &FsEventsMark,
        under: &Path,
        limit: Duration,
    ) -> Result<Replay, FsEventsError> {
        assert_eq!(*mark, scan_mark());
        self.replays.set(self.replays.get() + 1);
        self.limit.set(Some(limit));
        let replayed = (self.replay)(under)?;
        Ok(Replay {
            history_done: replayed.history_done && self.took <= limit,
            ..replayed
        })
    }

    fn mark(&self, _dev: u64, now: u64) -> Option<FsEventsMark> {
        Some(FsEventsMark {
            event_id: now,
            ..scan_mark()
        })
    }

    fn reusable(&self, _fs_type: &str) -> bool {
        self.reusable
    }
}

fn script(replay: Answer<'_>) -> Script<'_> {
    Script {
        now: Some(200),
        replay,
        replays: Cell::new(0),
        reusable: true,
        took: Duration::ZERO,
        limit: Cell::new(None),
    }
}

/// A replay of `root` that reports `dirs` (relative to it) changed.
fn reporting(root: &Path, dirs: &[&str]) -> Replay {
    Replay {
        root: root.to_owned(),
        dirs: dirs
            .iter()
            .map(|d| {
                if d.is_empty() {
                    root.to_owned()
                } else {
                    root.join(d)
                }
            })
            .collect(),
        history_done: true,
        ..Replay::default()
    }
}

/// The time now, Unix nanoseconds.
fn now_ns() -> i64 {
    let since = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    i64::try_from(since.as_nanos()).unwrap()
}

/// When a test's saved scan is dated: the window and a minute from now, so
/// that nothing in a tree made now is volatile (`VOLATILE_WINDOW_NS`) but
/// what a test dates otherwise.
fn settled_ns() -> i64 {
    now_ns() + VOLATILE_WINDOW_NS + 60_000_000_000
}

/// A scan's `scan_meta`, started at `started`.
fn meta(root: &Path, id: &str, started: i64, options: &str, excluded: u64) -> ScanMeta {
    ScanMeta {
        scan_id: ScanId::new(id.as_bytes(), started, [0; 8]),
        root: root.as_os_str().as_encoded_bytes().to_vec(),
        root_as_given: root.as_os_str().as_encoded_bytes().to_vec(),
        started_at: started,
        finished_at: started + 1,
        options: options.to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
        thread_count: 4,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: excluded,
        clones_unavailable: false,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.0.0".to_owned(),
    }
}

fn opts() -> WalkOptions {
    WalkOptions {
        threads: 4,
        ..WalkOptions::default()
    }
}

/// Writes `arena`'s index under `dir` and opens it.
fn write(mut arena: Arena, meta: &ScanMeta, dir: &Path) -> Index {
    let rollup = roll_up(&mut arena);
    IndexWriter::write(&arena, &rollup, meta, dir).unwrap();
    Index::open(&index_path(dir, &meta.scan_id)).unwrap()
}

/// A full scan of `root`, each volume marked, saved under `dir`.
fn full(root: &Path, dir: &Path, id: &str, started: i64, options: &str) -> (Index, WalkSummary) {
    full_with(&opts(), root, dir, id, started, options)
}

/// [`full`] with the walk's options `walk`.
fn full_with(
    walk: &WalkOptions,
    root: &Path,
    dir: &Path,
    id: &str,
    started: i64,
    options: &str,
) -> (Index, WalkSummary) {
    full_lasting(walk, root, dir, id, (started, started + 1), options)
}

/// [`full_with`] of a scan that started and finished at `times`.
fn full_lasting(
    walk: &WalkOptions,
    root: &Path,
    dir: &Path,
    id: &str,
    (started, finished): (i64, i64),
    options: &str,
) -> (Index, WalkSummary) {
    let mut arena = Arena::new(Attrs::Basic);
    let provider = provider(walk).unwrap();
    let summary = walk_with(&*provider, root, walk, |mut event| {
        if let ScanEvent::Volume(volume) = &mut event {
            volume.fsevents = volume.entered().then(scan_mark);
        }
        arena.push(event).unwrap();
    })
    .unwrap();
    let meta = ScanMeta {
        finished_at: finished,
        ..meta(root, id, started, options, summary.excluded)
    };
    (write(arena, &meta, dir), summary)
}

/// The incremental rescan of `parent`'s root, saved under `dir`.
fn incremental(
    parent: &Index,
    root: &Path,
    dir: &Path,
    history: &dyn History,
) -> Result<(Index, Merged), Stop> {
    incremental_with(&opts(), parent, root, dir, history)
}

/// [`incremental`] with the walk's options `walk`.
fn incremental_with(
    walk: &WalkOptions,
    parent: &Index,
    root: &Path,
    dir: &Path,
    history: &dyn History,
) -> Result<(Index, Merged), Stop> {
    let provider = provider(walk).unwrap();
    incremental_by(&*provider, walk, parent, root, dir, history)
        .map(|(index, merged, _)| (index, merged))
}

/// [`incremental_with`] read through `provider`, with the entries of its
/// volatile set.
fn incremental_by(
    provider: &dyn Provider,
    walk: &WalkOptions,
    parent: &Index,
    root: &Path,
    dir: &Path,
    history: &dyn History,
) -> Result<(Index, Merged, usize), Stop> {
    let checks = Checks {
        now_ns: parent.meta().started_at + 3_600_000_000_000,
        max_age_ns: MAX_AGE_NS,
        tool_version: "0.0.0",
        costs: None,
    };
    let planned = plan(parent, &checks, history, provider)?;
    let mut arena = Arena::new(Attrs::Basic);
    let merged = merge(
        &planned,
        parent,
        root,
        walk,
        provider,
        history,
        &mut |event| arena.push(event).unwrap(),
    )?;
    let mut meta = meta(
        root,
        "merged",
        parent.meta().started_at + 1,
        "{}",
        merged.summary.excluded,
    );
    meta.incremental = true;
    Ok((write(arena, &meta, dir), merged, planned.volatile()))
}

/// Every row of `table`, in its key's order.
fn rows(index: &Index, table: &str, order: &str) -> Vec<Vec<Value>> {
    let mut stmt = index
        .db()
        .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
        .unwrap();
    let width = stmt.column_count();
    stmt.query_map([], |row| {
        (0..width).map(|i| row.get::<_, Value>(i)).collect()
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

/// The tables two scans of one tree must hold alike.
const TABLES: [(&str, &str); 7] = [
    ("dirs", "id"),
    ("files", "id"),
    ("hardlinks", "dev, ino"),
    ("clones", "dev, clone_id"),
    ("shared_members", "id"),
    ("scan_errors", "dir_id, name"),
    ("type_stats", "ext"),
];

fn assert_same(merged: &Index, fresh: &Index) {
    for (table, order) in TABLES {
        let (got, want) = (rows(merged, table, order), rows(fresh, table, order));
        if got != want {
            let first = got
                .iter()
                .zip(&want)
                .position(|(a, b)| a != b)
                .unwrap_or(got.len().min(want.len()));
            panic!(
                "{table} differs ({} rows against {}), first at row {first}:\n merged {:?}\n  fresh {:?}",
                got.len(),
                want.len(),
                got.get(first),
                want.get(first)
            );
        }
    }
}

fn file(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![7u8; bytes]).unwrap();
}

/// Clones `from` to `to` (APFS `clonefile`, a reflink elsewhere); false
/// where the filesystem has neither.
fn clone(from: &Path, to: &Path) -> bool {
    let tries: [&[&str]; 2] = [&["-c"], &["--reflink=always"]];
    tries.iter().any(|flags| {
        Command::new("cp")
            .args(*flags)
            .arg(from)
            .arg(to)
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// A tree of 140 directories: 120 of bulk under `keep/`, beside the ones
/// the scripted changes touch.
fn tree(root: &Path) {
    for k in 0..120 {
        file(&root.join(format!("keep/k{k}/f.txt")), 100 + k);
    }
    for d in ["a/a1", "a/a2", "a/a3", "a/a4", "a/a5"] {
        file(&root.join(d).join("f"), 2000);
    }
    file(&root.join("a/a5/src.bin"), 64 * 1024);
    file(&root.join("b/bfile"), 1000);
    file(&root.join("links/x/one"), 30_000);
    fs::create_dir_all(root.join("links/y")).unwrap();
    file(&root.join("keep/k5/pair1"), 40_000);
    fs::create_dir_all(root.join("pair/z")).unwrap();
    fs::hard_link(root.join("keep/k5/pair1"), root.join("pair/z/pair2")).unwrap();
    file(&root.join("deep/d1/d2/d3/file"), 10);
    file(&root.join("doomed/sub1/sub2/file"), 10);
    file(&root.join("mover/m/file"), 500);
    // Entries other than files and directories, which nothing touches.
    let made = Command::new("mkfifo")
        .arg(root.join("keep/k11/pipe"))
        .status()
        .unwrap();
    assert!(made.success());
    std::os::unix::fs::symlink("f.txt", root.join("keep/k12/link")).unwrap();
}

#[test]
fn p5_core_01_a_merged_index_equals_a_full_scan_after_scripted_changes() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    // Clones where the filesystem makes them (APFS): a pair, one of which
    // goes, leaving the other alone in a directory nothing touches.
    let clones = clone(&root.join("keep/k7/f.txt"), &root.join("keep/k8/c2"));
    let index_dir = env.tmp_dir().join("index");
    let (parent, _) = full(&root, &index_dir, "parent", settled_ns(), "{}");

    // Creates, deletes, renames, links and chmods, each with the
    // directories FSEvents reports for it.
    let mut reported = Vec::new();
    file(&root.join("a/a1/new.txt"), 3000);
    reported.push("a/a1");
    fs::remove_file(root.join("deep/d1/d2/d3/file")).unwrap();
    reported.push("deep/d1/d2/d3");
    fs::remove_dir_all(root.join("doomed/sub1")).unwrap();
    reported.extend(["doomed", "doomed/sub1", "doomed/sub1/sub2"]);
    fs::rename(root.join("mover/m"), root.join("b/m")).unwrap();
    reported.extend(["mover", "b"]);
    // A new link of a file nothing else touches: FSEvents reports the new
    // name's directory, and the original's as a change of its parent.
    fs::hard_link(root.join("links/x/one"), root.join("links/y/one2")).unwrap();
    reported.extend(["links/y", "links"]);
    // One link of a pair gone: the other, untouched, has one link now.
    fs::remove_file(root.join("pair/z/pair2")).unwrap();
    reported.push("pair/z");
    fs::set_permissions(root.join("a/a2/f"), fs::Permissions::from_mode(0o600)).unwrap();
    reported.push("a/a2");
    // A directory's mode is a change of its parent's entries.
    fs::set_permissions(root.join("a/a3"), fs::Permissions::from_mode(0o700)).unwrap();
    reported.push("a");
    fs::write(root.join("b/bfile"), vec![9u8; 50_000]).unwrap();
    file(&root.join("a/a4/newdir/inner/file"), 4000);
    reported.extend(["a/a4", "a/a4/newdir", "a/a4/newdir/inner"]);
    if clones {
        // The pair's other member, now sharing nothing; and a new clone of
        // a file that shared nothing, whose directory FSEvents reports.
        fs::remove_file(root.join("keep/k8/c2")).unwrap();
        reported.push("keep/k8");
        assert!(clone(
            &root.join("a/a5/src.bin"),
            &root.join("keep/k9/dst.bin")
        ));
        reported.extend(["keep/k9", "a/a5"]);
    }

    let replay = |under: &Path| Ok(reporting(under, &reported));
    let history = script(&replay);
    let (merged, outcome) =
        incremental(&parent, &root, &env.tmp_dir().join("merged"), &history).unwrap();
    assert_eq!(history.replays.get(), 1, "one volume, replayed at the root");
    let (fresh, walked) = full(&root, &env.tmp_dir().join("fresh"), "fresh", now_ns(), "{}");
    assert_same(&merged, &fresh);
    assert_eq!(outcome.summary.entries, walked.entries);
    assert_eq!(outcome.summary.dirs, walked.dirs);
    // The reported directories, their subdirectories and the way down to
    // them were read; `keep/`'s untouched subdirectories were not.
    let total = rows(&fresh, "dirs", "id").len() as u64;
    assert!(
        outcome.rescanned_dirs < total / 3,
        "{} of {total} directories read",
        outcome.rescanned_dirs
    );
    // The new scan's volumes carry the event id sampled before the replay.
    let marks = rows(&merged, "scan_volumes", "rowid");
    assert_eq!(marks[0][10], Value::Integer(200), "{marks:?}");
}

/// The subdirectories of `wide/` in [`p5_core_08_a_merge_of_many_grafts_equals_a_full_scan`].
const WIDE: usize = 1_500;

#[test]
fn p5_core_08_a_merge_of_many_grafts_equals_a_full_scan() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    // A change in `wide/` reads it and its children, and takes each
    // child's `sub/` from the saved scan: one graft apiece, each holding a
    // directory and files, so each runs both of a subtree's reads.
    for w in 0..WIDE {
        file(&root.join(format!("wide/w{w}/f")), 10 + w);
        file(&root.join(format!("wide/w{w}/sub/g")), 20);
        file(&root.join(format!("wide/w{w}/sub/d/h")), 30 + w);
    }
    let (parent, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        settled_ns(),
        "{}",
    );
    file(&root.join("wide/new.txt"), 3000);
    let replay = |under: &Path| Ok(reporting(under, &["wide"]));
    let history = script(&replay);
    let (merged, outcome) =
        incremental(&parent, &root, &env.tmp_dir().join("merged"), &history).unwrap();
    let (fresh, walked) = full(&root, &env.tmp_dir().join("fresh"), "fresh", now_ns(), "{}");
    assert_same(&merged, &fresh);
    assert_eq!(outcome.summary.entries, walked.entries);
    assert_eq!(outcome.summary.dirs, walked.dirs);
    // Read: the root, `wide/` and its children. Every other directory came
    // from the saved scan: each child's `sub/` and `sub/d/`, and the
    // root's other children with theirs.
    assert_eq!(outcome.rescanned_dirs, 2 + WIDE as u64);
    assert!(walked.dirs - outcome.rescanned_dirs > 2 * WIDE as u64);
}

/// A saved scan of the test tree, and what `incremental` gives with the
/// history `replay`.
fn fallback_of(env: &TestEnv, change: impl FnOnce(&Path), replay: Answer<'_>) -> Option<Fallback> {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    let (parent, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        settled_ns(),
        "{}",
    );
    change(&root);
    let history = script(replay);
    match incremental(&parent, &root, &env.tmp_dir().join("merged"), &history) {
        Ok(_) => None,
        Err(Stop::Fallback(reason, detail)) => {
            assert!(!detail.is_empty());
            Some(reason)
        }
        Err(other) => panic!("{other:?}"),
    }
}

fn nothing(_: &Path) {}

#[test]
fn p5_core_01_each_failed_check_names_its_fallback_reason() {
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    assert_eq!(fallback_of(&TestEnv::new(), nothing, &quiet), None);
    let failing = |error: fn(&Path) -> FsEventsError| {
        move |under: &Path| -> Result<Replay, FsEventsError> { Err(error(under)) }
    };
    let cases: [(Fallback, Answer<'_>); 6] = [
        (
            Fallback::VolumeChanged,
            &failing(|_| FsEventsError::OtherHistory {
                dev: 1,
                recorded: "A".to_owned(),
                found: "B".to_owned(),
            }),
        ),
        (
            Fallback::HistoryGone,
            &failing(|_| FsEventsError::IdsBehind {
                since: 100,
                current: 3,
            }),
        ),
        (
            Fallback::FseventsDisabled,
            &failing(|under| FsEventsError::Disabled {
                mount_point: under.to_owned(),
            }),
        ),
        (Fallback::EventsDropped, &|under: &Path| {
            Ok(Replay {
                dropped: true,
                ..reporting(under, &[])
            })
        }),
        (Fallback::HistoryGone, &|under: &Path| {
            Ok(Replay {
                history_done: false,
                ..reporting(under, &[])
            })
        }),
        (Fallback::TooManyChanges, &|under: &Path| {
            let dirs: Vec<String> = (0..30).map(|k| format!("keep/k{k}")).collect();
            let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
            Ok(reporting(under, &dirs))
        }),
    ];
    for (reason, replay) in cases {
        assert_eq!(
            fallback_of(&TestEnv::new(), nothing, replay),
            Some(reason),
            "{}",
            reason.as_str()
        );
    }
    // The post-check: a directory changed that the history does not
    // report, deep in a subtree taken from the saved scan.
    assert_eq!(
        fallback_of(
            &TestEnv::new(),
            |root| file(&root.join("keep/k3/unreported"), 10),
            &quiet
        ),
        Some(Fallback::PostCheckFailed)
    );
    // The root itself replaced while a directory above it changed
    // (DEV-122): its ctime is not the scan's.
    let above = |under: &Path| {
        Ok(Replay {
            ancestors_changed: true,
            ..reporting(under, &[])
        })
    };
    assert_eq!(fallback_of(&TestEnv::new(), nothing, &above), None);
    assert_eq!(
        fallback_of(
            &TestEnv::new(),
            |root| fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap(),
            &above
        ),
        Some(Fallback::PostCheckFailed)
    );
}

#[test]
fn p5_core_01_age_options_and_history_are_checked_before_any_replay() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    let excludes = env.tmp_dir().join("excludes.txt");
    fs::write(&excludes, "*.tmp\n").unwrap();
    let options = format!(r#"{{"exclude_files": [{:?}]}}"#, excludes.to_str().unwrap());
    let started = now_ns();
    let (parent, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        started,
        &options,
    );
    let replay = |_: &Path| -> Result<Replay, FsEventsError> { panic!("replayed") };
    let history = script(&replay);
    let native = provider(&opts()).unwrap();
    let checked = |now_ns: i64, tool_version: &str, history: &dyn History| {
        let checks = Checks {
            now_ns,
            max_age_ns: MAX_AGE_NS,
            tool_version,
            costs: None,
        };
        match plan(&parent, &checks, history, &*native) {
            Err(Stop::Fallback(reason, _)) => Some(reason),
            Err(Stop::NoHistory) => None,
            other => panic!("{other:?}"),
        }
    };
    let day = 86_400_000_000_000;
    assert_eq!(
        checked(started + 8 * day, "0.0.0", &history),
        Some(Fallback::IndexTooOld)
    );
    assert_eq!(
        checked(started + day, "9.9.9", &history),
        Some(Fallback::OptionsChanged),
        "a scan another duscope took"
    );
    // The file `--exclude-from` named, edited since the scan.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&excludes, "*.tmp\n*.log\n").unwrap();
    assert_eq!(
        checked(started + day, "0.0.0", &history),
        Some(Fallback::OptionsChanged)
    );
    // No history on this platform: no check failed, and none ran.
    let none = Script {
        now: None,
        ..script(&replay)
    };
    assert_eq!(checked(started + 8 * day, "9.9.9", &none), None);
    // A scan that followed links read outside the root's history.
    let linked = fs::canonicalize(env.tmp_dir()).unwrap().join("linked");
    tree(&linked);
    let (followed, _) = full(
        &linked,
        &env.tmp_dir().join("index"),
        "followed",
        started,
        r#"{"follow_symlinks": true}"#,
    );
    let checks = Checks {
        now_ns: started,
        max_age_ns: MAX_AGE_NS,
        tool_version: "0.0.0",
        costs: None,
    };
    assert!(matches!(
        plan(&followed, &checks, &history, &*native),
        Err(Stop::Fallback(Fallback::HistoryGone, _))
    ));
}

#[test]
fn p5_core_01_a_scan_without_a_mark_is_volume_changed() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    // Saved with no mark, as on a volume FSEvents keeps no history of.
    let mut arena = Arena::new(Attrs::Basic);
    let provider = provider(&opts()).unwrap();
    walk_with(&*provider, &root, &opts(), |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let parent = write(
        arena,
        &meta(&root, "unmarked", now_ns(), "{}", 0),
        &env.tmp_dir(),
    );
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    assert!(matches!(
        incremental(&parent, &root, &env.tmp_dir().join("merged"), &history),
        Err(Stop::Fallback(Fallback::VolumeChanged, _))
    ));
    assert_eq!(history.replays.get(), 0);
}

#[test]
fn p5_core_01_reasons_are_the_conventions_values() {
    assert_eq!(
        Fallback::ALL.map(Fallback::as_str),
        [
            "index_too_old",
            "volume_changed",
            "history_gone",
            "fsevents_disabled",
            "options_changed",
            "too_many_changes",
            "events_dropped",
            "post_check_failed",
            "replay_slower",
        ]
    );
    assert_eq!(Fallback::OptionsChanged.words(), "options changed");
    for (walk, core) in [
        (
            duscope_walk::fsevents::Fallback::VolumeChanged,
            Fallback::VolumeChanged,
        ),
        (
            duscope_walk::fsevents::Fallback::HistoryGone,
            Fallback::HistoryGone,
        ),
        (
            duscope_walk::fsevents::Fallback::FseventsDisabled,
            Fallback::FseventsDisabled,
        ),
        (
            duscope_walk::fsevents::Fallback::EventsDropped,
            Fallback::EventsDropped,
        ),
    ] {
        assert_eq!(Fallback::from(walk), core);
        assert_eq!(walk.as_str(), core.as_str());
    }
}

/// A saved scan of the directories at `rels` and of every one above them,
/// made by hand: their ids in depth-first order, as a scan numbers them.
fn saved_of(rels: &[&[u8]]) -> Saved {
    use std::collections::{BTreeSet, HashMap};
    let mut all: BTreeSet<Vec<&[u8]>> = BTreeSet::from([Vec::new()]);
    for rel in rels {
        let names: Vec<&[u8]> = rel.split(|&c| c == b'/').collect();
        for depth in 1..=names.len() {
            all.insert(names[..depth].to_vec());
        }
    }
    // A path sorts before the paths below it, and those come together.
    let order: Vec<Vec<&[u8]>> = all.into_iter().collect();
    let id = |at: usize| u32::try_from(at).unwrap();
    let mut dirs = Vec::new();
    let mut children: HashMap<u32, HashMap<Box<[u8]>, usize>> = HashMap::new();
    for (at, names) in order.iter().enumerate() {
        let last = order[at..]
            .iter()
            .take_while(|below| below.starts_with(names))
            .count();
        let parent = match names.split_last() {
            Some((name, up)) => {
                let parent = id(order.iter().position(|dir| dir == up).unwrap());
                children
                    .entry(parent)
                    .or_default()
                    .insert(name.to_vec().into_boxed_slice(), at);
                parent
            }
            None => 0,
        };
        dirs.push(SavedDir {
            id: id(at),
            last_id: id(at + last - 1),
            parent,
            name: names.last().copied().unwrap_or_default().into(),
            mtime: 0,
            ctime: 0,
            dev: 1,
            flags: 0,
            errors: None,
        });
    }
    Saved {
        dirs,
        children,
        volumes: Vec::new(),
        by_dev: HashMap::new(),
        attrs: Attrs::Basic,
        excluded_files: 0,
        clones_unavailable: false,
    }
}

#[test]
fn p5_core_01_the_way_down_and_subtrees_to_read_whole() {
    let saved = saved_of(&[b"a/b/c/d/e", b"x/y/z/w", b"x/yy", b"q"]);
    let id = |rel: &[u8]| saved.at(rel).unwrap().id;
    let mut changes = Changes::default();
    changes.changed.insert(b"a/b/c".to_vec());
    changes.deep.insert(b"x/y".to_vec());
    changes.close(&saved);
    let above: Vec<&[u8]> = vec![b"", b"a", b"a/b", b"x"];
    for rel in above {
        assert!(changes.above.contains(rel), "{}", rel.escape_ascii());
    }
    assert_eq!(changes.above.len(), 4);
    // The children of a reported directory are read, not its grandchildren.
    let reads = |parent: &[u8], rel: &[u8]| changes.reads(parent, rel, id(rel));
    assert!(reads(b"a/b/c", b"a/b/c/d"));
    assert!(!reads(b"a/b/c/d", b"a/b/c/d/e"));
    assert!(reads(b"x", b"x/y"));
    assert!(reads(b"x/y/z", b"x/y/z/w"));
    assert!(!reads(b"x", b"x/yy"));
    assert!(!reads(b"", b"q"));
}

/// P5-SEC-11: a subtree read whole where the scan entered a
/// volume is held as the entry point's id, and every saved directory in
/// its id range is read, the ranges merged where they meet.
#[test]
fn p5_sec_11_a_subtree_read_whole_is_held_by_its_id() {
    let saved = saved_of(&[b"m/n/o", b"m/p", b"r/s", b"t"]);
    let id = |rel: &[u8]| saved.at(rel).unwrap().id;
    let mut changes = Changes::default();
    changes
        .deep_saved
        .extend([id(b"m"), id(b"m/n"), id(b"r/s")]);
    changes.close(&saved);
    let ranges: Vec<(u32, u32)> = [&b"m"[..], b"r/s"]
        .iter()
        .map(|rel| saved.at(rel).unwrap())
        .map(|dir| (dir.id, dir.last_id))
        .collect();
    assert_eq!(changes.deep_ranges, ranges);
    let above: std::collections::HashSet<u32> = [&b""[..], b"m", b"r"].map(id).into();
    assert_eq!(changes.above_saved, above);
    for (parent, rel, read) in [
        (&b""[..], &b"m"[..], true),
        (b"m", b"m/n", true),
        (b"m/n", b"m/n/o", true),
        (b"m", b"m/p", true),
        (b"", b"r", true),
        (b"r", b"r/s", true),
        (b"", b"t", false),
    ] {
        assert_eq!(
            changes.reads(parent, rel, id(rel)),
            read,
            "{}",
            rel.escape_ascii()
        );
    }
    // `m`'s subtree and `r/s`'s, each directory once: `m/n`'s is in `m`'s.
    assert_eq!(changes.count(&saved), 4 + 1);
}

/// A saved scan made by hand for the entry points' tests: its root on
/// device 1 and, below it, a directory for each of `devs`, a chain (each
/// below the one before) or siblings (each below the root), each on the
/// device given; every device a volume the scan entered, with a history.
fn saved_on(devs: &[u64], chain: bool) -> Saved {
    use std::collections::HashMap;
    let count = u32::try_from(devs.len()).unwrap();
    let mut dirs = vec![SavedDir {
        id: 0,
        last_id: count,
        parent: 0,
        name: Box::default(),
        mtime: 0,
        ctime: 0,
        dev: 1,
        flags: 0,
        errors: None,
    }];
    let mut children: HashMap<u32, HashMap<Box<[u8]>, usize>> = HashMap::new();
    for (at, &dev) in devs.iter().enumerate() {
        let id = u32::try_from(at).unwrap() + 1;
        let (parent, name) = if chain {
            (id - 1, b"d".to_vec())
        } else {
            (0, format!("c{id}").into_bytes())
        };
        children
            .entry(parent)
            .or_default()
            .insert(name.clone().into_boxed_slice(), dirs.len());
        dirs.push(SavedDir {
            id,
            last_id: if chain { count } else { id },
            parent,
            name: name.into_boxed_slice(),
            mtime: 0,
            ctime: 0,
            dev,
            flags: 0,
            errors: None,
        });
    }
    let mut seen: Vec<u64> = vec![1];
    for &dev in devs {
        if !seen.contains(&dev) {
            seen.push(dev);
        }
    }
    let volumes: Vec<SavedVolume> = seen
        .into_iter()
        .map(|dev| SavedVolume {
            dev,
            mnt_id: dev,
            mount_point: format!("/v{dev}").into_bytes(),
            fs_type: "apfs".to_owned(),
            read_only: false,
            entered: true,
            reason: None,
            case_sensitive: None,
            normalization: String::new(),
            mark: Some(scan_mark()),
            total_bytes: None,
            free_bytes: None,
            used_bytes: None,
            options: Vec::new(),
            atime_updates: None,
        })
        .collect();
    Saved {
        dirs,
        children,
        by_dev: by_dev(&volumes),
        volumes,
        attrs: Attrs::Basic,
        excluded_files: 0,
        clones_unavailable: false,
    }
}

/// What `replay` makes of `saved`, rooted at `/r`, with a history that
/// reports nothing: whether it fell back, why, the replays it made, and
/// the changes.
fn replayed(saved: &Saved) -> (Option<(Fallback, String)>, usize, Changes) {
    let quiet = |_: &Path| {
        Ok(Replay {
            history_done: true,
            ..Replay::default()
        })
    };
    let history = script(&quiet);
    let mut changes = Changes::default();
    let stopped = match replay(
        saved,
        Path::new("/r"),
        &history,
        REPLAY_TIMEOUT,
        false,
        &mut changes,
    ) {
        Ok(()) => None,
        Err(Stop::Fallback(reason, detail)) => Some((reason, detail)),
        Err(other) => panic!("{other:?}"),
    };
    (stopped, history.replays.get(), changes)
}

/// P5-SEC-11: a saved scan whose directories cross between
/// two entered volumes at every level, 2 × 64 + 1 of them, each one an
/// entry point: the root's volume holds 65 of them, past the cap, and the
/// rescan falls back before any replay, so before any entry point's path
/// is built. The history is asked of none (`replays` counts each, and a
/// path is built for each replay alone). Before, each of the 129 was
/// replayed, its path built from the root: the square of the depth.
#[test]
fn p5_sec_11_entry_points_past_the_cap_are_never_replayed() {
    let devs: Vec<u64> = (1..=2 * 64 + 1).map(|level| 1 + level % 2).collect();
    let saved = saved_on(&devs, true);
    assert_eq!(saved.entry_points()[&1].len(), 65);
    assert_eq!(saved.entry_points()[&2].len(), 65);
    let (stopped, replays, _) = replayed(&saved);
    let (reason, detail) = stopped.unwrap();
    assert_eq!(reason, Fallback::HistoryGone);
    assert_eq!(
        detail,
        "the scan entered the volume at /v1, its root's, at 65 directories, more than the 64 \
         its history is replayed at: the history cannot narrow the rescan"
    );
    assert_eq!(replays, 0);

    // A volume below the root entered at 65 directories, the root's at its
    // root alone: that volume is read whole at each of them, by id, and
    // only the root's history is replayed.
    let saved = saved_on(&[2; 65], false);
    let (stopped, replays, changes) = replayed(&saved);
    assert_eq!(stopped, None);
    assert_eq!(replays, 1);
    assert_eq!(changes.deep_saved.len(), 65);
    assert!((1..=65).all(|id| changes.deep_saved.contains(&id)));

    // A volume of its own for each directory of a chain: no volume meets
    // its cap, all of them together the cap of 256.
    let devs: Vec<u64> = (2..2 + 256).collect();
    let (stopped, replays, _) = replayed(&saved_on(&devs, true));
    let (reason, detail) = stopped.unwrap();
    assert_eq!(reason, Fallback::HistoryGone);
    assert_eq!(
        detail,
        "the scan entered its volumes at 257 directories, more than the 256 their histories \
         are replayed at: the history cannot narrow the rescan"
    );
    assert_eq!(replays, 0);
}

/// P5-SEC-11: an honest scan of `/`'s shape, its root on the
/// system volume and the Data volume entered at 20 directories (its
/// firmlinks), replays every entry point, as it did before, and reads none
/// whole; so does one at the cap, 64.
#[test]
fn p5_sec_11_an_honest_scan_of_roots_shape_replays_every_entry_point() {
    for points in [20, 64] {
        let (stopped, replays, changes) = replayed(&saved_on(&vec![2; points], false));
        assert_eq!(stopped, None);
        assert_eq!(replays, points + 1);
        assert!(changes.deep_saved.is_empty());
    }
}

/// P5-SEC-11: `too_many_changes` counts each directory once.
/// Two volumes below the root, entered at every level of a chain of
/// 10,000, past their caps, are read whole at each entry point, every
/// subtree inside the one above it: the count is the saved scan's
/// directories below the root, not the sum of the subtrees (50,005,000
/// before, "of the saved scan's 10001 directories").
#[test]
fn p5_sec_11_the_change_count_names_at_most_the_scans_directories() {
    let devs: Vec<u64> = (0..10_000).map(|level| 2 + level % 2).collect();
    let saved = saved_on(&devs, true);
    let (stopped, replays, mut changes) = replayed(&saved);
    assert_eq!(stopped, None);
    assert_eq!(replays, 1);
    assert_eq!(changes.deep_saved.len(), 10_000);
    assert_eq!(changes.count(&saved), 10_000);
    assert!(changes.count(&saved) <= saved.dirs.len());
    // A path reported changed inside a subtree read whole counts once; one
    // the scan does not hold counts once, however often it is reported.
    changes.changed.insert(b"d/d".to_vec());
    changes.changed.insert(b"new".to_vec());
    changes.deep.insert(b"new".to_vec());
    changes.changed.insert(Vec::new());
    assert_eq!(changes.count(&saved), 10_000 + 1 + 1);
}

#[test]
fn p5_core_01_the_post_check_sample_is_distinct_and_in_order() {
    assert_eq!(sample(5, 10), vec![0, 1, 2, 3, 4]);
    for _ in 0..20 {
        let picked = sample(10_000, 1000);
        assert_eq!(picked.len(), 1000);
        assert!(picked.windows(2).all(|w| w[0] < w[1]));
        assert!(picked.iter().all(|&i| i < 10_000));
    }
}

/// Globs as the binary compiles `--exclude`: anywhere below the root.
fn globs(patterns: &[&str]) -> duscope_walk::glob::Set {
    let mut set = Vec::new();
    for pattern in patterns {
        set.push(
            globset::GlobBuilder::new(&format!("**/{pattern}"))
                .literal_separator(true)
                .build()
                .unwrap(),
        );
    }
    duscope_walk::glob::Set::new(&set, duscope_walk::glob::Limits::Shell).unwrap()
}

#[test]
fn p5_core_01_what_the_excludes_left_out_is_counted_once() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    // A file and a directory left out where the history reports a change,
    // and the same where it does not.
    for dir in ["a/a1", "keep/k3"] {
        file(&root.join(dir).join("left.log"), 10);
        file(&root.join(dir).join("cachey/inside"), 10);
    }
    let walk = WalkOptions {
        excludes: globs(&["*.log", "cachey"]),
        ..opts()
    };
    let index_dir = env.tmp_dir().join("index");
    let (parent, saved) = full_with(&walk, &root, &index_dir, "parent", now_ns(), "{}");
    assert_eq!(saved.excluded, 4);
    file(&root.join("a/a1/new.txt"), 10);
    let replay = |under: &Path| Ok(reporting(under, &["a/a1"]));
    let history = script(&replay);
    let (merged, outcome) = incremental_with(
        &walk,
        &parent,
        &root,
        &env.tmp_dir().join("merged"),
        &history,
    )
    .unwrap();
    let (fresh, walked) = full_with(
        &walk,
        &root,
        &env.tmp_dir().join("fresh"),
        "fresh",
        now_ns(),
        "{}",
    );
    assert_same(&merged, &fresh);
    assert_eq!(outcome.summary.excluded, walked.excluded);
    assert_eq!(outcome.summary.skipped_dirs, walked.skipped_dirs);
}

#[test]
fn p5_core_01_a_volume_whose_history_is_never_reused_is_read_whole() {
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = Script {
        reusable: false,
        ..script(&quiet)
    };
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    let (parent, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        now_ns(),
        "{}",
    );
    assert!(matches!(
        incremental(&parent, &root, &env.tmp_dir().join("merged"), &history),
        Err(Stop::Fallback(Fallback::FseventsDisabled, _))
    ));
    assert_eq!(history.replays.get(), 0, "not replayed");
}

#[test]
fn p5_core_01_a_root_put_in_place_of_the_scanned_one_is_read_again() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = base.join("tree");
    tree(&root);
    let (parent, _) = full(&root, &base.join("index"), "parent", now_ns(), "{}");
    // Another tree in its place, a copy that keeps every time but the
    // status-change times no copy can keep, with an entry of its own: the
    // history reports the root changed, and a directory above it.
    fs::rename(&root, base.join("scanned")).unwrap();
    let copied = Command::new("cp")
        .arg("-Rp")
        .arg(base.join("scanned"))
        .arg(&root)
        .status()
        .unwrap();
    assert!(copied.success());
    file(&root.join("own.txt"), 10);
    let above = |under: &Path| {
        Ok(Replay {
            ancestors_changed: true,
            ..reporting(under, &[""])
        })
    };
    let history = script(&above);
    let (merged, outcome) = incremental(&parent, &root, &base.join("merged"), &history).unwrap();
    let (fresh, walked) = full(&root, &base.join("fresh"), "fresh", now_ns(), "{}");
    assert_same(&merged, &fresh);
    // No directory of the copy passed for the scanned one's.
    assert_eq!(outcome.rescanned_dirs, walked.dirs);
}

/// DEV-142: FSEvents records no reads, so an incremental rescan keeps the
/// saved scan's access times for what it takes from it. Under `--attrs full`
/// a saved scan that was itself an incremental rescan is read whole,
/// `index_too_old`, so those access times are never older than `--max-age`;
/// a full-attribute scan read whole, or a basic one, is rescanned
/// incrementally.
#[test]
fn p5_core_01_under_attrs_full_an_incremental_saved_scan_is_read_whole() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = base.join("tree");
    tree(&root);
    let started = now_ns();
    let reached = |attrs: Attrs, incremental: bool, id: &str| {
        let walk = WalkOptions { attrs, ..opts() };
        let mut arena = Arena::new(attrs);
        let provider = provider(&walk).unwrap();
        walk_with(&*provider, &root, &walk, |mut event| {
            if let ScanEvent::Volume(volume) = &mut event {
                volume.fsevents = volume.entered().then(scan_mark);
            }
            arena.push(event).unwrap();
        })
        .unwrap();
        let meta = ScanMeta {
            incremental,
            ..meta(&root, id, started, "{}", 0)
        };
        let saved = write(arena, &meta, &base.join(id));
        let quiet = |under: &Path| Ok(reporting(under, &[]));
        let history = script(&quiet);
        let checks = Checks {
            now_ns: started + 3_600_000_000_000,
            max_age_ns: MAX_AGE_NS,
            tool_version: "0.0.0",
            costs: None,
        };
        match plan(&saved, &checks, &history, &*provider) {
            Ok(_) => None,
            Err(Stop::Fallback(reason, _)) => Some(reason),
            Err(other) => panic!("{other:?}"),
        }
    };
    assert_eq!(
        reached(Attrs::Full, true, "full-incremental"),
        Some(Fallback::IndexTooOld)
    );
    assert_eq!(reached(Attrs::Full, false, "full-whole"), None);
    assert_eq!(reached(Attrs::Basic, true, "basic-incremental"), None);
}

#[test]
fn p5_sec_04_a_saved_scan_whose_rows_break_the_layout_is_index_corrupt() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    file(&root.join("root.txt"), 10);
    file(&root.join("a/b/f"), 8192);
    fs::create_dir_all(root.join("c")).unwrap();
    let started = now_ns();
    let (saved, _) = full(&root, &env.tmp_dir().join("index"), "rows", started, "{}");
    let names: Vec<(u32, Vec<u8>)> = saved
        .db()
        .prepare("SELECT id, name FROM dirs WHERE id > 0 ORDER BY id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        names,
        [(2, b"a".to_vec()), (3, b"b".to_vec()), (5, b"c".to_vec())],
        "the ids the cases name"
    );
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let checks = Checks {
        now_ns: started + 3_600_000_000_000,
        max_age_ns: MAX_AGE_NS,
        tool_version: "0.0.0",
        costs: None,
    };
    // Each case a copy of the saved scan in a directory of its own, changed
    // there: an index is never edited in place.
    let copy = |case: &str, sql: &str| -> Index {
        let dir = env.tmp_dir().join(case).join("scans");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(saved.file().file_name().unwrap());
        fs::copy(saved.file(), &file).unwrap();
        let db = rusqlite::Connection::open(&file).unwrap();
        db.execute_batch(sql).unwrap();
        drop(db);
        Index::open(&file).unwrap()
    };
    assert!(
        plan(
            &copy("sound", ""),
            &checks,
            &history,
            &*provider(&opts()).unwrap()
        )
        .is_ok()
    );
    for (case, sql, reported) in [
        (
            "cycle",
            "UPDATE dirs SET parent_id = 3 WHERE id = 2",
            "dirs row 2: its parent_id 3 is not below its id",
        ),
        (
            "self-parent",
            "UPDATE dirs SET parent_id = 2 WHERE id = 2",
            "dirs row 2: its parent_id 2 is not below its id",
        ),
        (
            "last-before-id",
            "UPDATE dirs SET last_id = 1 WHERE id = 2",
            "dirs row 2: id <= files_end <= last_id < n_entries fails (files_end 2, last_id 1, \
             n_entries 6)",
        ),
        (
            "last-past-the-scan",
            "UPDATE dirs SET last_id = 6 WHERE id = 2",
            "dirs row 2: id <= files_end <= last_id < n_entries fails (files_end 2, last_id 6, \
             n_entries 6)",
        ),
        (
            "no-parent",
            "UPDATE dirs SET parent_id = NULL WHERE id = 3",
            "dirs row 3: its parent_id is NULL, which only the root's may be",
        ),
    ] {
        match plan(
            &copy(case, sql),
            &checks,
            &history,
            &*provider(&opts()).unwrap(),
        ) {
            Err(Stop::Index(CoreError::IndexCorrupt { message, .. })) => {
                assert_eq!(message, reported, "{case}");
            }
            other => panic!("{case}: {other:?}"),
        }
    }
}

/// The rows an incremental rescan writes keep the layout: a merged index
/// after creates, deletes and a rename reads whole with no failed read, and
/// the next rescan loads its directories.
#[test]
fn p5_sec_04_a_merged_index_keeps_the_layout() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    let (parent, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        now_ns(),
        "{}",
    );
    file(&root.join("a/a4/newdir/inner/file"), 4000);
    fs::remove_dir_all(root.join("doomed/sub1")).unwrap();
    fs::rename(root.join("mover/m"), root.join("b/m")).unwrap();
    let reported = [
        "a/a4",
        "a/a4/newdir",
        "a/a4/newdir/inner",
        "doomed",
        "doomed/sub1",
        "doomed/sub1/sub2",
        "mover",
        "b",
    ];
    let replay = |under: &Path| Ok(reporting(under, &reported));
    let history = script(&replay);
    let (merged, _) = incremental(&parent, &root, &env.tmp_dir().join("merged"), &history).unwrap();
    assert!(merged.meta().incremental);
    for id in 0..merged.len() {
        merged.path(id);
        merged.child_dirs(id);
        // As a walk down the tree holds a directory's children.
        let _ = crate::query::children(&merged, &merged.node(id)).count();
    }
    assert!(merged.failure().is_none(), "{:?}", merged.failure());
    // As `scans --check` holds every row: dense ids, each nested where its
    // parent's ids place it.
    crate::check::rows_keep_the_layout(&merged).unwrap();
    let saved = super::Saved::load(&merged).unwrap();
    assert_eq!(saved.dirs.len() as u64, merged.node(0).dir_count);
}

/// The platform's provider, which reads a directory named `auto` as an
/// automount point not yet triggered.
struct Automounts(Box<dyn Provider>);

impl Provider for Automounts {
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
        entry.name.as_bytes() == b"auto"
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.0.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.0.root(path, opts)
    }
}

#[test]
fn p5_walk_06_an_incremental_rescan_asks_its_provider_for_automount_points() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    file(&root.join("auto/inside"), 10);
    file(&root.join("plain/inside"), 10);
    let (parent, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        now_ns(),
        "{}",
    );
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let checks = Checks {
        now_ns: parent.meta().started_at + 3_600_000_000_000,
        max_age_ns: MAX_AGE_NS,
        tool_version: "0.0.0",
        costs: None,
    };
    let inner = Automounts(provider(&opts()).unwrap());
    let planned = plan(&parent, &checks, &history, &inner).unwrap();
    let pruning = Pruning {
        inner: &inner,
        plan: &planned,
        decisions: Mutex::default(),
        reading: Mutex::default(),
        grafts: Mutex::default(),
        reads: AtomicU64::new(0),
    };
    // The walk asks the rescan's provider, which only the platform's under
    // it can answer.
    for (name, automount) in [("auto", true), ("plain", false)] {
        let entry = pruning.root(&root.join(name), &opts()).unwrap();
        assert_eq!(pruning.untriggered_automount(&entry), automount, "{name}");
    }
}

/// The platform's provider, which reports the files `open` held open for
/// writing.
struct Holding {
    inner: Box<dyn Provider>,
    open: Vec<PathBuf>,
}

impl Provider for Holding {
    fn read_dir(
        &self,
        dir: &DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<Entry>,
        errs: &mut Vec<ScanError>,
    ) -> io::Result<()> {
        self.inner.read_dir(dir, opts, out, errs)
    }

    fn volume(&self, path: &Path) -> io::Result<VolumeInfo> {
        self.inner.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> io::Result<Entry> {
        self.inner.root(path, opts)
    }

    fn open_for_write(&self, _under: &Path) -> Vec<PathBuf> {
        self.open.clone()
    }
}

/// The incremental rescan of `parent`'s root through `provider`, the
/// history reporting nothing, against a full scan made after it: the
/// directories it read and the entries of its volatile set.
fn unreported(env: &TestEnv, provider: &dyn Provider, parent: &Index) -> (u64, usize) {
    let root = parent.root_path().to_owned();
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let (merged, outcome, volatile) = incremental_by(
        provider,
        &opts(),
        parent,
        &root,
        &env.tmp_dir().join("merged"),
        &history,
    )
    .unwrap();
    let (fresh, _) = full(&root, &env.tmp_dir().join("fresh"), "fresh", now_ns(), "{}");
    assert_same(&merged, &fresh);
    (outcome.rescanned_dirs, volatile)
}

#[test]
fn p5_core_11_a_file_held_open_for_writing_is_read_again() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    let (parent, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        settled_ns(),
        "{}",
    );
    // Rewritten in place by a writer that still holds it, which FSEvents
    // reports only once it is closed: the history reports nothing.
    fs::write(root.join("b/bfile"), vec![9u8; 50_000]).unwrap();
    let held = Holding {
        inner: provider(&opts()).unwrap(),
        // Beside it, a file outside the root and one in a directory the
        // saved scan does not hold, which count for nothing.
        open: vec![
            root.join("b/bfile"),
            root.with_file_name("elsewhere.log"),
            root.join("new/dir/file"),
        ],
    };
    // The root and the file's directory alone.
    assert_eq!(unreported(&env, &held, &parent), (2, 1));
}

#[test]
fn p5_core_11_a_file_rewritten_in_place_inside_the_window_is_read_again() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    let started = settled_ns();
    // Written an hour before the saved scan, and an hour after its start;
    // the rest of the tree further back than the window.
    let hour = 3_600_000_000_000;
    for (rel, at) in [
        ("keep/k40/f.txt", started - hour),
        ("keep/k41/f.txt", started + hour),
    ] {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(at.cast_unsigned());
        let written = fs::OpenOptions::new()
            .write(true)
            .open(root.join(rel))
            .unwrap();
        written.set_modified(at).unwrap();
    }
    let (parent, _) = full(&root, &env.tmp_dir().join("index"), "parent", started, "{}");
    // Rewritten in place, their sizes changed, with their events
    // suppressed.
    for rel in ["keep/k40/f.txt", "keep/k41/f.txt"] {
        fs::write(root.join(rel), vec![3u8; 9000]).unwrap();
    }
    let native = provider(&opts()).unwrap();
    // The root, `keep/` on the way down, and the files' directories.
    assert_eq!(unreported(&env, &*native, &parent), (4, 2));
}

/// macOS alone flags a file sparse (`docs/index-format.md`), so elsewhere
/// the source holds nothing.
#[cfg(target_os = "macos")]
#[test]
fn p5_core_11_a_sparse_file_is_read_again() {
    use std::os::unix::fs::FileExt;
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    let hole = root.join("keep/k50/hole.bin");
    fs::File::create(&hole).unwrap().set_len(64 << 20).unwrap();
    let (parent, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        settled_ns(),
        "{}",
    );
    let flags: u32 = parent
        .db()
        .query_row(
            "SELECT flags FROM files WHERE name = CAST('hole.bin' AS BLOB)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    if flags & duscope_walk::Flags::SPARSE.bits() == 0 {
        duscope_testkit::skip(
            "this filesystem made no sparse file, so the sparse source is unchecked",
        );
        return;
    }
    // A chunk of data written into the hole: the size stays, the blocks
    // do not, and the history reports nothing.
    let written = fs::OpenOptions::new().write(true).open(&hole).unwrap();
    written
        .write_all_at(&vec![5u8; 64 * 1024], 1 << 20)
        .unwrap();
    written.sync_all().unwrap();
    drop(written);
    let native = provider(&opts()).unwrap();
    // The root, `keep/` on the way down, and the file's directory.
    assert_eq!(unreported(&env, &*native, &parent), (3, 1));
}

#[test]
fn p5_core_11_a_volatile_directory_is_read_and_its_children_decided() {
    let saved = saved_of(&[b"v/w/x", b"v/q"]);
    let id = |rel: &[u8]| saved.at(rel).unwrap().id;
    let mut changes = Changes::default();
    changes.volatile.insert(id(b"v/w"));
    changes.close(&saved);
    let reads = |parent: &[u8], rel: &[u8]| changes.reads(parent, rel, id(rel));
    assert!(reads(b"v", b"v/w"));
    // The way down to it is read; its subdirectories are decided by their
    // times, as any directory's are, where a reported one's are read.
    assert!(reads(b"", b"v"));
    assert!(!reads(b"v/w", b"v/w/x"));
    assert!(!reads(b"v", b"v/q"));
}

/// The bytes a set's elements hold: an id its own, a path its names too.
trait Held {
    fn held(&self) -> usize;
}

impl Held for u32 {
    fn held(&self) -> usize {
        std::mem::size_of::<u32>()
    }
}

impl Held for Vec<u8> {
    fn held(&self) -> usize {
        std::mem::size_of::<Vec<u8>>() + self.capacity()
    }
}

fn held<T: Held>(set: &std::collections::HashSet<T>) -> usize {
    set.iter().map(Held::held).sum()
}

/// The depth of the chains below.
const DEPTH: usize = 2000;

/// A tree in memory whose chain `d/d/...` is `DEPTH` deep, each of its
/// directories, the root's included, holding a file and, with `beside`, an
/// empty directory beside the chain; and its scan, saved under `dir` by
/// `id` an hour after the tree was written, so that all of it is in the
/// volatile window.
fn recent_chain(dir: &Path, id: &str, beside: bool) -> (duscope_walk::MemProvider, Index) {
    let mut tree = duscope_walk::MemProvider::new("/t");
    let mut at = PathBuf::from("/t");
    for level in 0..=DEPTH {
        tree.file(at.join("f"), 10);
        if beside {
            tree.dir(at.join("o"));
        }
        if level < DEPTH {
            at.push("d");
            tree.dir(&at);
        }
    }
    let root = tree.root_path().to_owned();
    let written = Provider::root(&tree, &root, &opts()).unwrap().mtime_ns;
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, &root, &opts(), |mut event| {
        if let ScanEvent::Volume(volume) = &mut event {
            volume.fsevents = volume.entered().then(scan_mark);
        }
        arena.push(event).unwrap();
    })
    .unwrap();
    let started = written + 3_600_000_000_000;
    let index = write(arena, &meta(&root, id, started, "{}", 0), dir);
    (tree, index)
}

/// P5-SEC-11: a saved scan whose 2,000-deep chain was all written
/// within the volatile window, each of its directories holding a file and
/// an empty one beside the chain. The rescan reads every directory of the
/// chain, the root's included, as before, and decides those beside it
/// by their times; the sets it holds to do so are the chain's ids, linear
/// in its depth, where it held each one's path before (the square of the
/// depth in names, 8 MB here, a GB at 4,000 levels of 64-byte names).
#[test]
fn p5_sec_11_a_recent_chain_holds_its_volatile_set_by_id() {
    let env = TestEnv::new();
    let (tree, parent) = recent_chain(&env.tmp_dir().join("index"), "parent", true);
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let planned = plan(&parent, &checks_at(&parent, None), &history, &tree).unwrap();
    // Each level's file, empty directory, and the chain's next.
    assert_eq!(planned.volatile(), 3 * (DEPTH + 1) - 1);
    let changes = &planned.changes;
    assert_eq!(changes.volatile.len(), DEPTH + 1);
    assert_eq!(changes.above_saved.len(), DEPTH);
    let bytes = held(&changes.changed)
        + held(&changes.deep)
        + held(&changes.above)
        + held(&changes.volatile)
        + held(&changes.above_saved)
        + held(&changes.deep_saved);
    assert!(
        bytes <= 2 * (DEPTH + 1) * std::mem::size_of::<u32>(),
        "{bytes} bytes held for a chain {DEPTH} deep"
    );
    let saved = &planned.saved;
    let (mut read, mut decided) = (0, 0);
    for dir in &saved.dirs[1..] {
        // A path per directory, for the test alone.
        let rel = saved.rel(dir);
        let parent_rel = &rel[..rel.len().saturating_sub(dir.name.len() + 1)];
        let reads = changes.reads(parent_rel, &rel, dir.id);
        assert_eq!(reads, &*dir.name == b"d", "{}", rel.escape_ascii());
        if reads {
            read += 1;
        } else {
            decided += 1;
        }
    }
    assert_eq!((read, decided), (DEPTH, DEPTH + 1));
}

/// P5-SEC-11: the rescan of such a chain, without the directories
/// beside it, reads it all again, and the merged index equals a full scan.
#[test]
fn p5_sec_11_a_recent_chain_is_read_again() {
    let env = TestEnv::new();
    let (tree, parent) = recent_chain(&env.tmp_dir().join("index"), "parent", false);
    let root = tree.root_path().to_owned();
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let (merged, outcome, volatile) = incremental_by(
        &tree,
        &opts(),
        &parent,
        &root,
        &env.tmp_dir().join("merged"),
        &history,
    )
    .unwrap();
    assert_eq!(volatile, 2 * DEPTH + 1);
    assert_eq!(outcome.rescanned_dirs, u64::try_from(DEPTH + 1).unwrap());
    let (_, fresh) = recent_chain(&env.tmp_dir().join("fresh"), "fresh", false);
    assert_same(&merged, &fresh);
}

/// The checks of an incremental rescan of `parent` an hour after it, under
/// the replay-or-walk rule `costs` (`None`: `--incremental`).
fn checks_at(parent: &Index, costs: Option<Costs>) -> Checks<'static> {
    Checks {
        now_ns: parent.meta().started_at + 3_600_000_000_000,
        max_age_ns: MAX_AGE_NS,
        tool_version: "0.0.0",
        costs,
    }
}

#[test]
fn p5_core_12_a_small_tree_walks_before_any_replay() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    let (parent, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        settled_ns(),
        "{}",
    );
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let native = provider(&opts()).unwrap();
    // A few hundred entries: their walk, well under a millisecond, is
    // predicted cheaper than a replay, which costs 1.1 s at the least.
    match plan(
        &parent,
        &checks_at(&parent, Some(Costs::default())),
        &history,
        &*native,
    ) {
        Err(Stop::Fallback(Fallback::ReplaySlower, detail)) => {
            assert!(detail.contains("predicted cheaper"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(history.replays.get(), 0, "decided before any replay");
    // `--incremental` replays whatever it costs, for as long as the
    // history takes up to REPLAY_TIMEOUT.
    assert!(plan(&parent, &checks_at(&parent, None), &history, &*native).is_ok());
    assert_eq!(history.replays.get(), 1);
    assert_eq!(history.limit.get(), Some(REPLAY_TIMEOUT));
}

#[test]
fn p5_core_12_a_root_whose_history_cannot_be_replayed_says_so_before_the_rule() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let native = provider(&opts()).unwrap();
    let costs = Some(Costs::default());
    // The tree is small enough for the rule to take the walk; the reason is
    // still the volume's, whose history a rescan never reuses.
    let (parent, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        settled_ns(),
        "{}",
    );
    let disabled = Script {
        reusable: false,
        ..script(&quiet)
    };
    assert!(matches!(
        plan(&parent, &checks_at(&parent, costs), &disabled, &*native),
        Err(Stop::Fallback(Fallback::FseventsDisabled, _))
    ));
    // Or the saved scan's, which recorded no history for its volume.
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&*native, &root, &opts(), |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let unmarked = write(
        arena,
        &meta(&root, "unmarked", settled_ns(), "{}", 0),
        &env.tmp_dir().join("unmarked"),
    );
    let history = script(&quiet);
    assert!(matches!(
        plan(&unmarked, &checks_at(&unmarked, costs), &history, &*native),
        Err(Stop::Fallback(Fallback::VolumeChanged, _))
    ));
    assert_eq!(history.replays.get(), 0);
}

#[test]
fn p5_core_12_a_replay_past_twice_the_saved_scans_duration_is_given_up() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    // A saved scan that took a second, and a rule whose floor is nothing,
    // so the replay is tried: it has two seconds.
    let started = settled_ns();
    let (parent, _) = full_lasting(
        &opts(),
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        (started, started + 1_000_000_000),
        "{}",
    );
    let costs = Some(Costs {
        replay_floor: Duration::ZERO,
        ..Costs::default()
    });
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let native = provider(&opts()).unwrap();
    let taking = |took: Duration| Script {
        took,
        ..script(&quiet)
    };
    // Three seconds on the history's clock: given up for the walk.
    let slow = taking(Duration::from_secs(3));
    match plan(&parent, &checks_at(&parent, costs), &slow, &*native) {
        Err(Stop::Fallback(Fallback::ReplaySlower, detail)) => {
            assert!(
                detail.contains("twice the saved scan's own duration"),
                "{detail}"
            );
        }
        other => panic!("{other:?}"),
    }
    // What is left of the two seconds when the replay starts.
    let given = slow.limit.get().unwrap();
    assert!(
        given <= Duration::from_secs(2) && given > Duration::from_millis(1900),
        "{given:?}"
    );
    // A second and a half: within it.
    let quick = taking(Duration::from_millis(1500));
    assert!(plan(&parent, &checks_at(&parent, costs), &quick, &*native).is_ok());
    // `--incremental` waits for the slow one.
    let slow = taking(Duration::from_secs(3));
    assert!(plan(&parent, &checks_at(&parent, None), &slow, &*native).is_ok());
}

/// P5-SEC-11: under the cost rule the replays
/// share one deadline at the cap too. A saved scan that took 20 s has 30 s
/// of replays in all, twice its duration past the cap: the replay is given
/// what is left of them, less than 30 s, and one that has not reached the
/// history's end by then is given up for the walk (`replay_slower`).
/// Before, a limit at the cap counted as no limit, and each entry point
/// had 30 s of its own: 36.9 s at 17 points, 32 minutes at 64.
#[test]
fn p5_sec_11_the_cost_rules_limit_is_shared_at_its_cap() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    tree(&root);
    let started = settled_ns();
    let (parent, _) = full_lasting(
        &opts(),
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        (started, started + 20_000_000_000),
        "{}",
    );
    let costs = Some(Costs {
        replay_floor: Duration::ZERO,
        ..Costs::default()
    });
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let native = provider(&opts()).unwrap();
    let history = script(&quiet);
    assert!(plan(&parent, &checks_at(&parent, costs), &history, &*native).is_ok());
    let given = history.limit.get().unwrap();
    assert!(
        given < REPLAY_TIMEOUT && given > REPLAY_TIMEOUT - Duration::from_secs(1),
        "what is left of the 30 s the replays share, not 30 s of its own: {given:?}"
    );
    // A history that takes 31 s on its own clock: past the time the replays
    // share, so the walk is taken.
    let slow = Script {
        took: Duration::from_secs(31),
        ..script(&quiet)
    };
    match plan(&parent, &checks_at(&parent, costs), &slow, &*native) {
        Err(Stop::Fallback(Fallback::ReplaySlower, detail)) => assert_eq!(
            detail,
            "the FSEvents history did not reach its end within the 30.0 s a rescan's replays \
             have in all, twice the saved scan's own duration and 30 s at most, past which the \
             walk is taken"
        ),
        other => panic!("{other:?}"),
    }
    // `--incremental` gives each replay 30 s of its own.
    assert!(plan(&parent, &checks_at(&parent, None), &history, &*native).is_ok());
    assert_eq!(history.limit.get(), Some(REPLAY_TIMEOUT));
}

#[test]
fn p5_core_12_the_envelope_lists_every_reason() {
    use crate::envelope::values;
    assert_eq!(
        values::FALLBACK_REASONS,
        Fallback::ALL.map(Fallback::as_str)
    );
    // The release that first prints each later reason, as the schemas'
    // `x-since` says.
    assert_eq!(values::FALLBACK_REASONS_SINCE, [("replay_slower", "0.4")]);
}

/// A copy of the saved scan `saved` in a directory of its own under
/// `case`, changed there by `change` and then by `remake` (a builder that
/// rewrites the file's pages): an index is never edited in place.
fn changed(
    env: &TestEnv,
    saved: &Index,
    case: &str,
    change: impl FnOnce(&rusqlite::Connection),
    remake: impl FnOnce(&Path),
) -> Index {
    let dir = env.tmp_dir().join(case).join("scans");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(saved.file().file_name().unwrap());
    fs::copy(saved.file(), &file).unwrap();
    let db = rusqlite::Connection::open(&file).unwrap();
    change(&db);
    drop(db);
    remake(&file);
    Index::open(&file).unwrap()
}

/// The message of a rescan refused `index_corrupt`.
fn refused(case: &str, rescan: Result<(Index, Merged), Stop>) -> String {
    match rescan {
        Err(Stop::Index(CoreError::IndexCorrupt { message, .. })) => message,
        Err(other) => panic!("{case}: {other:?}"),
        Ok(_) => panic!("{case}: answered"),
    }
}

/// P5-SEC-11: an incremental rescan holds each name
/// it reads of its parent to 1 KiB (`NAME_BYTES`), as the reader does, in
/// each of its reads: a parent with a longer name in `dirs`, in
/// `scan_errors`, or in `files`, recent (the volatile set reads it) or a
/// day old (a graft carries it into the new scan), is refused
/// `index_corrupt` at that row, the rescan falling back to nothing. A name
/// of 1 KiB is read, and the rescan answers. Parents whose
/// names share one overflow chain, in `scan_errors` or in `files`,
/// have names far past 1 KiB: no shorter name
/// overflows a page of a `dirs` or `files` row, so they are refused here.
#[test]
fn p5_sec_11_a_parent_name_past_1_kib_is_refused_in_each_read() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    file(&root.join("root.txt"), 10);
    file(&root.join("d/f"), 10);
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    // Dated now, every entry is in the volatile window; dated past it, none
    // is, and `d` is grafted.
    for (when, started) in [("recent", now_ns()), ("old", settled_ns())] {
        let (saved, _) = full(
            &root,
            &env.tmp_dir().join(when).join("index"),
            "parent",
            started,
            "{}",
        );
        let ids: Vec<(u32, Vec<u8>)> = saved
            .db()
            .prepare("SELECT id, name FROM dirs WHERE id > 0 UNION ALL SELECT id, name FROM files")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            ids,
            [
                (2, b"d".to_vec()),
                (1, b"root.txt".to_vec()),
                (3, b"f".to_vec())
            ],
            "the ids the cases name"
        );
        for (table, sql, reported) in [
            (
                "dirs",
                "UPDATE dirs SET name = ?1 WHERE id = 2",
                "dirs row 2: its name takes 1025 bytes, more than 1024",
            ),
            (
                "scan_errors",
                "INSERT INTO scan_errors VALUES (2, ?1, 13)",
                "scan_errors: a name directory 2 listed takes 1025 bytes, more than 1024",
            ),
            (
                "files",
                "UPDATE files SET name = ?1 WHERE id = 3",
                "files row 3: its name takes 1025 bytes, more than 1024",
            ),
        ] {
            for length in [1024, 1025] {
                let case = format!("{when}-{table}-{length}");
                let parent = changed(
                    &env,
                    &saved,
                    &case,
                    |db| {
                        db.execute(sql, [vec![b'n'; length]]).unwrap();
                    },
                    |_| {},
                );
                let rescan = incremental(
                    &parent,
                    &root,
                    &env.tmp_dir().join(&case).join("merged"),
                    &history,
                );
                if length == 1024 {
                    let (merged, _) = rescan.unwrap_or_else(|e| panic!("{case}: {e:?}"));
                    assert_eq!(merged.node(0).file_count, 2, "{case}");
                } else {
                    assert_eq!(refused(&case, rescan), reported, "{case}");
                }
            }
        }
    }
}

/// P5-SEC-11: every read of an incremental rescan
/// that keeps its parent's rows counts them against the bytes the file
/// holds (`Kept`), as `load_dirs` does, so a parent whose rows are met
/// more often than the file holds them is refused `index_corrupt` by the
/// read that meets them, the rescan falling back to nothing: its
/// `scan_errors` (`Grafting::new`), its `files` rows dated now (the
/// volatile set) or a day back (a graft). Each case's table is a b-tree
/// whose pages lead back to one leaf (`page_loop`), read 501 times; its
/// names, 900 bytes each, pass no other bound. An honest file holds each
/// row once, and the rescan of the same parent unchanged answers.
#[test]
fn p5_sec_11_a_parent_whose_rows_repeat_is_refused_in_each_read() {
    use crate::index::reader::tests::page_loop;
    type Change<'a> = &'a dyn Fn(&rusqlite::Connection);
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    file(&root.join("root.txt"), 10);
    file(&root.join("d/f"), 10);
    file(&root.join("d/g"), 10);
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let long = |db: &rusqlite::Connection, table: &str| {
        db.execute(
            &format!(
                "UPDATE {table} SET name = CAST(name || zeroblob(900 - length(name)) AS BLOB)"
            ),
            [],
        )
        .unwrap();
    };
    let errors = |db: &rusqlite::Connection| {
        // A table with a rowid, which
        // a loop of pages needs, its columns and key the writer's.
        db.execute_batch(
            "DROP TABLE scan_errors; \
             CREATE TABLE scan_errors (dir_id INTEGER NOT NULL, name BLOB NOT NULL, \
             errno INTEGER NOT NULL, PRIMARY KEY (dir_id, name));",
        )
        .unwrap();
        for k in 0..3u8 {
            db.execute(
                "INSERT INTO scan_errors VALUES (2, ?1, 13)",
                [vec![b'a' + k; 900]],
            )
            .unwrap();
        }
    };
    for (when, started) in [("recent", now_ns()), ("old", settled_ns())] {
        let (saved, _) = full(
            &root,
            &env.tmp_dir().join(when).join("index"),
            "parent",
            started,
            "{}",
        );
        // Each case: its name, its change, the table looped, the read refusing.
        let cases: [(&str, Change<'_>, &str, &str); 3] = [
            (
                "files",
                &|db| long(db, "files"),
                "files",
                match when {
                    "recent" => "the recent files and dirs",
                    _ => "the grafted dirs and files",
                },
            ),
            (
                "errors",
                &errors,
                "scan_errors",
                "shared_members and scan_errors",
            ),
            ("honest", &|db| long(db, "files"), "", ""),
        ];
        for (name, change, table, read) in cases {
            let case = format!("{when}-{name}");
            let parent = changed(&env, &saved, &case, change, |file| {
                if !table.is_empty() {
                    page_loop(file, table, 0);
                }
            });
            let rescan = incremental(
                &parent,
                &root,
                &env.tmp_dir().join(&case).join("merged"),
                &history,
            );
            if table.is_empty() {
                let (merged, _) = rescan.unwrap_or_else(|e| panic!("{case}: {e:?}"));
                assert_eq!(merged.node(0).file_count, 3, "{case}");
                continue;
            }
            let message = refused(&case, rescan);
            // The graft holds the rows it reads to every id of the
            // subtree in order, so a row read again may be refused there.
            if case != "old-files" || !out_of_layout(&message) {
                assert_kept(&case, &message, read);
            }
        }
    }
}

/// P5-SEC-11: the graft's reads of its parent's
/// `dirs` count every row they keep (`SubtreeRows::dirs`), over every
/// graft: a parent whose 80 sibling directories each claim the rest of
/// the scan as their subtree (`last_id`) has each graft read the rows of
/// the siblings after it, the square of their count, though `load_dirs`
/// reads each row once, and is refused `index_corrupt`.
#[test]
fn p5_sec_11_grafts_whose_subtrees_overlap_are_refused() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    file(&root.join("root.txt"), 10);
    for k in 0..80 {
        fs::create_dir_all(root.join(format!("s{k:02}{}", "x".repeat(240)))).unwrap();
    }
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let (saved, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        settled_ns(),
        "{}",
    );
    let (merged, _) = incremental(&saved, &root, &env.tmp_dir().join("sound"), &history).unwrap();
    assert_eq!(merged.node(0).dir_count, 81);
    let parent = changed(
        &env,
        &saved,
        "overlap",
        |db| {
            db.execute_batch(
                "UPDATE dirs SET last_id = (SELECT max(last_id) FROM dirs) WHERE id > 0",
            )
            .unwrap();
        },
        |_| {},
    );
    let rescan = incremental(
        &parent,
        &root,
        &env.tmp_dir().join("overlap").join("merged"),
        &history,
    );
    let message = refused("overlap", rescan);
    // The graft holds the rows it reads to every id of the subtree in
    // order, so the first overlapping row may be refused there.
    if !out_of_layout(&message) {
        assert_kept("overlap", &message, "the grafted dirs and files");
    }
}

/// Whether `message` refuses a row that breaks the index's layout, which
/// the graft's pass over every id of its subtree (P5-CORE-31) may find
/// before the rows it kept pass the bytes the file holds.
fn out_of_layout(message: &str) -> bool {
    message.starts_with("dirs row ") || message.starts_with("files row ")
}

/// Asserts `message` is the refusal of a read that kept the rows of
/// `read` past the bytes the file holds (`Kept`).
fn assert_kept(case: &str, message: &str, read: &str) {
    let held = message
        .strip_prefix(&format!("the rows read of {read} take more than the "))
        .and_then(|rest| rest.strip_suffix(" bytes the file holds"));
    assert!(
        held.is_some_and(|held| held.parse::<u64>().is_ok()),
        "{case}: {message}"
    );
}

/// P5-SEC-11: `above` holds every directory on the way down to
/// each change, the root's included, however the paths share their
/// directories and in whatever order the set yields them, though the climb from
/// each stops at the first directory already there: a chain whose every
/// level holds a change, a comb whose every level has one beside it, and
/// paths that share nothing. And `above_saved` holds the same
/// directories' ids for the volatile set's.
#[test]
fn p5_sec_11_above_holds_every_directory_on_the_way_down() {
    use std::collections::HashSet;
    let chain: Vec<Vec<u8>> = (1..=40)
        .map(|depth| vec!["c"; depth].join("/").into_bytes())
        .collect();
    let comb: Vec<Vec<u8>> = chain
        .iter()
        .map(|rel| [rel.as_slice(), b"/x"].concat())
        .collect();
    let apart = vec![b"p/q".to_vec(), b"r".to_vec(), b"s/t/u".to_vec()];
    for (shape, rels) in [("chain", chain), ("comb", comb), ("apart", apart)] {
        let mut want: HashSet<Vec<u8>> = HashSet::from([Vec::new()]);
        for rel in &rels {
            for (at, _) in rel.iter().enumerate().filter(|&(_, &c)| c == b'/') {
                want.insert(rel[..at].to_vec());
            }
        }
        let rels: Vec<&[u8]> = rels.iter().map(Vec::as_slice).collect();
        let saved = saved_of(&rels);
        let id = |rel: &[u8]| saved.at(rel).unwrap().id;
        let mut changes = Changes::default();
        changes.changed.extend(rels.iter().map(|rel| rel.to_vec()));
        changes.close(&saved);
        assert_eq!(changes.above, want, "{shape}, changed");
        // The volatile set climbs the same way by its ids.
        let mut changes = Changes::default();
        changes.volatile.extend(rels.iter().map(|rel| id(rel)));
        changes.close(&saved);
        let want: HashSet<u32> = want.iter().map(|rel| id(rel)).collect();
        assert_eq!(changes.above_saved, want, "{shape}, volatile");
        assert!(changes.above.is_empty(), "{shape}, volatile");
    }
}

proptest::proptest! {
    /// P5-SEC-11: a saved directory's path is its names joined
    /// once, byte for byte as joining them one at a time gives it, for any
    /// names a file holds: empty ones, `.`, `..`, slashes, and long ones.
    #[test]
    fn p5_sec_11_a_path_is_its_names_joined_once(
        names in proptest::collection::vec(
            proptest::prop_oneof![
                proptest::strategy::Just(Vec::new()),
                proptest::strategy::Just(b".".to_vec()),
                proptest::strategy::Just(b"..".to_vec()),
                proptest::strategy::Just(b"/".to_vec()),
                proptest::collection::vec(proptest::num::u8::ANY, 1..300),
            ],
            0..40,
        ),
    ) {
        let names: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
        let one_at_a_time = names.iter().fold(Vec::new(), |rel, name| super::join(&rel, name));
        proptest::prop_assert_eq!(super::joined(&names), one_at_a_time);
    }
}

mod mounts;
mod renames;

/// A rescan reads each volume's used bytes from the saved scan.
#[test]
fn p5_walk_14_a_rescan_reads_the_used_bytes_a_saved_scan_holds() {
    let env = TestEnv::new();
    let mut tree = duscope_walk::MemProvider::new("/t");
    tree.file("x", 1);
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, tree.root_path(), &WalkOptions::default(), |e| {
        let e = match e {
            ScanEvent::Volume(mut v) => {
                v.used_bytes = Some(4096);
                ScanEvent::Volume(v)
            }
            e => e,
        };
        arena.push(e).unwrap();
    })
    .unwrap();
    let dir = env.tmp_dir().join("scans");
    let index = write(arena, &meta(tree.root_path(), "used", 1, "{}", 0), &dir);
    let used = |index: &Index| -> Vec<Option<u64>> {
        Saved::load(index)
            .unwrap()
            .volumes
            .iter()
            .map(|v| v.used_bytes)
            .collect()
    };
    assert_eq!(used(&index), [Some(4096)]);
}

/// A rescan reads each volume's access-time fact from the saved scan, and
/// none from a 3.0 file saved before `scan_volumes.atime_updates` was
/// added, which it reads as the rest of the file.
#[test]
fn p5_core_21_a_rescan_reads_each_volumes_access_time_fact_or_none() {
    let env = TestEnv::new();
    let mut tree = duscope_walk::MemProvider::new("/t");
    tree.file("x", 1);
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, tree.root_path(), &WalkOptions::default(), |e| {
        let e = match e {
            ScanEvent::Volume(mut v) => {
                v.atime_updates = Some(duscope_walk::AtimeUpdates::FirstRead);
                ScanEvent::Volume(v)
            }
            e => e,
        };
        arena.push(e).unwrap();
    })
    .unwrap();
    let dir = env.tmp_dir().join("scans");
    let meta = meta(tree.root_path(), "atime", 1, "{}", 0);
    let index = write(arena, &meta, &dir);
    let facts = |index: &Index| -> Vec<Option<duscope_walk::AtimeUpdates>> {
        Saved::load(index)
            .unwrap()
            .volumes
            .iter()
            .map(|v| v.atime_updates)
            .collect()
    };
    assert_eq!(facts(&index), [Some(duscope_walk::AtimeUpdates::FirstRead)]);
    let dirs = Saved::load(&index).unwrap().dirs.len();
    drop(index);
    let file = index_path(&dir, &meta.scan_id);
    rusqlite::Connection::open(&file)
        .unwrap()
        .execute_batch("ALTER TABLE scan_volumes DROP COLUMN atime_updates")
        .unwrap();
    let index = Index::open(&file).unwrap();
    assert_eq!(facts(&index), [None]);
    assert_eq!(Saved::load(&index).unwrap().dirs.len(), dirs);
    assert!(index.failure().is_none());
}

/// P5-CORE-31: a saved scan of a tree whose `keep/` the history leaves
/// alone, so that a rescan takes it whole from the saved scan, one graft:
/// it holds `sub/deep/` with two files, `many/`, 600 files with long names,
/// whose rows take many pages, and twenty directories of a file, so that
/// the one directory the history reports is few of the scan's. The scan,
/// its tree's root, and the ids of `deep` and `sub` and of `many` and its
/// last.
fn grafted(env: &TestEnv) -> (Index, PathBuf, [u32; 4]) {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    file(&root.join("changed/f"), 10);
    file(&root.join("keep/sub/deep/f.txt"), 100);
    file(&root.join("keep/sub/deep/payload.bin"), 64 * 1024);
    for k in 0..20 {
        file(&root.join(format!("keep/k{k:02}/x")), 10 + k);
    }
    for f in 0..600 {
        file(
            &root.join(format!("keep/many/a-file-with-a-long-name-{f:04}.bin")),
            f % 7,
        );
    }
    let (saved, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "saved",
        settled_ns(),
        "{}",
    );
    let id = |name: &str, column: &str| -> u32 {
        saved
            .db()
            .query_row(
                &format!("SELECT {column} FROM dirs WHERE name = ?1"),
                [name.as_bytes()],
                |row| row.get(0),
            )
            .unwrap()
    };
    let ids = [
        id("deep", "id"),
        id("sub", "id"),
        id("many", "id"),
        id("many", "last_id"),
    ];
    (saved, root, ids)
}

/// A copy of `saved` in the directory `case` of `env`'s scratch, changed
/// there by `damage`: an index is never edited in place.
fn damaged(env: &TestEnv, saved: &Index, case: &str, damage: impl FnOnce(&Path)) -> Index {
    let dir = env.tmp_dir().join(case).join("scans");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(saved.file().file_name().unwrap());
    fs::copy(saved.file(), &file).unwrap();
    damage(&file);
    Index::open(&file).unwrap()
}

/// Runs `sql` on the saved scan `file`.
fn changed_by(sql: &str) -> impl FnOnce(&Path) + '_ {
    move |file| {
        let db = rusqlite::Connection::open(file).unwrap();
        db.execute_batch(sql).unwrap();
    }
}

/// A rescan that takes a subtree from a saved scan whose rows of it break
/// the layout fails `IndexCorrupt` before it writes, where it wrote a
/// smaller tree than the disk holds, which reads as sound: an id no row
/// holds; a directory whose parent comes before it but is not the
/// directory whose subtree holds it; a read of `files` that a damaged key
/// ends early. (Damage over a page's cells fails the rescan's read of the
/// recent files first, which reads the whole table.)
#[test]
fn p5_core_31_a_graft_from_a_damaged_saved_scan_fails() {
    let env = TestEnv::new();
    let (saved, root, [deep, sub, many, last]) = grafted(&env);
    let gap = many + 7;
    let replay = |under: &Path| Ok(reporting(under, &["changed"]));
    let history = script(&replay);
    let gone = damaged(
        &env,
        &saved,
        "gone",
        changed_by(&format!("DELETE FROM files WHERE id = {gap}")),
    );
    let moved = damaged(
        &env,
        &saved,
        "moved",
        changed_by(&format!("UPDATE dirs SET parent_id = 0 WHERE id = {deep}")),
    );
    let mut first = 0;
    let cut_short = damaged(&env, &saved, "cut", |file| {
        first = rekey(file, "files", many + 300, last - 1);
    });
    for (parent, reported) in [
        (gone, format!("no row of dirs or files has id {gap},")),
        (
            moved,
            format!("dirs row {deep}: its parent_id 0 is not {sub}, the directory"),
        ),
        (
            cut_short,
            format!("no row of dirs or files has id {first},"),
        ),
    ] {
        let dir = env.tmp_dir().join("merged");
        match incremental(&parent, &root, &dir, &history) {
            Err(Stop::Index(CoreError::IndexCorrupt { message, .. })) => {
                assert!(message.contains(&reported), "{reported}: {message}");
            }
            Err(other) => panic!("{reported}: {other:?}"),
            Ok((merged, _)) => panic!("{reported}: merged {} entries", merged.len()),
        }
        assert!(!dir.exists(), "{reported}: wrote {}", dir.display());
    }
}

/// A rescan that takes a subtree from a saved scan whose ids repeat in
/// pairs that balance fails `IndexCorrupt` before it writes: two files
/// moved onto the ids of two directories of the subtree, one up and one
/// down by one, so that the count, least id, greatest id and sum of the
/// subtree's ids are those of each id once. The graft holds each row, not
/// those four figures.
#[test]
fn p5_core_31_a_graft_from_ids_that_repeat_in_pairs_that_balance_fails() {
    let env = TestEnv::new();
    let (saved, root, _) = grafted(&env);
    let dir = |name: &str| -> (u32, u32) {
        saved
            .db()
            .query_row(
                "SELECT id, last_id FROM dirs WHERE name = ?1",
                [name.as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    };
    let ((first, last), (low, _), (high, _)) = (dir("keep"), dir("k03"), dir("k10"));
    let figures = |index: &Index| -> (i64, i64, i64, i64) {
        index
            .db()
            .query_row(
                "SELECT COUNT(*), MIN(id), MAX(id), SUM(id) FROM (SELECT id FROM dirs \
                 WHERE id BETWEEN ?1 AND ?2 UNION ALL SELECT id FROM files \
                 WHERE id BETWEEN ?1 AND ?2)",
                [first, last],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap()
    };
    let parents: (u32, u32) = saved
        .db()
        .query_row(
            "SELECT (SELECT parent_id FROM files WHERE id = ?1), \
             (SELECT parent_id FROM files WHERE id = ?2)",
            [low + 1, high - 1],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(parents, (low, dir("k09").0));
    let sql = format!(
        "UPDATE files SET id = {low} WHERE id = {}; UPDATE files SET id = {high} WHERE id = {};",
        low + 1,
        high - 1
    );
    let parent = damaged(&env, &saved, "balanced", changed_by(&sql));
    assert_eq!(figures(&parent), figures(&saved));
    let replay = |under: &Path| Ok(reporting(under, &["changed"]));
    let history = script(&replay);
    let merged = env.tmp_dir().join("merged");
    match incremental(&parent, &root, &merged, &history) {
        Err(Stop::Index(CoreError::IndexCorrupt { .. })) => {}
        Err(other) => panic!("{other:?}"),
        Ok((merged, _)) => panic!("merged {} entries", merged.len()),
    }
    assert!(!merged.exists(), "wrote {}", merged.display());
}

/// The same rescan of the honest saved scan grafts every row: it equals a
/// full scan.
#[test]
fn p5_core_31_a_graft_from_an_honest_saved_scan_equals_a_full_scan() {
    let env = TestEnv::new();
    let (saved, root, _) = grafted(&env);
    let replay = |under: &Path| Ok(reporting(under, &["changed"]));
    let history = script(&replay);
    let (merged, outcome) =
        incremental(&saved, &root, &env.tmp_dir().join("merged"), &history).unwrap();
    let (fresh, walked) = full(&root, &env.tmp_dir().join("fresh"), "fresh", now_ns(), "{}");
    assert_same(&merged, &fresh);
    assert_eq!(outcome.summary.entries, walked.entries);
    assert_eq!(outcome.rescanned_dirs, 2);
}

/// A graft holds the rows it reads of its parent to the bytes the file
/// holds (`Kept`) as well as to every id of the subtree: a parent whose
/// rows break no layout, each id met once, but whose names take more than
/// the data the file holds, as a file sparse in pages it claims gives (its
/// figures a test's: the data fill 55 hundredths of its pages, more than
/// the half the open asks for), is refused `index_corrupt` by the graft's
/// read. The same file, its data filling every page it claims, answers.
#[test]
fn p5_core_31_a_graft_whose_names_pass_what_the_file_holds_is_refused() {
    use crate::index::reader::tests::Figures;
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    for k in 0..1_200 {
        file(&root.join(format!("d/f{k:04}")), 1);
    }
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let (saved, _) = full(
        &root,
        &env.tmp_dir().join("index"),
        "parent",
        settled_ns(),
        "{}",
    );
    let parent = changed(
        &env,
        &saved,
        "long",
        |db| {
            db.execute(
                "UPDATE files SET name = CAST(name || zeroblob(900 - length(name)) AS BLOB)",
                [],
            )
            .unwrap();
        },
        |_| {},
    );
    let file = parent.file().to_owned();
    drop(parent);
    let bytes = fs::metadata(&file).unwrap().len();
    let names = 1_200 * 900;
    assert!(names * 100 > bytes * 70, "{names} of {bytes}");
    for (case, data) in [("sparse", bytes * 55 / 100), ("whole", bytes)] {
        let figures = Figures::new(1, Some(data));
        let parent = Index::open_on(&file, Some(&figures)).unwrap();
        let rescan = incremental(
            &parent,
            &root,
            &env.tmp_dir().join(case).join("merged"),
            &history,
        );
        if case == "whole" {
            let (merged, _) = rescan.unwrap_or_else(|e| panic!("{case}: {e:?}"));
            assert_eq!(merged.node(0).file_count, 1_200, "{case}");
            continue;
        }
        let message = refused(case, rescan);
        assert_kept(case, &message, "the grafted dirs and files");
    }
}
