//! P2-QRY-04: `explain` on the fixture tree: goldens for a hard-linked
//! file, a clone member, a `node_modules` with and without its
//! `package.json`, an ignored path, a precious path and a path no saved
//! scan holds; `tracked_inside` in a repository with an index; `--errors`.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Output;

use duscope_testkit::{TestEnv, golden, replace_values};

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
}

fn ok(out: &Output) -> serde_json::Value {
    assert!(
        out.status.success(),
        "exit {:?}: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// The checkout, the repository the fixture tree lies in when cargo's
/// target directory is `target/` (which it ignores).
fn checkout() -> PathBuf {
    fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("..")).unwrap()
}

/// `text` without what differs between runs and machines: the shared
/// normalisation, the scan id, the whole tree's totals (a directory's
/// blocks differ between runners), the entries' change, access and
/// creation times and owners, and the checkout's path. The modification
/// times stay: the fixture's are fixed by its manifest, and the test sets
/// its own file's.
fn normalize(text: &str, root: &Path, id: &str) -> String {
    let mut text = duscope_testkit::normalize(text, root);
    text = text.replace(id, "<id>");
    text = text.replace(checkout().to_str().unwrap(), "<checkout>");
    for key in ["total_allocated_bytes", "total_apparent_bytes"] {
        replace_values(&mut text, &format!("\"{key}\":"), ',', "<total>");
    }
    for key in ["ctime", "atime", "btime"] {
        replace_values(&mut text, &format!("\"{key}\":\""), '"', "<time>");
    }
    for key in ["uid", "gid"] {
        replace_values(&mut text, &format!("\"{key}\":"), ',', "<id>");
    }
    text
}

/// The end of the JSON string that opens at `start` in `text` (the byte
/// after its closing quote).
fn string_end(text: &str, start: usize) -> usize {
    let mut escaped = false;
    for (i, c) in text[start + 1..].char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return start + 1 + i + 1,
            _ => {}
        }
    }
    text.len()
}

/// `text` without the facts of the repository that holds the fixture tree:
/// the checkout's where cargo's target directory lies in it, another's or
/// none where it lies elsewhere. `git` reads `"<enclosing repository>"`,
/// and its evidence line is left out. For the cases that are not about git;
/// the ignored and precious cases read the fixture's own repository.
fn without_enclosing_git(text: &str) -> String {
    let mut text = text.to_owned();
    let key = "\"git\":";
    if let Some(at) = text.find(key) {
        let start = at + key.len();
        let end = if text[start..].starts_with("null") {
            start + "null".len()
        } else {
            let mut end = start;
            let mut at = start;
            while let Some(c) = text[at..].chars().next() {
                match c {
                    '"' => at = string_end(&text, at),
                    '}' => {
                        end = at + 1;
                        break;
                    }
                    _ => at += c.len_utf8(),
                }
            }
            end
        };
        text.replace_range(start..end, "\"<enclosing repository>\"");
    }
    for opening in [",\"git: ", "[\"git: "] {
        while let Some(at) = text.find(opening) {
            let start = at + 1;
            let end = string_end(&text, start);
            if opening.starts_with(',') {
                text.replace_range(at..end, "");
            } else if text[end..].starts_with(',') {
                text.replace_range(start..=end, "");
            } else {
                text.replace_range(start..end, "");
            }
        }
    }
    text
}

