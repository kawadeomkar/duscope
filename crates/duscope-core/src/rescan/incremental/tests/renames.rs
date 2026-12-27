//! P5-CORE-20: an incremental rescan agrees with a full scan, or falls back
//! with its reason, after the sequences a directory-level history cannot
//! see through: a directory renamed away and back below the root, across
//! it, above it, and the root itself; an option file replaced by an older
//! one; a chain of rescans past `--max-age`; and a volume whose times are
//! whole seconds. The history is scripted as `FSEvents` records such
//! changes, and the root's path's ctimes are read from the disk up to the
//! test's own directory, as the platform reads them up to the volume's root.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use duscope_testkit::TestEnv;
use duscope_walk::fsevents::Replay;
use duscope_walk::{Attrs, FsEventsError, FsEventsMark, WalkOptions, provider};

use super::super::{FsEvents, path_moved};
use super::{
    Answer, Checks, Fallback, History, Index, MAX_AGE_NS, Stop, assert_same, file, full, full_with,
    globs, merge, meta, opts, plan, reporting, scan_mark, script, settled_ns, write,
};
use crate::arena::Arena;
use crate::rescan::{Baseline, ScanOptions, option_files};

const DAY: i64 = 86_400_000_000_000;

/// The status-change time of the directory at `path`, Unix nanoseconds.
fn ctime(path: &Path) -> i64 {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path).unwrap();
    meta.ctime() * 1_000_000_000 + meta.ctime_nsec()
}

/// The ctimes of `dir` and of each directory above it up to `top`, `dir`
/// first: what [`History::path_ctimes`] reads up to the volume's root.
fn ctimes_up_to(dir: &Path, top: &Path) -> Option<Vec<i64>> {
    let mut ctimes = Vec::new();
    for at in dir.ancestors() {
        ctimes.push(ctime(at));
        if at == top {
            return Some(ctimes);
        }
    }
    None
}

/// A scripted history whose root's path is read from the disk up to `top`.
struct Pathed<'a> {
    script: super::Script<'a>,
    top: PathBuf,
}

impl History for Pathed<'_> {
    fn now(&self) -> Option<u64> {
        self.script.now()
    }

    fn replay(
        &self,
        dev: u64,
        mark: &FsEventsMark,
        under: &Path,
        limit: Duration,
    ) -> Result<Replay, FsEventsError> {
        self.script.replay(dev, mark, under, limit)
    }

    fn mark(&self, dev: u64, now: u64) -> Option<FsEventsMark> {
        self.script.mark(dev, now)
    }

    fn reusable(&self, fs_type: &str) -> bool {
        self.script.reusable(fs_type)
    }

    fn path_ctimes(&self, dir: &Path) -> Option<Vec<i64>> {
        ctimes_up_to(dir, &self.top)
    }
}

/// The options a scan records with `baseline`: the default ones.
fn recorded(baseline: &Baseline) -> String {
    let options: ScanOptions = serde_json::from_str("{}").unwrap();
    options.to_json_with(baseline)
}

/// The incremental rescan of `parent`'s root at `now_ns`, saved under `dir`
/// with what it records for the next one, as `rescan` saves it.
fn rescanned_at(
    parent: &Index,
    root: &Path,
    dir: &Path,
    history: &dyn History,
    now_ns: i64,
) -> Result<(Index, u64), Stop> {
    rescanned_by(&opts(), parent, root, dir, history, now_ns, || {})
}

/// [`rescanned_at`] with the walk's options `walk`, and `between` run after
/// the plan, its replays done, and before the merge's walk.
fn rescanned_by(
    walk: &WalkOptions,
    parent: &Index,
    root: &Path,
    dir: &Path,
    history: &dyn History,
    now_ns: i64,
    between: impl FnOnce(),
) -> Result<(Index, u64), Stop> {
    let checks = Checks {
        now_ns,
        max_age_ns: MAX_AGE_NS,
        tool_version: "0.0.0",
        costs: None,
    };
    let native = provider(walk).unwrap();
    let planned = plan(parent, &checks, history, &*native)?;
    between();
    let mut arena = Arena::new(Attrs::Basic);
    let merged = merge(
        &planned,
        parent,
        root,
        walk,
        &*native,
        history,
        &mut |event| arena.push(event).unwrap(),
    )?;
    let baseline = Baseline {
        full_read_started_at: planned.full_read_started_at(),
        path_ctimes: planned.path_ctimes().map(<[i64]>::to_vec),
        ..Baseline::default()
    };
    let mut meta = meta(
        root,
        "merged",
        now_ns,
        &recorded(&baseline),
        merged.summary.excluded,
    );
    meta.incremental = true;
    Ok((write(arena, &meta, dir), merged.rescanned_dirs))
}

