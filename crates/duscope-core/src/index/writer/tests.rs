use std::cell::{Cell, RefCell};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use duscope_walk::{Attrs, CheckedDir, MemProvider, WalkOptions, walk_with};
use rusqlite::types::Value;
use rusqlite::{Connection, ErrorCode};

use super::{
    IndexWriter, ScanMeta, Seams, Step, connect_path, create_empty, index_path, made_private,
    write_between, write_file_with, write_in, write_with,
};
use crate::CoreError;
use crate::arena::Arena;
use crate::index::{SCAN_META_KEYS, ScanId, reader};
use crate::query::{ArenaView, TreeView};
use crate::rollup::{RollUp, roll_up};

/// A small tree: files and a symbolic link at the root, a directory with
/// files and a subdirectory, an unreadable directory, and an entry its
/// directory lists but cannot read (EACCES: ENOENT would be a vanished entry).
fn scanned() -> (Arena, RollUp) {
    let mut tree = MemProvider::new("/t");
    tree.file("z.txt", 3)
        .file("a.tar.gz", 5000)
        .symlink("link", 7)
        .dir("src")
        .file("src/main.rs", 1200)
        .file("src/lib.rs", 800)
        .dir("src/deep")
        .file("src/deep/data.bin", 70_000)
        .dir("closed")
        .unreadable("closed", 13)
        .file("gone", 1)
        .unstatable("gone", 13);
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, Path::new("/t"), &WalkOptions::default(), |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

fn meta(id: &str) -> ScanMeta {
    ScanMeta {
        scan_id: ScanId::new(id.as_bytes(), 1, [0; 8]),
        root: b"/t".to_vec(),
        root_as_given: b"t".to_vec(),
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
        error_count: 2,
        vanished_count: 0,
        excluded_count: 0,
        clones_unavailable: false,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.0.0".to_owned(),
    }
}

fn written(dir: &Path) -> (Arena, RollUp, PathBuf) {
    let (arena, rollup) = scanned();
    let meta = meta("a");
    let id = IndexWriter::write(&arena, &rollup, &meta, dir).unwrap();
    assert_eq!(id, meta.scan_id);
    let path = index_path(dir, &id);
    (arena, rollup, path)
}

fn count(db: &Connection, sql: &str) -> i64 {
    db.query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn p2_idx_02_the_index_holds_every_entry_in_preorder() {
    let env = duscope_testkit::TestEnv::new();
    let (arena, rollup, path) = written(&env.index_dir());
    let db = Connection::open(&path).unwrap();
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/t"));
    let n = i64::from(view.len());
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM dirs") + count(&db, "SELECT COUNT(*) FROM files"),
        n
    );
    // One id space, 0 .. n - 1, split between the two tables.
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM (SELECT id FROM dirs UNION SELECT id FROM files)"
        ),
        n
    );
    assert_eq!(
        count(
            &db,
            "SELECT MAX(id) FROM (SELECT id FROM dirs UNION SELECT id FROM files)"
        ),
        n - 1
    );
    // The root: id 0, no parent, the root's path as its name, the scan's totals.
    let (parent, name, cum, last): (Option<i64>, Vec<u8>, i64, i64) = db
        .query_row(
            "SELECT parent_id, name, cum_allocated, last_id FROM dirs WHERE id = 0",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    let root = view.node(0);
    assert_eq!(parent, None);
    assert_eq!(name, b"/t");
    assert_eq!(cum, i64::try_from(root.allocated).unwrap());
    assert_eq!(last, n - 1);
    // Every row against the view: parents, names, sizes, ranges.
    for id in 0..view.len() {
        let node = view.node(id);
        let table = if node.kind == duscope_walk::Kind::Dir {
            "dirs"
        } else {
            "files"
        };
        let (row_parent, row_name): (Option<i64>, Vec<u8>) = db
            .query_row(
                &format!("SELECT parent_id, name FROM {table} WHERE id = ?1"),
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        if id != 0 {
            assert_eq!(row_parent, Some(i64::from(node.parent)), "{id}");
            assert_eq!(row_name, &*view.name(id), "{id}");
        }
        if table == "dirs" {
            let (files_end, last_id, cum): (u32, u32, i64) = db
                .query_row(
                    "SELECT files_end, last_id, cum_apparent FROM dirs WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert_eq!((files_end, last_id), (node.files_end, node.last_id), "{id}");
            assert_eq!(cum, i64::try_from(node.apparent).unwrap(), "{id}");
        }
    }
    // The unreadable directory and the entry that could not be read.
    assert_eq!(
        count(
            &db,
            "SELECT errors FROM dirs WHERE name = CAST('closed' AS BLOB)"
        ),
        13
    );
    assert_eq!(
        count(
            &db,
            "SELECT errno FROM scan_errors WHERE name = CAST('gone' AS BLOB)"
        ),
        13
    );
    assert_eq!(
        count(&db, "SELECT COUNT(*) FROM files WHERE kind = 'symlink'"),
        1
    );
    // Extensions as by-type reads them.
    assert_eq!(
        count(&db, "SELECT n FROM type_stats WHERE ext = 'tar.gz'"),
        1
    );
    assert_eq!(count(&db, "SELECT n FROM type_stats WHERE ext = 'rs'"), 2);
    assert_eq!(
        count(&db, "SELECT SUM(n) FROM type_stats"),
        count(&db, "SELECT COUNT(*) FROM files")
    );
}

#[test]
fn p2_idx_02_scan_meta_has_every_key() {
    let env = duscope_testkit::TestEnv::new();
    let (_, rollup, path) = written(&env.index_dir());
    let db = Connection::open(&path).unwrap();
    let mut keys: Vec<String> = db
        .prepare("SELECT key FROM scan_meta")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    keys.sort();
    let mut expected: Vec<String> = SCAN_META_KEYS.iter().map(|k| (*k).to_owned()).collect();
    expected.sort();
    assert_eq!(keys, expected);
    let value = |key: &str| -> Value {
        db.query_row("SELECT value FROM scan_meta WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .unwrap()
    };
    assert_eq!(value("index_version"), Value::Text("3.0".to_owned()));
    assert_eq!(value("root"), Value::Blob(b"/t".to_vec()));
    assert_eq!(
        value("n_entries"),
        Value::Integer(i64::try_from(rollup.len()).unwrap())
    );
    assert_eq!(value("parent_scan_id"), Value::Null);
    assert_eq!(value("attrs"), Value::Text("basic".to_owned()));
    assert_eq!(value("sibling_order"), Value::Text("bytewise".to_owned()));
}

#[test]
fn p2_idx_02_the_file_is_0600_in_a_0700_directory_and_nothing_else_is_left() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("fresh");
    let (_, _, path) = written(&dir);
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&dir.join("scans")), 0o700);
    let names: Vec<String> = fs::read_dir(dir.join("scans"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, [path.file_name().unwrap().to_str().unwrap()]);
}

#[test]
fn p2_idx_02_a_failed_write_leaves_no_file() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir();
    let scans = dir.join("scans");
    fs::create_dir_all(&scans).unwrap();
    let (arena, rollup) = scanned();
    let meta = meta("b");
    // The final name is taken by a directory: the rename fails.
    fs::create_dir(index_path(&dir, &meta.scan_id)).unwrap();
    let error = IndexWriter::write(&arena, &rollup, &meta, &dir).unwrap_err();
    assert!(
        error.to_string().starts_with("cannot write the index "),
        "{error}"
    );
    let left: Vec<String> = fs::read_dir(&scans)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(
        left,
        [format!("{}.db", meta.scan_id)],
        "the temporary file is gone"
    );
}

/// What a build fails with when `SQLite` cannot write its temporary file:
/// `SQLITE_FULL`.
fn disk_full() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
        Some("database or disk is full".to_owned()),
    )
}

/// `temp_store` as it reads inside a build: 1 is `FILE`, 2 is `MEMORY`.
fn temp_store(db: &Connection) -> i64 {
    db.pragma_query_value(None, "temp_store", |row| row.get(0))
        .unwrap()
}

