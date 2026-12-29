//! P2-CLI-03: `import` of ncdu's and gdu's JSON and of `GrandPerspective`'s
//! `.gpscan`: an export imported again holds the scan's directory totals;
//! gdu's cumulative sizes are added up again from the entries; an import
//! is read where `--scan` names it, not in place of a scan; the errors.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::{MetadataExt, symlink};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use duscope_testkit::{TestEnv, golden, normalize};
use rusqlite::Connection;
use serde_json::{Value, json};

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn ok(out: &Output) -> Vec<u8> {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout.clone()
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&ok(out)).unwrap()
}

/// A tree with a hard link, a symbolic link, an empty file, nested
/// directories and a name that needs escaping.
fn tree(env: &TestEnv) -> PathBuf {
    let root = env.tmp_dir().join("tree");
    let files: [(&str, usize); 6] = [
        ("a.bin", 50_000),
        ("empty", 0),
        ("say \"hi\" & bye\tnow.txt", 300),
        ("sub dir/x.txt", 1),
        ("sub dir/deeper/y.bin", 9000),
        ("other/z", 70_000),
    ];
    for (path, size) in files {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, vec![b'x'; size]).unwrap();
    }
    fs::create_dir_all(root.join("void")).unwrap();
    fs::hard_link(root.join("a.bin"), root.join("other/a-link.bin")).unwrap();
    symlink("a.bin", root.join("lnk")).unwrap();
    fs::canonicalize(root).unwrap()
}

/// The saved scan with `id`.
fn index(env: &TestEnv, id: &str) -> Connection {
    Connection::open(env.index_dir().join("scans").join(format!("{id}.db"))).unwrap()
}

/// A directory's id, name, depth and totals.
type DirRow = (u32, Vec<u8>, u32, i64, i64, i64, i64);

/// Every directory's totals, in pre-order.
fn dirs(db: &Connection) -> Vec<DirRow> {
    let mut stmt = db
        .prepare(
            "SELECT id, name, depth, cum_allocated, cum_apparent, n_files, n_dirs \
             FROM dirs ORDER BY id",
        )
        .unwrap();
    stmt.query_map([], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
        ))
    })
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

fn meta(db: &Connection, key: &str) -> String {
    db.query_row(
        "SELECT CAST(value AS TEXT) FROM scan_meta WHERE key = ?1",
        [key],
        |r| r.get(0),
    )
    .unwrap()
}

/// Saves a scan of `root` and exports it as `format` into `file`; the
/// scan's id.
fn scan_and_export(env: &TestEnv, root: &Path, format: &str, file: &Path) -> String {
    let path = root.to_str().unwrap();
    let scan = json(&run(
        env,
        &["scan", path, "--save", "--json", "--threads", "4"],
    ));
    ok(&run(
        env,
        &[
            "export",
            path,
            "--format",
            format,
            "-o",
            file.to_str().unwrap(),
        ],
    ));
    scan["scan"]["id"].as_str().unwrap().to_owned()
}

#[test]
fn p2_cli_03_an_ncdu_export_imports_to_the_scans_totals() {
    let env = TestEnv::new();
    let root = tree(&env);
    let file = env.tmp_dir().join("tree.json");
    let scan_id = scan_and_export(&env, &root, "ncdu", &file);
    // --format names the file's format, --json the output's.
    let imported = json(&run(
        &env,
        &[
            "import",
            file.to_str().unwrap(),
            "--format",
            "ncdu",
            "--json",
        ],
    ));
    assert_eq!(imported["query"]["command"], "import");
    assert_eq!(imported["scan"]["root"], root.to_str().unwrap());
    let import_id = imported["scan"]["id"].as_str().unwrap();
    let (scan, import) = (index(&env, &scan_id), index(&env, import_id));
    // Every directory, at the same id, with the same totals.
    assert_eq!(dirs(&import), dirs(&scan));
    assert_eq!(meta(&import, "source"), "import:ncdu");
    assert_eq!(meta(&scan, "source"), "scan");
    // The time the tree was read is the scan's.
    assert_eq!(
        meta(&import, "started_at").parse::<i64>().unwrap() / 1_000_000_000,
        meta(&scan, "started_at").parse::<i64>().unwrap() / 1_000_000_000
    );
    // Gzipped and from stdin, as the file shows it.
    let mut child = env
        .cmd()
        .args(["import", "-", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let gz = flate(&fs::read(&file).unwrap());
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), &gz).unwrap();
    drop(child.stdin.take());
    let piped: Value = serde_json::from_slice(&ok(&child.wait_with_output().unwrap())).unwrap();
    let piped_id = piped["scan"]["id"].as_str().unwrap();
    assert_eq!(dirs(&index(&env, piped_id)), dirs(&scan));
}

/// `bytes` gzipped by the system's `gzip`.
fn flate(bytes: &[u8]) -> Vec<u8> {
    let mut child = std::process::Command::new("gzip")
        .arg("-c")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), bytes).unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    out.stdout
}

#[test]
fn p2_cli_03_a_gpscan_imports_to_the_files_it_holds() {
    let env = TestEnv::new();
    let root = tree(&env);
    let file = env.tmp_dir().join("tree.gpscan");
    let scan_id = scan_and_export(&env, &root, "gpscan", &file);
    let imported = json(&run(&env, &["import", file.to_str().unwrap(), "--json"]));
    let import_id = imported["scan"]["id"].as_str().unwrap();
    let (scan, import) = (index(&env, &scan_id), index(&env, import_id));
    assert_eq!(meta(&import, "source"), "import:gpscan");
    // The .gpscan holds each charged file of some size, at its bytes on
    // disk, and no folder sizes: the import's totals are those files'.
    let (bytes, files): (i64, i64) = scan
        .query_row(
            "SELECT SUM(allocated), COUNT(*) FROM files WHERE charged AND allocated > 0",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let root_row = &dirs(&import)[0];
    // The index names its root row by the root's path.
    assert_eq!(root_row.1, root.as_os_str().as_encoded_bytes());
    assert_eq!((root_row.3, root_row.4, root_row.5), (bytes, bytes, files));
    assert_eq!(imported["scan"]["root"], root.to_str().unwrap());
}

/// gdu's export of a tree: its directories carry their cumulative sizes and
/// an item count.
const GDU: &str = r#"[1,2,{"progname":"gdu","progver":"v5.31.0","timestamp":2114380800},
[{"name":"/srv/data","asize":1000000,"dsize":1000000,"items":5,"mtime":2114380000},
{"name":"big.iso","asize":700000,"dsize":704512,"mtime":2114370000},
{"name":"note.txt","asize":12,"dsize":4096,"mtime":2114370000},
[{"name":"logs","asize":500000,"dsize":500000,"items":3,"mtime":2114370000},
{"name":"a.log","asize":3000,"dsize":4096,"ino":42,"hlnkc":true,"mtime":2114370000},
{"name":"b.log","asize":3000,"dsize":4096,"ino":42,"hlnkc":true,"mtime":2114370000},
{"name":"current","notreg":true}]]]
"#;

#[test]
fn p2_cli_03_gdu_totals_are_added_up_from_the_entries() {
    let env = TestEnv::new();
    let file = env.tmp_dir().join("gdu.json");
    fs::create_dir_all(env.tmp_dir()).unwrap();
    fs::write(&file, GDU).unwrap();
    let out = run(&env, &["import", file.to_str().unwrap(), "--json"]);
    let imported = json(&out);
    // The cumulative sizes gdu wrote are not counted again.
    assert_eq!(
        imported["scan"]["total_apparent_bytes"],
        700_000 + 12 + 3000
    );
    assert_eq!(
        imported["scan"]["total_allocated_bytes"],
        704_512 + 4096 + 4096
    );
    assert_eq!(imported["scan"]["file_count"], 5);
    let text = String::from_utf8(out.stdout).unwrap();
    golden(
        "import_json_gdu.snap",
        &normalize(&text, Path::new("/srv/data")),
    );
    let import_id = imported["scan"]["id"].as_str().unwrap();
    assert_eq!(meta(&index(&env, import_id), "source"), "import:gdu");
}