/// The sequences' tree: `base/up/tree`, with `D/sub/deep/file.bin`
/// two levels below a directory the sequences move, and 60 directories
/// beside it, so that the few the history reports stay under 15%.
fn v1_tree(base: &Path) -> PathBuf {
    let root = base.join("up/tree");
    file(&root.join("keep/a/f"), 5);
    file(&root.join("D/top.txt"), 4);
    file(&root.join("D/sub/mid.txt"), 4);
    file(&root.join("D/sub/deep/file.bin"), 10_000);
    file(&root.join("D/sub/deep/inner/x.txt"), 2);
    for i in 0..60 {
        file(&root.join(format!("pad/p{i:03}/f")), 0);
    }
    fs::create_dir_all(base.join("outside")).unwrap();
    root
}

/// The change made while a directory is away, below its other path `now`.
fn change(now: &Path, how: &str) {
    match how {
        "append" => {
            let mut bytes = fs::read(now.join("sub/deep/file.bin")).unwrap();
            bytes.extend(vec![1u8; 30_000]);
            fs::write(now.join("sub/deep/file.bin"), bytes).unwrap();
        }
        "newfile" => file(&now.join("sub/deep/new.bin"), 30_000),
        other => panic!("{other}"),
    }
}

/// What came of one of the rename sequences: the rescan's index equals a full
/// scan's (`None`), or it fell back for a reason (`Some`).
fn sequence(how: &str, what: &str) -> Option<Fallback> {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = v1_tree(&base);
    let path = ctimes_up_to(&root, &base);
    let options = recorded(&Baseline {
        path_ctimes: path,
        ..Baseline::default()
    });
    let (parent, _) = full(&root, &base.join("index"), "parent", settled_ns(), &options);
    // The ctimes are nanoseconds, but a rename in the same tick as the
    // tree's making would leave one alone.
    std::thread::sleep(Duration::from_millis(20));
    let d = root.join("D");
    // The directories the history reports for each sequence, relative to
    // the root, and whether it reports one above the root.
    let (reported, above): (&[&str], bool) = match how {
        // `mv D E`, the change, `mv E D`: the root twice, and the changed
        // directory under its other name.
        "within" => {
            fs::rename(&d, root.join("E")).unwrap();
            change(&root.join("E"), what);
            fs::rename(root.join("E"), &d).unwrap();
            (&["", "E/sub/deep"], false)
        }
        // Moved out of the root and back: outside it, the history of the
        // root holds nothing of the change.
        "across" => {
            fs::rename(&d, base.join("outside/D")).unwrap();
            change(&base.join("outside/D"), what);
            fs::rename(base.join("outside/D"), &d).unwrap();
            (&[""], false)
        }
        // The root's parent moved away and back: a directory above the
        // root changed, nothing at or below it.
        "above" => {
            fs::rename(base.join("up"), base.join("up2")).unwrap();
            change(&base.join("up2/tree/D"), what);
            fs::rename(base.join("up2"), base.join("up")).unwrap();
            (&[], true)
        }
        // The root itself moved away and back; with `root-entry`, an entry
        // of its own added after, so that the history reports its entries.
        "root" | "root-entry" => {
            fs::rename(&root, base.join("up/tree2")).unwrap();
            change(&base.join("up/tree2/D"), what);
            fs::rename(base.join("up/tree2"), &root).unwrap();
            if how == "root-entry" {
                file(&root.join("added-after.txt"), 4);
                (&[""], true)
            } else {
                (&[], true)
            }
        }
        other => panic!("{other}"),
    };
    let replay = |under: &Path| {
        Ok(Replay {
            ancestors_changed: above,
            ..reporting(under, reported)
        })
    };
    let history = Pathed {
        script: script(&replay),
        top: base.clone(),
    };
    let now = settled_ns() + 3_600_000_000_000;
    match rescanned_at(&parent, &root, &base.join("merged"), &history, now) {
        Ok((merged, _)) => {
            let (fresh, _) = full(&root, &base.join("fresh"), "fresh", settled_ns(), "{}");
            assert_same(&merged, &fresh);
            None
        }
        Err(Stop::Fallback(reason, detail)) => {
            assert!(!detail.is_empty());
            Some(reason)
        }
        Err(other) => panic!("{other:?}"),
    }
}