#[test]
fn p2_idx_07_the_sort_spills_to_a_file_under_sqlites_default_cache() {
    let env = duscope_testkit::TestEnv::new();
    let tmp = env.tmp_dir().join("pragmas.db");
    let (arena, rollup) = scanned();
    let seen = RefCell::new(None);
    let create = |db: &Connection, ddl: &str| {
        let cache: i64 = db
            .pragma_query_value(None, "cache_size", |row| row.get(0))
            .unwrap();
        *seen.borrow_mut() = Some((temp_store(db), cache));
        db.execute_batch(ddl)
    };
    write_file_with(&arena, &rollup, &meta("pragmas"), &tmp, &create).unwrap();
    assert_eq!(
        seen.into_inner(),
        Some((1, -2000)),
        "temp_store = FILE and SQLite's own default cache of about 2 MB"
    );
}

#[test]
fn p2_idx_07_a_sort_file_that_fails_builds_the_file_again_in_memory() {
    let env = duscope_testkit::TestEnv::new();
    let tmp = env.tmp_dir().join("retry.db");
    let (arena, rollup) = scanned();
    let tries = RefCell::new(Vec::new());
    let create = |db: &Connection, ddl: &str| {
        tries.borrow_mut().push(temp_store(db));
        if tries.borrow().len() == 1 {
            return Err(disk_full());
        }
        db.execute_batch(ddl)
    };
    write_file_with(&arena, &rollup, &meta("retry"), &tmp, &create).unwrap();
    assert_eq!(*tries.borrow(), [1, 2], "once on a file, once in memory");
    // The second build started over: every row is there once, and the
    // indexes, whatever the first one left behind.
    let db = Connection::open(&tmp).unwrap();
    let dirs = count(&db, "SELECT count(*) FROM dirs");
    let files = count(&db, "SELECT count(*) FROM files");
    assert_eq!(usize::try_from(dirs + files).unwrap(), rollup.len());
    let indexes = "SELECT count(*) FROM sqlite_schema WHERE type = 'index' AND sql IS NOT NULL";
    assert_eq!(count(&db, indexes), 6);
    let ok: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
}

#[test]
fn p2_idx_07_a_second_failure_is_reported_after_one_retry() {
    let env = duscope_testkit::TestEnv::new();
    let tmp = env.tmp_dir().join("twice.db");
    let (arena, rollup) = scanned();
    let tries = Cell::new(0);
    let create = |_: &Connection, _: &str| {
        tries.set(tries.get() + 1);
        Err(disk_full())
    };
    let error = write_file_with(&arena, &rollup, &meta("twice"), &tmp, &create).unwrap_err();
    assert_eq!(tries.get(), 2, "one retry");
    assert!(error.contains("full"), "{error}");
}

#[test]
fn p2_idx_07_a_failure_the_sort_file_cannot_cause_is_not_retried() {
    let env = duscope_testkit::TestEnv::new();
    let tmp = env.tmp_dir().join("other.db");
    let (arena, rollup) = scanned();
    let tries = Cell::new(0);
    let create = |_: &Connection, _: &str| {
        tries.set(tries.get() + 1);
        Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOMEM),
            None,
        ))
    };
    write_file_with(&arena, &rollup, &meta("other"), &tmp, &create).unwrap_err();
    assert_eq!(tries.get(), 1, "only the temporary file's failures retry");
}

