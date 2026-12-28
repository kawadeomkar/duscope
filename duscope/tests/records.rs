//! P5-CLI-08: records a reader can split. Every `--plain` record splits on
//! its tabs back into its fields, whatever bytes a name holds, by the rule
//! the README states; every line of `--format ndjson` names its kind in
//! `type` and passes `schemas/envelope/ndjson.schema.json`; `diff`'s stream
//! names both scans and carries the totals; `query --plain` writes its
//! heading only with `--header`, as every list does.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use duscope_testkit::TestEnv;
use proptest::prelude::*;
use serde_json::Value;

fn os(s: &str) -> &OsStr {
    OsStr::new(s)
}

/// `duscope <args>`.
fn run(env: &TestEnv, args: &[&OsStr]) -> Output {
    env.cmd().args(args).output().unwrap()
}

/// `out`'s stdout, checked to have succeeded.
fn ok(out: Output, what: &str) -> Vec<u8> {
    assert!(
        out.status.success(),
        "{what}: {:?}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

/// A field read back by the README's rule: `\\` is a backslash; `\x` and
/// the lowercase hex code point of an escaped character, two digits for a
/// control character, three for U+061C, four for the others (which start
/// `20` or `fe`); anything else as it is.
fn unescape(field: &str) -> String {
    let mut text = String::new();
    let mut rest = field;
    while let Some(at) = rest.find('\\') {
        text.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix("\\\\") {
            text.push('\\');
            rest = after;
            continue;
        }
        let hex = rest
            .strip_prefix("\\x")
            .expect("a backslash starts an escape");
        let digits = match &hex[..2] {
            "61" => 3,
            "20" | "fe" => 4,
            _ => 2,
        };
        let code = u32::from_str_radix(&hex[..digits], 16).unwrap();
        text.push(char::from_u32(code).unwrap());
        rest = &hex[digits..];
    }
    text.push_str(rest);
    text
}

/// `--plain`'s `bytes`, each record ended by `end`, split on its tabs and
/// each field read back ([`unescape`]).
fn records(bytes: &[u8], end: u8) -> Vec<Vec<String>> {
    if bytes.is_empty() {
        return Vec::new();
    }
    assert_eq!(
        bytes.last(),
        Some(&end),
        "{}",
        String::from_utf8_lossy(bytes)
    );
    bytes[..bytes.len() - 1]
        .split(|&b| b == end)
        .map(|record| {
            assert!(
                !record.contains(&b'\n') && !record.contains(&0),
                "{record:?}"
            );
            std::str::from_utf8(record)
                .unwrap()
                .split('\t')
                .map(unescape)
                .collect()
        })
        .collect()
}

/// `path` as UTF-8, a byte that is not shown as U+FFFD: what JSON's `path`
/// and a `--plain` field read back hold.
fn lossy(path: &Path) -> String {
    String::from_utf8_lossy(path.as_os_str().as_bytes()).into_owned()
}

/// A name's bytes: arbitrary but for `/` and NUL, weighted towards what a
/// record's shape rests on (a tab, a newline, a backslash, a comma) and what
/// is escaped (ESC, C1, the bidirectional, zero-width and separator
/// characters, a byte that is not UTF-8).
fn name_bytes() -> impl Strategy<Value = Vec<u8>> {
    let piece = prop_oneof![
        any::<u8>()
            .prop_filter("a name holds no / or NUL", |b| !matches!(b, b'/' | 0))
            .prop_map(|b| vec![b]),
        prop::sample::select(vec![
            &b"\t"[..],
            b"\n",
            b"\\",
            b"\\x1b",
            b",",
            b"\x1b[31m",
            b"\xc2\x9b",
            b"\x7f",
            b"\xd8\x9c",
            b"\xe2\x80\x8b",
            b"\xe2\x80\xae",
            b"\xe2\x80\xa8",
            b"\xef\xbb\xbf",
            b"\xff",
            b"\xe2\x80",
            "é写".as_bytes(),
        ])
        .prop_map(<[u8]>::to_vec),
    ];
    prop::collection::vec(piece, 1..10).prop_map(|pieces| pieces.concat())
}

/// Every file under `dir`, as the filesystem names it.
fn files_under(dir: &Path, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            files_under(&entry.path(), into);
        } else {
            into.push(entry.path());
        }
    }
}

