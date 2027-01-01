//! A partial read says so: the entries a scan listed but could not examine
//! count in `partial_read` and `--strict` beside the directories it could
//! not read, each counted under the path read; and the Full Disk Access
//! hint names a command whose scan the next read takes. The refusal of
//! macOS's privacy protections is mocked as `macos_depth.rs` mocks it:
//! `DUSCOPE_TEST_TCC=denied` for the probe and the walk's list of protected
//! folders, and mode 000 on `~/Library/Mail` and `~/Library/Safari` for the
//! walk, in the test's own home; "the grant" is mode 755 and the variable
//! unset. A directory's mode denies nothing to root: each check skips there.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Output;

use duscope_core::query::timegrammar;
use duscope_testkit::TestEnv;
use serde_json::Value;

/// `partial_read`'s hint after a verb that takes no `--strict`.
const UNREADABLE: &str = "Rerun duscope as a user who can read them";

/// `partial_read`'s hint after a list verb.
const UNREADABLE_STRICT: &str =
    "Rerun duscope as a user who can read them, or with --strict to fail instead";

/// The refusal mocked.
const DENIED: [(&str, &str); 1] = [("DUSCOPE_TEST_TCC", "denied")];

fn run(env: &TestEnv, args: &[&str], vars: &[(&str, &str)]) -> Output {
    env.cmd()
        .args(args)
        .envs(vars.iter().copied())
        .output()
        .unwrap()
}

/// [`run`], `hours` after the instant the environment's clock reads: a scan
/// saved then is newer than one saved before.
fn run_at(env: &TestEnv, hours: i64, args: &[&str]) -> Output {
    let now = timegrammar::parse_date(env.test_now()).unwrap().ns;
    let later = timegrammar::iso8601(now + hours * 3_600_000_000_000);
    run(env, args, &[("DUSCOPE_TEST_NOW", &later)])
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

/// The warning `code` of `envelope`, if it has one.
fn warning<'a>(envelope: &'a Value, code: &str) -> Option<&'a Value> {
    envelope["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["code"] == code)
}

/// The count, message and hint of `envelope`'s `partial_read`.
fn partial(envelope: &Value) -> Option<(u64, String, String)> {
    warning(envelope, "partial_read").map(|w| {
        (
            w["count"].as_u64().unwrap(),
            w["message"].as_str().unwrap().to_owned(),
            w["hint"].as_str().unwrap().to_owned(),
        )
    })
}

/// Gives each directory mode 755 again when dropped, the test passed or
/// not, so that the test's directory can be removed: declared after the
/// [`TestEnv`], it drops first.
struct Restore(Vec<PathBuf>);

impl Drop for Restore {
    fn drop(&mut self) {
        for dir in &self.0 {
            let _ = fs::set_permissions(dir, Permissions::from_mode(0o755));
        }
    }
}

/// Gives `dir` mode `mode`, to be restored by `restore`.
fn chmod(restore: &mut Restore, dir: &Path, mode: u32) {
    fs::set_permissions(dir, Permissions::from_mode(mode)).unwrap();
    restore.0.push(dir.to_owned());
}

/// `dir`, made with `files` files of 1,000 bytes in it.
fn holding(dir: &Path, files: usize) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    for n in 0..files {
        fs::write(dir.join(format!("f{n}")), vec![b'x'; 1_000]).unwrap();
    }
    dir.to_owned()
}

/// Whether a mode denies this process anything: not for root. `probe` is a
/// directory of mode 0644 that holds `f0`.
fn modes_deny(probe: &Path) -> bool {
    if fs::symlink_metadata(probe.join("f0")).is_ok() {
        eprintln!("skipped: running as root, a directory's mode denies nothing");
        return false;
    }
    true
}

/// A tree under the work directory, its path resolved and a word a shell
/// takes unquoted: `open` with one file, and `locked`, which can be listed
/// but not searched (mode 0644), with three.
fn unsearchable(env: &TestEnv, restore: &mut Restore) -> PathBuf {
    let root = env.work_dir().join("t");
    holding(&root.join("open"), 1);
    let locked = holding(&root.join("locked"), 3);
    chmod(restore, &locked, 0o644);
    fs::canonicalize(root).unwrap()
}