#[test]
fn p2_qry_04_goldens_for_each_kind_of_fact() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.fixtures().root()).unwrap();
    let saved = ok(&run(
        &env,
        &[
            "scan",
            root.to_str().unwrap(),
            "--save",
            "--json",
            "--threads",
            "4",
        ],
    ));
    let id = saved["scan"]["id"].as_str().unwrap().to_owned();
    let loose = env.tmp_dir().join("loose.txt");
    fs::write(&loose, b"not in any scan").unwrap();
    // Its mode, whatever the umask, and a fixed modification time
    // (2023-11-14T22:13:20Z): the golden shows both.
    fs::set_permissions(&loose, fs::Permissions::from_mode(0o644)).unwrap();
    let mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(&loose)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(mtime))
        .unwrap();
    let os = std::env::consts::OS;
    let cases: [(&str, PathBuf); 7] = [
        ("hard_link", root.join("cases/hard-links/a/original.bin")),
        ("clone_member", root.join("cases/clones/clone-1.img")),
        (
            "node_modules",
            root.join("home/Projects/npm-app/node_modules"),
        ),
        (
            "node_modules_no_marker",
            root.join("cases/no-marker/node_modules"),
        ),
        ("ignored", root.join("home/Projects/notes-repo/debug.log")),
        (
            "precious",
            root.join("home/Projects/notes-repo/important.cache"),
        ),
        ("unknown", loose.clone()),
    ];
    // The cases about links, clones and node_modules show no git facts:
    // theirs are those of the repository the target directory lies in.
    let about_git = ["ignored", "precious", "unknown"];
    for (name, path) in &cases {
        let out = run(&env, &["explain", path.to_str().unwrap(), "--json"]);
        ok(&out);
        let text = String::from_utf8(out.stdout).unwrap();
        let mut text =
            normalize(&text, &root, &id).replace(env.tmp_dir().to_str().unwrap(), "<tmp>");
        if !about_git.contains(name) {
            text = without_enclosing_git(&text);
        }
        golden(&format!("explain_json_{name}@{os}.snap"), &text);
    }
    // The facts the goldens show, said plainly.
    let facts = |path: &Path| ok(&run(&env, &["explain", path.to_str().unwrap(), "--json"]));
    let ignored = facts(&cases[4].1);
    assert_eq!(ignored["result"]["git"]["ignored"], true);
    assert_eq!(ignored["result"]["git"]["precious"], false);
    let precious = facts(&cases[5].1);
    assert_eq!(precious["result"]["git"]["precious"], true);
    let unknown = facts(&loose);
    assert!(unknown["scan"].is_null());
    assert_eq!(unknown["result"]["confidence"], "low");
}

/// Runs git in `dir`, or says why the test is left out where git is missing.
fn git(env: &TestEnv, dir: &Path, args: &[&str]) -> bool {
    match env.command("git").args(args).current_dir(dir).output() {
        Ok(out) if out.status.success() => true,
        Ok(out) => panic!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr)),
        Err(e) => {
            duscope_testkit::skip(&format!("no git here ({e})"));
            false
        }
    }
}

#[test]
fn p2_qry_04_tracked_inside_reads_the_repository_index() {
    let env = TestEnv::new();
    let repo = env.tmp_dir().join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("scratch")).unwrap();
    fs::write(repo.join("src/main.rs"), b"fn main() {}\n").unwrap();
    fs::write(repo.join("scratch/notes.txt"), b"later\n").unwrap();
    if !git(&env, &repo, &["init", "-q"]) {
        return;
    }
    git(&env, &repo, &["add", "src/main.rs"]);
    ok(&run(
        &env,
        &["scan", repo.to_str().unwrap(), "--save", "--json"],
    ));
    let facts = |rel: &str| {
        ok(&run(
            &env,
            &["explain", repo.join(rel).to_str().unwrap(), "--json"],
        ))["result"]["git"]
            .clone()
    };
    assert_eq!(facts("src")["tracked_inside"], true);
    assert_eq!(facts("src/main.rs")["tracked_inside"], true);
    assert_eq!(facts("scratch")["tracked_inside"], false);
    assert_eq!(facts("scratch")["ignored"], false);
    assert_eq!(
        facts("src")["repo_root"],
        fs::canonicalize(&repo).unwrap().to_str().unwrap()
    );
}