#[test]
fn p2_cli_03_an_import_is_read_where_scan_names_it() {
    let env = TestEnv::new();
    let root = tree(&env);
    let path = root.to_str().unwrap();
    let file = env.tmp_dir().join("tree.json");
    let scan_id = scan_and_export(&env, &root, "ncdu", &file);
    let imported = json(&run(&env, &["import", file.to_str().unwrap(), "--json"]));
    let import_id = imported["scan"]["id"].as_str().unwrap().to_owned();
    // The import starts when the scan did, but the newest scan of the
    // path is the scan; with the scan gone, nothing answers --no-scan.
    let top = json(&run(&env, &["top", path, "--json", "--no-scan"]));
    assert_eq!(top["scan"]["id"], scan_id.as_str());
    fs::remove_file(env.index_dir().join("scans").join(format!("{scan_id}.db"))).unwrap();
    let out = run(&env, &["top", path, "--json", "--no-scan"]);
    assert_eq!(
        out.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let named = json(&run(&env, &["top", path, "--json", "--scan", &import_id]));
    assert_eq!(named["scan"]["id"], import_id.as_str());
    // diff sets it against a scan of the tree here.
    let fresh = json(&run(&env, &["scan", path, "--save", "--json"]));
    let fresh_id = fresh["scan"]["id"].as_str().unwrap();
    let diff = json(&run(&env, &["diff", &import_id, fresh_id, "--json"]));
    assert_eq!(diff["query"]["command"], "diff");
    // latest names the newest scan, never an import.
    let diff = json(&run(
        &env,
        &["diff", &import_id, "latest", "--under", path, "--json"],
    ));
    assert_eq!(diff["diff"]["new_scan"], fresh_id);
    // An import has no scan options to scan with again.
    let out = run(&env, &["rescan", "--scan", &import_id, "--json"]);
    assert_eq!(out.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("is an import"),
        "{error}"
    );
}

#[test]
fn p2_cli_03_what_cannot_be_imported() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    let garbage = env.tmp_dir().join("garbage.json");
    fs::write(&garbage, b"[1,2,{},[{\"name\":\"/x\"},{\"name\":\"a/b\"}]]").unwrap();
    let path = garbage.to_str().unwrap();
    // Not a tree: a usage error that names the file and what is wrong.
    let out = run(&env, &["import", path, "--json"]);
    assert_eq!(out.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with(path) && message.contains("slash"),
        "{message}"
    );
    // A format import does not read, another verb's format.
    for format in ["csv", "json", "qdirstat"] {
        let out = run(&env, &["import", path, "--format", format, "--json"]);
        assert_eq!(out.status.code(), Some(2), "{format}");
        let error: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            error["error"]["message"],
            "import reads --format ncdu, gdu or gpscan"
        );
    }
    // Elsewhere --format names the output, as --json does: not both.
    let out = run(&env, &["top", path, "--format", "plain", "--json"]);
    assert_eq!(out.status.code(), Some(2));
    // gdu is import's alone.
    let out = run(&env, &["top", path, "--format", "gdu"]);
    assert_eq!(out.status.code(), Some(2));
    let out = run(&env, &["export", path, "--format", "gdu"]);
    assert_eq!(out.status.code(), Some(2));
    // A file that is not there.
    let out = run(&env, &["import", "/nonexistent/x.json", "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "io_error");
    // Nothing was saved.
    let saved = fs::read_dir(env.index_dir().join("scans")).map_or(0, Iterator::count);
    assert_eq!(saved, 0);
}

/// P5-SEC-16: `format`'s file (`ncdu`, `gdu` or `gpscan`) of the tree at
/// `root`, with a file named `name` beside a directory and its file; a
/// `.gpscan` names its root by the volume's path and the folder's name.
/// Each entry has its modification time, as ncdu's `-e` and gdu write
/// it, and a `.gpscan` its `modified`: `reads_back` asks `stale`, which
/// refuses an import of a file without them.
fn export_of(format: &str, root: &str, name: &str) -> Vec<u8> {
    if format == "gpscan" {
        let (volume, folder) = match root.rfind('/') {
            Some(0) => ("/", &root[1..]),
            Some(at) => (&root[..at], &root[at + 1..]),
            None => unreachable!("{root}"),
        };
        return format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<GrandPerspectiveScanDump appVersion="3.8.1" formatVersion="7">
<ScanInfo volumePath="{volume}" scanTime="2037-01-01T00:00:00Z" fileSizeMeasure="physical">
<Folder name="{folder}" modified="2037-01-01T00:00:00Z"><File name="{name}" size="10" modified="2037-01-01T00:00:00Z"/><Folder name="sub" modified="2037-01-01T00:00:00Z"><File name="inner" size="7" modified="2037-01-01T00:00:00Z"/></Folder></Folder>
</ScanInfo>
</GrandPerspectiveScanDump>
"#
        )
        .into_bytes();
    }
    format!(
        r#"[1,2,{{"progname":"{format}","progver":"2.4","timestamp":2114380800}},
[{{"name":"{root}","asize":4096,"dsize":4096,"mtime":2114380800}},
{{"name":"{name}","asize":10,"dsize":4096,"mtime":2114380800}},
[{{"name":"sub","asize":4096,"dsize":4096,"mtime":2114380800}},{{"name":"inner","asize":7,"dsize":4096,"mtime":2114380800}}]]]"#
    )
    .into_bytes()
}

/// `under` (a directory's path, or empty for `/`) and the components below
/// it that make a path of `len` bytes: of 200 bytes each, as a filesystem
/// allows, and a last one of 1 to 201.
fn path_of(under: &str, len: usize) -> String {
    let mut path = under.to_owned();
    while path.len() + 202 < len {
        path.push('/');
        path.push_str(&"d".repeat(200));
    }
    path.push('/');
    while path.len() < len {
        path.push('e');
    }
    path
}