#[test]
fn p5_core_34_an_unsearchable_directory_warns_partial_read() {
    let env = TestEnv::new();
    let mut restore = Restore(Vec::new());
    let root = unsearchable(&env, &mut restore);
    if !modes_deny(&root.join("locked")) {
        return;
    }
    let root = root.to_str().unwrap();
    // Its three entries could not be examined: the scan says so.
    let scanned = ok(&run(&env, &["scan", root, "--json"], &[]));
    assert_eq!(scanned["scan"]["error_count"], 3);
    assert_eq!(
        partial(&scanned),
        Some((
            3,
            "3 entries could not be examined; the totals are a lower bound".to_owned(),
            UNREADABLE.to_owned()
        ))
    );
    let listed = ok(&run(&env, &["top", root, "--json", "--no-save"], &[]));
    assert_eq!(
        partial(&listed).map(|(count, _, hint)| (count, hint)),
        Some((3, UNREADABLE_STRICT.to_owned()))
    );
    // Beside a directory that could not be read, both are named.
    let closed = holding(&Path::new(root).join("closed"), 1);
    chmod(&mut restore, &closed, 0o000);
    let both = ok(&run(&env, &["scan", root, "--json"], &[]));
    assert_eq!(both["scan"]["error_count"], 4);
    assert_eq!(
        partial(&both).map(|(count, message, _)| (count, message)),
        Some((
            4,
            "1 directories could not be read and 3 entries could not be examined; the totals \
             are a lower bound"
                .to_owned()
        ))
    );
    // With no entry it could not examine, the message reads as before.
    fs::set_permissions(
        Path::new(root).join("locked"),
        Permissions::from_mode(0o755),
    )
    .unwrap();
    let dirs = ok(&run(&env, &["scan", root, "--json"], &[]));
    assert_eq!(
        partial(&dirs).map(|(count, message, _)| (count, message)),
        Some((
            1,
            "1 directories could not be read; the totals are a lower bound".to_owned()
        ))
    );
}