#[test]
fn p2_qry_04_errors_lists_what_a_scan_could_not_read() {
    let env = TestEnv::new();
    let fixtures = env.fixtures();
    if !fixtures.unreadable_effective() {
        return duscope_testkit::skip("root reads the unreadable directories");
    }
    let root = fs::canonicalize(fixtures.root()).unwrap();
    let saved = ok(&run(
        &env,
        &["scan", root.to_str().unwrap(), "--save", "--json"],
    ));
    let id = saved["scan"]["id"].as_str().unwrap();
    let listed = ok(&run(&env, &["explain", "--errors", id, "--json"]));
    let rows = listed["entries"].as_array().unwrap();
    assert!(!rows.is_empty());
    assert!(rows.iter().all(|r| r["errno"] == 13), "{rows:?}");
    assert!(
        rows.iter().any(|r| r["kind"] == "directory"
            && r["path"].as_str().unwrap().contains("cases/unreadable")),
        "{rows:?}"
    );
    assert_eq!(listed["query"]["command"], "explain --errors");
    assert_eq!(listed["scan"]["id"], id);
    // A path and --errors do not go together.
    let out = run(&env, &["explain", root.to_str().unwrap(), "--errors", id]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn p2_qry_04_a_link_is_explained_as_itself() {
    let env = TestEnv::new();
    let root = fs::canonicalize(env.fixtures().root()).unwrap();
    ok(&run(
        &env,
        &["scan", root.to_str().unwrap(), "--save", "--json"],
    ));
    let link = root.join("cases/symlinks/to-dir");
    let facts = ok(&run(&env, &["explain", link.to_str().unwrap(), "--json"]));
    assert_eq!(facts["result"]["kind"], "symlink");
    assert_eq!(facts["result"]["path"], link.to_str().unwrap());
    assert!(facts["result"]["allocated_bytes"].as_u64().unwrap() < 8192);
}

#[test]
fn p2_qry_04_a_directory_the_scan_did_not_enter_is_unknown() {
    let env = TestEnv::new();
    let home = fs::canonicalize(env.fixtures().path("home")).unwrap();
    let config = env.xdg_config_home().join("duscope");
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("config.toml"),
        "[excludes]\npatterns = [\"node_modules\"]\n",
    )
    .unwrap();
    let saved = ok(&run(
        &env,
        &["scan", home.to_str().unwrap(), "--save", "--json"],
    ));
    let id = saved["scan"]["id"].as_str().unwrap();
    let modules = home.join("Projects/npm-app/node_modules");
    let facts = ok(&run(
        &env,
        &["explain", modules.to_str().unwrap(), "--json", "--scan", id],
    ));
    assert_eq!(facts["scan"]["id"], id);
    assert_eq!(facts["result"]["confidence"], "low");
    assert!(facts["result"]["freeable_now_bytes"].is_null());
    assert!(
        facts["result"]["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e.as_str().unwrap().contains("did not enter"))
    );
}

#[test]
fn p2_qry_04_git_config_names_the_ignore_file_and_case() {
    let env = TestEnv::new();
    let repo = env.tmp_dir().join("repo");
    fs::create_dir_all(repo.join(".git/info")).unwrap();
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(repo.join("debug.log"), b"log").unwrap();
    fs::write(repo.join("notes.TMP"), b"tmp").unwrap();
    // core.excludesFile in the user's ~/.gitconfig; ignorecase in the
    // repository's configuration.
    fs::write(
        env.home().join(".gitconfig"),
        "[core]\n\texcludesfile = ~/.ignores\n",
    )
    .unwrap();
    fs::write(env.home().join(".ignores"), "*.log\n").unwrap();
    fs::write(repo.join(".git/config"), "[core]\n\tignorecase = true\n").unwrap();
    fs::write(repo.join(".gitignore"), "*.tmp\n").unwrap();
    let git = |name: &str| {
        ok(&run(
            &env,
            &["explain", repo.join(name).to_str().unwrap(), "--json"],
        ))["result"]["git"]
            .clone()
    };
    assert_eq!(git("debug.log")["ignored"], true);
    assert_eq!(git("notes.TMP")["ignored"], true);
}

/// `file`'s access and modification times set to `atime` and `mtime`,
/// whole seconds after the epoch.
fn set_times(file: &Path, atime: u64, mtime: u64) {
    let at = |secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    let times = fs::FileTimes::new()
        .set_accessed(at(atime))
        .set_modified(at(mtime));
    fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_times(times)
        .unwrap();
}

#[test]
fn p5_core_27_times_and_owner_are_the_filesystems() {
    use std::os::unix::fs::MetadataExt;

    use duscope_core::query::timegrammar::iso8601;

    let env = TestEnv::new();
    let root = env.tmp_dir().join("times");
    fs::create_dir_all(&root).unwrap();
    let root = fs::canonicalize(root).unwrap();
    let file = root.join("f.txt");
    let loose = fs::canonicalize(env.tmp_dir()).unwrap().join("loose.txt");
    // Fixed whole seconds in the past, the access time apart from the
    // modification time so that one read for the other shows.
    for path in [&file, &loose] {
        fs::write(path, b"times").unwrap();
        set_times(path, 1_600_000_000, 1_650_000_000);
    }
    let time = |secs: i64, nsec: i64| serde_json::json!(iso8601(secs * 1_000_000_000 + nsec));
    // The creation time where the filesystem answers one, else null.
    let created = |meta: &fs::Metadata| {
        meta.created().ok().map_or(serde_json::Value::Null, |t| {
            let since = t.duration_since(std::time::UNIX_EPOCH).unwrap();
            serde_json::json!(iso8601(i64::try_from(since.as_nanos()).unwrap()))
        })
    };
    let scan = |attrs: &str| {
        let saved = ok(&run(
            &env,
            &[
                "scan",
                root.to_str().unwrap(),
                "--save",
                "--attrs",
                attrs,
                "--json",
            ],
        ));
        saved["scan"]["id"].as_str().unwrap().to_owned()
    };
    let explain = |path: &Path, scan: Option<&str>| {
        let mut args = vec!["explain", path.to_str().unwrap(), "--json"];
        args.extend(scan.iter().flat_map(|id| ["--scan", id]));
        ok(&run(&env, &args))["result"].clone()
    };
    // A scan's id is its instant, which the test fixes: each scan is read
    // before the next one replaces it.
    let basic = explain(&file, Some(&scan("basic")));
    let full = explain(&file, Some(&scan("full")));
    // Read after the scans, as the change time is.
    let meta = fs::symlink_metadata(&file).unwrap();
    let theirs = |facts: &serde_json::Value, meta: &fs::Metadata, every: bool| {
        assert_eq!(facts["mtime"], "2022-04-15T05:20:00Z", "{facts}");
        assert_eq!(facts["mtime"], time(meta.mtime(), meta.mtime_nsec()));
        assert_eq!(facts["ctime"], time(meta.ctime(), meta.ctime_nsec()));
        if every {
            assert_eq!(facts["atime"], "2020-09-13T12:26:40Z", "{facts}");
            assert_eq!(facts["atime"], time(meta.atime(), meta.atime_nsec()));
            assert_eq!(facts["mode"], meta.mode());
            assert_eq!(facts["uid"], meta.uid());
            assert_eq!(facts["gid"], meta.gid());
        } else {
            // What a basic scan does not record.
            for key in ["atime", "btime", "mode", "uid", "gid"] {
                assert!(facts[key].is_null(), "{key}: {facts}");
            }
        }
    };
    theirs(&full, &meta, true);
    assert_eq!(full["btime"], created(&meta));
    theirs(&basic, &meta, false);
    // A path no saved scan holds, from a fresh `lstat`.
    let meta = fs::symlink_metadata(&loose).unwrap();
    let facts = explain(&loose, None);
    assert!(facts["evidence"][0].as_str().unwrap().starts_with("stat: "));
    theirs(&facts, &meta, true);
    assert_eq!(facts["btime"], created(&meta));
}

/// git in `dir` under the test's environment, reading no system
/// configuration, as duscope reads none: whether it exited 0 (`Some(true)`)
/// or 1 (`Some(false)`); `None` where git is missing, which is noted.
fn git_answers(env: &TestEnv, dir: &Path, args: &[&std::ffi::OsStr]) -> Option<bool> {
    let out = match env
        .command("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .current_dir(dir)
        .output()
    {
        Ok(out) => out,
        Err(e) => {
            duscope_testkit::skip(&format!("no git here ({e})"));
            return None;
        }
    };
    match out.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        _ => panic!(
            "git {args:?}: {:?}: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ),
    }
}

/// git run in `dir` for its effect: true where it succeeded, false (noted)
/// where git is missing or refuses, as an old one refuses a sparse index.
fn git_does(env: &TestEnv, dir: &Path, args: &[&str]) -> bool {
    let out = env
        .command("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=duscope test",
            "-c",
            "user.email=test@duscope.invalid",
        ])
        .args(args)
        .current_dir(dir)
        .output();
    match out {
        Ok(out) if out.status.success() => true,
        Ok(out) => {
            duscope_testkit::skip(&format!(
                "git {args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
            false
        }
        Err(e) => {
            duscope_testkit::skip(&format!("no git here ({e})"));
            false
        }
    }
}

/// Appends `text` to `file`.
fn append(file: &Path, text: &str) {
    use std::io::Write as _;
    fs::OpenOptions::new()
        .append(true)
        .open(file)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

#[test]
#[allow(clippy::too_many_lines)]
fn p5_core_27_facts_equal_git_on_each_case() {
    let env = TestEnv::new();
    let cases = env.tmp_dir().join("cases");
    fs::create_dir_all(&cases).unwrap();
    let cases = fs::canonicalize(cases).unwrap();
    // A repository of its own for each case, git's `init` and its
    // configuration as written, then the case's own lines.
    let repo = |name: &str| -> Option<PathBuf> {
        let repo = cases.join(name);
        fs::create_dir_all(&repo).unwrap();
        git_does(&env, &repo, &["init", "-q"]).then_some(repo)
    };
    let config = |repo: &Path, text: &str| append(&repo.join(".git/config"), text);
    let shared = cases.join("shared-ignore");
    fs::write(&shared, "*.cmt\n").unwrap();
    // Each path to compare, the directory both run from, and whether it is
    // a directory.
    let mut asked: Vec<(PathBuf, PathBuf)> = Vec::new();

    // An inline comment after the excludes file.
    let Some(r) = repo("comment") else { return };
    config(
        &r,
        &format!(
            "[core]\n\texcludesFile = {} ; the shared one\n",
            shared.display()
        ),
    );
    fs::write(r.join("b.cmt"), b"b").unwrap();
    asked.push((r.join("b.cmt"), r.clone()));
    // git's booleans: yes, on, 1, and a bare key, each past `init`'s own
    // `ignorecase` where it wrote one.
    for (name, line) in [
        ("yes", "ignorecase = yes"),
        ("on", "ignorecase = on"),
        ("one", "ignorecase = 1"),
        ("bare", "ignorecase"),
    ] {
        let Some(r) = repo(&format!("bool-{name}")) else {
            return;
        };
        config(&r, &format!("[core]\n\t{line}\n"));
        fs::write(r.join(".gitignore"), "*.low\n").unwrap();
        fs::write(r.join("Upper.LOW"), b"u").unwrap();
        asked.push((r.join("Upper.LOW"), r.clone()));
    }
    // A key on the section's line.
    let Some(r) = repo("same-line") else { return };
    config(&r, &format!("[core] excludesFile = {}\n", shared.display()));
    fs::write(r.join("c.cmt"), b"c").unwrap();
    asked.push((r.join("c.cmt"), r.clone()));
    // A relative excludes file, both run from a subdirectory.
    let Some(r) = repo("relative") else { return };
    config(&r, "[core]\n\texcludesFile = rel-ignore\n");
    fs::write(r.join("rel-ignore"), "*.rel\n").unwrap();
    fs::create_dir_all(r.join("sub")).unwrap();
    fs::write(r.join("sub/s.rel"), b"s").unwrap();
    asked.push((r.join("sub/s.rel"), r.join("sub")));
    // Names decomposed on the disk, as git's `init` configures the
    // repository: on macOS it sets `core.precomposeUnicode` and git
    // compares them composed, elsewhere byte for byte; duscope alike.
    let Some(r) = repo("decomposed") else { return };
    fs::write(r.join(".gitignore"), "ign\u{e9}.log\n").unwrap();
    fs::write(r.join("cafe\u{301}.txt"), b"c").unwrap();
    fs::create_dir_all(r.join("dire\u{301}")).unwrap();
    fs::write(r.join("dire\u{301}/notes.txt"), b"n").unwrap();
    fs::write(r.join("igne\u{301}.log"), b"i").unwrap();
    if !git_does(&env, &r, &["add", "cafe\u{301}.txt", "dire\u{301}"]) {
        return;
    }
    for rel in [
        "cafe\u{301}.txt",
        "dire\u{301}",
        "dire\u{301}/notes.txt",
        "igne\u{301}.log",
    ] {
        asked.push((r.join(rel), r.clone()));
    }
    // A `.gitignore` that is a directory.
    let Some(r) = repo("folder") else { return };
    fs::create_dir_all(r.join(".gitignore")).unwrap();
    fs::create_dir_all(r.join("sub")).unwrap();
    fs::write(r.join("sub/.gitignore"), "f\n").unwrap();
    fs::write(r.join("sub/f"), b"f").unwrap();
    fs::write(r.join("g"), b"g").unwrap();
    asked.push((r.join("sub/f"), r.clone()));
    asked.push((r.join("g"), r.clone()));
    // A sparse index: `b/` one entry, a file written below it since and a
    // tracked name made again there by hand.
    let Some(r) = repo("sparse") else { return };
    for (rel, text) in [
        ("a/one.txt", "1"),
        ("b/two.txt", "2"),
        ("b/deep/three.txt", "3"),
    ] {
        fs::create_dir_all(r.join(rel).parent().unwrap()).unwrap();
        fs::write(r.join(rel), text).unwrap();
    }
    for args in [
        &["add", "-A"][..],
        &["commit", "-q", "-m", "tree"],
        &["sparse-checkout", "set", "--cone", "--sparse-index", "a"],
    ] {
        if !git_does(&env, &r, args) {
            return;
        }
    }
    fs::create_dir_all(r.join("b/new")).unwrap();
    for rel in ["b/two.txt", "b/untracked.txt", "b/new/untracked.txt"] {
        fs::write(r.join(rel), b"later").unwrap();
    }
    for rel in ["a/one.txt", "a", "b"] {
        asked.push((r.join(rel), r.clone()));
    }
    let below: Vec<PathBuf> = [
        "b/two.txt",
        "b/untracked.txt",
        "b/new",
        "b/new/untracked.txt",
    ]
    .iter()
    .map(|rel| r.join(rel))
    .collect();

    // One saved scan of every case, then duscope's facts before git runs
    // again (`ls-files` may expand a sparse index).
    ok(&run(
        &env,
        &["scan", cases.to_str().unwrap(), "--save", "--json"],
    ));
    let explain = |path: &Path, cwd: &Path| {
        ok(&env
            .cmd()
            .args(["explain", path.to_str().unwrap(), "--json"])
            .current_dir(cwd)
            .output()
            .unwrap())["result"]
            .clone()
    };
    let ours: Vec<serde_json::Value> = asked.iter().map(|(p, cwd)| explain(p, cwd)).collect();
    let sparse: Vec<serde_json::Value> = below.iter().map(|p| explain(p, &r)).collect();
    for ((path, cwd), facts) in asked.iter().zip(&ours) {
        let git = &facts["git"];
        assert!(git.is_object(), "{}: {facts}", path.display());
        assert_eq!(facts["confidence"], "high", "{}: {facts}", path.display());
        let p = path.as_os_str();
        let ignored = git_answers(
            &env,
            cwd,
            &[
                "check-ignore".as_ref(),
                "-q".as_ref(),
                "--no-index".as_ref(),
                p,
            ],
        );
        let tracked = git_answers(
            &env,
            cwd,
            &["ls-files".as_ref(), "--error-unmatch".as_ref(), p],
        );
        let (Some(ignored), Some(tracked)) = (ignored, tracked) else {
            return;
        };
        assert_eq!(git["ignored"], ignored, "{}: {facts}", path.display());
        assert_eq!(
            git["tracked_inside"],
            tracked,
            "{}: {facts}",
            path.display()
        );
    }
    // Below the sparse entry, the decided rule: nothing reads as tracked,
    // confidence is lowered, and the evidence names the entry.
    let named = format!(
        "git: {} is one entry of a sparse index, which lists none of the files below it",
        r.join("b").display()
    );
    for (path, facts) in below.iter().zip(&sparse) {
        assert_eq!(
            facts["git"]["tracked_inside"],
            false,
            "{}: {facts}",
            path.display()
        );
        assert_eq!(facts["confidence"], "medium", "{}: {facts}", path.display());
        let evidence = facts["evidence"].as_array().unwrap();
        assert!(
            evidence.iter().any(|e| *e == *named),
            "{}: {facts}",
            path.display()
        );
    }
}

/// Where a lookup stops, as git's failure or explain's evidence names it: a
/// line not in git's syntax and its file, a key whose value is refused (as
/// git spells it, in lower case), a directory as an exclude file, or
/// another user's home.
#[derive(Debug, PartialEq, Eq)]
enum Stop {
    Line(PathBuf, usize),
    Refused(String),
    Directory(PathBuf),
    UserHome,
}

/// The stop git's message names, a relative path in it read from `dir`.
fn git_stop(stderr: &str, dir: &Path) -> Stop {
    let quoted = |after: &str| -> Option<String> {
        let (_, rest) = stderr.split_once(after)?;
        Some(rest.split('\'').next()?.to_owned())
    };
    if let Some(key) = quoted("missing value for '").or_else(|| quoted("invalid value for '")) {
        return Stop::Refused(key);
    }
    if stderr.contains("bad boolean config value") {
        let (_, key) = stderr.trim_end().rsplit_once(" for '").unwrap();
        return Stop::Refused(key.trim_end_matches('\'').to_owned());
    }
    if stderr.contains("failed to expand user dir") {
        return Stop::UserHome;
    }
    if let Some((_, rest)) = stderr.split_once("cannot use ") {
        let (file, _) = rest.split_once(" as an exclude file").unwrap();
        return Stop::Directory(dir.join(file));
    }
    let (_, rest) = stderr.split_once("bad config line ").unwrap();
    let (line, file) = rest.split_once(" in file ").unwrap();
    Stop::Line(dir.join(file.trim_end()), line.parse().unwrap())
}

/// The stop explain's evidence names, from its failed git lookup.
fn our_stop(facts: &serde_json::Value) -> Stop {
    let evidence = facts["evidence"].as_array().unwrap();
    let failed = evidence
        .iter()
        .find_map(|e| e.as_str()?.strip_prefix("git: the lookup failed: "))
        .unwrap_or_else(|| panic!("no failed lookup: {facts}"));
    if let Some(key) = failed
        .split_once("git refuses its ")
        .and_then(|(_, rest)| rest.strip_suffix(" setting"))
    {
        return Stop::Refused(key.to_lowercase());
    }
    if failed.contains("names another user's home") {
        return Stop::UserHome;
    }
    if let Some(file) =
        failed.strip_suffix(": it is a directory, which git cannot use as an exclude file")
    {
        return Stop::Directory(PathBuf::from(file));
    }
    let (file, rest) = failed.rsplit_once(": line ").unwrap();
    let line = rest
        .strip_suffix(" is not in git's configuration syntax")
        .unwrap();
    Stop::Line(PathBuf::from(file), line.parse().unwrap())
}

#[test]
#[allow(clippy::too_many_lines)]
fn p5_core_27_where_git_fails_explain_fails_at_the_same_stop() {
    let env = TestEnv::new();
    let top = env.tmp_dir().join("stops");
    fs::create_dir_all(&top).unwrap();
    let top = fs::canonicalize(top).unwrap();
    let (home, xdg) = (env.home(), env.xdg_config_home());
    let gitconfig = home.join(".gitconfig");
    let xdg_config = xdg.join("git").join("config");
    let maybe = "[core]\n\tignorecase = maybe\n";
    let broken = "[core\n";
    let sha512 = "[extensions]\n\tobjectformat = sha512\n";
    let other = "[core]\n\texcludesFile = ~duscope-no-such-user-27/x\n";
    // Each case: the lines added to the repository's configuration, those
    // of `~/.gitconfig` and of the XDG file, and a directory made where an
    // exclude file is read (`repo:`, `home:` or `xdg:` relative).
    let cases: [(&str, &str, &str, &str, &str); 16] = [
        (
            "a relative directory",
            "[core]\n\texcludesFile = sub\n",
            "",
            "",
            "repo:sub",
        ),
        ("info/exclude", "", "", "", "repo:.git/info/exclude"),
        (
            "a directory in the home",
            "",
            "[core]\n\texcludesFile = ~/xd\n",
            "",
            "home:xd",
        ),
        ("the default file", "", "", "", "xdg:git/ignore"),
        ("another user", "", other, "", ""),
        (
            "another user, overridden",
            "[core]\n\texcludesFile = /nonexistent\n",
            other,
            "",
            "",
        ),
        (
            "a value, then a line",
            "",
            "[core]\n\tignorecase = maybe\n\tbad line here\n",
            "",
            "",
        ),
        ("the XDG value, the home's line", "", broken, maybe, ""),
        ("the XDG line, the home's value", "", maybe, broken, ""),
        (
            "the home's value, the repository's line",
            broken,
            maybe,
            "",
            "",
        ),
        (
            "the home's line, the repository's value",
            maybe,
            broken,
            "",
            "",
        ),
        (
            "the format, then a line",
            "[extensions]\n\tobjectformat = sha512\n[core\n",
            "",
            "",
            "",
        ),
        ("the home's line, the format", sha512, broken, "", ""),
        ("the home's value, the format", sha512, maybe, "", ""),
        (
            "the home's value, a directory",
            "[core]\n\texcludesFile = sub\n",
            maybe,
            "",
            "repo:sub",
        ),
        (
            "a bare excludes file",
            "[core]\n\texcludesFile\n",
            "",
            "",
            "",
        ),
    ];
    // Every repository first, while the user's files hold nothing git
    // refuses.
    let mut repos = Vec::new();
    for n in 0..cases.len() {
        let repo = top.join(format!("r{n}"));
        fs::create_dir_all(&repo).unwrap();
        if !git_does(&env, &repo, &["init", "-q"]) {
            return;
        }
        fs::write(repo.join("f"), b"f").unwrap();
        repos.push(repo);
    }
    for ((name, repo_lines, home_text, xdg_text, dir), repo) in cases.iter().zip(&repos) {
        append(&repo.join(".git/config"), repo_lines);
        for (file, text) in [(&gitconfig, home_text), (&xdg_config, xdg_text)] {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        let made = match dir.split_once(':') {
            Some(("repo", rel)) => Some(repo.join(rel)),
            Some(("home", rel)) => Some(home.join(rel)),
            Some((_, rel)) => Some(xdg.join(rel)),
            None => None,
        };
        if let Some(made) = &made {
            let _ = fs::remove_file(made);
            fs::create_dir_all(made).unwrap();
        }
        let out = env
            .command("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["check-ignore", "-q", "--no-index", "f"])
            .current_dir(repo)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(128), "{name}: git: {stderr}");
        let theirs = git_stop(&stderr, repo);
        let out = env
            .cmd()
            .args(["explain", repo.join("f").to_str().unwrap(), "--json"])
            .current_dir(repo)
            .output()
            .unwrap();
        let facts = &serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()["result"];
        assert!(facts["git"].is_null(), "{name}: {facts}");
        assert_eq!(facts["confidence"], "low", "{name}: {facts}");
        assert_eq!(our_stop(facts), theirs, "{name}: git: {stderr}; {facts}");
        if let Some(made) = made.filter(|made| !made.starts_with(repo)) {
            fs::remove_dir(made).unwrap();
        }
    }
}