/// The files in the index directory's `scans`, temporary ones included.
fn saved_files(env: &TestEnv) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(env.index_dir().join("scans"))
        .map(|dir| {
            dir.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// `import FILE --json`, its envelope never spilled to a file
/// (`--max-chars 0`): a root of 4 KiB makes every path in it long.
fn import_json(env: &TestEnv, file: &Path) -> Output {
    let file = file.to_str().unwrap();
    run(env, &["import", file, "--json", "--max-chars", "0"])
}

/// `out` is import's refusal of `file`: `usage`, exit 2, the file named
/// and `why` said.
fn refused(out: &Output, file: &Path, why: &str) {
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "usage", "{error}");
    let message = error["error"]["message"].as_str().unwrap();
    assert!(
        message.starts_with(&format!("{}: ", file.display())) && message.contains(why),
        "{message}"
    );
}

/// The saved scan `id` reads back in every verb that reads its rows, and
/// its ncdu export holds `name`. No envelope is spilled to a file
/// (`--max-chars 0`): a root of 4 KiB makes every path in one long.
fn reads_back(env: &TestEnv, id: &str, name: &str) {
    for verb in [
        &["top"][..],
        &["top", "--files"],
        &["tree"],
        &["by-type"],
        &["stale"],
        &["caches"],
        &["summary"],
    ] {
        let mut args = verb.to_vec();
        args.extend(["--scan", id, "--json", "--max-chars", "0"]);
        let out = json(&run(env, &args));
        assert_eq!(out["ok"], true, "{verb:?}: {out}");
    }
    let export = ok(&run(env, &["export", "--scan", id, "--format", "ncdu"]));
    assert!(
        String::from_utf8(export).unwrap().contains(name),
        "export of {id}"
    );
    let check = run(env, &["scans", "--check", id, "--json", "--max-chars", "0"]);
    let check: Value = serde_json::from_slice(&check.stdout).unwrap();
    assert_eq!(check["entries"][0]["quick_check"], "ok", "{check}");
    let scans = json(&run(env, &["scans", "--json", "--max-chars", "0"]));
    assert!(
        scans["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|scan| scan["id"] == id),
        "{scans}"
    );
}

/// A name of 1,024 bytes, the longest a saved scan's reader reads, is
/// imported and read back by every verb, from each format; one byte more
/// is refused, `usage`, with the length and the limit, and nothing is
/// saved: no scan and no temporary file.
#[test]
fn p5_sec_16_a_name_past_1_kib_is_refused_and_nothing_is_saved() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    for format in ["ncdu", "gdu", "gpscan"] {
        for len in [1024, 1025] {
            let name = "n".repeat(len);
            let file = env.tmp_dir().join(format!("{format}-name-{len}"));
            fs::write(&file, export_of(format, "/srv/imported", &name)).unwrap();
            let before = saved_files(&env);
            let out = import_json(&env, &file);
            if len == 1024 {
                let imported = json(&out);
                let id = imported["scan"]["id"].as_str().unwrap();
                assert_eq!(saved_files(&env).len(), before.len() + 1, "{format}");
                assert_eq!(meta(&index(&env, id), "source"), format!("import:{format}"));
                reads_back(&env, id, &name);
            } else {
                refused(
                    &out,
                    &file,
                    "takes 1025 bytes, more than 1024, the longest a saved scan reads",
                );
                assert_eq!(saved_files(&env), before, "{format}");
            }
        }
    }
}

/// Far past the limits, past 1 MiB, a name and a root are refused as at
/// the limits, from each format: `usage`, the length and the limit that
/// applies (a name's 1,024 bytes, the root's 4,096), and nothing is saved.
#[test]
fn p5_sec_16_a_name_or_root_past_1_mib_is_refused_with_its_length_and_nothing_is_saved() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    let len = (1 << 20) + 1;
    let name = "n".repeat(len);
    let root = path_of("", len);
    for format in ["ncdu", "gdu", "gpscan"] {
        for (what, file, why) in [
            (
                "name",
                export_of(format, "/srv/imported", &name),
                format!(
                    "the name \"{}\"… takes {len} bytes, more than 1024, the longest a saved scan reads",
                    &name[..64]
                ),
            ),
            (
                "root",
                export_of(format, &root, "f"),
                format!(
                    "the root's path \"{}\"… takes {len} bytes, more than 4096, the longest a saved scan reads",
                    &root[..64]
                ),
            ),
        ] {
            let path = env.tmp_dir().join(format!("{format}-{what}-{len}"));
            fs::write(&path, file).unwrap();
            let out = import_json(&env, &path);
            refused(&out, &path, &why);
            assert_eq!(saved_files(&env), Vec::<String>::new(), "{format} {what}");
        }
    }
}

/// The resident size of the process `pid`, in KiB, as `ps` reports it.
fn rss_kib(env: &TestEnv, pid: u32) -> u64 {
    let out = env
        .command("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let rss = String::from_utf8(out.stdout).unwrap();
    rss.trim()
        .parse()
        .unwrap_or_else(|_| panic!("ps -p {pid}: {rss:?}, the process is gone"))
}

/// Past 4 KiB a name is counted as it is read, not held: `import -` is
/// given a name of 33 MiB through a pipe, and while it reads the last
/// 32 MiB of it the process does not grow with them, where a reader that
/// kept the name would hold every byte. The name is then refused with its
/// exact length, and nothing is saved. Through the pipe the test knows how
/// far the import has read when it measures: all it was given but the
/// pipe's and the reader's buffers.
#[test]
fn p5_sec_16_a_name_past_4_kib_is_counted_as_it_is_read_not_held() {
    use std::io::Write as _;

    /// The name's bytes before the import's size is first measured, and
    /// after: each a whole number of `CHUNK`s.
    const BEFORE: usize = 1 << 20;
    const AFTER: usize = 32 << 20;
    const CHUNK: usize = 1 << 16;
    /// The most the import may grow by while it reads `AFTER`, in KiB: a
    /// quarter of what holding those bytes takes.
    const LIMIT_KIB: u64 = 8 << 10;

    let env = TestEnv::new();
    let file = export_of("ncdu", "/srv/imported", "@");
    let at = file.iter().position(|&b| b == b'@').unwrap();
    let mut child = env
        .cmd()
        .args(["import", "-", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&file[..at]).unwrap();
    let chunk = vec![b'n'; CHUNK];
    let mut send = |len: usize| {
        for _ in 0..len / CHUNK {
            stdin
                .write_all(&chunk)
                .unwrap_or_else(|e| panic!("the import stopped reading the name: {e}"));
        }
    };
    send(BEFORE);
    let before = rss_kib(&env, child.id());
    send(AFTER);
    let after = rss_kib(&env, child.id());
    stdin.write_all(&file[at + 1..]).unwrap();
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    let grew = after.saturating_sub(before);
    assert!(
        grew < LIMIT_KIB,
        "the import grew from {before} KiB to {after} KiB as it read {AFTER} bytes more of one name"
    );
    refused(
        &out,
        Path::new("-"),
        &format!(
            "takes {} bytes, more than 1024, the longest a saved scan reads",
            BEFORE + AFTER
        ),
    );
    assert_eq!(saved_files(&env), Vec::<String>::new());
}

/// A root whose path takes 4,096 bytes, the longest a saved scan's reader
/// reads, is imported and read back by every verb, from each format; one
/// byte more is refused, `usage`, and nothing is saved. The path counts as
/// it is saved: a relative root joined to the working directory.
#[test]
fn p5_sec_16_a_root_path_past_4_kib_is_refused_and_nothing_is_saved() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    fs::create_dir_all(env.work_dir()).unwrap();
    // The working directory as the import's process finds it.
    let cwd = fs::canonicalize(env.work_dir()).unwrap();
    let cwd = cwd.to_str().unwrap();
    for format in ["ncdu", "gdu", "gpscan"] {
        for len in [4096, 4097] {
            let absolute = path_of("", len);
            let relative = path_of(cwd, len)[cwd.len() + 1..].to_owned();
            assert_eq!(cwd.len() + 1 + relative.len(), len);
            for (root, saved_as) in [
                (&absolute, absolute.clone()),
                (&relative, format!("{cwd}/{relative}")),
            ] {
                let file = env.tmp_dir().join(format!("{format}-root-{len}"));
                fs::write(&file, export_of(format, root, "f")).unwrap();
                let before = saved_files(&env);
                let out = import_json(&env, &file);
                if len == 4096 {
                    let imported = json(&out);
                    assert_eq!(imported["scan"]["root"], saved_as.as_str(), "{format}");
                    let id = imported["scan"]["id"].as_str().unwrap();
                    assert_eq!(saved_files(&env).len(), before.len() + 1, "{format}");
                    reads_back(&env, id, "inner");
                    let db = index(&env, id);
                    assert_eq!(dirs(&db)[0].1, saved_as.as_bytes(), "{format}");
                } else {
                    refused(
                        &out,
                        &file,
                        "takes 4097 bytes, more than 4096, the longest a saved scan reads",
                    );
                    let message = String::from_utf8(out.stdout).unwrap();
                    assert!(message.contains(&saved_as[..32]), "{message}");
                    assert_eq!(saved_files(&env), before, "{format}");
                }
            }
        }
    }
}

/// P5-CORE-18: a relative root is held to the 4,096 bytes a saved scan's
/// reader reads once it is the path the scan is saved with, joined to the
/// working directory and its `.` and `..` resolved, not before. A root of
/// `./u/../` and a path that the working directory makes 4,096 bytes long
/// takes more joined as the file gives it; it is imported, and saved as
/// the resolved path.
#[test]
fn p5_core_18_a_relative_root_is_measured_once_resolved() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    fs::create_dir_all(env.work_dir()).unwrap();
    // The working directory as the import's process finds it.
    let cwd = fs::canonicalize(env.work_dir()).unwrap();
    let cwd = cwd.to_str().unwrap();
    let saved_as = path_of(cwd, 4096);
    let root = format!("./u/../{}", &saved_as[cwd.len() + 1..]);
    let joined = format!("{cwd}/{root}");
    assert!(
        root.len() <= 4096 && joined.len() > 4096,
        "given {} bytes, joined {}",
        root.len(),
        joined.len()
    );
    let file = env.tmp_dir().join("relative-root");
    fs::write(&file, export_of("ncdu", &root, "f")).unwrap();
    let before = saved_files(&env);
    let imported = json(&import_json(&env, &file));
    assert_eq!(imported["scan"]["root"], saved_as.as_str());
    let id = imported["scan"]["id"].as_str().unwrap();
    assert_eq!(saved_files(&env).len(), before.len() + 1);
    let db = index(&env, id);
    assert_eq!(meta(&db, "root"), saved_as);
    assert_eq!(dirs(&db)[0].1, saved_as.as_bytes());
}