#[test]
fn p2_idx_02_scan_ids_are_twelve_hex_digits() {
    let a = ScanId::new(b"/home/me", 1_700_000_000_000_000_000, [1; 8]);
    let b = ScanId::new(b"/home/me", 1_700_000_000_000_000_000, [2; 8]);
    let c = ScanId::new(b"/home/me", 1_700_000_000_000_000_001, [1; 8]);
    for id in [&a, &b, &c] {
        assert_eq!(id.as_str().len(), 12);
        assert!(
            id.as_str()
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
    }
    assert_ne!(a, b, "the random bytes salt the id");
    assert_ne!(a, c);
    assert_eq!(
        a,
        ScanId::new(b"/home/me", 1_700_000_000_000_000_000, [1; 8])
    );
    assert_ne!(
        crate::index::random_bytes().unwrap(),
        crate::index::random_bytes().unwrap()
    );
}

#[test]
fn p5_walk_01_scan_volumes_keep_each_volumes_fsevents_mark() {
    let env = duscope_testkit::TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("a", 1);
    let mark = duscope_walk::FsEventsMark {
        uuid: "8332A5A0-3024-4BB2-AB99-D8AB8FC0AECC".to_owned(),
        event_id: 2_694_539_488,
        os_build: "25G332".to_owned(),
    };
    let marked = (
        Some(mark.uuid.clone()),
        Some(2_694_539_488),
        Some(mark.os_build.clone()),
    );
    for (name, fsevents, columns) in [
        ("marked", Some(mark), marked),
        ("unmarked", None, (None, None, None)),
    ] {
        let mut arena = Arena::new(Attrs::Basic);
        walk_with(&tree, Path::new("/t"), &WalkOptions::default(), |event| {
            let event = match event {
                duscope_walk::ScanEvent::Volume(mut volume) => {
                    volume.fsevents = fsevents.clone();
                    duscope_walk::ScanEvent::Volume(volume)
                }
                event => event,
            };
            arena.push(event).unwrap();
        })
        .unwrap();
        let rollup = roll_up(&mut arena);
        let id = IndexWriter::write(&arena, &rollup, &meta(name), &env.index_dir()).unwrap();
        let db = Connection::open(index_path(&env.index_dir(), &id)).unwrap();
        let row: (Option<String>, Option<i64>, Option<String>) = db
            .query_row(
                "SELECT fsevents_uuid, fsevents_event_id, os_build FROM scan_volumes",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(row, columns, "{name}");
    }
}

/// A tree of `files` files in one directory: rows enough that each of
/// `files`' statements, the inserts and the index over it, runs past
/// [`super::PROGRESS_OPS`] steps.
fn wide(files: usize) -> (Arena, RollUp) {
    let mut tree = MemProvider::new("/t");
    tree.dir("d");
    for n in 0..files {
        tree.file(format!("d/f{n}"), 4096);
    }
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, Path::new("/t"), &WalkOptions::default(), |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

/// The names under `dir/scans`, none when it does not exist.
fn left(dir: &Path) -> Vec<String> {
    fs::read_dir(dir.join("scans"))
        .map(|entries| {
            entries
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn p5_core_07_a_write_stopped_before_it_starts_leaves_nothing() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir();
    let (arena, rollup) = scanned();
    let stop = Arc::new(AtomicBool::new(true));
    let error =
        IndexWriter::write_until(&arena, &rollup, &meta("before"), &dir, &stop).unwrap_err();
    assert!(matches!(error, CoreError::IndexWriteStopped), "{error:?}");
    assert_eq!(left(&dir), Vec::<String>::new());
}

/// Stopped while the indexes are built, after the rows: the next statement
/// past [`super::PROGRESS_OPS`] steps is interrupted by the progress
/// handler, not run to its end, and the temporary file goes.
#[test]
fn p5_core_07_a_write_stopped_under_way_interrupts_its_statement_and_leaves_nothing() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir();
    let (arena, rollup) = wide(2_000);
    let stop = Arc::new(AtomicBool::new(false));
    let seen = RefCell::new(None);
    let create = |db: &Connection, ddl: &str| {
        // The rows are in, under the name the write will rename.
        let mut names = left(&dir);
        names.sort();
        *seen.borrow_mut() = Some(names);
        stop.store(true, Ordering::Relaxed);
        let built = db.execute_batch(ddl);
        let code = built
            .as_ref()
            .err()
            .and_then(rusqlite::Error::sqlite_error_code);
        assert_eq!(code, Some(ErrorCode::OperationInterrupted), "{built:?}");
        built
    };
    let meta = meta("under-way");
    let error = write_in(&arena, &rollup, &meta, &dir, &stop, &create).unwrap_err();
    assert!(matches!(error, CoreError::IndexWriteStopped), "{error:?}");
    let pid = std::process::id();
    assert_eq!(
        seen.into_inner(),
        Some(vec![
            format!("{}.db.tmp-{pid}", meta.scan_id),
            format!("{}.db.tmp-{pid}.lock", meta.scan_id)
        ])
    );
    assert_eq!(left(&dir), Vec::<String>::new(), "no .db, no .db.tmp-*");
}

/// Stopped once the last statement has run: the look before the rename
/// finds it, and the finished file is not given its name.
#[test]
fn p5_core_07_a_write_stopped_after_its_last_statement_is_not_renamed() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir();
    let (arena, rollup) = scanned();
    let stop = Arc::new(AtomicBool::new(false));
    let create = |db: &Connection, ddl: &str| {
        db.execute_batch(ddl)?;
        stop.store(true, Ordering::Relaxed);
        Ok(())
    };
    let error = write_in(&arena, &rollup, &meta("last"), &dir, &stop, &create).unwrap_err();
    assert!(matches!(error, CoreError::IndexWriteStopped), "{error:?}");
    assert_eq!(left(&dir), Vec::<String>::new());
}

/// A sort file that fails while the write is stopped does not start the
/// build again in memory.
#[test]
fn p5_core_07_a_stopped_write_is_not_built_again() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir();
    let (arena, rollup) = scanned();
    let stop = Arc::new(AtomicBool::new(false));
    let tries = Cell::new(0);
    let create = |_: &Connection, _: &str| {
        tries.set(tries.get() + 1);
        stop.store(true, Ordering::Relaxed);
        Err(disk_full())
    };
    let error = write_in(&arena, &rollup, &meta("again"), &dir, &stop, &create).unwrap_err();
    assert!(matches!(error, CoreError::IndexWriteStopped), "{error:?}");
    assert_eq!(tries.get(), 1, "no second build");
    assert_eq!(left(&dir), Vec::<String>::new());
}

/// A flag never set changes nothing: the file is written whole, under its
/// name, as `write` writes it.
#[test]
fn p5_core_07_a_write_never_stopped_is_whole() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir();
    let (arena, rollup) = wide(2_000);
    let stop = Arc::new(AtomicBool::new(false));
    let meta = meta("whole");
    let id = IndexWriter::write_until(&arena, &rollup, &meta, &dir, &stop).unwrap();
    assert_eq!(left(&dir), [format!("{id}.db")]);
    let db = Connection::open(index_path(&dir, &id)).unwrap();
    assert_eq!(count(&db, "SELECT COUNT(*) FROM files"), 2_000);
    let ok: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(ok, "ok");
}

/// `EACCES`, with which a Linux CIFS (SMB) mount refuses a lock another
/// holds: 13 on Linux and on macOS.
fn refused() -> Result<(), fs::TryLockError> {
    Err(fs::TryLockError::Error(std::io::Error::from_raw_os_error(
        13,
    )))
}

/// A lock refused with `EACCES` is one another holds, for a sweep's look
/// and for a save alike (`tried`): the save tries for it again as it does
/// for one refused with `EWOULDBLOCK`, and takes it once it is free, or
/// finds it held after its tries. Any other error says neither.
#[test]
fn p5_mcp_05_a_lock_refused_with_eacces_is_held_by_another_and_tried_again() {
    use super::{HOLD_TRIES, Tried, lock, tried};
    assert!(matches!(tried(refused()), Tried::Held));
    assert!(matches!(
        tried(Err(fs::TryLockError::WouldBlock)),
        Tried::Held
    ));
    assert!(matches!(tried(Ok(())), Tried::Taken));
    assert!(matches!(
        tried(Err(fs::TryLockError::Error(std::io::Error::from(
            std::io::ErrorKind::Unsupported
        )))),
        Tried::Failed(_)
    ));
    let env = duscope_testkit::TestEnv::new();
    let path = env.tmp_dir().join("lock");
    let file = fs::File::create(&path).unwrap();
    let mut tries = 0;
    let found = lock(&file, |_| {
        tries += 1;
        if tries < 5 { refused() } else { Ok(()) }
    });
    assert!(matches!(found, Tried::Taken), "{found:?}");
    assert_eq!(tries, 5);
    let mut tries = 0;
    let found = lock(&file, |_| {
        tries += 1;
        refused()
    });
    assert!(matches!(found, Tried::Held), "{found:?}");
    assert_eq!(tries, HOLD_TRIES);
}

/// The writer sets the page size the reader holds a file to, 4 KiB, rather
/// than take `SQLite`'s default, which a build may set lower
/// (`SQLITE_DEFAULT_PAGE_SIZE`), and the reader would then refuse every
/// scan it saved (P5-SEC-11). The bundled
/// `SQLite`'s default is 4 KiB too, so on this build the test pins what the
/// reader needs rather than tell the pragma from the default.
#[test]
fn p5_sec_11_the_writer_sets_the_page_size_the_reader_needs() {
    let env = duscope_testkit::TestEnv::new();
    let tmp = env.tmp_dir().join("pages.db");
    let (arena, rollup) = scanned();
    let seen = Cell::new(0);
    let create = |db: &Connection, ddl: &str| {
        seen.set(
            db.pragma_query_value(None, "page_size", |row| row.get(0))
                .unwrap(),
        );
        db.execute_batch(ddl)
    };
    write_file_with(&arena, &rollup, &meta("pages"), &tmp, &create).unwrap();
    assert_eq!(seen.get(), 4096, "as the indexes are built");
    let db = Connection::open(&tmp).unwrap();
    let size: i64 = db
        .pragma_query_value(None, "page_size", |row| row.get(0))
        .unwrap();
    assert_eq!(size, 4096, "in the file saved");
}

/// Another program's `SQLite` database at `path`: a table of notes, and its
/// bytes.
fn another_database(path: &Path) -> Vec<u8> {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let db = Connection::open(path).unwrap();
    db.execute_batch("CREATE TABLE notes(x); INSERT INTO notes VALUES ('theirs');")
        .unwrap();
    drop(db);
    fs::read(path).unwrap()
}

/// A save of the small tree under the index directory `dir`, `between` run
/// once its temporary file is created and before `SQLite` opens it, and the
/// message it fails with, which must be a failed save's.
fn refused_save(dir: &Path, id: &str, between: &dyn Fn(&Path)) -> String {
    let (arena, rollup) = scanned();
    let create = |db: &Connection, ddl: &str| db.execute_batch(ddl);
    let saved = write_between(
        &arena,
        &rollup,
        &meta(id),
        dir,
        &Arc::default(),
        &create,
        &|step, tmp| {
            if step == Step::Created {
                between(tmp);
            }
        },
    );
    match saved {
        Err(CoreError::IndexWrite { message, .. }) => message,
        other => panic!("{other:?}"),
    }
}

/// P5-SEC-11: `SQLite` opens the temporary file duscope
/// created and nothing else. Someone who can write in `scans` puts, between
/// duscope's create and `SQLite`'s open, a link at the file's name (to a
/// file that does not exist, or to another program's database), or removes
/// the file, or swaps `scans` itself for a link to a directory holding a
/// database of the file's name. Each save fails as a failed save does
/// (`index_write_failed`), nothing is made or changed where a link leads,
/// no file is made at the path, and duscope removes its own file, and no
/// other, from the `scans` it created it in.
/// Before, `SQLite` opened the path with its defaults, `CREATE` and
/// links followed: it made the scan where the link led, mode 0644, or added
/// its tables to the other database.
#[test]
fn p5_sec_11_a_save_never_writes_through_a_link_put_at_its_temporary_file() {
    let env = duscope_testkit::TestEnv::new();
    let pid = std::process::id();
    let tmp_of = |id: &str| format!("{}.db.tmp-{pid}", meta(id).scan_id);

    // A link to a file that does not exist, outside the index directory.
    let dir = env.index_dir().join("to-none");
    let none = env.tmp_dir().join("elsewhere/none.db");
    fs::create_dir_all(none.parent().unwrap()).unwrap();
    let message = refused_save(&dir, "to-none", &|tmp| {
        fs::remove_file(tmp).unwrap();
        std::os::unix::fs::symlink(&none, tmp).unwrap();
    });
    assert!(message.contains("a symbolic link"), "{message}");
    assert!(!none.exists(), "made through the link");
    // The link is another's, left; duscope's own file lost its name to it.
    assert_eq!(left(&dir), [tmp_of("to-none")]);
    assert!(
        fs::symlink_metadata(dir.join("scans").join(tmp_of("to-none")))
            .unwrap()
            .is_symlink()
    );

    // A link to another program's database.
    let dir = env.index_dir().join("to-theirs");
    let theirs = env.tmp_dir().join("elsewhere/theirs.db");
    let before = another_database(&theirs);
    let message = refused_save(&dir, "to-theirs", &|tmp| {
        fs::remove_file(tmp).unwrap();
        std::os::unix::fs::symlink(&theirs, tmp).unwrap();
    });
    assert!(message.contains("a symbolic link"), "{message}");
    assert_eq!(
        fs::read(&theirs).unwrap(),
        before,
        "written through the link"
    );

    // The file removed: SQLite makes none in its place.
    let dir = env.index_dir().join("removed");
    refused_save(&dir, "removed", &|tmp| fs::remove_file(tmp).unwrap());
    assert_eq!(
        left(&dir),
        Vec::<String>::new(),
        "a file was made at the path"
    );

    // `scans` swapped for a link to a directory holding a database of the
    // temporary file's name.
    let dir = env.index_dir().join("scans-swapped");
    let other = env.tmp_dir().join("other-scans");
    let planted = other.join(tmp_of("scans-swapped"));
    let before = another_database(&planted);
    let message = refused_save(&dir, "scans-swapped", &|_| {
        fs::rename(dir.join("scans"), dir.join("scans.real")).unwrap();
        std::os::unix::fs::symlink(&other, dir.join("scans")).unwrap();
    });
    assert!(message.contains("a symbolic link"), "{message}");
    assert_eq!(
        fs::read(&planted).unwrap(),
        before,
        "written through the link"
    );
    // duscope's own file was created in the real `scans`, opened once, and
    // is removed from it through that descriptor, wherever it was moved.
    assert_eq!(
        fs::read_dir(dir.join("scans.real")).unwrap().count(),
        0,
        "the temporary file was left"
    );
}

/// P5-SEC-11: an index directory that is itself a symbolic link
/// to a real one (`--index-dir` given one, a cache directory behind one,
/// `/tmp` on macOS) still saves: `SQLite` is handed the temporary file under
/// the directory made canonical, so the link is no component of it. The
/// scan lands in the real directory, 0600.
#[test]
fn p5_sec_11_a_save_into_an_index_directory_reached_through_a_link_is_whole() {
    let env = duscope_testkit::TestEnv::new();
    let real = env.tmp_dir().join("real-index");
    fs::create_dir_all(&real).unwrap();
    let linked = env.tmp_dir().join("linked-index");
    std::os::unix::fs::symlink(&real, &linked).unwrap();
    let (arena, rollup) = scanned();
    let id = IndexWriter::write(&arena, &rollup, &meta("linked"), &linked).unwrap();
    assert_eq!(left(&real), [format!("{id}.db")]);
    let file = index_path(&real, &id);
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let db = Connection::open(&file).unwrap();
    assert_eq!(
        usize::try_from(
            count(&db, "SELECT count(*) FROM dirs") + count(&db, "SELECT count(*) FROM files")
        )
        .unwrap(),
        rollup.len()
    );
}

/// P5-SEC-11: a regular file of another's renamed over the
/// temporary file between duscope's create and `SQLite`'s open, empty as
/// duscope's own is, is never saved, nor written: before the rename
/// the save finds that the name no longer holds the file it created, and
/// fails `index_write_failed`, with no `<id>.db` made and the other's file
/// left where it was put.
#[test]
fn p5_sec_11_a_file_put_at_the_temporary_files_name_is_never_saved() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("theirs");
    let theirs = env.tmp_dir().join("theirs");
    fs::write(&theirs, b"").unwrap();
    let message = refused_save(&dir, "file", &|tmp| fs::rename(&theirs, tmp).unwrap());
    assert!(
        message.contains("was replaced while the scan was written"),
        "{message}"
    );
    let pid = std::process::id();
    assert_eq!(
        left(&dir),
        [format!("{}.db.tmp-{pid}", meta("file").scan_id)]
    );
    let put = dir
        .join("scans")
        .join(format!("{}.db.tmp-{pid}", meta("file").scan_id));
    assert_eq!(fs::metadata(&put).unwrap().len(), 0, "written into it");
}