#[test]
fn p5_core_20_a_directory_renamed_away_and_back_within_the_root_is_read_again() {
    for what in ["append", "newfile"] {
        assert_eq!(sequence("within", what), None, "{what}");
    }
}

#[test]
fn p5_core_20_a_directory_moved_out_of_the_root_and_back_is_read_again() {
    for what in ["append", "newfile"] {
        assert_eq!(sequence("across", what), None, "{what}");
    }
}

#[test]
fn p5_core_20_the_root_renamed_with_a_directory_above_it_is_read_again() {
    for what in ["append", "newfile"] {
        assert_eq!(sequence("above", what), None, "{what}");
    }
}

#[test]
fn p5_core_20_the_root_renamed_away_and_back_falls_back_or_is_read_again() {
    for what in ["append", "newfile"] {
        // Its own entries unchanged: not the directory the scan read.
        assert_eq!(
            sequence("root", what),
            Some(Fallback::PostCheckFailed),
            "{what}"
        );
        // Its own entries changed too, which also move its ctime: read whole.
        assert_eq!(sequence("root-entry", what), None, "{what}");
    }
}

/// A directory renamed away and back, then given an entry of its own,
/// which the history reports as well: its ctime moved with both, so it is
/// read whole, not listed alone with its subdirectories taken by their
/// times.
#[test]
fn p5_core_20_a_renamed_directory_whose_own_entries_changed_too_is_read_whole() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = v1_tree(&base);
    let (parent, _) = full(&root, &base.join("index"), "parent", settled_ns(), "{}");
    std::thread::sleep(Duration::from_millis(20));
    fs::rename(root.join("D"), root.join("E")).unwrap();
    change(&root.join("E"), "append");
    fs::rename(root.join("E"), root.join("D")).unwrap();
    file(&root.join("D/later.txt"), 3);
    let replay = |under: &Path| Ok(reporting(under, &["", "D", "E/sub/deep"]));
    let history = script(&replay);
    let now = settled_ns() + 3_600_000_000_000;
    let (merged, read) = rescanned_at(&parent, &root, &base.join("merged"), &history, now).unwrap();
    let (fresh, _) = full(&root, &base.join("fresh"), "fresh", settled_ns(), "{}");
    assert_same(&merged, &fresh);
    // The root, keep, pad, D and its three directories: the 61 below keep
    // and pad are taken from the saved scan.
    assert_eq!(read, 7);
}

/// The rule's cost where nothing was renamed: a directory whose ctime
/// stayed is listed alone even where its parent's entries changed, and one
/// whose parent's did not is taken by its times as before.
#[test]
fn p5_core_20_a_directory_whose_ctime_stayed_is_not_read_whole() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = v1_tree(&base);
    let (parent, _) = full(&root, &base.join("index"), "parent", settled_ns(), "{}");
    std::thread::sleep(Duration::from_millis(20));
    file(&root.join("new-at-root.txt"), 3);
    file(&root.join("pad/p001/g"), 3);
    let replay = |under: &Path| Ok(reporting(under, &["", "pad/p001"]));
    let history = script(&replay);
    let now = settled_ns() + 3_600_000_000_000;
    let (merged, read) = rescanned_at(&parent, &root, &base.join("merged"), &history, now).unwrap();
    let (fresh, _) = full(&root, &base.join("fresh"), "fresh", settled_ns(), "{}");
    assert_same(&merged, &fresh);
    // The root, its three subdirectories, and pad/p001: pad's other 59 and
    // everything below D and keep are taken from the saved scan.
    assert_eq!(read, 5);
}

/// A history that reports `dirs` changed from whatever mark it is asked
/// from: a rescan's own volumes carry its event id, which [`super::Script`]
/// does not take.
struct Since(&'static [&'static str]);

impl History for Since {
    fn now(&self) -> Option<u64> {
        Some(300)
    }

    fn replay(
        &self,
        _dev: u64,
        _mark: &FsEventsMark,
        under: &Path,
        _limit: Duration,
    ) -> Result<Replay, FsEventsError> {
        Ok(reporting(under, self.0))
    }

