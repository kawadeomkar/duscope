//! P5-CORE-01: `rescan`'s modes on this platform, and, among the platform
//! tests (macOS), the incremental rescan on the real `FSEvents` history: a
//! copy of the fixture tree on a disk image, changed by a script of creates,
//! deletes, renames, links, clones and `chmod`s, rescanned from its history
//! into an index equal to a full scan's in every row.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::Path;
use std::process::Output;
use std::time::{Duration, Instant};

use duscope_core::query::timegrammar;
use duscope_testkit::TestEnv;
use serde_json::Value;

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Saves a scan of `root` and returns its id.
fn save(env: &TestEnv, root: &Path) -> String {
    let saved = ok(&run(
        env,
        &["scan", root.to_str().unwrap(), "--save", "--json"],
    ));
    saved["scan"]["id"].as_str().unwrap().to_owned()
}

/// `rescan root` with `args`, `hours` after the environment's clock.
fn rescan(env: &TestEnv, root: &Path, hours: i64, args: &[&str]) -> Output {
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    env.cmd()
        .env(
            "DUSCOPE_TEST_NOW",
            timegrammar::iso8601(now + hours * 3_600_000_000_000),
        )
        .arg("rescan")
        .arg(root)
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn p5_core_01_the_rescan_modes_and_their_scan_block() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    for dir in ["a", "b/c"] {
        fs::create_dir_all(root.join(dir)).unwrap();
        fs::write(root.join(dir).join("f"), b"bytes").unwrap();
    }
    let parent = save(&env, &root);
    let history = duscope_walk::fsevents::current_event_id().is_some();
    // Asked for the whole tree: no reason to give.
    let full = ok(&rescan(&env, &root, 1, &["--full", "--json"]));
    assert_eq!(full["scan"]["parent_scan_id"], parent.as_str());
    assert_eq!(full["scan"]["incremental"], false);
    assert_eq!(full["scan"]["rescanned_dirs"], Value::Null);
    assert_eq!(full["scan"]["fallback_reason"], Value::Null);
    let incremental = rescan(&env, &root, 2, &["--incremental", "--json"]);
    let table = rescan(&env, &root, 2, &["--format", "table"]);
    assert!(table.status.success());
    let footer = String::from_utf8(table.stdout).unwrap();
    let footer = footer.lines().last().unwrap();
    if history {
        // A saved scan older than --max-age: the whole tree, and why; and
        // --incremental fails rather than read it. Each rescan renews the
        // newest scan of the root, the one before it.
        let old = ok(&rescan(&env, &root, 10, &["--max-age", "2h", "--json"]));
        assert_eq!(old["scan"]["incremental"], false);
        assert_eq!(old["scan"]["fallback_reason"], "index_too_old");
        let refused = rescan(
            &env,
            &root,
            40,
            &["--incremental", "--max-age", "1d", "--json"],
        );
        assert_eq!(refused.status.code(), Some(2));
        let error: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert_eq!(error["error"]["code"], "not_available");
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("index_too_old"),
            "{error}"
        );
        let table = rescan(&env, &root, 60, &["--max-age", "1d", "--format", "table"]);
        let text = String::from_utf8(table.stdout).unwrap();
        assert!(
            text.contains(" · full rescan: index too old · rescan of saved scan "),
            "{text}"
        );
        // Within the age the footer says how much was read again, or why
        // the whole tree was: a tree this small and this new is often
        // still in the history's newest chunk, all of it reported changed.
        let read_again = footer
            .split(" · ")
            .find(|part| part.starts_with("rescanned "))
            .map(|part| part.split(' ').collect::<Vec<_>>());
        match read_again {
            Some(words) => {
                assert_eq!(words[2], "of", "{footer}");
                assert_eq!(words[4..6], ["directories", "in"], "{footer}");
                assert!(
                    footer.contains(" s (FSEvents) · rescan of saved scan "),
                    "{footer}"
                );
            }
            None => assert!(footer.contains(" · full rescan: "), "{footer}"),
        }
        // Within the age, --incremental reads what the history reports or
        // says which check failed; either way the block says which.
        if incremental.status.success() {
            let answer: Value = serde_json::from_slice(&incremental.stdout).unwrap();
            assert_eq!(answer["scan"]["incremental"], true);
            assert!(answer["scan"]["rescanned_dirs"].as_u64().unwrap() >= 1);
            assert_eq!(answer["scan"]["fallback_reason"], Value::Null);
        } else {
            assert_eq!(incremental.status.code(), Some(2));
        }
    } else {
        // No change history to read (Linux): --incremental is not
        // available, and a rescan reads the whole tree with no reason to
        // give, since no check failed.
        assert_eq!(incremental.status.code(), Some(2));
        let error: Value = serde_json::from_slice(&incremental.stdout).unwrap();
        assert_eq!(error["error"]["code"], "not_available");
        assert!(
            error["error"]["hint"]
                .as_str()
                .unwrap()
                .contains("duscope diff"),
            "{error}"
        );
        let auto = ok(&rescan(&env, &root, 3, &["--json"]));
        assert_eq!(auto["scan"]["incremental"], false);
        assert_eq!(auto["scan"]["fallback_reason"], Value::Null);
        assert_eq!(auto["scan"]["rescanned_dirs"], Value::Null);
        // The table's rescan renewed the newest scan, the --full one's.
        let renewed = footer
            .rsplit(" · ")
            .next()
            .and_then(|last| last.strip_prefix("rescan of saved scan "))
            .unwrap_or_default();
        assert!(
            renewed.len() >= 4
                && full["scan"]["id"].as_str().unwrap().starts_with(renewed)
                && !footer.contains("full rescan:")
                && !footer.contains("(FSEvents)"),
            "{footer}"
        );
    }
    // A wrong --max-age costs no scan.
    let out = rescan(&env, &root, 4, &["--max-age", "5m", "--json"]);
    assert_eq!(out.status.code(), Some(2));
}