/// `format`'s file of `/srv/deep` holding a chain of `depth` directories,
/// each in the one before, and a file in the last.
fn chain_of(format: &str, depth: usize) -> Vec<u8> {
    let mut out = Vec::new();
    if format == "gpscan" {
        out.extend_from_slice(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<GrandPerspectiveScanDump appVersion="3.8.1" formatVersion="7">
<ScanInfo volumePath="/srv" scanTime="2037-01-01T00:00:00Z" fileSizeMeasure="physical">
<Folder name="deep">"#,
        );
        out.extend(br#"<Folder name="d">"#.repeat(depth));
        out.extend_from_slice(br#"<File name="leaf" size="1"/>"#);
        out.extend(b"</Folder>".repeat(depth));
        out.extend_from_slice(b"</Folder>\n</ScanInfo>\n</GrandPerspectiveScanDump>\n");
    } else {
        out.extend_from_slice(
            format!(
                r#"[1,2,{{"progname":"{format}","timestamp":2114380800}},[{{"name":"/srv/deep"}}"#
            )
            .as_bytes(),
        );
        out.extend(br#",[{"name":"d"}"#.repeat(depth));
        out.extend_from_slice(br#",{"name":"leaf","asize":1}"#);
        out.extend(b"]".repeat(depth));
        out.extend_from_slice(b"]]\n");
    }
    out
}

/// A gzipped file whose directories nest 4,096 levels below its root, the
/// deepest one for each 256 KiB of the 1 GiB it may decompress to, is
/// imported and saved whole, from each format; one level more is refused,
/// `usage`, with the limit and how it follows from the cap, as it is read,
/// and nothing is saved: no scan and no temporary file. The same file not
/// gzipped is read whole.
#[test]
fn p5_sec_17_a_gzipped_import_past_4096_levels_is_refused_and_nothing_is_saved() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    for format in ["ncdu", "gdu", "gpscan"] {
        for depth in [4096, 4097] {
            let file = env.tmp_dir().join(format!("{format}-deep-{depth}.gz"));
            fs::write(&file, flate(&chain_of(format, depth))).unwrap();
            let before = saved_files(&env);
            let out = import_json(&env, &file);
            if depth == 4096 {
                let imported = json(&out);
                let id = imported["scan"]["id"].as_str().unwrap();
                assert_eq!(saved_files(&env).len(), before.len() + 1, "{format}");
                let saved = dirs(&index(&env, id));
                assert_eq!(saved.len(), 4097, "{format}");
                assert_eq!(saved.iter().map(|dir| dir.2).max(), Some(4096), "{format}");
                assert_eq!(saved[0].6, 4096, "{format}");
            } else {
                refused(
                    &out,
                    &file,
                    "a directory lies more than 4096 levels below the root, the deepest a \
                     gzipped file may nest: a level for each 262144 bytes of the 1073741824 it \
                     may decompress to; a file not gzipped has no such limit",
                );
                assert_eq!(saved_files(&env), before, "{format}");
            }
        }
        let file = env.tmp_dir().join(format!("{format}-deep-plain"));
        fs::write(&file, chain_of(format, 4097)).unwrap();
        let imported = json(&import_json(&env, &file));
        let id = imported["scan"]["id"].as_str().unwrap();
        assert_eq!(dirs(&index(&env, id)).len(), 4098, "{format}");
    }
}

/// A chain shaped like the 2 MB gzip that held 15 GiB, a directory in a
/// directory for each 15 bytes it decompresses to, but of 100,000 levels,
/// is refused at the depth limit, from each format, and nothing is saved.
#[test]
fn p5_sec_17_a_chain_like_the_2_mb_gzip_is_refused_and_nothing_is_saved() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    for format in ["ncdu", "gpscan"] {
        let file = env.tmp_dir().join(format!("{format}-chain.gz"));
        let gz = flate(&chain_of(format, 100_000));
        assert!(gz.len() < 100_000, "{} bytes of gzip", gz.len());
        fs::write(&file, gz).unwrap();
        let out = import_json(&env, &file);
        refused(&out, &file, "more than 4096 levels below the root");
        assert_eq!(saved_files(&env), Vec::<String>::new(), "{format}");
    }
}

/// `import - --json` with `stdin` its standard input: the output, once it
/// ends. Whatever it gives the import is written from a thread, which a
/// refusal may cut short (a broken pipe, not a failure).
fn import_stdin(env: &TestEnv, stdin: Stdio, write: Option<Vec<u8>>) -> Output {
    let mut child = env
        .cmd()
        .args(["import", "-", "--json", "--max-chars", "0"])
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let writer = write.map(|bytes| {
        let mut pipe = child.stdin.take().unwrap();
        std::thread::spawn(move || {
            let _ = std::io::Write::write_all(&mut pipe, &bytes);
        })
    });
    let out = child.wait_with_output().unwrap();
    if let Some(writer) = writer {
        writer.join().unwrap();
    }
    out
}

/// What the refusal of a tree from a pipe deeper than 4,096 levels says.
const PIPE_TOO_DEEP: &str = "a directory lies more than 4096 levels below the root, the deepest a \
                             pipe may nest: a level for each 262144 bytes of the 1073741824 read \
                             from it; a file not gzipped has no such limit";

/// A tree read from a pipe has no file's size to hold it, so it is held to
/// the cap and limits of a gzipped file, gzipped or not: a chain of 4,096
/// levels below the root imports from stdin, and one of 4,097 is refused,
/// `usage`, nothing saved; so is the chain `gzip -dc` writes of a gzipped
/// file of 100,000 levels, and the same chain read from a FIFO named by its
/// path. Stdin redirected from the regular file is that file, and imports
/// whole, as the file named does.
#[test]
fn p5_sec_17_a_tree_from_a_pipe_is_held_to_the_limits_of_a_gzipped_file() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    let stdin = Path::new("-");
    for format in ["ncdu", "gdu", "gpscan"] {
        let at = import_stdin(&env, Stdio::piped(), Some(chain_of(format, 4096)));
        let id = json(&at)["scan"]["id"].as_str().unwrap().to_owned();
        assert_eq!(dirs(&index(&env, &id)).len(), 4097, "{format}");
        let before = saved_files(&env);
        let past = import_stdin(&env, Stdio::piped(), Some(chain_of(format, 4097)));
        refused(&past, stdin, PIPE_TOO_DEEP);
        assert_eq!(saved_files(&env), before, "{format}");
        // gzip -dc FILE.gz | duscope import -
        let gz = env.tmp_dir().join(format!("{format}-chain.gz"));
        fs::write(&gz, flate(&chain_of(format, 100_000))).unwrap();
        let mut gunzip = std::process::Command::new("gzip")
            .arg("-dc")
            .arg(&gz)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let piped = Stdio::from(gunzip.stdout.take().unwrap());
        let out = import_stdin(&env, piped, None);
        let _ = gunzip.wait();
        refused(&out, stdin, PIPE_TOO_DEEP);
        assert_eq!(saved_files(&env), before, "{format}");
        // A FIFO, named by its path.
        let fifo = env.tmp_dir().join(format!("{format}-fifo"));
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        let child = env
            .cmd()
            .args([
                "import",
                fifo.to_str().unwrap(),
                "--json",
                "--max-chars",
                "0",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let path = fifo.clone();
        let bytes = chain_of(format, 4097);
        let writer = std::thread::spawn(move || {
            let mut pipe = fs::OpenOptions::new().write(true).open(path).unwrap();
            let _ = std::io::Write::write_all(&mut pipe, &bytes);
        });
        let out = child.wait_with_output().unwrap();
        writer.join().unwrap();
        refused(&out, &fifo, PIPE_TOO_DEEP);
        assert_eq!(saved_files(&env), before, "{format}");
        // Stdin from the regular file: a file, read whole.
        let plain = env.tmp_dir().join(format!("{format}-deep-plain"));
        fs::write(&plain, chain_of(format, 4097)).unwrap();
        let from_file = import_stdin(&env, Stdio::from(fs::File::open(&plain).unwrap()), None);
        let id = json(&from_file)["scan"]["id"].as_str().unwrap().to_owned();
        assert_eq!(dirs(&index(&env, &id)).len(), 4098, "{format}");
    }
}

/// Anything read that is not a regular file has no size to hold the tree
/// it describes, not only a pipe or a FIFO: a socket on stdin is held to
/// the limits of a gzipped file too. A chain of 4,096 levels below the
/// root imports from it, and one of 4,097 is refused, `usage`, nothing
/// saved, from each format.
#[test]
fn p5_sec_17_a_tree_from_a_socket_is_held_to_the_limits_of_a_gzipped_file() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    let stdin = Path::new("-");
    let through_a_socket = |bytes: Vec<u8>| {
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        // Closed as it ends, so that the import reads the end of the stream.
        let writer = std::thread::spawn(move || {
            let _ = std::io::Write::write_all(&mut ours, &bytes);
        });
        let out = import_stdin(&env, Stdio::from(OwnedFd::from(theirs)), None);
        writer.join().unwrap();
        out
    };
    for format in ["ncdu", "gdu", "gpscan"] {
        let at = through_a_socket(chain_of(format, 4096));
        let id = json(&at)["scan"]["id"].as_str().unwrap().to_owned();
        assert_eq!(dirs(&index(&env, &id)).len(), 4097, "{format}");
        let before = saved_files(&env);
        let past = through_a_socket(chain_of(format, 4097));
        refused(&past, stdin, PIPE_TOO_DEEP);
        assert_eq!(saved_files(&env), before, "{format}");
    }
}

/// A refusal for a limit of a gzipped file or a pipe says how a tree that
/// large imports (from a file not gzipped) and leaves the choice to the
/// person (`fixable_by` `user`): following its hint imports the tree. A
/// refusal of a file that is not what its format says keeps its own hint,
/// for an agent.
#[test]
fn p5_sec_17_a_refusal_for_a_limit_hints_at_a_file_not_gzipped_for_the_person() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    let hint = "Rerun duscope import on the export saved to a file, not gzipped, if you trust it";
    let error = |out: &Output| -> Value {
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"].clone()
    };
    let gz = env.tmp_dir().join("deep.json.gz");
    fs::write(&gz, flate(&chain_of("ncdu", 4097))).unwrap();
    let piped = import_stdin(&env, Stdio::piped(), Some(chain_of("ncdu", 4097)));
    for out in [import_json(&env, &gz), piped] {
        let error = error(&out);
        assert_eq!(error["code"], "usage", "{error}");
        assert_eq!(error["hint"], hint, "{error}");
        assert_eq!(error["fixable_by"], "user", "{error}");
        assert_eq!(error["retryable"], false, "{error}");
    }
    // The hint, followed: gzip -dc deep.json.gz > deep.json.
    let plain = env.tmp_dir().join("deep.json");
    let gunzipped = std::process::Command::new("gzip")
        .arg("-dc")
        .arg(&gz)
        .output()
        .unwrap();
    assert!(gunzipped.status.success());
    fs::write(&plain, gunzipped.stdout).unwrap();
    let id = json(&import_json(&env, &plain))["scan"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(dirs(&index(&env, &id)).len(), 4098);
    // A file that is not a tree: the agent's to fix.
    let twice = env.tmp_dir().join("twice.json.gz");
    let body = br#"[1,2,{"progname":"ncdu"},[{"name":"/t"},{"name":"x"},{"name":"x"}]]"#;
    fs::write(&twice, flate(body)).unwrap();
    let error = error(&import_json(&env, &twice));
    assert_eq!(
        error["hint"],
        "Rerun duscope import with --format naming the tool that wrote the file"
    );
    assert_eq!(error["fixable_by"], "agent", "{error}");
}

/// ncdu 1.19's export of a tree as `ncdu -0 -o FILE` writes it, its
/// default: no `mtime`, `uid`, `gid` or `mode`; its root renamed.
const NCDU_DEFAULT: &str = r#"[1,2,{"progname":"ncdu","progver":"1.19","timestamp":2114380800},
[{"name":"/srv/tree","asize":4096,"dsize":4096,"dev":2049},
{"name":"today.bin","asize":3000000,"dsize":3002368},
{"name":"one","asize":10,"dsize":4096,"ino":9,"hlnkc":true},
{"name":"two","asize":10,"dsize":4096,"ino":9,"hlnkc":true},
[{"name":"sub","asize":4096,"dsize":4096},
{"name":"fresh.dat","asize":1000000,"dsize":1003520},
{"name":"old-2019.iso","asize":1500000,"dsize":1503232}]]]
"#;

/// The same tree as `ncdu -0 -e -o FILE` writes it, a day before the
/// tests' clock but `old-2019.iso`.
const NCDU_EXTENDED: &str = r#"[1,2,{"progname":"ncdu","progver":"1.19","timestamp":2114380800},
[{"name":"/srv/tree","asize":4096,"dsize":4096,"dev":2049,"uid":1000,"gid":1000,"mode":16893,"mtime":2114294400},
{"name":"today.bin","asize":3000000,"dsize":3002368,"uid":1000,"gid":1000,"mode":33204,"mtime":2114294400},
{"name":"one","asize":10,"dsize":4096,"ino":9,"hlnkc":true,"uid":0,"gid":0,"mode":33188,"mtime":2114294400},
{"name":"two","asize":10,"dsize":4096,"ino":9,"hlnkc":true,"uid":0,"gid":0,"mode":33188,"mtime":2114294400},
[{"name":"sub","asize":4096,"dsize":4096,"uid":1000,"gid":1000,"mode":16893,"mtime":2114294400},
{"name":"fresh.dat","asize":1000000,"dsize":1003520,"uid":1000,"gid":1000,"mode":33204,"mtime":2114294400},
{"name":"old-2019.iso","asize":1500000,"dsize":1503232,"uid":1000,"gid":1000,"mode":33204,"mtime":1551441600}]]]
"#;