/// `root` with a file for each of `names` the filesystem takes, a project
/// whose folder is named by the first name it takes, and a cache in it:
/// how many names were not UTF-8, and the project's folder.
fn named_tree(root: &Path, names: &[Vec<u8>]) -> (usize, Option<PathBuf>) {
    fs::create_dir_all(root).unwrap();
    let mut not_utf8 = 0;
    let mut project = None;
    for (i, name) in names.iter().enumerate() {
        // A number first: each name differs, and none is `.` or `..`.
        let name = [format!("{i}-").into_bytes(), name.clone()].concat();
        let path = root.join(OsStr::from_bytes(&name));
        // APFS takes only UTF-8.
        if fs::write(&path, vec![b'x'; 100 + i]).is_err() {
            continue;
        }
        not_utf8 += usize::from(std::str::from_utf8(&name).is_err());
        if project.is_none() {
            let dir = root.join(OsStr::from_bytes(&[b"p-", &name[..]].concat()));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("package.json"), "{}").unwrap();
            fs::create_dir_all(dir.join("node_modules/m")).unwrap();
            fs::write(
                dir.join("node_modules/m").join(OsStr::from_bytes(&name)),
                [0u8; 4096],
            )
            .unwrap();
            project = Some(dir);
        }
    }
    (not_utf8, project)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8))]

    /// Names of arbitrary bytes on disk, through `top`, `caches` and
    /// `query --sql`, with and without `-0`: every record splits into as
    /// many fields as the heading names, and each path read back is the
    /// file's, as `--json`'s `path` gives it. On Linux names that are not
    /// UTF-8 are among them; APFS refuses those, and takes the rest.
    #[test]
    fn p5_cli_08_plain_records_of_names_on_disk_split_back_into_their_fields(
        names in prop::collection::vec(name_bytes(), 2..7),
    ) {
        let env = TestEnv::new();
        let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
        let (not_utf8, project) = named_tree(&root, &names);
        if std::env::consts::OS == "linux" {
            prop_assert_eq!(not_utf8, names.iter().filter(|n| std::str::from_utf8(n).is_err()).count());
        }
        let mut files = Vec::new();
        files_under(&root, &mut files);
        let mut expected: Vec<String> = files.iter().map(|p| lossy(p)).collect();
        expected.sort();
        ok(run(&env, &[os("scan"), root.as_os_str(), os("--save"), os("--json")]), "scan");

        // top --files, every row, NUL-ended, with the heading.
        let top = ok(
            run(&env, &[os("top"), root.as_os_str(), os("--files"), os("--all"), os("--no-scan"),
                os("--plain"), os("-0"), os("--header")]),
            "top",
        );
        let top = records(&top, 0);
        let (heading, rows) = top.split_first().unwrap();
        let at = heading.iter().position(|f| f == "path").unwrap();
        for row in rows {
            prop_assert_eq!(row.len(), heading.len(), "{:?}", row);
        }
        let mut paths: Vec<String> = rows.iter().map(|row| row[at].clone()).collect();
        paths.sort();
        prop_assert_eq!(&paths, &expected);

        // The name and the path agree, and a list (the folders cut
        // through) is one field.
        let named = ok(
            run(&env, &[os("top"), root.as_os_str(), os("--files"), os("--all"), os("--no-scan"),
                os("--plain"), os("--fields"), os("name,path,via")]),
            "top --fields",
        );
        let named = records(&named, b'\n');
        prop_assert_eq!(named.len(), expected.len());
        for row in &named {
            prop_assert_eq!(row.len(), 3, "{:?}", row);
            prop_assert!(row[1].ends_with(&format!("/{}", row[0])), "{:?}", row);
            prop_assert!(serde_json::from_str::<Vec<String>>(&row[2]).is_ok(), "{:?}", row);
        }

        // caches: two path fields, the project's and the cache's.
        if let Some(project) = &project {
            let caches = ok(
                run(&env, &[os("caches"), root.as_os_str(), os("--no-scan"), os("--min-size"),
                    os("1"), os("--plain"), os("-0"), os("--header")]),
                "caches",
            );
            let caches = records(&caches, 0);
            let (heading, rows) = caches.split_first().unwrap();
            let field = |name: &str| heading.iter().position(|f| f == name).unwrap();
            prop_assert_eq!(rows.len(), 1, "{:?}", caches);
            prop_assert_eq!(rows[0].len(), heading.len());
            prop_assert_eq!(&rows[0][field("project_root")], &lossy(project));
            prop_assert_eq!(&rows[0][field("path")], &lossy(&project.join("node_modules")));
        }

        // query --sql: names as the index holds them, BLOBs.
        let query = ok(
            run(&env, &[os("query"), root.as_os_str(), os("--sql"),
                os("SELECT name FROM files"), os("--plain"), os("-0")]),
            "query",
        );
        let mut names: Vec<String> = records(&query, 0).into_iter().map(|mut row| {
            assert_eq!(row.len(), 1);
            row.remove(0)
        }).collect();
        names.sort();
        let mut own: Vec<String> = files
            .iter()
            .map(|p| String::from_utf8_lossy(p.file_name().unwrap().as_bytes()).into_owned())
            .collect();
        own.sort();
        prop_assert_eq!(names, own);
    }
}