    fn mark(&self, _dev: u64, now: u64) -> Option<FsEventsMark> {
        Some(FsEventsMark {
            event_id: now,
            ..scan_mark()
        })
    }

    fn reusable(&self, _fs_type: &str) -> bool {
        true
    }
}

/// A directory renamed away and back after a rescan's replay, before its
/// walk, a file two levels below it grown meanwhile, while its parent is
/// read on the way down to a sibling the history reports: the rescan, whose
/// history holds none of it, and the next one, whose history holds the
/// renames and the growth under the other name, each equal a full scan.
#[test]
fn p5_core_20_a_directory_renamed_away_and_back_after_the_replay_is_read_whole() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = base.join("tree");
    for k in 0..60 {
        file(&root.join(format!("keep/k{k}/f.txt")), 100);
    }
    file(&root.join("a/x/deep/deeper/f.bin"), 1000);
    file(&root.join("a/w/g.txt"), 10);
    let started = settled_ns();
    let (saved, _) = full(&root, &base.join("saved"), "saved", started, "{}");
    file(&root.join("a/w/g2.txt"), 10);
    // The ctimes are nanoseconds, but a rename in the same tick as the
    // tree's making would leave one alone.
    std::thread::sleep(Duration::from_millis(20));
    let renamed = || {
        fs::rename(root.join("a/x"), root.join("a/y")).unwrap();
        let mut grown = fs::OpenOptions::new()
            .append(true)
            .open(root.join("a/y/deep/deeper/f.bin"))
            .unwrap();
        std::io::Write::write_all(&mut grown, &vec![7u8; 1 << 20]).unwrap();
        grown.sync_all().unwrap();
        fs::rename(root.join("a/y"), root.join("a/x")).unwrap();
    };
    let hour = 3_600_000_000_000;
    let (first, _) = rescanned_by(
        &opts(),
        &saved,
        &root,
        &base.join("first"),
        &Since(&["a/w"]),
        started + hour,
        renamed,
    )
    .unwrap();
    let (fresh, _) = full(&root, &base.join("fresh"), "fresh", started, "{}");
    assert_same(&first, &fresh);
    let history = Since(&["a", "a/y", "a/y/deep", "a/y/deep/deeper"]);
    let (next, _) = rescanned_at(
        &first,
        &root,
        &base.join("next"),
        &history,
        started + 2 * hour,
    )
    .unwrap();
    assert_same(&next, &fresh);
}

#[test]
fn p5_core_20_two_neighbours_on_the_path_both_moved_is_a_rename() {
    let at = |saved: &[i64], now: &[i64]| path_moved(saved, Some(now));
    assert_eq!(at(&[1, 2, 3], &[1, 2, 3]), None);
    // One alone moved: its own entries or attributes changed.
    assert_eq!(at(&[1, 2, 3], &[9, 2, 3]), None);
    assert_eq!(at(&[1, 2, 3], &[9, 2, 9]), None);
    assert!(at(&[1, 2, 3], &[9, 9, 3]).unwrap().contains("its parent"));
    assert!(
        at(&[1, 2, 3, 4], &[1, 9, 9, 4])
            .unwrap()
            .contains("2 and 1")
    );
    // Another path, or none read: nothing to compare, so read whole.
    assert!(at(&[1, 2, 3], &[1, 2]).is_some());
    assert!(path_moved(&[1, 2], None).is_some());
}

/// What the plan's checks make of `index`, a scan of [`v1_tree`] the
/// history reports nothing of since: `None` where it goes on.
fn options_checked(index: &Index) -> Option<Fallback> {
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let checks = Checks {
        now_ns: settled_ns() + 3_600_000_000_000,
        max_age_ns: MAX_AGE_NS,
        tool_version: "0.0.0",
        costs: None,
    };
    match plan(index, &checks, &history, &*provider(&opts()).unwrap()) {
        Ok(_) => None,
        Err(Stop::Fallback(reason, _)) => Some(reason),
        Err(other) => panic!("{other:?}"),
    }
}