/// A `.gpscan` of a tree whose elements lack `modified`.
const GPSCAN_UNDATED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<GrandPerspectiveScanDump appVersion="3.8.1" formatVersion="7">
<ScanInfo volumePath="/srv" scanTime="2037-01-01T00:00:00Z" fileSizeMeasure="physical">
<Folder name="tree"><File name="a" size="10"/><Folder name="sub"><File name="inner" size="7"/></Folder></Folder>
</ScanInfo>
</GrandPerspectiveScanDump>
"#;

/// `text` imported from a file named `name`; the saved scan's id.
fn imported(env: &TestEnv, name: &str, text: &str) -> String {
    let file = env.tmp_dir().join(name);
    fs::write(&file, text).unwrap();
    let out = json(&run(env, &["import", file.to_str().unwrap(), "--json"]));
    out["scan"]["id"].as_str().unwrap().to_owned()
}

/// `out` is the failure `attrs_not_collected`, exit 1, whose message
/// starts with `message` and whose hint holds `hint`.
fn not_collected(out: &Output, message: &str, hint: &str) {
    assert_eq!(
        out.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    let error: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(error["error"]["code"], "attrs_not_collected", "{error}");
    let text = error["error"]["message"].as_str().unwrap();
    assert!(text.starts_with(message), "{text}");
    let hinted = error["error"]["hint"].as_str().unwrap();
    assert!(hinted.contains(hint), "{hinted}");
}

/// ncdu writes no modification time without `-e`, nor a `.gpscan`
/// without `modified`: every age question on such an import refuses,
/// naming what it asked and `ncdu -e`, where it answered on times of 1970.
/// A question of no age answers.
#[test]
fn p5_core_32a_every_age_question_refuses_an_import_without_times() {
    let env = TestEnv::new();
    let ncdu = imported(&env, "default.json", NCDU_DEFAULT);
    let gpscan = imported(&env, "undated.gpscan", GPSCAN_UNDATED);
    for id in [&ncdu, &gpscan] {
        for (asked, args) in [
            ("stale", &["stale"][..]),
            ("stale", &["stale", "--older-than", "1d", "--min-size", "0"]),
            ("--older-than", &["top", "--files", "--older-than", "30d"]),
            ("--newer-than", &["top", "--newer-than", "1d"]),
            ("--since", &["tree", "--since", "2026-01-01"]),
            ("--until", &["by-type", "--until", "2026-01-01"]),
            ("--sort mtime", &["top", "--files", "--sort", "mtime"]),
            ("--older-than", &["caches", "--older-than", "30d"]),
        ] {
            let mut args = args.to_vec();
            args.extend(["--scan", id, "--json"]);
            not_collected(
                &run(&env, &args),
                &format!("{asked} needs modification times, and saved scan {id} holds none"),
                "ncdu -e -o FILE",
            );
        }
        for args in [&["top", "--files"][..], &["tree"], &["summary"]] {
            let mut args = args.to_vec();
            args.extend(["--scan", id, "--json"]);
            assert_eq!(json(&run(&env, &args))["ok"], true, "{args:?}");
        }
    }
}

/// An import with times judges them, and no change time, which no file
/// it reads holds: `stale` lists by the modification time alone and
/// warns that it did; `--time ctime` refuses. Its ncdu export writes the
/// times and owners it holds, and a default import's writes neither, and
/// `scans --check` reads it.
#[test]
fn p5_core_32a_an_import_answers_on_what_it_holds() {
    let env = TestEnv::new();
    let id = imported(&env, "extended.json", NCDU_EXTENDED);
    let out = json(&run(
        &env,
        &["stale", "--scan", &id, "--min-size", "0", "--json"],
    ));
    let names: Vec<&str> = out["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["path"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["/srv/tree/sub/old-2019.iso"], "{out}");
    let warnings = out["warnings"].as_array().unwrap();
    assert!(
        warnings.iter().any(|w| w["code"] == "attrs_not_collected"
            && w["message"]
                .as_str()
                .unwrap()
                .ends_with("stale judged the modification times alone")),
        "{out}"
    );
    not_collected(
        &run(
            &env,
            &[
                "top",
                "--files",
                "--time",
                "ctime",
                "--older-than",
                "1d",
                "--scan",
                &id,
                "--json",
            ],
        ),
        &format!("--time ctime needs change times, and saved scan {id} holds none"),
        "--time mtime",
    );
    let old = json(&run(
        &env,
        &[
            "top",
            "--files",
            "--older-than",
            "30d",
            "--scan",
            &id,
            "--json",
        ],
    ));
    assert_eq!(old["entries"].as_array().unwrap().len(), 1, "{old}");
    let export = |id: &str| {
        String::from_utf8(ok(&run(
            &env,
            &["export", "--scan", id, "--format", "ncdu"],
        )))
        .unwrap()
    };
    let extended = export(&id);
    assert!(
        extended.contains(r#""mode":33204,"mtime":1551441600"#),
        "{extended}"
    );
    // ncdu 1 marks the two links without a count: none is written back.
    assert_eq!(
        extended.matches(r#""ino":9,"hlnkc":true,"uid""#).count(),
        2,
        "{extended}"
    );
    let default = export(&imported(&env, "default.json", NCDU_DEFAULT));
    assert!(
        !default.contains("mtime") && !default.contains("mode"),
        "{default}"
    );
    // `scans --check` reads the import's directories, which hold no change
    // time, and counts them as changed: nothing proves them unchanged.
    let out = run(&env, &["scans", "--check", &id, "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let check: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(check["entries"][0]["quick_check"], "ok", "{check}");
    assert_eq!(check["entries"][0]["structurally_stale"], true, "{check}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("is stale: its tree changed"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// `export --format qdirstat` needs each entry's owner and mode, which an
/// import of ncdu's `-e` holds: of one without them it refuses, naming
/// `ncdu -e` first, where it named `--attrs full`, which no import takes.
#[test]
fn p5_core_32a_qdirstat_export_of_an_import_needs_its_owners() {
    let env = TestEnv::new();
    let default = imported(&env, "default.json", NCDU_DEFAULT);
    // The failure goes to stderr: stdout is the format's.
    let out = run(
        &env,
        &["export", "--scan", &default, "--format", "qdirstat"],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!(
            "export --format qdirstat needs each entry's owner and mode, and saved scan \
             {default} holds none"
        )) && stderr.contains("hint: Export the tree again with ncdu -e -o FILE"),
        "{stderr}"
    );
    let extended = imported(&env, "extended.json", NCDU_EXTENDED);
    let cache = String::from_utf8(ok(&run(
        &env,
        &["export", "--scan", &extended, "--format", "qdirstat"],
    )))
    .unwrap();
    assert!(cache.contains("\t1000\t1000\t0664\t"), "{cache}");
}

/// A `.gpscan` is saved in the measure it names, which `scan_meta`
/// records; one measured by tally is refused and nothing is saved.
#[test]
fn p5_core_32a_a_gpscan_is_saved_in_the_measure_it_names() {
    let env = TestEnv::new();
    let gpscan = GPSCAN_UNDATED;
    for (measure, kind) in [("logical", "apparent"), ("physical", "allocated")] {
        let text = gpscan.replace(
            r#"fileSizeMeasure="physical""#,
            &format!(r#"fileSizeMeasure="{measure}""#),
        );
        let id = imported(&env, &format!("{measure}.gpscan"), &text);
        let db = index(&env, &id);
        assert_eq!(meta(&db, "size_measure"), kind, "{measure}");
        assert_eq!(meta(&db, "size_kind"), kind, "{measure}");
    }
    let before = saved_files(&env);
    let file = env.tmp_dir().join("tally.gpscan");
    fs::write(
        &file,
        gpscan.replace(
            r#"fileSizeMeasure="physical""#,
            r#"fileSizeMeasure="tally""#,
        ),
    )
    .unwrap();
    refused(
        &import_json(&env, &file),
        &file,
        "the .gpscan measures its files by tally",
    );
    assert_eq!(saved_files(&env), before);
}

/// What an import does not hold is null in the rows: `stale`'s and
/// `explain`'s `ctime` for every entry, and `nlink` for a hard link ncdu 1
/// lists without its count, where they gave the modification time and 2.
#[test]
fn p5_core_32a_stale_and_explain_give_null_where_an_import_holds_none() {
    let env = TestEnv::new();
    let id = imported(&env, "extended.json", NCDU_EXTENDED);
    let stale = json(&run(
        &env,
        &["stale", "--scan", &id, "--min-size", "0", "--json"],
    ));
    let row = &stale["entries"][0];
    assert_eq!(row["path"], "/srv/tree/sub/old-2019.iso", "{stale}");
    assert_eq!(row["mtime"], "2019-03-01T12:00:00Z", "{stale}");
    assert!(
        row["ctime"].is_null() && row.get("ctime").is_some(),
        "{stale}"
    );
    assert_eq!(row["nlink"], 1, "{stale}");
    let explain = |path: &str| json(&run(&env, &["explain", path, "--scan", &id, "--json"]));
    let one = explain("/srv/tree/one");
    let result = &one["result"];
    assert!(
        result["ctime"].is_null() && result.get("ctime").is_some(),
        "{one}"
    );
    assert!(
        result["nlink"].is_null() && result.get("nlink").is_some(),
        "{one}"
    );
    assert_eq!(explain("/srv/tree/today.bin")["result"]["nlink"], 1);
}

/// ncdu `-e`'s export of `root` and the file `name` in it, as they are now.
fn exported_now(root: &Path, name: &str) -> String {
    let entry = |path: &Path, name: &str| {
        let stat = fs::symlink_metadata(path).unwrap();
        json!({
            "name": name, "asize": stat.len(), "dsize": stat.blocks() * 512,
            "uid": stat.uid(), "gid": stat.gid(), "mode": stat.mode(), "mtime": stat.mtime(),
        })
    };
    let mut top = entry(root, root.to_str().unwrap());
    top["dev"] = fs::symlink_metadata(root).unwrap().dev().into();
    json!([
        1,
        2,
        {"progname": "ncdu", "progver": "1.19", "timestamp": 2_114_380_800},
        [top, entry(&root.join(name), name)],
    ])
    .to_string()
}

/// No import holds a change time, so `clean` cannot tell a file is the one
/// the import's file listed, and does not take it to be: one whose size,
/// blocks and modification time all match is priced from disk with a
/// warning in a dry run, and `duscope_delete` refuses it, by the handle
/// `explain` gave, as changed. Nothing moves.
#[test]
fn p5_core_32a_clean_takes_no_imported_file_for_the_one_listed() {
    let env = TestEnv::new();
    let root = env.tmp_dir().join("live");
    let file = root.join("old.iso");
    fs::create_dir(&root).unwrap();
    fs::write(&file, vec![7u8; 1500]).unwrap();
    // A whole second, as ncdu writes it.
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_551_441_600))
        .unwrap();
    let id = imported(&env, "live.json", &exported_now(&root, "old.iso"));
    let path = file.to_str().unwrap();
    let out = run(&env, &["clean", path, "--scan", &id, "--json"]);
    assert_eq!(out.status.code(), Some(1));
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(value["error"]["code"], "confirmation_required", "{value}");
    assert_eq!(
        value["warnings"][0]["code"], "changed_since_scan",
        "{value}"
    );
    let item = &value["result"]["plan"]["items"][0];
    assert_eq!(item["frees_kind"], "upper_bound", "{value}");
    let facts = json(&run(&env, &["explain", path, "--scan", &id, "--json"]));
    let delete = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
            },
            "name": "duscope_delete",
            "arguments": {
                "dry_run": true,
                "items": [{
                    "path": path,
                    "handle": facts["result"]["handle"],
                    "expect_bytes": facts["result"]["freeable_now_bytes"],
                }],
            },
        },
    });
    let mut server = env
        .cmd()
        .args(["mcp", "--roots", root.to_str().unwrap(), "--allow-delete"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(server.stdin.take().unwrap(), "{delete}").unwrap();
    let out = server.wait_with_output().unwrap();
    let response: Value = serde_json::from_slice(&out.stdout).unwrap();
    let result = &response["result"];
    assert_eq!(result["isError"], true, "{response}");
    let error = &result["structuredContent"]["error"];
    assert_eq!(error["code"], "path_changed", "{response}");
    assert!(file.exists());
}

/// The gpscan export of an import whose file held no times writes no date,
/// as that file did, where it wrote 1970: an import of the export holds no
/// times either, and refuses an age question. That of an import with times
/// writes them.
#[test]
fn p5_core_32a_a_gpscan_export_dates_nothing_its_import_did_not_hold() {
    let env = TestEnv::new();
    for (name, text, dated) in [
        ("default.json", NCDU_DEFAULT, false),
        ("extended.json", NCDU_EXTENDED, true),
    ] {
        let id = imported(&env, name, text);
        let file = env.tmp_dir().join(format!("{name}.gpscan"));
        let to = file.to_str().unwrap();
        ok(&run(
            &env,
            &["export", "--scan", &id, "--format", "gpscan", "-o", to],
        ));
        let mut xml = String::new();
        flate2::read::GzDecoder::new(fs::File::open(&file).unwrap())
            .read_to_string(&mut xml)
            .unwrap();
        for attribute in [" created=\"", " modified=\""] {
            assert_eq!(xml.contains(attribute), dated, "{xml}");
        }
        let again = json(&run(&env, &["import", to, "--json"]));
        let again = again["scan"]["id"].as_str().unwrap();
        let stale = run(
            &env,
            &["stale", "--scan", again, "--min-size", "0", "--json"],
        );
        if dated {
            assert!(
                xml.contains(r#"<File name="old-2019.iso" size="1503232" created="2019-03-01T12:00:00Z" modified="2019-03-01T12:00:00Z"/>"#),
                "{xml}"
            );
            assert_eq!(json(&stale)["entries"][0]["mtime"], "2019-03-01T12:00:00Z");
        } else {
            not_collected(
                &stale,
                &format!("stale needs modification times, and saved scan {again} holds none"),
                "ncdu -e -o FILE",
            );
        }
    }
}

/// The hint to name the format with `--format` is given where the import
/// told the format from the file; where `--format` named it, the hint is
/// to let the import tell it. A refusal for a limit keeps its own hint,
/// the person's, with `--format` too.
#[test]
fn p5_core_26a_the_format_hint_only_where_the_format_was_guessed() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    let error = |args: &[&str]| -> Value {
        let out = run(&env, args);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"].clone()
    };
    let guessed = "Rerun duscope import with --format naming the tool that wrote the file";
    let named = "Rerun duscope import without --format if another tool may have written the file";
    let twice = env.tmp_dir().join("twice.json");
    let body = br#"[1,2,{"progname":"ncdu"},[{"name":"/t"},{"name":"x"},{"name":"x"}]]"#;
    fs::write(&twice, body).unwrap();
    let gpscan = env.tmp_dir().join("tree.gpscan");
    fs::write(&gpscan, GPSCAN_UNDATED).unwrap();
    let (twice, gpscan) = (twice.to_str().unwrap(), gpscan.to_str().unwrap());
    for (file, format) in [(twice, "ncdu"), (gpscan, "ncdu"), (twice, "gpscan")] {
        let error = error(&["import", file, "--format", format, "--json"]);
        assert_eq!(error["code"], "usage", "{error}");
        assert_eq!(error["hint"], named, "{format}: {error}");
        assert_eq!(error["fixable_by"], "agent", "{error}");
    }
    let error_guessed = error(&["import", twice, "--json"]);
    assert_eq!(error_guessed["hint"], guessed, "{error_guessed}");
    // Past a limit of a gzipped file: the person's, as without --format.
    let gz = env.tmp_dir().join("deep.json.gz");
    fs::write(&gz, flate(&chain_of("ncdu", 4097))).unwrap();
    let limit = error(&["import", gz.to_str().unwrap(), "--format", "ncdu", "--json"]);
    assert_eq!(
        limit["hint"],
        "Rerun duscope import on the export saved to a file, not gzipped, if you trust it"
    );
    assert_eq!(limit["fixable_by"], "user", "{limit}");
}

/// A relative root within the longest path a saved scan reads as the file
/// gives it, but past it once joined to the working directory, is refused
/// with the hint every other refusal of the file gives: to leave
/// `--format` out where it named the format, to name it where the import
/// told it.
#[test]
fn p5_core_26a_a_root_too_long_once_joined_hints_as_the_files_refusals_do() {
    let env = TestEnv::new();
    fs::create_dir_all(env.tmp_dir()).unwrap();
    // 4,095 bytes: within the 4,096 a saved scan reads, as the file gives
    // it; more once joined to any absolute directory.
    let root = vec!["x"; 2048].join("/");
    let file = env.tmp_dir().join("long-root.json");
    fs::write(
        &file,
        format!(r#"[1,2,{{"progname":"ncdu"}},[{{"name":"{root}"}}]]"#),
    )
    .unwrap();
    let file = file.to_str().unwrap();
    for (args, hint) in [
        (
            vec!["import", file, "--format", "ncdu", "--json"],
            "Rerun duscope import without --format if another tool may have written the file",
        ),
        (
            vec!["import", file, "--json"],
            "Rerun duscope import with --format naming the tool that wrote the file",
        ),
    ] {
        let out = run(&env, &args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        let error = serde_json::from_slice::<Value>(&out.stdout).unwrap()["error"].clone();
        let message = error["message"].as_str().unwrap();
        assert!(
            message.contains("the root's path") && message.contains("more than 4096"),
            "{args:?}: {error}"
        );
        assert_eq!(error["hint"], hint, "{args:?}: {error}");
    }
}

/// `summary --json` of the saved scan `id`: its scan block.
fn scan_block(env: &TestEnv, id: &str) -> Value {
    json(&run(env, &["summary", "--scan", id, "--json"]))["scan"].clone()
}

/// Every entry that is not a directory: its id, name and kind.
fn kinds(db: &Connection) -> Vec<(u32, Vec<u8>, String)> {
    let mut stmt = db
        .prepare("SELECT id, name, kind FROM files ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// `diff` of the saved scans `old` and `new` finds nothing changed but
/// the files named `shrunk`, each down to no bytes, and no net change.
fn unchanged(env: &TestEnv, old: &str, new: &str, shrunk: &[&str]) {
    let diff = json(&run(env, &["diff", old, new, "--json"]));
    let mut names: Vec<&str> = diff["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            assert_eq!(
                (&e["change"], &e["new_bytes"]),
                (&json!("shrunk"), &json!(0)),
                "{diff}"
            );
            e["name"].as_str().unwrap()
        })
        .collect();
    names.sort_unstable();
    assert_eq!(names, shrunk, "{diff}");
    for field in ["net_bytes", "added_count", "removed_count"] {
        assert_eq!(diff["diff"][field], 0, "{field}: {diff}");
    }
}

/// The round trip's tree, canonical: a directory an exclude leaves out
/// (`skip`) and a cache its `CACHEDIR.TAG` marks, a hard link, a symbolic
/// link, a file dated 2300, and a name with U+FFFE where the filesystem
/// takes one.
fn trip_tree(env: &TestEnv) -> PathBuf {
    let root = env.tmp_dir().join("trip");
    for (path, size) in [
        ("a.bin", 50_000),
        ("keep/b.txt", 3000),
        ("skip/c.bin", 9000),
        ("cache/d.bin", 7000),
        ("late.bin", 100),
    ] {
        let file = root.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, vec![b'x'; size]).unwrap();
    }
    // A cache its CACHEDIR.TAG marks.
    fs::write(
        root.join("cache/CACHEDIR.TAG"),
        b"Signature: 8a477f597d28d172789f06886806bc55\n",
    )
    .unwrap();
    fs::hard_link(root.join("a.bin"), root.join("keep/a-link.bin")).unwrap();
    symlink("a.bin", root.join("lnk")).unwrap();
    // 2300-01-01.
    let late = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(10_413_792_000);
    let file = fs::File::options()
        .write(true)
        .open(root.join("late.bin"))
        .unwrap();
    if file.set_modified(late).is_err() {
        duscope_testkit::skip("the filesystem refuses a time past 2262");
    }
    // APFS takes no noncharacter in a name, as it takes no name that is not
    // UTF-8; a filesystem of names of any bytes takes it.
    if fs::write(root.join("odd\u{fffe}.txt"), b"odd").is_err() {
        assert!(
            !env.fixtures().built("non-utf8-names"),
            "the fixtures hold a name that is not UTF-8, this directory refused U+FFFE"
        );
        eprintln!("skipped: the filesystem refuses U+FFFE in a name");
    }
    fs::canonicalize(root).unwrap()
}

/// The directories a scan block lists as excluded: their paths and why.
fn excluded_of(block: &Value) -> Vec<(String, String)> {
    block["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["path"].as_str().unwrap().to_owned(),
                e["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

/// A tree through ncdu's JSON and back is the scan it came from: a
/// directory an exclude kept the scan out of and a cache directory (whose
/// mark comes back as a pattern's), a symbolic link, a hard link, a name
/// with U+FFFE where the filesystem takes one, a time past 2262 (saved as
/// the walk saturates it), and clones where the filesystem makes them.
/// Every directory with its totals, every entry with its kind, and the
/// excluded directories and their count come back; `diff` finds nothing
/// changed but each clone charged elsewhere, shrunk to no bytes. Through a
/// `.gpscan`, the total is the bytes the scan charged the files (a
/// `.gpscan` holds no directory's own), and `diff` finds nothing changed.
#[test]
fn p5_core_26a_a_round_trip_gives_back_the_scans_totals() {
    let env = TestEnv::new();
    let root = trip_tree(&env);
    let clones = fs::canonicalize(env.fixtures().path("cases/clones")).unwrap();
    let leave_out = ["--exclude", "skip", "--exclude-caches"];
    for (root, options) in [(&root, &leave_out[..]), (&clones, &[])] {
        let path = root.to_str().unwrap();
        let mut args = vec!["scan", path, "--save", "--json"];
        args.extend(options);
        let scan = json(&run(&env, &args))["scan"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let scan_db = index(&env, &scan);
        let ncdu = env.tmp_dir().join("trip.json");
        let to = ncdu.to_str().unwrap();
        ok(&run(
            &env,
            &["export", "--scan", &scan, "--format", "ncdu", "-o", to],
        ));
        let back = json(&run(&env, &["import", to, "--json"]))["scan"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let back_db = index(&env, &back);
        assert_eq!(dirs(&back_db), dirs(&scan_db), "{path}");
        assert_eq!(kinds(&back_db), kinds(&scan_db), "{path}");
        let (was, is) = (scan_block(&env, &scan), scan_block(&env, &back));
        for field in [
            "total_allocated_bytes",
            "total_apparent_bytes",
            "file_count",
            "dir_count",
            "error_count",
            "excluded_count",
        ] {
            assert_eq!(is[field], was[field], "{path}, {field}");
        }
        // The cache's mark comes back as a pattern's.
        let mut expected = excluded_of(&was);
        for (_, reason) in &mut expected {
            if reason == "excluded_cache" {
                "excluded".clone_into(reason);
            }
        }
        assert_eq!(excluded_of(&is), expected, "{path}");
        let expected_count = if options.is_empty() { 0 } else { 2 };
        assert_eq!(expected.len(), expected_count, "{path}");
        // Clones the scan charged once: every other member, and each link
        // of its inode, carries no bytes on disk in the export, which
        // `diff` shows as each shrunk to none, the totals unchanged.
        let mut elsewhere: Vec<String> = scan_db
            .prepare("SELECT name FROM files WHERE charged = 0 AND kind = 'file' AND nlink = 1")
            .unwrap()
            .query_map([], |r| r.get::<_, Vec<u8>>(0))
            .unwrap()
            .map(|name| String::from_utf8(name.unwrap()).unwrap())
            .collect();
        elsewhere.sort_unstable();
        let grouped: i64 = scan_db
            .query_row("SELECT COUNT(*) FROM clones", [], |r| r.get(0))
            .unwrap();
        if grouped > 0 {
            assert_eq!(elsewhere.len(), 2, "{elsewhere:?}");
            let text = fs::read_to_string(&ncdu).unwrap();
            let members = text
                .lines()
                .filter(|line| line.contains(".img\"") && line.contains("\"dsize\":0,"))
                .count();
            assert_eq!(members, 2, "{text}");
        } else {
            assert_eq!(elsewhere, Vec::<String>::new());
        }
        let shrunk: Vec<&str> = elsewhere.iter().map(String::as_str).collect();
        unchanged(&env, &scan, &back, &shrunk);
        // Through a .gpscan: the bytes the scan charged the files.
        let gpscan = env.tmp_dir().join("trip.gpscan");
        let to = gpscan.to_str().unwrap();
        ok(&run(
            &env,
            &["export", "--scan", &scan, "--format", "gpscan", "-o", to],
        ));
        let held = json(&run(&env, &["import", to, "--json"]))["scan"]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let charged: i64 = scan_db
            .query_row(
                "SELECT SUM(allocated) FROM files WHERE charged = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dirs(&index(&env, &held))[0].3, charged, "{path}");
        unchanged(&env, &scan, &held, &[]);
    }
}