/// A tree with a project and its cache, saved twice with changes between:
/// the root, the two scans' ids, a file in it.
fn saved_twice(env: &TestEnv) -> (PathBuf, String, String, PathBuf) {
    let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    fs::create_dir_all(root.join("app/node_modules/m")).unwrap();
    fs::write(root.join("app/package.json"), "{}").unwrap();
    fs::write(root.join("app/node_modules/m/i.js"), vec![b'x'; 40_000]).unwrap();
    fs::write(root.join("a.bin"), vec![b'x'; 20_000]).unwrap();
    fs::write(root.join("gone.bin"), vec![b'x'; 30_000]).unwrap();
    let save = || {
        let out = ok(
            run(
                env,
                &[os("scan"), root.as_os_str(), os("--save"), os("--json")],
            ),
            "scan",
        );
        let envelope: Value = serde_json::from_slice(&out).unwrap();
        envelope["scan"]["id"].as_str().unwrap().to_owned()
    };
    let old = save();
    fs::remove_file(root.join("gone.bin")).unwrap();
    fs::write(root.join("a.bin"), vec![b'x'; 90_000]).unwrap();
    fs::write(root.join("new.bin"), vec![b'x'; 50_000]).unwrap();
    let new = save();
    let file = root.join("a.bin");
    (root, old, new, file)
}

/// The schema file `name` under `schemas/envelope/`.
fn schema(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../schemas/envelope")
        .join(format!("{name}.schema.json"));
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// Where `instance` breaks `schema`, one line each.
fn violations(schema: &Value, instance: &Value) -> Vec<String> {
    let validator = jsonschema::draft202012::new(schema).unwrap();
    validator
        .iter_errors(instance)
        .map(|e| format!("{}: {e}", e.instance_path()))
        .collect()
}

/// What an `ndjson` stream holds.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shape {
    /// A list: `scan`, a line per row, `end`.
    List,
    /// `scans`: `listing`, a line per row, `end`.
    Listing,
    /// A one-object answer: one `result` line, the verb's `--json` answer,
    /// which its schema (`Some`) describes.
    Answer(Option<&'static str>),
    /// `clean`'s dry run: its plan, a `result` line whose `ok` is false
    /// (exit 1).
    DryRun,
    /// `export`: a line per row, `entry`.
    Rows,
    /// A failure: one `error` line.
    Failure,
}

/// Every line of `stdout`, checked against the ndjson schema, typed as
/// `shape` says, in its order.
fn check_stream(stdout: &[u8], shape: Shape, what: &str) -> Vec<Value> {
    let text = std::str::from_utf8(stdout).unwrap();
    assert!(text.ends_with('\n'), "{what}: {text:?}");
    let lines: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|e| panic!("{what}: {e}: {line}")))
        .collect();
    let ndjson = schema("ndjson");
    for line in &lines {
        let broken = violations(&ndjson, line);
        assert!(broken.is_empty(), "{what}: {broken:?}\n{line}");
    }
    let types: Vec<&str> = lines
        .iter()
        .map(|line| {
            line["type"]
                .as_str()
                .unwrap_or_else(|| panic!("{what}: {line}"))
        })
        .collect();
    let rows = |first: &str| {
        assert!(types.len() >= 2, "{what}: {types:?}");
        assert_eq!(types[0], first, "{what}");
        assert_eq!(types[types.len() - 1], "end", "{what}");
        assert!(
            types[1..types.len() - 1].iter().all(|t| *t == "entry"),
            "{what}: {types:?}"
        );
    };
    match shape {
        Shape::List => rows("scan"),
        Shape::Listing => rows("listing"),
        Shape::Answer(verb) => {
            assert_eq!(types, ["result"], "{what}");
            if let Some(verb) = verb {
                let mut answer = lines[0].clone();
                answer.as_object_mut().unwrap().remove("type");
                let broken = violations(&schema(verb), &answer);
                assert!(broken.is_empty(), "{what}: {broken:?}");
            }
        }
        Shape::DryRun => {
            assert_eq!(types, ["result"], "{what}");
            assert_eq!(lines[0]["ok"], false, "{what}");
            let mut answer = lines[0].clone();
            answer.as_object_mut().unwrap().remove("type");
            let broken = violations(&schema("clean"), &answer);
            assert!(broken.is_empty(), "{what}: {broken:?}");
        }
        Shape::Rows => assert!(types.iter().all(|t| *t == "entry"), "{what}: {types:?}"),
        Shape::Failure => assert_eq!(types, ["error"], "{what}"),
    }
    lines
}