/// P5-SEC-11: the save writes the file it made and no other. What
/// is put at the temporary file's name between duscope's create and
/// `SQLite`'s open, another program's database or a hard link to one outside
/// the index directory, keeps every byte, and the save fails.
#[test]
fn p5_sec_11_a_save_writes_only_the_file_it_made() {
    let env = duscope_testkit::TestEnv::new();
    for id in ["other-file", "hard-link"] {
        let dir = env.index_dir().join(id);
        let theirs = env.tmp_dir().join(id).join("theirs.db");
        let before = another_database(&theirs);
        let message = refused_save(&dir, id, &|tmp| {
            if id == "hard-link" {
                fs::remove_file(tmp).unwrap();
                fs::hard_link(&theirs, tmp).unwrap();
            } else {
                fs::rename(&theirs, tmp).unwrap();
            }
        });
        assert!(
            message.contains("was replaced while the scan was written"),
            "{id}: {message}"
        );
        let name = format!("{}.db.tmp-{}", meta(id).scan_id, std::process::id());
        let now = fs::read(dir.join("scans").join(&name)).unwrap();
        assert_eq!(left(&dir), [name], "{id}");
        assert!(now == before, "{id}: written");
    }
}

/// P5-SEC-11: a FIFO put at the temporary file's name between
/// duscope's create and `SQLite`'s open never holds the save, which fails:
/// on macOS `SQLite` opens the file duscope made, and elsewhere its open of
/// the path is given up at the reader's deadline. The save runs on a thread
/// of its own, so a wait fails the test.
#[test]
fn p5_sec_11_a_fifo_at_the_temporary_files_name_never_holds_the_save() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("fifo-at-tmp");
    let fifo = env.tmp_dir().join("fifo");
    let made = env.command("mkfifo").arg(&fifo).status().unwrap();
    assert!(made.success(), "mkfifo {}", fifo.display());
    fs::set_permissions(&fifo, fs::Permissions::from_mode(0o400)).unwrap();
    let (done, saved) = mpsc::channel();
    std::thread::spawn(move || {
        let refused = refused_save(&dir, "fifo-tmp", &|tmp| fs::rename(&fifo, tmp).unwrap());
        done.send(refused).unwrap();
    });
    saved
        .recv_timeout(Duration::from_secs(30))
        .expect("the save never ended, or did not fail");
}

/// P5-SEC-11: `SQLite` never looks beside the temporary file for a
/// journal where the platform names the file duscope made (macOS): a file at
/// the journal's name is left as it is, where an open by path removes it.
#[test]
fn p5_sec_11_a_save_leaves_a_file_at_its_journals_name() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("journal");
    let (arena, rollup) = scanned();
    let create = |db: &Connection, ddl: &str| db.execute_batch(ddl);
    let beside = std::cell::RefCell::new(PathBuf::new());
    let put = |step: Step, tmp: &Path| {
        if step == Step::Created {
            *beside.borrow_mut() = PathBuf::from(format!("{}-journal", tmp.display()));
            fs::write(&*beside.borrow(), b"notes").unwrap();
        }
    };
    let meta = meta("journal");
    let saved = write_between(&arena, &rollup, &meta, &dir, &Arc::default(), &create, &put);
    assert!(index_path(&dir, &saved.unwrap()).is_file());
    let named = duscope_walk::descriptor_path(&fs::File::open(env.tmp_dir()).unwrap());
    if !matches!(named, Ok(None)) {
        assert_eq!(fs::read(&*beside.borrow()).unwrap(), b"notes");
    }
}