/// A scan of [`v1_tree`] under `base` whose options name `excludes`,
/// stamped as the scan read it.
fn excluding(base: &Path, root: &Path, excludes: &Path) -> Index {
    let mut options: ScanOptions = serde_json::from_str("{}").unwrap();
    options.exclude_files = vec![excludes.to_str().unwrap().to_owned()];
    let baseline = Baseline {
        option_files: option_files(&options),
        ..Baseline::default()
    };
    assert_eq!(baseline.option_files.len(), 1);
    full(
        root,
        &base.join("index"),
        "parent",
        settled_ns(),
        &options.to_json_with(&baseline),
    )
    .0
}

/// The file `--exclude-from` named, rewritten in place with other
/// patterns and its modification time put back: the same file, by device
/// and inode, whose status-change time moved.
#[test]
fn p5_core_20_an_option_file_rewritten_in_place_is_options_changed() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = v1_tree(&base);
    let excludes = base.join("excludes.txt");
    fs::write(
        &excludes, "*.tmp
",
    )
    .unwrap();
    let modified = fs::metadata(&excludes).unwrap().modified().unwrap();
    let parent = excluding(&base, &root, &excludes);
    assert_eq!(
        options_checked(&parent),
        None,
        "the file as the scan read it"
    );
    std::thread::sleep(Duration::from_millis(20));
    fs::write(
        &excludes, "*.bin
",
    )
    .unwrap();
    fs::File::options()
        .write(true)
        .open(&excludes)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(
        fs::metadata(&excludes).unwrap().modified().unwrap(),
        modified
    );
    assert_eq!(options_checked(&parent), Some(Fallback::OptionsChanged));
}

/// The file `--exclude-from` named, replaced by an older one with
/// other patterns (`mv`), passes no check that compares modification times.
#[test]
fn p5_core_20_an_option_file_replaced_by_an_older_one_is_options_changed() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = v1_tree(&base);
    let excludes = base.join("excludes.txt");
    fs::write(&excludes, "*.tmp\n").unwrap();
    let older = base.join("older.txt");
    fs::write(&older, "*.bin\n").unwrap();
    let day_ago = std::time::SystemTime::now() - Duration::from_secs(86_400);
    fs::File::options()
        .write(true)
        .open(&older)
        .unwrap()
        .set_modified(day_ago)
        .unwrap();
    let parent = excluding(&base, &root, &excludes);
    assert_eq!(
        options_checked(&parent),
        None,
        "the file as the scan read it"
    );
    fs::rename(&older, &excludes).unwrap();
    assert_eq!(options_checked(&parent), Some(Fallback::OptionsChanged));
    // A scan that recorded no stamp for a file its options name cannot
    // tell it unchanged.
    let mut options: ScanOptions = serde_json::from_str("{}").unwrap();
    options.exclude_files = vec![excludes.to_str().unwrap().to_owned()];
    let (unstamped, _) = full(
        &root,
        &base.join("index"),
        "unstamped",
        settled_ns(),
        &options.to_json(),
    );
    assert_eq!(options_checked(&unstamped), Some(Fallback::OptionsChanged));
}

/// A chain of incremental rescans, each younger than `--max-age`,
/// never read the whole tree. `--max-age` now bounds the time since the
/// tree was last read whole, which each link carries on.
#[test]
fn p5_core_20_max_age_bounds_the_time_since_the_last_full_read() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = v1_tree(&base);
    let started = settled_ns();
    let options = recorded(&Baseline {
        full_read_started_at: Some(started),
        ..Baseline::default()
    });
    let (parent, _) = full(&root, &base.join("index"), "parent", started, &options);
    let quiet = |under: &Path| Ok(reporting(under, &[]));
    let history = script(&quiet);
    let (day6, _) = rescanned_at(
        &parent,
        &root,
        &base.join("day6"),
        &history,
        started + 6 * DAY,
    )
    .unwrap();
    assert_eq!(
        crate::rescan::baseline(&day6).full_read_started_at,
        Some(started),
        "the link carries the last full read on"
    );
    // Two days after the link, eight after the full read.
    let stopped = rescanned_at(
        &day6,
        &root,
        &base.join("day8"),
        &history,
        started + 8 * DAY,
    );
    assert!(
        matches!(stopped, Err(Stop::Fallback(Fallback::IndexTooOld, ref detail)) if detail.contains("last read whole")),
        "{stopped:?}"
    );
    // A saved scan that records no full read is measured from its start.
    let (plain, _) = full(&root, &base.join("index"), "plain", started, "{}");
    assert!(rescanned_at(&plain, &root, &base.join("p6"), &history, started + 6 * DAY).is_ok());
}