#[test]
fn p5_cli_08_every_ndjson_line_carries_its_type() {
    let env = TestEnv::new();
    let (root, old, new, file) = saved_twice(&env);
    let r = root.to_str().unwrap();
    let skill = env.work_dir().join("skill");
    fs::create_dir_all(&skill).unwrap();
    let skill = skill.to_str().unwrap().to_owned();
    let cache = root.join("app/node_modules");
    let missing = root.join("missing");
    let cases: Vec<(Vec<&str>, Shape)> = vec![
        (vec!["top", r], Shape::List),
        (
            vec!["top", r, "--files", "--fields", "name,via"],
            Shape::List,
        ),
        (vec!["tree", r], Shape::List),
        (vec!["by-type", r], Shape::List),
        (vec!["stale", r, "--min-size", "1"], Shape::List),
        (vec!["caches", r, "--min-size", "1"], Shape::List),
        (
            vec!["caches", r, "--min-size", "1", "--by-project"],
            Shape::List,
        ),
        (vec!["explain", "--errors", &new], Shape::List),
        (vec!["diff", &old, &new, "--min-delta", "1"], Shape::List),
        (vec!["scan", r], Shape::List),
        (vec!["scans"], Shape::Listing),
        (vec!["summary", r], Shape::Answer(Some("summary"))),
        (
            vec!["explain", file.to_str().unwrap()],
            Shape::Answer(Some("explain")),
        ),
        (vec!["schema", r], Shape::Answer(Some("schema"))),
        (vec!["schema", "--envelope"], Shape::Answer(Some("schema"))),
        (
            vec!["query", r, "--sql", "SELECT 1 AS a"],
            Shape::Answer(Some("query")),
        ),
        (vec!["clean", cache.to_str().unwrap()], Shape::DryRun),
        (vec!["top", "--fields", "help"], Shape::Answer(None)),
        (
            vec!["agent", "--skill", "--dir", &skill],
            Shape::Answer(None),
        ),
        (vec!["export", r], Shape::Rows),
        (
            vec!["top", missing.to_str().unwrap(), "--no-scan"],
            Shape::Failure,
        ),
        (vec!["top", r, "--no-such-flag"], Shape::Failure),
        (vec!["schema", "--envelope", "top"], Shape::Failure),
    ];
    for (args, shape) in cases {
        let mut argv: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let mut cmd = env.cmd();
        // agent --skill takes --json alone as a flag; the variable decides
        // its format otherwise.
        if args[0] == "agent" {
            cmd.env("DUSCOPE_FORMAT", "ndjson");
        } else {
            argv.extend([os("--format"), os("ndjson")]);
        }
        let out = cmd.args(&argv).output().unwrap();
        let what = args.join(" ");
        assert_eq!(
            out.status.success(),
            !matches!(shape, Shape::Failure | Shape::DryRun),
            "{what}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        check_stream(&out.stdout, shape, &what);
    }
    // A read that fails after rows were written ends them with the error
    // line: P2-QRY-13's tests cut a stream so; here the line's type alone.
    let out = run(
        &env,
        &[
            os("top"),
            os("--scan"),
            os("nope"),
            os("--format"),
            os("ndjson"),
        ],
    );
    let lines = check_stream(&out.stdout, Shape::Failure, "top --scan nope");
    assert_eq!(lines[0]["ok"], false);
}

#[test]
fn p5_cli_08_diffs_stream_names_both_scans_and_carries_the_totals() {
    let env = TestEnv::new();
    let (_, old, new, _) = saved_twice(&env);
    // Every change; then one that leaves the grown file (by about 70 KB) out
    // of the rows, which the totals still count.
    for (delta, rows) in [("1", 3), ("100000", 2)] {
        let base = [os("diff"), os(&old), os(&new), os("--min-delta"), os(delta)];
        let mut args = base.to_vec();
        args.push(os("--json"));
        let json: Value = serde_json::from_slice(&ok(run(&env, &args), "diff --json")).unwrap();
        let totals = json["diff"].as_object().unwrap();
        assert_eq!(totals["changed_count"], 1, "{json}");
        for extra in [&[][..], &["--fields", "change,path"], &["--detail"]] {
            let mut args = base.to_vec();
            args.extend(extra.iter().map(|a| os(a)));
            args.extend([os("--format"), os("ndjson")]);
            let out = ok(run(&env, &args), "diff --format ndjson");
            let what = format!("diff --min-delta {delta} {extra:?} --format ndjson");
            let lines = check_stream(&out, Shape::List, &what);
            let (first, last) = (&lines[0], &lines[lines.len() - 1]);
            assert_eq!(lines.len() - 2, rows, "{what}");
            // The first line names both scans, as --json's diff block does;
            // the new one is the scan the line describes.
            assert_eq!(first["old_scan"], totals["old_scan"], "{first}");
            assert_eq!(first["new_scan"], totals["new_scan"], "{first}");
            assert_eq!(first["scan"]["id"], totals["new_scan"], "{first}");
            // The last carries the byte totals and the three counts.
            for key in [
                "added_bytes",
                "removed_bytes",
                "net_bytes",
                "added_count",
                "removed_count",
                "changed_count",
            ] {
                assert_eq!(last[key], totals[key], "{key}: {last}");
            }
            assert_eq!(last["returned_count"], rows);
        }
    }
    // No other verb's lines carry them.
    let out = ok(
        run(
            &env,
            &[
                os("top"),
                os("--format"),
                os("ndjson"),
                env.work_dir().as_os_str(),
            ],
        ),
        "top",
    );
    let lines = check_stream(&out, Shape::List, "top --format ndjson");
    assert!(lines[0].get("old_scan").is_none(), "{}", lines[0]);
    assert!(lines[lines.len() - 1].get("added_bytes").is_none());
}

#[test]
fn p5_cli_08_query_plain_writes_its_heading_only_with_header() {
    let env = TestEnv::new();
    let (root, ..) = saved_twice(&env);
    // A tab in a column's name and in its value.
    let sql = "SELECT 1 AS a, 'x\ty' AS \"b\tc\"";
    let base = [
        os("query"),
        root.as_os_str(),
        os("--sql"),
        os(sql),
        os("--plain"),
    ];
    assert_eq!(ok(run(&env, &base), "query --plain"), b"1\tx\\x09y\n");
    let mut header = base.to_vec();
    header.push(os("--header"));
    assert_eq!(
        ok(run(&env, &header), "query --plain --header"),
        b"a\tb\\x09c\n1\tx\\x09y\n"
    );
    header.push(os("-0"));
    assert_eq!(
        ok(run(&env, &header), "query --plain --header -0"),
        b"a\tb\\x09c\x001\tx\\x09y\x00"
    );
    // As every list verb: top's heading only with --header too.
    let top = ok(
        run(
            &env,
            &[os("top"), root.as_os_str(), os("--no-scan"), os("--plain")],
        ),
        "top",
    );
    assert!(
        !top.starts_with(b"allocated_bytes"),
        "{}",
        String::from_utf8_lossy(&top)
    );
}

#[test]
fn p5_cli_08_a_list_in_a_plain_field_is_its_json() {
    let env = TestEnv::new();
    // A folder holding nearly all of its parent's bytes is cut through, and
    // its path, holding a comma and a tab, is one item of `via`.
    let root = fs::canonicalize(env.work_dir()).unwrap().join("tree");
    let deep = root.join("a,b\tc").join("inner");
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("big.bin"), vec![b'x'; 200_000]).unwrap();
    fs::write(root.join("small"), b"x").unwrap();
    let out = ok(
        run(
            &env,
            &[
                os("top"),
                root.as_os_str(),
                os("--plain"),
                os("--fields"),
                os("via,path"),
            ],
        ),
        "top --fields via",
    );
    let rows = records(&out, b'\n');
    let cut: Vec<&Vec<String>> = rows.iter().filter(|row| row[0] != "[]").collect();
    assert!(!cut.is_empty(), "{rows:?}");
    for row in cut {
        let via: Vec<String> = serde_json::from_str(&row[0]).unwrap();
        assert!(via.contains(&lossy(&root.join("a,b\tc"))), "{row:?}");
    }
}