/// P5-SEC-11: where the platform does not name the file duscope
/// made (Linux), `SQLite` opens its path. A link there is not followed,
/// another program's database is not written, and a FIFO holds the open to
/// the deadline alone. Run on every platform, so macOS tests it too.
#[test]
fn p5_sec_11_an_open_by_path_writes_only_the_file_made() {
    static PARKED: reader::Parked = reader::Parked::new(1);
    let env = duscope_testkit::TestEnv::new();
    let scans = fs::canonicalize(env.tmp_dir()).unwrap().join("scans");
    fs::create_dir_all(&scans).unwrap();
    let folder = CheckedDir::open(&scans).unwrap();
    let made_at = |name: &str| (scans.join(name), create_empty(&folder, name).unwrap());
    // The cases that answer get the deadline a save has; the FIFO alone
    // waits out a short one.
    let answers = Duration::from_secs(10);

    let (tmp, made) = made_at("honest");
    let db = connect_path(&tmp, &made, "FILE", answers, &PARKED).unwrap();
    // It looked for a journal as it was set up, and does not look again: it
    // would remove a file there, the database being empty.
    let journal = scans.join("honest-journal");
    fs::write(&journal, b"notes").unwrap();
    db.execute_batch("CREATE TABLE t(x)").unwrap();
    assert!(made.metadata().unwrap().len() > 0);
    assert_eq!(fs::read(&journal).unwrap(), b"notes");

    let theirs = env.tmp_dir().join("theirs.db");
    let before = another_database(&theirs);
    let (tmp, made) = made_at("link");
    fs::remove_file(&tmp).unwrap();
    std::os::unix::fs::symlink(&theirs, &tmp).unwrap();
    let refused = connect_path(&tmp, &made, "FILE", answers, &PARKED).unwrap_err();
    assert!(
        refused.contains("a symbolic link, not followed"),
        "{refused}"
    );

    let (tmp, made) = made_at("gone");
    fs::remove_file(&tmp).unwrap();
    connect_path(&tmp, &made, "FILE", answers, &PARKED).unwrap_err();
    assert!(!tmp.exists(), "made again");

    let (tmp, made) = made_at("file");
    fs::rename(&theirs, &tmp).unwrap();
    let refused = connect_path(&tmp, &made, "FILE", answers, &PARKED).unwrap_err();
    assert!(refused.contains("was replaced"), "{refused}");
    assert!(fs::read(&tmp).unwrap() == before, "written");

    let (tmp, made) = made_at("fifo");
    fs::remove_file(&tmp).unwrap();
    let fifo = env.command("mkfifo").arg(&tmp).status().unwrap();
    assert!(fifo.success(), "mkfifo {}", tmp.display());
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o400)).unwrap();
    let (done, refused) = mpsc::channel();
    let at = tmp.clone();
    std::thread::spawn(move || {
        let soon = Duration::from_millis(300);
        done.send(connect_path(&at, &made, "FILE", soon, &PARKED).err())
            .unwrap();
    });
    let refused = refused.recv_timeout(Duration::from_secs(30));
    refused.expect("the open never ended").expect("it opened");
}

/// P5-SEC-11: where `SQLite` opens the path
/// (Linux), its setup ([`super::ready`]) is the first read of the file it
/// opened, which looks for a journal beside it; in a file with pages, a FIFO
/// at the journal's name holds that look until a writer comes. It is given
/// up at the deadline, as the open is. The state is made without a race:
/// the file made holds pages. Run on every platform, on a thread of its own,
/// so a wait fails the test.
#[test]
fn p5_sec_11_a_fifo_at_the_journal_holds_the_setup_to_the_deadline_alone() {
    static PARKED: reader::Parked = reader::Parked::new(1);
    let env = duscope_testkit::TestEnv::new();
    let scans = fs::canonicalize(env.tmp_dir()).unwrap().join("scans");
    fs::create_dir_all(&scans).unwrap();
    let folder = CheckedDir::open(&scans).unwrap();
    let tmp = scans.join("pages");
    let made = create_empty(&folder, "pages").unwrap();
    Connection::open(&tmp)
        .unwrap()
        .execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")
        .unwrap();
    let journal = scans.join("pages-journal");
    let fifo = env.command("mkfifo").arg(&journal).status().unwrap();
    assert!(fifo.success(), "mkfifo {}", journal.display());
    let (done, refused) = mpsc::channel();
    let at = tmp.clone();
    std::thread::spawn(move || {
        let soon = Duration::from_millis(300);
        done.send(connect_path(&at, &made, "FILE", soon, &PARKED).err())
            .unwrap();
    });
    let refused = refused.recv_timeout(Duration::from_secs(30));
    // A writer and reader at once, which never waits: the look it held ends.
    drop(fs::OpenOptions::new().read(true).write(true).open(&journal));
    let refused = refused
        .expect("the setup never ended")
        .expect("it was set up");
    assert!(refused.contains("in time"), "{refused}");
}

/// A save of the small tree under `dir`, `last` run with the temporary
/// file's path once its indexes are built, `SQLite` still holding it open,
/// and the message the save fails with.
fn refused_at_the_look(dir: &Path, id: &str, last: &dyn Fn(&Path)) -> String {
    let (arena, rollup) = scanned();
    let meta = meta(id);
    let name = format!("{}.db.tmp-{}", meta.scan_id, std::process::id());
    let create = |db: &Connection, ddl: &str| {
        db.execute_batch(ddl)?;
        last(&dir.join("scans").join(&name));
        Ok(())
    };
    let saved = write_in(&arena, &rollup, &meta, dir, &Arc::default(), &create);
    assert!(!index_path(dir, &meta.scan_id).exists(), "{id}: saved");
    match saved {
        Err(CoreError::IndexWrite { message, .. }) => message,
        other => panic!("{other:?}"),
    }
}

/// P5-SEC-11: the save's look at the temporary file's name before
/// the rename. A file with something in it, put at the name once `SQLite`
/// has the scan's own file open, is not saved in the scan's place, though
/// the scan is whole in the file duscope made.
#[test]
fn p5_sec_11_another_file_at_the_name_before_the_rename_is_not_saved() {
    let env = duscope_testkit::TestEnv::new();
    let theirs = env.tmp_dir().join("theirs");
    fs::write(&theirs, b"theirs").unwrap();
    let dir = env.index_dir().join("name");
    let message = refused_at_the_look(&dir, "name", &|tmp| fs::rename(&theirs, tmp).unwrap());
    assert!(
        message.contains("was replaced while the scan was written"),
        "{message}"
    );
}

/// P5-SEC-11: the save's look at the length of the file it made
/// before the rename: one that is empty, still at its name, is not saved.
#[test]
fn p5_sec_11_an_empty_file_is_not_saved() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("length");
    let message = refused_at_the_look(&dir, "length", &|tmp| {
        fs::OpenOptions::new()
            .write(true)
            .open(tmp)
            .unwrap()
            .set_len(0)
            .unwrap();
    });
    assert!(
        message.contains("was replaced while the scan was written"),
        "{message}"
    );
    assert_eq!(left(&dir), Vec::<String>::new());
}

/// P5-SEC-11: the save creates its temporary file through
/// `scans` opened from `/` without following a link, never by a path
/// through one. A `scans` that is a link when the save looks is refused
/// (`scans_dir`, `untrusted_index`), and one swapped in before the open
/// fails the open (`CheckedDir::open`); one swapped for a link after the
/// open has the file made in the `scans` that was opened, never where the
/// link leads.
#[test]
fn p5_sec_11_the_temporary_file_is_never_created_through_a_link_at_scans() {
    let env = duscope_testkit::TestEnv::new();
    let elsewhere = env.tmp_dir().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let dir = env.index_dir().join("swapped-scans");
    fs::create_dir_all(dir.join("scans")).unwrap();
    let folder = CheckedDir::open(&fs::canonicalize(&dir).unwrap().join("scans")).unwrap();
    fs::rename(dir.join("scans"), dir.join("scans.real")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join("scans")).unwrap();
    assert!(CheckedDir::open(&fs::canonicalize(&dir).unwrap().join("scans")).is_err());
    let name = "000000000001.db.tmp-1";
    create_empty(&folder, name).unwrap();
    assert_eq!(
        fs::read_dir(&elsewhere).unwrap().count(),
        0,
        "made through the link"
    );
    assert!(dir.join("scans.real").join(name).is_file());
}