/// A rescan that read the whole tree records no older full read: the next
/// one measures `--max-age` from its own start.
#[test]
fn p5_core_20_a_rescan_that_reads_the_whole_tree_is_a_full_read() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = v1_tree(&base);
    let started = settled_ns();
    let options = recorded(&Baseline {
        full_read_started_at: Some(started),
        path_ctimes: ctimes_up_to(&root, &base),
        ..Baseline::default()
    });
    let (parent, _) = full(&root, &base.join("index"), "parent", started, &options);
    std::thread::sleep(Duration::from_millis(20));
    fs::rename(base.join("up"), base.join("up2")).unwrap();
    fs::rename(base.join("up2"), base.join("up")).unwrap();
    let above = |under: &Path| {
        Ok(Replay {
            ancestors_changed: true,
            ..reporting(under, &[])
        })
    };
    let history = Pathed {
        script: script(&above),
        top: base.clone(),
    };
    let now = started + 2 * DAY;
    let (merged, read) = rescanned_at(&parent, &root, &base.join("m"), &history, now).unwrap();
    let (_, walked) = full(&root, &base.join("fresh"), "fresh", started, "{}");
    assert_eq!(read, walked.dirs, "every directory read");
    // No older full read carried on: the next rescan measures `--max-age`
    // from this one's start, as for any index without the key
    // (`p5_core_20_max_age_bounds_the_time_since_the_last_full_read`).
    assert_eq!(crate::rescan::baseline(&merged).full_read_started_at, None);
    assert_eq!(merged.meta().started_at, now);
}

/// A rescan that read the whole tree counts what the excludes left out as
/// its walk counted it: a file left out since the scan with the rest.
#[test]
fn p5_core_20_a_rescan_that_reads_the_whole_tree_counts_the_excluded_as_it_walked() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = v1_tree(&base);
    file(&root.join("keep/a/left.log"), 10);
    let walk = WalkOptions {
        excludes: globs(&["*.log"]),
        ..opts()
    };
    let started = settled_ns();
    let options = recorded(&Baseline {
        path_ctimes: ctimes_up_to(&root, &base),
        ..Baseline::default()
    });
    let (parent, saved) = full_with(
        &walk,
        &root,
        &base.join("index"),
        "parent",
        started,
        &options,
    );
    assert_eq!(saved.excluded, 1);
    file(&root.join("pad/p007/later.log"), 10);
    std::thread::sleep(Duration::from_millis(20));
    fs::rename(base.join("up"), base.join("up2")).unwrap();
    fs::rename(base.join("up2"), base.join("up")).unwrap();
    let above = |under: &Path| {
        Ok(Replay {
            ancestors_changed: true,
            ..reporting(under, &["pad/p007"])
        })
    };
    let history = Pathed {
        script: script(&above),
        top: base.clone(),
    };
    let (merged, read) = rescanned_by(
        &walk,
        &parent,
        &root,
        &base.join("m"),
        &history,
        started + DAY,
        || {},
    )
    .unwrap();
    let (fresh, walked) = full_with(&walk, &root, &base.join("fresh"), "fresh", started, "{}");
    assert_eq!(read, walked.dirs, "every directory read");
    assert_same(&merged, &fresh);
    assert_eq!(walked.excluded, 2);
    assert_eq!(merged.meta().excluded_count, walked.excluded);
}

/// With whole-second times (HFS+), a directory put in another's
/// place within one second passes for it. The system's history is reused
/// on APFS alone; an HFS+ volume is read whole, `fsevents_disabled`.
#[test]
fn p5_core_20_a_volume_with_whole_second_times_is_read_whole() {
    assert!(FsEvents.reusable("apfs"));
    assert!(!FsEvents.reusable("hfs"), "HFS+ keeps whole seconds");
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = v1_tree(&base);
    let (parent, _) = full(&root, &base.join("index"), "parent", settled_ns(), "{}");
    let quiet: Answer<'_> = &|under: &Path| Ok(reporting(under, &[]));
    let hfs = super::Script {
        reusable: FsEvents.reusable("hfs"),
        ..script(quiet)
    };
    assert!(matches!(
        rescanned_at(&parent, &root, &base.join("m"), &hfs, settled_ns() + DAY),
        Err(Stop::Fallback(Fallback::FseventsDisabled, _))
    ));
}