/// The options a saved scan records, as JSON.
fn recorded_options(env: &TestEnv, id: &str) -> Value {
    let path = env.index_dir().join("scans").join(format!("{id}.db"));
    let db =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    let (options, started): (String, i64) = db
        .query_row(
            "SELECT (SELECT value FROM scan_meta WHERE key = 'options'), \
             (SELECT value FROM scan_meta WHERE key = 'started_at')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let mut options: Value = serde_json::from_str(&options).unwrap();
    options["(started_at)"] = started.into();
    options
}

/// How long a test waits for a scan during which no directory on its
/// root's path changed.
const QUIET: Duration = Duration::from_secs(60);

/// Saves a scan of `root` with `save` until no directory on `root`'s path
/// changed while it ran, within [`QUIET`]: its envelope, and the path's
/// ctimes, the same before the scan and after it, where the platform keeps
/// a history to check them by. The directories above the test's own, the
/// temporary directory among them, are other processes' and other tests'
/// too, and change when they make or remove an entry there; a saved scan
/// during which one changed is removed, and the scan taken again.
fn saved_while_the_path_held(
    env: &TestEnv,
    root: &Path,
    save: impl Fn() -> Value,
) -> (Value, Option<Vec<i64>>) {
    let started = Instant::now();
    loop {
        let before = duscope_walk::fsevents::path_ctimes(root);
        let saved = save();
        let after = duscope_walk::fsevents::path_ctimes(root);
        if before == after {
            return (saved, after);
        }
        let id = saved["scan"]["id"].as_str().unwrap();
        fs::remove_file(env.index_dir().join("scans").join(format!("{id}.db"))).unwrap();
        assert!(
            started.elapsed() < QUIET,
            "a directory on {}'s path changed during each scan for {QUIET:?}: \
             {before:?}, then {after:?}",
            root.display()
        );
    }
}

/// A scan records with its options what the next rescan checks it
/// against: each file its options name as it was before the scan read it,
/// and, where the platform keeps a change history, the ctimes of the root's
/// path. A scan reads the whole tree, so it records no older full read:
/// `--max-age` counts from its own start, and a full rescan's options are
/// its parent's. None of them changes which saved scan answers for a tree.
#[test]
fn p5_core_20_a_scan_records_what_the_next_rescan_checks() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = base.join("tree");
    fs::create_dir_all(root.join("a")).unwrap();
    fs::write(root.join("a/f.txt"), b"bytes").unwrap();
    fs::write(root.join("a/g.tmp"), b"left out").unwrap();
    let excludes = base.join("excludes.txt");
    fs::write(&excludes, "*.tmp\n").unwrap();
    let from = excludes.to_str().unwrap();
    let (saved, path_ctimes) = saved_while_the_path_held(&env, &root, || {
        ok(&run(
            &env,
            &[
                "scan",
                root.to_str().unwrap(),
                "--exclude-from",
                from,
                "--save",
                "--json",
            ],
        ))
    });
    let id = saved["scan"]["id"].as_str().unwrap();
    let options = recorded_options(&env, id);
    assert!(options.get("full_read_started_at").is_none(), "{options}");
    let stamp = &options["option_files"][from];
    assert_eq!(
        stamp["ino"].as_u64(),
        Some(std::os::unix::fs::MetadataExt::ino(
            &fs::metadata(&excludes).unwrap()
        )),
        "{options}"
    );
    // The root's path, where the platform keeps a history to check it by.
    match path_ctimes {
        Some(now) => assert_eq!(options["path_ctimes"], serde_json::json!(now)),
        None => assert!(options.get("path_ctimes").is_none(), "{options}"),
    }
    // The same scan asked for again is the saved one.
    let reused = ok(&run(
        &env,
        &[
            "scan",
            root.to_str().unwrap(),
            "--exclude-from",
            from,
            "--reuse",
            "1h",
            "--json",
        ],
    ));
    assert_eq!(reused["scan"]["id"], id);
    // A full rescan is a full read of its own.
    let full = ok(&rescan(&env, &root, 1, &["--full", "--json"]));
    let options = recorded_options(&env, full["scan"]["id"].as_str().unwrap());
    assert!(options.get("full_read_started_at").is_none(), "{options}");
    assert!(options["option_files"].get(from).is_some(), "{options}");
}

/// A scan whose options hold an exclude pattern ending in `/` records how
/// it read the pattern, `exclude_dialect`, beside what the next rescan
/// checks it against: the same scan asked for again is the saved one, and
/// its rescan, which records the same, is not told its options changed.
#[test]
fn p5_core_20_a_scan_records_its_exclude_dialect_beside_what_the_next_rescan_checks() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    let root = base.join("tree");
    fs::create_dir_all(root.join("a/build")).unwrap();
    fs::write(root.join("a/f.txt"), b"bytes").unwrap();
    fs::write(root.join("a/build/g.o"), b"left out").unwrap();
    let scan = |more: &[&str]| {
        let mut args = vec!["scan", root.to_str().unwrap(), "--exclude", "build/"];
        args.extend_from_slice(more);
        ok(&run(&env, &args))
    };
    let (saved, path_ctimes) =
        saved_while_the_path_held(&env, &root, || scan(&["--save", "--json"]));
    let id = saved["scan"]["id"].as_str().unwrap();
    let options = recorded_options(&env, id);
    assert_eq!(options["exclude_dialect"], "glob", "{options}");
    match path_ctimes {
        Some(now) => assert_eq!(options["path_ctimes"], serde_json::json!(now)),
        None => assert!(options.get("path_ctimes").is_none(), "{options}"),
    }
    // The same scan asked for again is the saved one.
    let reused = scan(&["--reuse", "1h", "--json"]);
    assert_eq!(reused["scan"]["id"], id);
    // Its rescan reads the pattern as the scan did.
    let next = ok(&rescan(&env, &root, 1, &["--json"]));
    assert_ne!(next["scan"]["fallback_reason"], "options_changed", "{next}");
    let options = recorded_options(&env, next["scan"]["id"].as_str().unwrap());
    assert_eq!(options["exclude_dialect"], "glob", "{options}");
}