/// P5-SEC-11: a FIFO put at `scans` once the scan is renamed into
/// place never holds the save: `scans` is synced through the directory the
/// save opened, not opened again by its path. Before, it was, and the
/// save waited until a writer opened the FIFO. The save runs on a thread of
/// its own, so such a wait fails the test and never holds it.
#[test]
fn p5_sec_11_a_fifo_put_at_scans_never_holds_the_save() {
    use std::os::unix::fs::FileTypeExt;

    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("fifo-at-scans");
    fs::create_dir_all(&dir).unwrap();
    let (scans, real) = (dir.join("scans"), dir.join("scans.real"));
    let fifo = dir.join("fifo");
    let made = env.command("mkfifo").arg(&fifo).status().unwrap();
    assert!(made.success(), "mkfifo {}", fifo.display());
    let (done, saved) = mpsc::channel();
    {
        let (dir, scans, real) = (dir.clone(), scans.clone(), real.clone());
        std::thread::spawn(move || {
            let (arena, rollup) = scanned();
            let create = |db: &Connection, ddl: &str| db.execute_batch(ddl);
            let swap = |step: Step, _: &Path| {
                if step == Step::Renamed {
                    fs::rename(&scans, &real).unwrap();
                    fs::rename(&fifo, &scans).unwrap();
                }
            };
            let meta = meta("fifo");
            let answer = write_between(
                &arena,
                &rollup,
                &meta,
                &dir,
                &Arc::default(),
                &create,
                &swap,
            );
            done.send(answer).unwrap();
        });
    }
    let answer = saved.recv_timeout(Duration::from_secs(30));
    let id = answer.expect("the save never ended").unwrap();
    assert!(real.join(format!("{id}.db")).is_file());
    let there = fs::symlink_metadata(&scans).unwrap();
    assert!(there.file_type().is_fifo(), "{there:?}");
}

/// A save of the small tree under `dir` with `meta`, through `rename`,
/// `link` and `draw` in place of the system's: what [`write_with`] returns.
fn save_with(
    dir: &Path,
    meta: &ScanMeta,
    rename: &dyn Fn(&CheckedDir, &std::ffi::OsStr, &std::ffi::OsStr) -> std::io::Result<()>,
    link: &dyn Fn(&CheckedDir, &std::ffi::OsStr, &std::ffi::OsStr) -> std::io::Result<()>,
    draw: &dyn Fn() -> std::io::Result<[u8; 8]>,
) -> Result<ScanId, CoreError> {
    let (arena, rollup) = scanned();
    let seams = Seams {
        create_indexes: &|db: &Connection, ddl: &str| db.execute_batch(ddl),
        between: &|_, _| (),
        rename,
        link,
        draw,
        chmod: &duscope_walk::make_private,
    };
    write_with(&arena, &rollup, meta, dir, &Arc::default(), &seams)
}

/// The id recorded in the saved scan at `file`.
fn recorded_id(file: &Path) -> String {
    let db = Connection::open(file).unwrap();
    db.query_row(
        "SELECT value FROM scan_meta WHERE key = 'scan_id'",
        [],
        |r| r.get(0),
    )
    .unwrap()
}

/// A rename that the filesystem refuses its flag for, as NFS refuses
/// `RENAME_NOREPLACE`: nothing renamed.
fn no_exclusive_rename(
    _: &CheckedDir,
    _: &std::ffi::OsStr,
    _: &std::ffi::OsStr,
) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the filesystem cannot rename without replacing (Invalid argument (os error 22))",
    ))
}

/// P5-CORE-30: a save whose scan id names a saved scan already never
/// replaces it: the saved file stays byte for byte, and the scan is saved
/// under a fresh id, which the save returns and the new file records, from
/// the same root and start with fresh random bytes. Before, the rename
/// replaced the older file, the one place an index changed after its save.
#[test]
fn p5_core_30_a_save_never_replaces_a_saved_scan() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("collide");
    let (_, _, first) = written(&dir);
    let before = fs::read(&first).unwrap();
    let (arena, rollup) = scanned();
    let mut again = meta("a");
    again.finished_at = 3_000;
    let id = IndexWriter::write(&arena, &rollup, &again, &dir).unwrap();
    assert_ne!(id, again.scan_id);
    assert_eq!(fs::read(&first).unwrap(), before, "the saved scan changed");
    let second = index_path(&dir, &id);
    assert_eq!(recorded_id(&second), id.as_str());
    assert_eq!(recorded_id(&first), again.scan_id.as_str());
    let mut names = left(&dir);
    names.sort();
    let mut expected = vec![format!("{}.db", again.scan_id), format!("{id}.db")];
    expected.sort();
    assert_eq!(names, expected, "nothing else is left");
    // The fresh id is the root's and start's, with fresh random bytes.
    let draws = std::cell::Cell::new(0);
    let other = env.index_dir().join("collide-drawn");
    written(&other);
    let id = save_with(
        &other,
        &again,
        &duscope_walk::rename_no_replace,
        &duscope_walk::link_no_replace,
        &|| {
            draws.set(draws.get() + 1);
            Ok([7; 8])
        },
    )
    .unwrap();
    assert_eq!(id, ScanId::new(b"/t", 1_000, [7; 8]));
    assert_eq!(draws.get(), 1);
}

/// P5-CORE-30: the fresh ids are bounded. Where every id drawn names a
/// saved scan too, the save gives up after four, each saved file unchanged
/// and no temporary file left, and says why.
#[test]
fn p5_core_30_the_fresh_ids_a_save_draws_are_bounded() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("bounded");
    let meta = meta("bounded");
    let fresh = ScanId::new(b"/t", 1_000, [9; 8]);
    fs::create_dir_all(dir.join("scans")).unwrap();
    for id in [&meta.scan_id, &fresh] {
        fs::write(index_path(&dir, id), id.as_str()).unwrap();
    }
    let draws = std::cell::Cell::new(0);
    let error = save_with(
        &dir,
        &meta,
        &duscope_walk::rename_no_replace,
        &duscope_walk::link_no_replace,
        &|| {
            draws.set(draws.get() + 1);
            Ok([9; 8])
        },
    )
    .unwrap_err();
    let CoreError::IndexWrite { message, .. } = &error else {
        panic!("{error:?}");
    };
    assert!(
        message.contains("each of the 4 scan ids drawn for it names a saved scan already"),
        "{message}"
    );
    assert_eq!(draws.get(), 3, "the scan's own id, then three fresh ones");
    for id in [&meta.scan_id, &fresh] {
        assert_eq!(
            fs::read(index_path(&dir, id)).unwrap(),
            id.as_str().as_bytes()
        );
    }
    assert_eq!(left(&dir).len(), 2, "{:?}", left(&dir));
}

/// P5-CORE-30: where the filesystem cannot rename without replacing (NFS's
/// `EINVAL` for `RENAME_NOREPLACE`, macOS's `ENOTSUP` for `RENAME_EXCL`),
/// the save never falls back to a plain rename: it links its file at the
/// scan's name, which never replaces, then removes the temporary name. The
/// scan is whole under its id, with one link, and nothing else is left.
/// Where a file has the name already, the link refuses as the rename does,
/// and the scan is saved under a fresh id, the other file unchanged.
#[test]
fn p5_core_30_where_the_rename_cannot_refuse_a_name_the_file_is_linked_into_place() {
    use std::os::unix::fs::MetadataExt;

    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("linked");
    let meta = meta("linked");
    let id = save_with(
        &dir,
        &meta,
        &no_exclusive_rename,
        &duscope_walk::link_no_replace,
        &super::super::random_bytes,
    )
    .unwrap();
    assert_eq!(id, meta.scan_id);
    let file = index_path(&dir, &id);
    assert_eq!(fs::metadata(&file).unwrap().nlink(), 1);
    assert_eq!(recorded_id(&file), id.as_str());
    assert_eq!(left(&dir), [format!("{id}.db")]);
    reader::Index::open(&file).unwrap();
    // The name taken: a fresh id, through the link again.
    let before = fs::read(&file).unwrap();
    let again = save_with(
        &dir,
        &meta,
        &no_exclusive_rename,
        &duscope_walk::link_no_replace,
        &|| Ok([3; 8]),
    )
    .unwrap();
    assert_eq!(again, ScanId::new(b"/t", 1_000, [3; 8]));
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(recorded_id(&index_path(&dir, &again)), again.as_str());
    assert_eq!(left(&dir).len(), 2, "{:?}", left(&dir));
}

