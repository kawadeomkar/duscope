//! P2-CLI-03: `import` of ncdu's and gdu's JSON and of `GrandPerspective`'s
//! `.gpscan`: an export imported again holds the scan's directory totals;
//! gdu's cumulative sizes are added up again from the entries; an import
//! is read where `--scan` names it, not in place of a scan; the errors.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use duscope_testkit::{TestEnv, golden, normalize};
use rusqlite::Connection;
use serde_json::Value;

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
<Folder name="{folder}"><File name="{name}" size="10"/><Folder name="sub"><File name="inner" size="7"/></Folder></Folder>
</ScanInfo>
</GrandPerspectiveScanDump>
"#
        )
        .into_bytes();
    }
    format!(
        r#"[1,2,{{"progname":"{format}","progver":"2.4","timestamp":2114380800}},
[{{"name":"{root}","asize":4096,"dsize":4096}},
{{"name":"{name}","asize":10,"dsize":4096}},
[{{"name":"sub","asize":4096,"dsize":4096}},{{"name":"inner","asize":7,"dsize":4096}}]]]"#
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