#[test]
fn p5_core_34_strict_fails_on_entries_the_scan_could_not_examine() {
    let env = TestEnv::new();
    let mut restore = Restore(Vec::new());
    let root = unsearchable(&env, &mut restore);
    if !modes_deny(&root.join("locked")) {
        return;
    }
    let root = root.to_str().unwrap();
    let strict = |args: &[&str]| {
        let out = run(&env, args, &[]);
        assert_eq!(out.status.code(), Some(4), "{args:?}");
        let envelope: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(envelope["error"]["code"], "permission_denied");
        envelope["error"]["message"].as_str().unwrap().to_owned()
    };
    let message = "3 entries could not be examined, and --strict asks for all of them";
    // A scan run for the verb, and the same tree saved.
    assert_eq!(
        strict(&["top", root, "--strict", "--json", "--no-save"]),
        message
    );
    ok(&run(&env, &["scan", root, "--save", "--json"], &[]));
    assert_eq!(strict(&["top", root, "--strict", "--json"]), message);
    // The part of the tree read in full is no failure.
    let open = format!("{root}/open");
    let out = run(&env, &["top", &open, "--strict", "--json"], &[]);
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn p5_core_34_a_saved_scan_read_at_a_subpath_counts_partial_read_within_it() {
    let env = TestEnv::new();
    let mut restore = Restore(Vec::new());
    let root = env.work_dir().join("t");
    let x = holding(&root.join("x/locked"), 2);
    let y = holding(&root.join("y/locked"), 1);
    let closed = holding(&root.join("y/closed"), 1);
    holding(&root.join("z"), 1);
    for dir in [&x, &y] {
        chmod(&mut restore, dir, 0o644);
    }
    chmod(&mut restore, &closed, 0o000);
    if !modes_deny(&x) {
        return;
    }
    let root = fs::canonicalize(root).unwrap();
    let root = root.to_str().unwrap();
    let saved = ok(&run(&env, &["scan", root, "--save", "--json"], &[]));
    let id = saved["scan"]["id"].as_str().unwrap();
    assert_eq!(partial(&saved).unwrap().0, 4);
    let at = |rel: &str| {
        let read = ok(&run(
            &env,
            &["top", &format!("{root}/{rel}"), "--json", "--scan", id],
            &[],
        ));
        assert_eq!(read["scan"]["id"], id);
        partial(&read).map(|(count, message, _)| (count, message))
    };
    assert_eq!(
        at("x"),
        Some((
            2,
            "2 entries could not be examined; the totals are a lower bound".to_owned()
        ))
    );
    assert_eq!(
        at("y"),
        Some((
            2,
            "1 directories could not be read and 1 entries could not be examined; the totals \
             are a lower bound"
                .to_owned()
        ))
    );
    assert_eq!(at("z"), None);
    // --strict reads the same count.
    for (rel, code) in [("x", 4), ("y", 4), ("z", 0)] {
        let path = format!("{root}/{rel}");
        let out = run(
            &env,
            &["top", &path, "--strict", "--json", "--scan", id],
            &[],
        );
        assert_eq!(out.status.code(), Some(code), "{rel}");
    }
}

/// A home as the privacy protections leave it to a process without Full
/// Disk Access: `Library/Mail` and `Library/Safari`, each with a file, of
/// mode 000, beside `Documents`. Its path, resolved, a word a shell takes
/// unquoted.
fn refused_home(env: &TestEnv, restore: &mut Restore) -> PathBuf {
    let home = env.home();
    holding(&home.join("Documents"), 1);
    for folder in ["Library/Mail", "Library/Safari"] {
        let dir = holding(&home.join(folder), 1);
        chmod(restore, &dir, 0o000);
    }
    let home = fs::canonicalize(home).unwrap();
    let plain = home
        .to_str()
        .unwrap()
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./_-".contains(c));
    assert!(plain, "{}", home.display());
    home
}

/// The grant: both folders readable again.
fn grant(home: &Path) {
    for folder in ["Library/Mail", "Library/Safari"] {
        fs::set_permissions(home.join(folder), Permissions::from_mode(0o755)).unwrap();
    }
}

/// The words of the command a Full Disk Access hint names, after
/// `then run duscope `.
fn command_of(hint: &str) -> Vec<String> {
    let (_, command) = hint
        .split_once(", then run duscope ")
        .unwrap_or_else(|| panic!("no command in {hint}"));
    command.split(' ').map(str::to_owned).collect()
}

/// The hint of `envelope`'s `full_disk_access_missing`.
fn fda(envelope: &Value) -> String {
    let Some(found) = warning(envelope, "full_disk_access_missing") else {
        panic!("no full_disk_access_missing in {envelope}")
    };
    found["hint"].as_str().unwrap().to_owned()
}

/// The end of a Full Disk Access hint that names the saved scan `id` of
/// `root` to take again, with `--index-dir` where it is not in the index
/// directory the command reads without the flag.
fn rescans(id: &str, index_dir: Option<&str>, root: &str) -> String {
    let dir = index_dir.map_or_else(String::new, |dir| format!(" --index-dir {dir}"));
    format!("then run duscope rescan --full{dir} --scan {id} {root}")
}

/// The id of `envelope`'s scan.
fn id_of(envelope: &Value) -> String {
    envelope["scan"]["id"].as_str().unwrap().to_owned()
}

/// `dir`, made, as a word a shell takes unquoted.
fn plain_dir(dir: &Path) -> String {
    fs::create_dir_all(dir).unwrap();
    let dir = fs::canonicalize(dir).unwrap();
    let dir = dir.to_str().unwrap().to_owned();
    assert!(
        dir.chars()
            .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./_-".contains(c)),
        "{dir}"
    );
    dir
}

/// `top <root>`, refused, with the configuration naming `dir` as the index
/// directory and neither `--index-dir` nor `DUSCOPE_INDEX_DIR` given.
fn top_configured(env: &TestEnv, root: &str, dir: &str) -> Value {
    let config = env.work_dir().join("config.toml");
    fs::write(&config, format!("[defaults]\nindex_dir = \"{dir}\"\n")).unwrap();
    ok(&env
        .cmd()
        .args(["top", root, "--json", "--config", config.to_str().unwrap()])
        .envs(DENIED)
        .env_remove("DUSCOPE_INDEX_DIR")
        .output()
        .unwrap())
}

#[test]
fn p5_core_34_the_full_disk_access_hint_names_a_command_that_replaces_the_saved_scan() {
    let env = TestEnv::new();
    let mut restore = Restore(Vec::new());
    let home = refused_home(&env, &mut restore);
    if fs::read_dir(home.join("Library/Mail")).is_ok() {
        eprintln!("skipped: running as root, a directory's mode denies nothing");
        return;
    }
    let shown = home.to_str().unwrap();
    let saving = format!("then run duscope scan --save {shown}");
    // A scan not saved: a scan saved, which the next read takes.
    let unsaved = ok(&run(&env, &["scan", shown, "--json"], &DENIED));
    let hint = fda(&unsaved);
    assert!(hint.starts_with("Grant "), "{hint}");
    assert!(hint.ends_with(&saving), "{hint}");
    // A list verb's scan, which it saves before it answers; a scan saved as
    // asked; a rescan: a rescan of all of that scan, named by its id, which
    // takes it again with its options.
    for args in [
        &["top", shown, "--json"][..],
        &["scan", shown, "--save", "--json"],
        &["rescan", shown, "--json"],
    ] {
        let saved = ok(&run(&env, args, &DENIED));
        let hint = fda(&saved);
        assert!(
            hint.ends_with(&rescans(&id_of(&saved), None, shown)),
            "{args:?}: {hint}"
        );
    }
    // Saved in another index directory than the command reads without
    // --index-dir: the rescan is told where.
    let other = plain_dir(&env.work_dir().join("other"));
    let there = ok(&run(
        &env,
        &["top", shown, "--json", "--index-dir", &other],
        &DENIED,
    ));
    let hint = fda(&there);
    assert!(
        hint.ends_with(&rescans(&id_of(&there), Some(&other), shown)),
        "{hint}"
    );
    // Saved in the index directory the configuration names, with neither
    // --index-dir nor DUSCOPE_INDEX_DIR given: a command without the flag
    // reads it, so the rescan is not told where.
    let configured = plain_dir(&env.work_dir().join("configured"));
    let kept = top_configured(&env, shown, &configured);
    let saved_in = Path::new(&configured).join(format!("scans/{}.db", id_of(&kept)));
    assert!(saved_in.is_file(), "{kept}");
    let hint = fda(&kept);
    assert!(
        hint.ends_with(&rescans(&id_of(&kept), None, shown)),
        "{hint}"
    );
    // A save the index directory refused: nothing saved, and a scan saved.
    let closed = plain_dir(&env.work_dir().join("closed"));
    chmod(&mut restore, Path::new(&closed), 0o500);
    let refused = ok(&run(
        &env,
        &["top", shown, "--json", "--index-dir", &closed],
        &DENIED,
    ));
    assert!(warning(&refused, "index_not_saved").is_some(), "{refused}");
    assert!(refused["scan"]["id"].is_null());
    let hint = fda(&refused);
    assert!(hint.ends_with(&saving), "{hint}");
    assert!(partial(&refused).unwrap().2.ends_with(&saving));
    // A tree `import` read, which no rescan takes again: a scan saved, as
    // the import and as a read of it.
    let file = env.work_dir().join("home.ncdu");
    let exported = run(
        &env,
        &[
            "export",
            shown,
            "--scan",
            &id_of(&there),
            "--index-dir",
            &other,
            "--format",
            "ncdu",
            "-o",
            file.to_str().unwrap(),
        ],
        &DENIED,
    );
    assert!(exported.status.success(), "{exported:?}");
    let imported = ok(&run(
        &env,
        &[
            "import",
            file.to_str().unwrap(),
            "--format",
            "ncdu",
            "--json",
        ],
        &DENIED,
    ));
    let (count, _, hint) = partial(&imported).unwrap();
    assert_eq!(count, 2);
    assert!(hint.ends_with(&saving), "{hint}");
    let read = ok(&run(
        &env,
        &["top", shown, "--scan", &id_of(&imported), "--json"],
        &DENIED,
    ));
    assert!(partial(&read).unwrap().2.ends_with(&saving));
}

#[test]
fn p5_core_34_partial_read_over_mail_or_safari_gives_the_full_disk_access_hint() {
    let env = TestEnv::new();
    let mut restore = Restore(Vec::new());
    let home = refused_home(&env, &mut restore);
    if fs::read_dir(home.join("Library/Mail")).is_ok() {
        eprintln!("skipped: running as root, a directory's mode denies nothing");
        return;
    }
    let closed = holding(&home.join("Documents/closed"), 1);
    chmod(&mut restore, &closed, 0o000);
    let shown = home.to_str().unwrap();
    let saved = ok(&run(&env, &["scan", shown, "--save", "--json"], &DENIED));
    let id = saved["scan"]["id"].as_str().unwrap();
    let fda = format!(
        "Full Disk Access in System Settings > Privacy & Security > Full Disk Access, {}",
        rescans(id, None, shown)
    );
    let read = |path: &str| {
        let read = ok(&run(&env, &["top", path, "--json", "--scan", id], &DENIED));
        partial(&read).map(|(count, _, hint)| (count, hint))
    };
    // Read where the protected folders are among those unread: the hint is
    // the grant's, with no --strict offered.
    let (count, hint) = read(shown).unwrap();
    assert_eq!(count, 3);
    assert!(hint.starts_with("Grant ") && hint.ends_with(&fda), "{hint}");
    let library = format!("{shown}/Library");
    let (count, hint) = read(&library).unwrap();
    assert_eq!(count, 2);
    assert!(hint.ends_with(&fda), "{hint}");
    // Read where they are not: the hint is the usual one.
    let documents = format!("{shown}/Documents");
    assert_eq!(read(&documents), Some((1, UNREADABLE_STRICT.to_owned())));
    // The scan's own warnings, as `scan --save` gives them: the same.
    let (_, _, hint) = partial(&saved).unwrap();
    assert!(hint.ends_with(&fda), "{hint}");
}

#[test]
fn p5_core_34_following_the_hint_makes_the_next_read_use_the_new_scan() {
    let env = TestEnv::new();
    let mut restore = Restore(Vec::new());
    let home = refused_home(&env, &mut restore);
    if fs::read_dir(home.join("Library/Mail")).is_ok() {
        eprintln!("skipped: running as root, a directory's mode denies nothing");
        return;
    }
    let shown = home.to_str().unwrap();
    let files = |envelope: &Value| envelope["scan"]["file_count"].as_u64().unwrap();
    // The hint's command of `envelope`, run `hours` on, with --json.
    let follow = |envelope: &Value, hours: i64| {
        let command = command_of(&fda(envelope));
        let args: Vec<&str> = command.iter().map(String::as_str).collect();
        ok(&run_at(
            &env,
            hours,
            &[args.as_slice(), &["--json"]].concat(),
        ))
    };
    // No access: the first `top ~` scans and saves, missing two files. A
    // newer scan of the home with other options is saved beside it, which
    // `top ~` does not read.
    let first = ok(&run(&env, &["top", shown, "--json"], &DENIED));
    assert_eq!(files(&first), 1);
    assert_eq!(partial(&first).unwrap().0, 2);
    let other = ok(&run_at(&env, 1, &["scan", shown, "-x", "--save", "--json"]));
    assert_ne!(id_of(&other), id_of(&first));
    // The grant, then the hint's command: the next `top ~` reads its scan,
    // of the options `top ~` reads, not the newer one's.
    grant(&home);
    let followed = follow(&first, 2);
    assert_eq!(followed["scan"]["parent_scan_id"], id_of(&first).as_str());
    let next = ok(&run_at(&env, 2, &["top", shown, "--json"]));
    assert_eq!(id_of(&next), id_of(&followed));
    assert_eq!(files(&next), 3);
    assert!(partial(&next).is_none());
    // The same from a scan not saved, after a saved scan that missed them:
    // the hint's command saves the scan the next read takes.
    let env = TestEnv::new();
    let mut restore = Restore(Vec::new());
    let home = refused_home(&env, &mut restore);
    let shown = home.to_str().unwrap();
    let stale = ok(&run(&env, &["top", shown, "--json"], &DENIED));
    let unsaved = ok(&run(&env, &["scan", shown, "--json"], &DENIED));
    let command = command_of(&fda(&unsaved));
    assert_eq!(command[0], "scan");
    grant(&home);
    let args: Vec<&str> = command.iter().map(String::as_str).collect();
    let followed = ok(&run_at(&env, 1, &[args.as_slice(), &["--json"]].concat()));
    let next = ok(&run_at(&env, 1, &["top", shown, "--json"]));
    assert_ne!(next["scan"]["id"], stale["scan"]["id"]);
    assert_eq!(next["scan"]["id"], followed["scan"]["id"]);
    assert_eq!(files(&next), 3);
    // And from a scan saved in another index directory: the rescan finds
    // it there, and the next read there takes the new scan.
    let env = TestEnv::new();
    let mut restore = Restore(Vec::new());
    let home = refused_home(&env, &mut restore);
    let shown = home.to_str().unwrap();
    let other = plain_dir(&env.work_dir().join("other"));
    let there = ["top", shown, "--json", "--index-dir", &other];
    let first = ok(&run(&env, &there, &DENIED));
    grant(&home);
    let command = command_of(&fda(&first));
    let args: Vec<&str> = command.iter().map(String::as_str).collect();
    let followed = ok(&run_at(&env, 1, &[args.as_slice(), &["--json"]].concat()));
    let next = ok(&run_at(&env, 1, &there));
    assert_eq!(id_of(&next), id_of(&followed));
    assert_eq!(files(&next), 3);
}