/// P5-CORE-30: a filesystem with neither a rename that refuses a name nor
/// hard links (the link refused with `EPERM`, as FAT's) refuses the save,
/// saying both, rather than rename over whatever may have the name: no file
/// at the scan's name, no temporary file left.
#[test]
fn p5_core_30_a_filesystem_with_neither_refuses_the_save() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("neither");
    let meta = meta("neither");
    let error = save_with(
        &dir,
        &meta,
        &no_exclusive_rename,
        // EPERM, 1 on Linux and macOS alike.
        &|_, _, _| Err(std::io::Error::from_raw_os_error(1)),
        &super::super::random_bytes,
    )
    .unwrap_err();
    let CoreError::IndexWrite { message, .. } = &error else {
        panic!("{error:?}");
    };
    assert!(
        message.contains("can neither rename a file without replacing")
            && message.contains("nor link one"),
        "{message}"
    );
    assert_eq!(left(&dir), Vec::<String>::new());
}

/// P5-CORE-30: a write the system refuses for a reason other than a full
/// disk is "disk I/O error" to `SQLite`, a disk quota reached among them
/// (`EDQUOT`): the message names the quota beside a failing disk. A full
/// disk keeps `SQLite`'s own words.
#[test]
fn p5_core_30_a_refused_write_names_the_disk_quota() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir();
    let (arena, rollup) = scanned();
    let refused = |db: &Connection, ddl: &str| {
        db.execute_batch(ddl)?;
        Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_IOERR_WRITE),
            Some("disk I/O error".to_owned()),
        ))
    };
    let meta = meta("quota");
    let error = write_in(&arena, &rollup, &meta, &dir, &Arc::default(), &refused).unwrap_err();
    let CoreError::IndexWrite { message, .. } = &error else {
        panic!("{error:?}");
    };
    assert!(
        message.starts_with("disk I/O error") && message.contains("disk quota"),
        "{message}"
    );
    let full = |db: &Connection, ddl: &str| {
        db.execute_batch(ddl)?;
        Err(disk_full())
    };
    let error = write_in(&arena, &rollup, &meta, &dir, &Arc::default(), &full).unwrap_err();
    assert!(!error.to_string().contains("quota"), "{error}");
    assert_eq!(left(&dir), Vec::<String>::new());
}

/// P5-CORE-30: a save into a `scans` it cannot open or write says so: an
/// open, or a create, that was refused, never "cannot remove", which the
/// error it shares with a removal said of the directory.
#[test]
fn p5_core_30_a_save_into_a_scans_it_cannot_open_says_so() {
    if duscope_walk::effective_uid() == 0 {
        duscope_testkit::skip("root opens a directory of mode 000");
        return;
    }
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("closed");
    let scans = dir.join("scans");
    fs::create_dir_all(&scans).unwrap();
    fs::set_permissions(&scans, fs::Permissions::from_mode(0o000)).unwrap();
    let (arena, rollup) = scanned();
    let error = IndexWriter::write(&arena, &rollup, &meta("closed"), &dir).unwrap_err();
    fs::set_permissions(&scans, fs::Permissions::from_mode(0o700)).unwrap();
    let message = error.to_string();
    assert!(!message.contains("cannot remove"), "{message}");
    assert!(message.contains("Permission denied"), "{message}");
}

/// P5-CORE-30: every directory a save makes on the way to `scans` is the
/// owner's alone, 0700, and one there already is left as it is.
#[test]
fn p5_core_30_the_directories_a_save_makes_are_0700_and_others_are_left() {
    let env = duscope_testkit::TestEnv::new();
    let deeper = env.index_dir().join("made").join("deeper");
    written(&deeper);
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    for dir in [
        env.index_dir().join("made"),
        deeper.clone(),
        deeper.join("scans"),
    ] {
        assert_eq!(mode(&dir), 0o700, "{}", dir.display());
    }
    let kept = env.index_dir().join("kept");
    fs::create_dir_all(&kept).unwrap();
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o750)).unwrap();
    written(&kept);
    assert_eq!(mode(&kept), 0o750);
    assert_eq!(mode(&kept.join("scans")), 0o700);
}

/// P5-CORE-30: a save under the usual umask (022) sets no mode by its name:
/// mkdir's 0700 is the owner's already, so a sandbox that refuses the call
/// (here, every call answered `EPERM`) never meets it, and the save, three
/// directories made, succeeds.
#[test]
fn p5_core_30_a_save_under_the_usual_umask_sets_no_mode_by_name() {
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir().join("a").join("b");
    let calls = Cell::new(0);
    let refused = |_: &Path| {
        calls.set(calls.get() + 1);
        Err(std::io::Error::from_raw_os_error(1))
    };
    let (arena, rollup) = scanned();
    let seams = Seams {
        create_indexes: &|db: &Connection, ddl: &str| db.execute_batch(ddl),
        between: &|_, _| (),
        rename: &duscope_walk::rename_no_replace,
        link: &duscope_walk::link_no_replace,
        draw: &|| Ok([7; 8]),
        chmod: &refused,
    };
    let meta = meta("a1b2c3d4e5f6");
    let id = write_with(&arena, &rollup, &meta, &dir, &Arc::default(), &seams).unwrap();
    assert!(index_path(&dir, &id).is_file());
    assert_eq!(
        calls.get(),
        0,
        "a mode was set by name under the usual umask"
    );
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    for made in [env.index_dir().join("a"), dir.clone(), dir.join("scans")] {
        assert_eq!(mode(&made), 0o700, "{}", made.display());
    }
}

/// P5-CORE-30: where the umask took a bit of the directory a save made and
/// setting the mode by its name is refused (a sandbox's `EPERM`), the mode
/// is set through a descriptor of the directory; where that cannot open it
/// either (no read bit for its owner, as under umask 0777), the save fails
/// and the directory goes, so nothing is left for a later save to fail on:
/// beside an index directory of 0750 there already, which stays 0750, no
/// `scans` of 0000 is left, and the next save makes it 0700.
#[test]
fn p5_core_30_a_mode_refused_by_name_is_set_through_the_directory_or_it_goes() {
    if duscope_walk::effective_uid() == 0 {
        duscope_testkit::skip("root opens a directory of mode 000");
        return;
    }
    let env = duscope_testkit::TestEnv::new();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    let refused = |_: &Path| Err(std::io::Error::from_raw_os_error(1));
    let readable = env.index_dir().join("readable");
    fs::create_dir_all(&readable).unwrap();
    fs::set_permissions(&readable, fs::Permissions::from_mode(0o500)).unwrap();
    made_private(&readable, &refused).unwrap();
    assert_eq!(mode(&readable), 0o700);
    let kept = env.index_dir().join("kept");
    fs::create_dir_all(&kept).unwrap();
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o750)).unwrap();
    let scans = kept.join("scans");
    fs::create_dir(&scans).unwrap();
    fs::set_permissions(&scans, fs::Permissions::from_mode(0o000)).unwrap();
    made_private(&scans, &refused).unwrap_err();
    assert!(
        fs::symlink_metadata(&scans).is_err(),
        "a scans of 0000 is left"
    );
    assert_eq!(mode(&kept), 0o750);
    written(&kept);
    assert_eq!(mode(&kept), 0o750);
    assert_eq!(mode(&scans), 0o700);
}