#[cfg(target_os = "macos")]
mod macos {
    use std::collections::BTreeSet;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};

    use duscope_testkit::TestEnv;
    use duscope_walk::FsEventsMark;
    use duscope_walk::fsevents::{REPLAY_TIMEOUT, replay, volume_uuid};
    use rusqlite::types::Value as Sql;
    use rusqlite::{Connection, OpenFlags};
    use serde_json::Value;

    use super::{ok, rescan, run, save};

    /// An APFS disk image of `size`, made at `path` and attached nowhere,
    /// named `name`.
    fn small_image(env: &TestEnv, path: &Path, size: &str, name: &str) -> PathBuf {
        env.hdiutil(&[
            &"create",
            &"-ov",
            &"-size",
            &size,
            &"-type",
            &"SPARSE",
            &"-fs",
            &"APFS",
            &"-volname",
            &name,
            &path,
        ]);
        path.with_extension("sparseimage")
    }

    fn platform_tests() -> bool {
        if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
            eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
            return false;
        }
        true
    }

    /// Detaches a disk image however the test ends, forced, as the other
    /// image tests' detaches are.
    struct Detach<'a>(&'a TestEnv, PathBuf);

    impl Drop for Detach<'_> {
        fn drop(&mut self) {
            let _ = self
                .0
                .command("hdiutil")
                .args(["detach", "-force"])
                .arg(&self.1)
                .output();
        }
    }

    /// The device of the directory at `path`, as the walk reads it.
    fn dev_of(path: &Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(path).unwrap().dev()
    }

    /// Waits, for at most the replay's timeout, until `ready` holds.
    fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + REPLAY_TIMEOUT;
        while !ready() {
            assert!(Instant::now() < deadline, "waited too long for {what}");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Attaches `image` at `mount`, browsable (fseventsd keeps no history of
    /// a volume attached with `-nobrowse`), and waits for its history.
    fn attach(env: &TestEnv, image: &Path, mount: &Path) {
        env.hdiutil(&[&"attach", &"-mountpoint", &mount, &image]);
        wait_for("the image's FSEvents history", || {
            volume_uuid(dev_of(mount)).is_some()
        });
    }

    /// An APFS disk image of `size` at `work/image.sparseimage`.
    fn image(env: &TestEnv, work: &Path, size: &str) -> PathBuf {
        let image = work.join("image.sparseimage");
        env.hdiutil(&[
            &"create",
            &"-ov",
            &"-size",
            &size,
            &"-type",
            &"SPARSE",
            &"-fs",
            &"APFS",
            &"-volname",
            &"DUSCOPE",
            &work.join("image"),
        ]);
        image
    }

    /// The index file of the saved scan `id`.
    fn index(env: &TestEnv, id: &str) -> Connection {
        let path = env.index_dir().join("scans").join(format!("{id}.db"));
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap()
    }

    /// Every row of `table`, in `order`.
    fn rows(db: &Connection, table: &str, order: &str) -> Vec<Vec<Sql>> {
        let mut stmt = db
            .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
            .unwrap();
        let width = stmt.column_count();
        stmt.query_map([], |row| (0..width).map(|i| row.get::<_, Sql>(i)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    /// The names of `table`'s columns, in order.
    fn columns(db: &Connection, table: &str) -> Vec<String> {
        let stmt = db
            .prepare(&format!("SELECT * FROM {table} LIMIT 0"))
            .unwrap();
        stmt.column_names().map(str::to_owned).collect()
    }

    /// A value for a failure's message, a blob as text.
    fn shown(value: &Sql) -> String {
        match value {
            Sql::Blob(bytes) => format!("{:?}", String::from_utf8_lossy(bytes)),
            other => format!("{other:?}"),
        }
    }

    /// How `got` differs from `want`, rows of `table` with these columns:
    /// the row counts, then each differing row (at most twenty) by its id
    /// and name, with the columns that differ.
    fn differing(table: &str, columns: &[String], got: &[Vec<Sql>], want: &[Vec<Sql>]) -> String {
        let named = columns.iter().position(|c| c == "name");
        let mut lines = vec![format!(
            "{table}: {} rows against a full scan's {}",
            got.len(),
            want.len()
        )];
        let rows = got
            .iter()
            .zip(want)
            .enumerate()
            .filter(|(_, (a, b))| a != b);
        for (at, (a, b)) in rows.take(20) {
            let changed: Vec<String> = columns
                .iter()
                .zip(a.iter().zip(b))
                .filter(|(_, (x, y))| x != y)
                .map(|(column, (x, y))| format!("{column} {} against {}", shown(x), shown(y)))
                .collect();
            let name = named.map(|i| shown(&b[i])).unwrap_or_default();
            lines.push(format!(
                "  row {at} ({} {name}): {}",
                shown(&b[0]),
                changed.join("; ")
            ));
        }
        lines.join("\n")
    }

    /// The mark the saved scan `id` recorded for the volume on `dev`.
    fn mark_of(db: &Connection, dev: u64) -> FsEventsMark {
        db.query_row(
            "SELECT fsevents_uuid, fsevents_event_id, os_build FROM scan_volumes WHERE dev = ?1",
            [dev.cast_signed()],
            |row| {
                Ok(FsEventsMark {
                    uuid: row.get(0)?,
                    event_id: row.get::<_, i64>(1)?.cast_unsigned(),
                    os_build: row.get(2)?,
                })
            },
        )
        .unwrap()
    }

    fn sh(env: &TestEnv, program: &str, args: &[&Path]) {
        let out = env.command(program).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{program}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// The script: creates, deletes, renames, links, clones and chmods on
    /// the tree at `tree`; returns the directories `FSEvents` reports for
    /// them.
    fn change(env: &TestEnv, tree: &Path) -> BTreeSet<PathBuf> {
        let t = |rel: &str| tree.join(rel);
        fs::write(t("home/Documents/new.txt"), b"hello\n").unwrap();
        fs::create_dir_all(t("home/Documents/newproj/src")).unwrap();
        fs::write(t("home/Documents/newproj/src/main.rs"), b"fn main() {}\n").unwrap();
        fs::remove_file(t("home/Downloads/notes.txt")).unwrap();
        fs::remove_dir_all(t("cases/extensions")).unwrap();
        fs::rename(t("home/Music"), t("home/Documents/Music2")).unwrap();
        fs::rename(t("home/Documents/graph.md"), t("home/Documents/graph2.md")).unwrap();
        // A link of a linked file; a first link, elsewhere, of a file that
        // had one, in a directory nothing else changes (its directory's
        // entry changed, FSEvents says: its link count and ctime did); the
        // first link of a group removed; a write through one link of a
        // group, whose other links are read again.
        fs::hard_link(
            t("cases/hard-links/pair/one.txt"),
            t("home/Documents/one-link.txt"),
        )
        .unwrap();
        fs::hard_link(
            t("home/Projects/rust-cli/src/main.rs"),
            t("cases/empty/main-link.rs"),
        )
        .unwrap();
        fs::remove_file(t("cases/hard-links/a/original.bin")).unwrap();
        // The script grows no file: APFS gives a file that grows into a new
        // block the rest of a 64 KiB chunk, and releases it at a time of its
        // own (on a CI runner, between the rescan and the full scan after
        // it, 15 blocks apart). Writing in place and shortening allocate
        // nothing.
        let mut linked = fs::OpenOptions::new()
            .write(true)
            .open(t("cases/hard-links/b/other-dir.bin"))
            .unwrap();
        std::io::Write::write_all(&mut linked, b"more").unwrap();
        drop(linked);
        // A clone joining a group, a member leaving it, and a new group from
        // a file that shared nothing, in a directory nothing else changes
        // (FSEvents records the clone at both).
        sh(
            env,
            "cp",
            &[
                Path::new("-c"),
                &t("cases/clones/original.img"),
                &t("home/Movies/clone-3.img"),
            ],
        );
        fs::remove_file(t("cases/clones/clone-1.img")).unwrap();
        sh(
            env,
            "cp",
            &[
                Path::new("-c"),
                &t("home/Projects/php-app/composer.lock"),
                &t("cases/special/composer-clone.lock"),
            ],
        );
        fs::set_permissions(
            t("home/Documents/velvet.dat"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        fs::set_permissions(t("home/Pictures/field"), fs::Permissions::from_mode(0o700)).unwrap();
        // A file whose size changes.
        let pdf = fs::OpenOptions::new()
            .write(true)
            .open(t("home/Downloads/invoice-2036-11.pdf"))
            .unwrap();
        pdf.set_len(pdf.metadata().unwrap().len() - 4).unwrap();
        drop(pdf);
        // The directories FSEvents reports for them, measured on macOS 26.6:
        // a link's or a clone's source among them, which the rescan reads
        // only because the history names it.
        [
            "home",
            "home/Documents",
            "home/Documents/newproj/src",
            "home/Downloads",
            "home/Pictures",
            "home/Movies",
            "home/Projects/rust-cli",
            "home/Projects/php-app",
            "cases",
            "cases/empty",
            "cases/clones",
            "cases/special",
            "cases/hard-links/a",
            "cases/hard-links/b",
        ]
        .iter()
        .map(|rel| t(rel))
        .collect()
    }

    /// The incremental rescan against the full scan, on the real history:
    /// the fixture tree built on an image, which is attached again so the
    /// history's current chunk holds none of the tree's creation, then
    /// scanned, changed by the script, rescanned from its history and
    /// scanned whole.
    #[test]
    #[ignore = "attaches a disk image and replays its FSEvents history; DUSCOPE_TEST_PLATFORM=1"]
    fn p5_core_01_macos_an_incremental_rescan_equals_a_full_scan_of_the_fixture_tree() {
        let env = TestEnv::new();
        if !platform_tests() {
            return;
        }
        let work = fs::canonicalize(env.tmp_dir()).unwrap().join("image");
        let mount = work.join("mnt");
        fs::create_dir_all(&mount).unwrap();
        let image = image(&env, &work, "1g");
        attach(&env, &image, &mount);
        let detach = Detach(&env, mount.clone());
        let started = Instant::now();
        let tree = duscope_testkit::build_fixture_tree(&mount.join("fixtures"));
        eprintln!(
            "fixture tree built in {:.1} s",
            started.elapsed().as_secs_f64()
        );
        env.hdiutil(&[&"detach", &"-force", &mount]);
        attach(&env, &image, &mount);
        let dev = dev_of(&mount);
        let parent = save(&env, &tree);

        let touched = change(&env, &tree);
        // fseventsd numbers a change a moment after it is made.
        let mark = mark_of(&index(&env, &parent), dev);
        wait_for("the script in the history", || {
            let replayed = replay(dev, &mark, &tree, REPLAY_TIMEOUT).unwrap();
            let dirs: BTreeSet<&PathBuf> = replayed.dirs.iter().collect();
            touched.iter().all(|dir| dirs.contains(dir))
        });

        let answer = ok(&rescan(&env, &tree, 1, &["--incremental", "--json"]));
        let scan = &answer["scan"];
        assert_eq!(scan["incremental"], true, "{scan}");
        assert_eq!(scan["parent_scan_id"], parent.as_str());
        assert_eq!(scan["fallback_reason"], Value::Null);
        let read = scan["rescanned_dirs"].as_u64().unwrap();
        let dirs = scan["dir_count"].as_u64().unwrap();
        assert!(
            read > 0 && read < dirs / 10,
            "{read} of {dirs} directories read"
        );
        let merged = scan["id"].as_str().unwrap().to_owned();
        let fresh = save(&env, &tree);
        let (merged, fresh) = (index(&env, &merged), index(&env, &fresh));
        let mut differences = Vec::new();
        for (table, order) in [
            ("dirs", "id"),
            ("files", "id"),
            ("hardlinks", "dev, ino"),
            ("clones", "dev, clone_id"),
            ("shared_members", "id"),
            ("scan_errors", "dir_id, name"),
            ("type_stats", "ext"),
        ] {
            let (got, want) = (rows(&merged, table, order), rows(&fresh, table, order));
            if got != want {
                differences.push(differing(table, &columns(&fresh, table), &got, &want));
            }
        }
        assert!(
            differences.is_empty(),
            "the incremental rescan's index differs from a full scan's:\n{}",
            differences.join("\n")
        );
        let incremental: i64 = merged
            .query_row(
                "SELECT value FROM scan_meta WHERE key = 'incremental'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(incremental, 1);
        drop(detach);
    }

    /// How the saved scan `merged` differs from `fresh` in the tables two
    /// scans of one tree hold alike; empty when they are equal.
    fn index_differences(merged: &Connection, fresh: &Connection) -> Vec<String> {
        let tables = [
            ("dirs", "id"),
            ("files", "id"),
            ("hardlinks", "dev, ino"),
            ("clones", "dev, clone_id"),
            ("shared_members", "id"),
            ("scan_errors", "dir_id, name"),
            ("type_stats", "ext"),
        ];
        tables
            .into_iter()
            .filter_map(|(table, order)| {
                let (got, want) = (rows(merged, table, order), rows(fresh, table, order));
                (got != want).then(|| differing(table, &columns(fresh, table), &got, &want))
            })
            .collect()
    }

    /// A saved scan of `tree`, on the image `image` attached at `mount`,
    /// from whose mark the history reports nothing below the tree with
    /// nothing changed since, and the volume's device. A replay delivers the
    /// whole stored chunk of history that holds its mark, so a tree made
    /// just before its scan has every directory reported until unrelated
    /// events close the chunk: between tries, files are made and removed
    /// beside the tree. Before each scan the image is attached again, which
    /// writes out what fseventsd holds of it in memory, so the replay that
    /// checks the scan's mark sees the history as every later one will.
    fn settled_scan(env: &TestEnv, image: &Path, mount: &Path, tree: &Path) -> (String, u64) {
        settled_scan_with(env, image, mount, tree, None)
    }

    /// [`settled_scan`], the scan taken with `-x`, with `inner`, an image
    /// and where in the tree to attach it (`-nobrowse`), attached there
    /// for each scan, when given.
    fn settled_scan_with(
        env: &TestEnv,
        image: &Path,
        mount: &Path,
        tree: &Path,
        inner: Option<(&Path, &Path)>,
    ) -> (String, u64) {
        let noise = mount.join("noise");
        fs::create_dir_all(&noise).unwrap();
        for round in 0..10 {
            if let Some((_, at)) = inner {
                // Attached on the image's volume: detached first.
                let _ = env
                    .command("hdiutil")
                    .args(["detach", "-force"])
                    .arg(at)
                    .output();
            }
            env.hdiutil(&[&"detach", &"-force", &mount]);
            attach(env, image, mount);
            let dev = dev_of(mount);
            let id = match inner {
                None => save(env, tree),
                Some((inner, at)) => {
                    env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &at, &inner]);
                    assert_ne!(dev_of(at), dev);
                    save_x(env, tree)
                }
            };
            let mark = mark_of(&index(env, &id), dev);
            // fseventsd numbers a change a moment after it is made.
            std::thread::sleep(Duration::from_secs(2));
            let replayed = replay(dev, &mark, tree, REPLAY_TIMEOUT).unwrap();
            let below = |dirs: &[PathBuf]| dirs.iter().any(|dir| dir.starts_with(tree));
            if replayed.history_done
                && !below(&replayed.dirs)
                && !below(&replayed.must_scan_subdirs)
            {
                eprintln!("the history settled after {round} rounds of noise");
                return (id, dev);
            }
            for i in 0..30_000 {
                fs::write(noise.join(i.to_string()), b"").unwrap();
            }
            for i in 0..30_000 {
                fs::remove_file(noise.join(i.to_string())).unwrap();
            }
        }
        panic!("the history still reports the tree's making");
    }

    /// Saves a scan of `root` with `-x` and returns its id.
    fn save_x(env: &TestEnv, root: &Path) -> String {
        let saved = ok(&run(
            env,
            &["scan", root.to_str().unwrap(), "-x", "--save", "--json"],
        ));
        saved["scan"]["id"].as_str().unwrap().to_owned()
    }

    /// Appends `mib` MiB to `file`, written to the disk.
    fn append(file: &mut fs::File, mib: usize) {
        let chunk = vec![7u8; 1 << 20];
        for _ in 0..mib {
            std::io::Write::write_all(file, &chunk).unwrap();
        }
        file.sync_all().unwrap();
    }

    /// The incremental rescan against the full scan with a file appended
    /// to while its writer holds it open, which `FSEvents` reports only
    /// when it is closed (DEV-214), beside one appended to and closed,
    /// which it reports at once. The tree is made on an image and the
    /// history settled before the scan, so the replay reports the closed
    /// file's directory alone: without that every directory is read again
    /// and the test proves nothing. The writer is this test, whose user the
    /// rescan's is. It runs from a debug build, whose test clock dates the
    /// scans years after the tree's real times, so that only the held file
    /// is volatile (DEV-227).
    #[test]
    #[ignore = "attaches a disk image and replays its FSEvents history; DUSCOPE_TEST_PLATFORM=1"]
    fn p5_core_11_macos_an_incremental_rescan_equals_a_full_scan_with_a_file_held_open() {
        let env = TestEnv::new();
        if !platform_tests() {
            return;
        }
        assert!(
            cfg!(debug_assertions),
            "a release build dates the scans by the real clock, which puts the whole tree in the \
             volatile window: run this test from a debug build (just platform-tests does)"
        );
        let work = fs::canonicalize(env.tmp_dir()).unwrap().join("image");
        let mount = work.join("mnt");
        fs::create_dir_all(&mount).unwrap();
        let image = image(&env, &work, "64m");
        attach(&env, &image, &mount);
        let detach = Detach(&env, mount.clone());
        let tree = mount.join("tree");
        // A MiB each, as the appends are: APFS gives a file that grows into
        // part of a 64 KiB chunk the rest of it, and frees it at a time of
        // its own.
        for rel in ["a/held.img", "b/closed.log", "c/untouched.bin"] {
            fs::create_dir_all(tree.join(rel).parent().unwrap()).unwrap();
            append(&mut fs::File::create(tree.join(rel)).unwrap(), 1);
        }
        // More than seven directories, so the ones the history reports stay
        // under its 15% bound.
        for i in 0..60 {
            fs::create_dir_all(tree.join(format!("pad/p{i}"))).unwrap();
            fs::write(tree.join(format!("pad/p{i}/x.txt")), i.to_string()).unwrap();
        }
        let (parent, dev) = settled_scan(&env, &image, &mount, &tree);

        let open = |rel: &str| {
            fs::OpenOptions::new()
                .append(true)
                .open(tree.join(rel))
                .unwrap()
        };
        let mut held = open("a/held.img");
        append(&mut held, 8);
        append(&mut open("b/closed.log"), 8);
        let mark = mark_of(&index(&env, &parent), dev);
        wait_for("the closed file in the history", || {
            let replayed = replay(dev, &mark, &tree, REPLAY_TIMEOUT).unwrap();
            replayed.dirs.contains(&tree.join("b"))
        });
        let replayed = replay(dev, &mark, &tree, REPLAY_TIMEOUT).unwrap();
        assert!(
            !replayed.dirs.contains(&tree.join("a")),
            "the history reports the held file's directory: {:?}",
            replayed.dirs
        );

        let answer = ok(&rescan(&env, &tree, 1, &["--incremental", "--json"]));
        let scan = &answer["scan"];
        assert_eq!(scan["incremental"], true, "{scan}");
        assert_eq!(scan["fallback_reason"], Value::Null);
        let read = scan["rescanned_dirs"].as_u64().unwrap();
        let dirs = scan["dir_count"].as_u64().unwrap();
        assert!(read < dirs / 4, "{read} of {dirs} directories read");
        let merged = scan["id"].as_str().unwrap().to_owned();
        let fresh = save(&env, &tree);
        let differences = index_differences(&index(&env, &merged), &index(&env, &fresh));
        assert!(
            differences.is_empty(),
            "the incremental rescan's index differs from a full scan's:\n{}",
            differences.join("\n")
        );
        // The held file alone: the tree's times lie years before the test
        // clock's scans, and nothing in it is sparse.
        assert_eq!(scan["volatile_count"], 1, "{scan}");
        drop(held);
        drop(detach);
    }

    /// The incremental rescan against the full scan after a directory is
    /// renamed away and back with a file below it grown meanwhile, on the
    /// real history: first within the root (`mv D E`, the append, `mv E
    /// D`), which the history reports as a change to the root's entries
    /// and to `E/sub/deep`, a directory the rescan never finds; then the
    /// root's parent (`mv up up2`, the append, `mv up2 up`), which it
    /// reports above the root alone. The renamed directory is read whole,
    /// and then the whole tree, where a rescan that went by the
    /// directories' other times took `deep` from the saved scan, a file
    /// 8 MiB short.
    #[test]
    #[ignore = "attaches a disk image and replays its FSEvents history; DUSCOPE_TEST_PLATFORM=1"]
    fn p5_core_20_macos_a_directory_renamed_away_and_back_is_read_again() {
        let env = TestEnv::new();
        if !platform_tests() {
            return;
        }
        assert!(
            cfg!(debug_assertions),
            "a release build dates the scans by the real clock, which puts the whole tree in the \
             volatile window: run this test from a debug build (just platform-tests does)"
        );
        let work = fs::canonicalize(env.tmp_dir()).unwrap().join("image");
        let mount = work.join("mnt");
        fs::create_dir_all(&mount).unwrap();
        let image = image(&env, &work, "128m");
        attach(&env, &image, &mount);
        let detach = Detach(&env, mount.clone());
        let tree = mount.join("up/tree");
        fs::create_dir_all(tree.join("D/sub/deep/inner")).unwrap();
        fs::write(tree.join("D/top.txt"), b"top").unwrap();
        append(
            &mut fs::File::create(tree.join("D/sub/deep/file.bin")).unwrap(),
            1,
        );
        // Enough directories that the ones the history reports stay under
        // its 15% bound.
        for i in 0..60 {
            fs::create_dir_all(tree.join(format!("pad/p{i}"))).unwrap();
            fs::write(tree.join(format!("pad/p{i}/x.txt")), i.to_string()).unwrap();
        }
        // `D`, wherever it is while away.
        let grow = |d: &Path| {
            let file = d.join("sub/deep/file.bin");
            append(
                &mut fs::OpenOptions::new().append(true).open(file).unwrap(),
                8,
            );
        };
        // Each sequence's rescan names its parent: the scans saved since
        // are dated later by the test clock.
        let agrees = |parent: &str, hours: i64| {
            let args = ["--scan", parent, "--incremental", "--json"];
            let answer = ok(&rescan(&env, &tree, hours, &args));
            let scan = answer["scan"].clone();
            assert_eq!(scan["incremental"], true, "{scan}");
            let merged = scan["id"].as_str().unwrap().to_owned();
            let fresh = save(&env, &tree);
            let differences = index_differences(&index(&env, &merged), &index(&env, &fresh));
            assert!(
                differences.is_empty(),
                "the incremental rescan's index differs from a full scan's:\n{}",
                differences.join("\n")
            );
            scan
        };

        let (parent, dev) = settled_scan(&env, &image, &mount, &tree);
        fs::rename(tree.join("D"), tree.join("E")).unwrap();
        grow(&tree.join("E"));
        fs::rename(tree.join("E"), tree.join("D")).unwrap();
        let mark = mark_of(&index(&env, &parent), dev);
        wait_for("the root's entries in the history", || {
            let replayed = replay(dev, &mark, &tree, REPLAY_TIMEOUT).unwrap();
            replayed.dirs.contains(&tree)
        });
        let scan = agrees(&parent, 1);
        let read = scan["rescanned_dirs"].as_u64().unwrap();
        let dirs = scan["dir_count"].as_u64().unwrap();
        assert!(read < dirs / 4, "{read} of {dirs} directories read");

        let (parent, dev) = settled_scan(&env, &image, &mount, &tree);
        fs::rename(mount.join("up"), mount.join("up2")).unwrap();
        grow(&mount.join("up2/tree/D"));
        fs::rename(mount.join("up2"), mount.join("up")).unwrap();
        let mark = mark_of(&index(&env, &parent), dev);
        wait_for("the change above the root in the history", || {
            replay(dev, &mark, &tree, REPLAY_TIMEOUT)
                .unwrap()
                .ancestors_changed
        });
        let scan = agrees(&parent, 2);
        assert_eq!(scan["rescanned_dirs"], scan["dir_count"], "{scan}");
        drop(detach);
    }

    /// The incremental rescan against the full scan after a volume is
    /// mounted, since the scan, on a directory two levels below the root
    /// that nothing else changes (`hdiutil attach -mountpoint`): mounting
    /// writes nothing the covering volume's history records, and the
    /// directory's parent, its times unchanged, would be taken from the
    /// saved scan with the directory it covers, the volume left out. Then
    /// the volume is detached, and the rescan of the one that read it finds
    /// the covered directory again. The tree holds 10,101 directories, of
    /// which the post-check reads 1,000 taken from the saved scan, so it
    /// seldom finds the covered one in the rescan's place.
    #[test]
    #[ignore = "attaches two disk images and replays the FSEvents history of one; DUSCOPE_TEST_PLATFORM=1"]
    fn p5_core_20_macos_a_volume_mounted_below_the_root_is_read() {
        let env = TestEnv::new();
        if !platform_tests() {
            return;
        }
        assert!(
            cfg!(debug_assertions),
            "a release build dates the scans by the real clock, which puts the whole tree in the \
             volatile window: run this test from a debug build (just platform-tests does)"
        );
        let work = fs::canonicalize(env.tmp_dir()).unwrap().join("image");
        let mount = work.join("mnt");
        fs::create_dir_all(&mount).unwrap();
        let image = image(&env, &work, "256m");
        attach(&env, &image, &mount);
        let detach = Detach(&env, mount.clone());
        let tree = mount.join("tree");
        for d in 0..100 {
            for s in 0..100 {
                fs::create_dir_all(tree.join(format!("d{d:02}/s{s:02}"))).unwrap();
            }
        }
        for d in [0, 10, 20, 30] {
            fs::write(tree.join(format!("d{d:02}/file.txt")), b"a file").unwrap();
        }
        let covered = tree.join("d10/s10");
        // The volume to mount there, filled at a mount point of its own,
        // outside the tree, before the scan. Attached `-nobrowse`, as the
        // other tests' images are: fseventsd keeps no history of it, and the
        // rescans read it whole wherever they enter it.
        let filling = work.join("filling");
        fs::create_dir_all(&filling).unwrap();
        env.hdiutil(&[
            &"create",
            &"-ov",
            &"-size",
            &"16m",
            &"-type",
            &"SPARSE",
            &"-fs",
            &"APFS",
            &"-volname",
            &"DUSCOPE-INNER",
            &work.join("inner"),
        ]);
        let inner = work.join("inner.sparseimage");
        env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &filling, &inner]);
        {
            let _filled = Detach(&env, filling.clone());
            fs::create_dir_all(filling.join("sub")).unwrap();
            append(
                &mut fs::File::create(filling.join("sub/payload.bin")).unwrap(),
                2,
            );
        }
        let payload = |id: &str| -> i64 {
            index(&env, id)
                .query_row(
                    "SELECT count(*) FROM files WHERE name = CAST('payload.bin' AS BLOB)",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        let agrees = |parent: &str, hours: i64| {
            let args = ["--scan", parent, "--incremental", "--json"];
            let answer = ok(&rescan(&env, &tree, hours, &args));
            let scan = answer["scan"].clone();
            assert_eq!(scan["incremental"], true, "{scan}");
            let merged = scan["id"].as_str().unwrap().to_owned();
            let fresh = save(&env, &tree);
            let differences = index_differences(&index(&env, &merged), &index(&env, &fresh));
            assert!(
                differences.is_empty(),
                "the incremental rescan's index differs from a full scan's:\n{}",
                differences.join("\n")
            );
            (scan, merged)
        };

        let (parent, dev) = settled_scan(&env, &image, &mount, &tree);
        env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &covered, &inner]);
        let detach_inner = Detach(&env, covered.clone());
        assert_ne!(dev_of(&covered), dev);
        let (scan, merged) = agrees(&parent, 1);
        let read = scan["rescanned_dirs"].as_u64().unwrap();
        let dirs = scan["dir_count"].as_u64().unwrap();
        assert!(read < dirs / 4, "{read} of {dirs} directories read");
        assert_eq!(payload(&merged), 1);

        drop(detach_inner);
        wait_for("the image detached", || dev_of(&covered) == dev);
        let (_, unmounted) = agrees(&merged, 2);
        assert_eq!(payload(&unmounted), 0);
        drop(detach);
    }

    /// `-x`: a volume mounted, before the scan, on a directory two levels
    /// below the root, which the scan crosses onto and does not enter, is
    /// detached. Nothing replays the history of a volume the scan did not
    /// enter, and detaching it writes nothing the covering volume's history
    /// records: the rescan finds the directory it covered from the mount
    /// table alone, which no longer lists a mount there. Without that, the
    /// directory's parent, its times unchanged, would be taken from the
    /// saved scan, with the boundary in it, and the file the volume hid
    /// left out; the post-check, which reads 1,000 of the 10,101
    /// directories taken from the saved scan, seldom finds it.
    #[test]
    #[ignore = "attaches two disk images and replays the FSEvents history of one; DUSCOPE_TEST_PLATFORM=1"]
    fn p5_core_20_macos_a_volume_the_scan_did_not_enter_is_read_where_it_was_detached() {
        let env = TestEnv::new();
        if !platform_tests() {
            return;
        }
        assert!(
            cfg!(debug_assertions),
            "a release build dates the scans by the real clock, which puts the whole tree in the \
             volatile window: run this test from a debug build (just platform-tests does)"
        );
        let work = fs::canonicalize(env.tmp_dir()).unwrap().join("image");
        let mount = work.join("mnt");
        fs::create_dir_all(&mount).unwrap();
        let image = image(&env, &work, "256m");
        attach(&env, &image, &mount);
        let detach = Detach(&env, mount.clone());
        let tree = mount.join("tree");
        for d in 0..100 {
            for s in 0..100 {
                fs::create_dir_all(tree.join(format!("d{d:02}/s{s:02}"))).unwrap();
            }
        }
        for d in [0, 10, 20, 30] {
            fs::write(tree.join(format!("d{d:02}/file.txt")), b"a file").unwrap();
        }
        let covered = tree.join("d10/s10");
        fs::write(covered.join("covered.txt"), b"hidden by the mount").unwrap();
        let inner = small_image(&env, &work.join("inner"), "16m", "DUSCOPE-INNER");
        let named = |id: &str, name: &str| -> i64 {
            index(&env, id)
                .query_row(
                    "SELECT count(*) FROM files WHERE name = CAST(?1 AS BLOB)",
                    [name],
                    |row| row.get(0),
                )
                .unwrap()
        };

        // Detached before the image it is attached on, however the test ends.
        let detach_inner = Detach(&env, covered.clone());
        let (parent, dev) =
            settled_scan_with(&env, &image, &mount, &tree, Some((&inner, &covered)));
        assert_eq!(named(&parent, "covered.txt"), 0, "the mount hides it");
        drop(detach_inner);
        wait_for("the image detached", || dev_of(&covered) == dev);
        let args = ["--scan", &parent, "--incremental", "--json"];
        let answer = ok(&rescan(&env, &tree, 1, &args));
        let scan = answer["scan"].clone();
        assert_eq!(scan["incremental"], true, "{scan}");
        let read = scan["rescanned_dirs"].as_u64().unwrap();
        let dirs = scan["dir_count"].as_u64().unwrap();
        assert!(read < dirs / 4, "{read} of {dirs} directories read");
        let merged = scan["id"].as_str().unwrap().to_owned();
        let fresh = save_x(&env, &tree);
        let differences = index_differences(&index(&env, &merged), &index(&env, &fresh));
        assert!(
            differences.is_empty(),
            "the incremental rescan's index differs from a full scan's:\n{}",
            differences.join("\n")
        );
        assert_eq!(named(&merged, "covered.txt"), 1);
        drop(detach);
    }

    /// A volume whose history fseventsd does not keep (an image attached
    /// with `-nobrowse`): the scan records no mark, and the rescan reads
    /// the whole tree, `volume_changed`, or with `--incremental` fails.
    #[test]
    #[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
    fn p5_core_01_macos_a_volume_without_history_is_rescanned_whole() {
        let env = TestEnv::new();
        if !platform_tests() {
            return;
        }
        let work = fs::canonicalize(env.tmp_dir()).unwrap().join("image");
        let mount = work.join("mnt");
        fs::create_dir_all(&mount).unwrap();
        let image = image(&env, &work, "16m");
        env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
        let detach = Detach(&env, mount.clone());
        fs::create_dir_all(mount.join("dir")).unwrap();
        fs::write(mount.join("dir/file"), b"bytes").unwrap();
        let parent = save(&env, &mount);
        let whole = ok(&rescan(&env, &mount, 1, &["--json"]));
        assert_eq!(whole["scan"]["incremental"], false);
        assert_eq!(whole["scan"]["fallback_reason"], "volume_changed");
        assert_eq!(whole["scan"]["parent_scan_id"], parent.as_str());
        let refused = rescan(&env, &mount, 2, &["--incremental", "--json"]);
        assert_eq!(refused.status.code(), Some(2));
        let error: Value = serde_json::from_slice(&refused.stdout).unwrap();
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains("volume_changed"),
            "{error}"
        );
        let _ = run(&env, &["scans", "--json"]);
        drop(detach);
    }
}