/// `MemProvider`'s tree on a filesystem that reports `old`'s change time
/// before 1677 and its link count past `u32::MAX` (a FUSE, network or
/// crafted one): the walk clamps them to `i64::MIN` and `u32::MAX`, the
/// values an import holds for none.
struct Clamped(MemProvider);

impl Clamped {
    fn clamped(entry: &mut duscope_walk::Entry) {
        if entry.name.as_bytes() == b"old" {
            entry.ctime_ns = i64::MIN;
            entry.nlink = u32::MAX;
        }
    }
}

impl duscope_walk::Provider for Clamped {
    fn read_dir(
        &self,
        dir: &duscope_walk::DirHandle,
        opts: &WalkOptions,
        out: &mut Vec<duscope_walk::Entry>,
        errs: &mut Vec<duscope_walk::ScanError>,
    ) -> std::io::Result<()> {
        self.0.read_dir(dir, opts, out, errs)?;
        out.iter_mut().for_each(Clamped::clamped);
        Ok(())
    }

    fn volume(&self, path: &Path) -> std::io::Result<duscope_walk::VolumeInfo> {
        self.0.volume(path)
    }

    fn root(&self, path: &Path, opts: &WalkOptions) -> std::io::Result<duscope_walk::Entry> {
        let mut entry = self.0.root(path, opts)?;
        Clamped::clamped(&mut entry);
        Ok(entry)
    }
}

/// A volume's place in its history.
fn history_mark(event_id: u64) -> duscope_walk::FsEventsMark {
    duscope_walk::FsEventsMark {
        uuid: "5A1E0000-0000-0000-0000-000000000000".to_owned(),
        event_id,
        os_build: "25G332".to_owned(),
    }
}

/// A history in which nothing changed since the scan.
struct Quiet;

impl crate::rescan::History for Quiet {
    fn now(&self) -> Option<u64> {
        Some(200)
    }

    fn replay(
        &self,
        _dev: u64,
        _mark: &duscope_walk::FsEventsMark,
        under: &Path,
        _limit: Duration,
    ) -> Result<duscope_walk::fsevents::Replay, duscope_walk::FsEventsError> {
        Ok(duscope_walk::fsevents::Replay {
            root: under.to_owned(),
            history_done: true,
            ..duscope_walk::fsevents::Replay::default()
        })
    }

    fn mark(&self, _dev: u64, now: u64) -> Option<duscope_walk::FsEventsMark> {
        Some(history_mark(now))
    }

    fn reusable(&self, _fs_type: &str) -> bool {
        true
    }
}

/// A scan stores the change time and the link count the walk read, a
/// change time before 1677 and a link count past `u32::MAX` clamped to the
/// values an import holds for none included, where an import's file holds
/// none: its incremental rescan reads every row back, where a NULL in a
/// scan's rows was `index_corrupt`, and stores them again.
#[test]
fn p5_core_32a_a_scan_holding_a_change_time_before_1677_rescans() {
    use crate::rescan::{Checks, MAX_AGE_NS, merge, plan};

    let env = duscope_testkit::TestEnv::new();
    let mut tree = MemProvider::new("/t");
    tree.file("new", 20)
        .file("sub/old", 10)
        .file("sub/kept", 30);
    let provider = Clamped(tree);
    let opts = WalkOptions::default();
    // After the tree's times and the window in which they would be read
    // again, so that the rescan takes `sub`'s rows from the saved scan.
    let started = 1_800_000_000_000_000_000;
    let saved = |id: &str| ScanMeta {
        scan_id: ScanId::new(id.as_bytes(), started, [0; 8]),
        started_at: started,
        finished_at: started + 1,
        error_count: 0,
        ..meta(id)
    };
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&provider, Path::new("/t"), &opts, |mut event| {
        if let duscope_walk::ScanEvent::Volume(volume) = &mut event {
            volume.fsevents = volume.entered().then(|| history_mark(100));
        }
        arena.push(event).unwrap();
    })
    .unwrap();
    let rollup = roll_up(&mut arena);
    let scan = IndexWriter::write(&arena, &rollup, &saved("clamped"), &env.index_dir()).unwrap();
    // Its change time and link count, and its group's link count.
    let old = |path: &Path| -> (i64, i64, i64) {
        Connection::open(path)
            .unwrap()
            .query_row(
                "SELECT ctime, f.nlink, h.nlink FROM files f JOIN hardlinks h \
                 ON h.first_id = f.id WHERE name = CAST('old' AS BLOB)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
    };
    let clamped = (i64::MIN, i64::from(u32::MAX), i64::from(u32::MAX));
    assert_eq!(old(&index_path(&env.index_dir(), &scan)), clamped);
    let index = crate::index::Index::open(&index_path(&env.index_dir(), &scan)).unwrap();
    let checks = Checks {
        now_ns: started + 3_600_000_000_000,
        max_age_ns: MAX_AGE_NS,
        tool_version: "0.0.0",
        costs: None,
    };
    let planned = plan(&index, &checks, &Quiet, &provider).unwrap();
    let mut merged = Arena::new(Attrs::Basic);
    let outcome = merge(
        &planned,
        &index,
        Path::new("/t"),
        &opts,
        &provider,
        &Quiet,
        &mut |event| merged.push(event).unwrap(),
    )
    .unwrap();
    // The root alone is read again.
    assert_eq!(outcome.rescanned_dirs, 1, "{outcome:?}");
    let rollup = roll_up(&mut merged);
    let again = IndexWriter::write(&merged, &rollup, &saved("merged"), &env.index_dir()).unwrap();
    assert_eq!(old(&index_path(&env.index_dir(), &again)), clamped);
}

/// A volume whose sizes the scan did not read (`total_bytes` 0: a network
/// mount it did not enter) is saved with NULL sizes, unknown, beside the
/// root's volume, whose sizes it read; each reads back as it was saved.
#[test]
fn p5_core_21_an_unread_volume_saves_null_sizes() {
    let mut tree = MemProvider::new("/t");
    tree.file("x", 1);
    let mut arena = Arena::new(Attrs::Basic);
    walk_with(&tree, Path::new("/t"), &WalkOptions::default(), |event| {
        arena.push(event).unwrap();
    })
    .unwrap();
    let read = arena.volumes()[0].clone();
    arena
        .push(duscope_walk::ScanEvent::Volume(duscope_walk::VolumeInfo {
            dev: read.dev + 1,
            mnt_id: read.mnt_id + 1,
            mount_point: PathBuf::from("/t/nfs"),
            fs_type: "nfs".to_owned(),
            class: duscope_walk::VolumeClass::Network,
            total_bytes: 0,
            free_bytes: 0,
            used_bytes: Some(0),
            reason: Some(duscope_walk::Skip::Network),
            ..read.clone()
        }))
        .unwrap();
    let rollup = roll_up(&mut arena);
    let env = duscope_testkit::TestEnv::new();
    let dir = env.index_dir();
    fs::create_dir_all(&dir).unwrap();
    let id = IndexWriter::write(&arena, &rollup, &meta("unread"), &dir).unwrap();
    let file = index_path(&dir, &id);
    let rows: Vec<(String, Value, Value, Value)> = Connection::open(&file)
        .unwrap()
        .prepare(
            "SELECT fs_type, total_bytes, free_bytes, used_bytes FROM scan_volumes ORDER BY dev",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let int = |v: u64| Value::Integer(i64::try_from(v).unwrap());
    assert_eq!(
        rows,
        [
            (
                read.fs_type.clone(),
                int(read.total_bytes),
                int(read.free_bytes),
                read.used_bytes.map_or(Value::Null, int),
            ),
            ("nfs".to_owned(), Value::Null, Value::Null, Value::Null),
        ]
    );
    let index = reader::Index::open(&file).unwrap();
    let sizes: Vec<(Option<u64>, Option<u64>, Option<u64>)> = index
        .volumes()
        .iter()
        .map(|v| (v.total_bytes, v.free_bytes, v.used_bytes))
        .collect();
    assert_eq!(
        sizes,
        [
            (
                Some(read.total_bytes),
                Some(read.free_bytes),
                read.used_bytes
            ),
            (None, None, None),
        ]
    );
}
