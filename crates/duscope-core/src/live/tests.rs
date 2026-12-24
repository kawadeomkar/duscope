//! P5-SEC-07: under [`checked`], what a query reads of the tree beside a
//! saved scan (cache markers, `CACHEDIR.TAG`, git's files) is read with no
//! link in any component; by path otherwise, as from a shell.

use std::cell::Cell;
use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use duscope_testkit::TestEnv;
use duscope_walk::Kind;

use super::{
    MAX_PATH_BYTES, Unread, cachedir_tag, checked, checked_until, holds_file, is_checked, kept_len,
    kept_limit, kept_under, kind, read_regular, stat,
};
use crate::git;
use crate::query::{ExplainQuery, explain_stat};
use crate::rules::Caches;

thread_local! {
    /// The most a checked call begun on this thread keeps, when set, in
    /// place of its share of the descriptor limit.
    pub(crate) static LIMIT: Cell<Option<usize>> = const { Cell::new(None) };
    /// How many directories the checked reads on this thread have opened.
    pub(crate) static OPENED: Cell<usize> = const { Cell::new(0) };
    /// How many checked reads on this thread have opened a directory or
    /// found it kept.
    pub(crate) static READS: Cell<usize> = const { Cell::new(0) };
    /// The most descriptors of its share the checked call on this thread
    /// had in use, taken at each keep and each hold: the directories it
    /// kept, and two for each directory it held.
    pub(crate) static IN_USE: Cell<usize> = const { Cell::new(0) };
}

/// Notes that the checked call on this thread keeps `kept` directories and
/// holds those of `held` still alive ([`IN_USE`]).
pub(super) fn in_use(kept: usize, held: &[std::sync::Weak<duscope_walk::HeldRoot>]) {
    let held = held.iter().filter(|held| held.strong_count() > 0).count();
    IN_USE.set(IN_USE.get().max(kept + held * super::HELD_FDS));
}

/// The directories opened and the reads made on this thread while `f`
/// runs, beside what it returns.
pub(crate) fn counted<R>(f: impl FnOnce() -> R) -> (R, usize, usize) {
    let (opened, reads) = (OPENED.get(), READS.get());
    let out = f();
    (out, OPENED.get() - opened, READS.get() - reads)
}

/// The most the checked call on this thread keeps.
pub(crate) fn bound() -> usize {
    kept_limit()
}

/// The most levels of `a` a part of a [`Deep`] chain holds: its paths stay
/// well under macOS's `PATH_MAX` (1,024 bytes) below a test's directory.
const PART: usize = 200;

/// `levels` directories `a` below `top`, the deepest holding a directory
/// `leaf`, which holds a file `f`; made and removed a part at a time, so
/// that no path past macOS's `PATH_MAX` is handed to the kernel. `top` and
/// all it holds are removed when this is dropped.
pub(crate) struct Deep {
    top: PathBuf,
    /// `leaf`, the deepest directory.
    pub(crate) leaf: PathBuf,
}

impl Deep {
    pub(crate) fn new(top: &Path, levels: usize, leaf: &str) -> Deep {
        let parts = top.with_extension("parts");
        fs::create_dir_all(top).unwrap();
        fs::create_dir_all(&parts).unwrap();
        let sizes: Vec<usize> = (0..levels)
            .step_by(PART)
            .map(|at| PART.min(levels - at))
            .collect();
        let deepest = |part: usize| {
            let mut dir = parts.join(part.to_string());
            for _ in 0..sizes[part] {
                dir.push("a");
            }
            dir
        };
        for part in 0..sizes.len() {
            fs::create_dir_all(deepest(part)).unwrap();
        }
        let bottom = sizes.len().checked_sub(1).map_or(top.to_owned(), deepest);
        fs::create_dir(bottom.join(leaf)).unwrap();
        fs::write(bottom.join(leaf).join("f"), b"f").unwrap();
        // Joined from the bottom: each part's chain moves below the deepest
        // directory of the part above it, and the first below `top`.
        for part in (1..sizes.len()).rev() {
            let from = parts.join(part.to_string()).join("a");
            fs::rename(from, deepest(part - 1).join("a")).unwrap();
        }
        if !sizes.is_empty() {
            fs::rename(parts.join("0").join("a"), top.join("a")).unwrap();
        }
        fs::remove_dir_all(&parts).unwrap();
        let mut path = top.to_owned();
        for _ in 0..levels {
            path.push("a");
        }
        Deep {
            top: top.to_owned(),
            leaf: path.join(leaf),
        }
    }
}

impl Drop for Deep {
    fn drop(&mut self) {
        // From the top, the chain below `PART` levels moves out beside it,
        // what is left is removed by path, and so on with what moved.
        let mut at = self.top.clone();
        for cut in 0.. {
            let mut below = at.clone();
            for _ in 0..PART {
                below.push("a");
            }
            let out = self.top.with_extension(format!("cut{cut}"));
            let moved = fs::rename(&below, &out).is_ok();
            let _ = fs::remove_dir_all(&at);
            if !moved {
                break;
            }
            at = out;
        }
    }
}

/// `base/real`, a directory holding a valid `CACHEDIR.TAG`, a
/// `package.json` and a `.gitignore`; `base/link`, a link to it;
/// `base/repo`, a repository whose `.gitignore` ignores `secret`, holding
/// `sub/secret`; and in it `inner`, a link to `base/elsewhere`, whose own
/// `.gitignore` ignores `other`, which it holds.
fn tree(env: &TestEnv) -> PathBuf {
    let base = fs::canonicalize(env.tmp_dir()).unwrap().join("base");
    let real = base.join("real");
    fs::create_dir_all(&real).unwrap();
    fs::write(
        real.join("CACHEDIR.TAG"),
        b"Signature: 8a477f597d28d172789f06886806bc55\n# a cache\n",
    )
    .unwrap();
    fs::write(real.join("package.json"), b"{}").unwrap();
    fs::write(real.join(".gitignore"), b"x\n").unwrap();
    symlink(&real, base.join("link")).unwrap();
    let repo = base.join("repo");
    fs::create_dir_all(repo.join(".git/info")).unwrap();
    fs::create_dir_all(repo.join("sub")).unwrap();
    fs::write(repo.join(".gitignore"), b"secret\n").unwrap();
    fs::write(repo.join("sub/secret"), b"s").unwrap();
    let elsewhere = base.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join(".gitignore"), b"other\n").unwrap();
    fs::write(elsewhere.join("other"), b"o").unwrap();
    symlink(&elsewhere, repo.join("inner")).unwrap();
    base
}

/// No variable is set.
fn no_env(_: &str) -> Option<std::ffi::OsString> {
    None
}

#[test]
fn p5_sec_07_by_path_a_link_on_the_way_is_followed_as_from_a_shell() {
    let env = TestEnv::new();
    let base = tree(&env);
    let link = base.join("link");
    assert!(!is_checked());
    assert!(cachedir_tag(&link));
    assert!(holds_file(&link, "package.json"));
    assert_eq!(
        read_regular(&link.join(".gitignore"), 64, true).unwrap(),
        b"x\n"
    );
    // `kind` reads through descriptors whatever the mode: git asks it only
    // under `checked`.
    assert_eq!(kind(&link.join("package.json")).unwrap(), None);
    assert_eq!(
        kind(&base.join("real/package.json")).unwrap(),
        Some(Kind::File)
    );
    // The `.gitignore` the link leads to is read.
    let facts = git::facts(&base.join("repo/inner/other"), false, no_env)
        .unwrap()
        .unwrap();
    assert_eq!(facts.repo_root, base.join("repo"));
    assert!(facts.ignored);
}

#[test]
fn p5_sec_07_checked_a_link_on_the_way_is_never_followed() {
    let env = TestEnv::new();
    let base = tree(&env);
    let link = base.join("link");
    checked(|| {
        assert!(is_checked());
        assert!(!cachedir_tag(&link));
        assert!(!holds_file(&link, "package.json"));
        let error = read_regular(&link.join(".gitignore"), 64, true).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        assert_eq!(kind(&link.join("package.json")).unwrap(), None);
        // The link itself is read as the link.
        assert_eq!(kind(&link).unwrap(), Some(Kind::Symlink));
        // The `.gitignore` the link leads to is never read.
        let facts = git::facts(&base.join("repo/inner/other"), false, no_env)
            .unwrap()
            .unwrap();
        assert_eq!(facts.repo_root, base.join("repo"));
        assert!(!facts.ignored);
    });
    assert!(!is_checked());
}

#[test]
fn p5_sec_07_checked_reads_what_has_no_link_on_the_way_as_by_path() {
    let env = TestEnv::new();
    let base = tree(&env);
    let real = base.join("real");
    let secret = base.join("repo/sub/secret");
    let shell = git::facts(&secret, false, no_env).unwrap();
    checked(|| {
        assert!(cachedir_tag(&real));
        assert!(holds_file(&real, "package.json"));
        assert!(!holds_file(&real, "absent"));
        assert_eq!(
            read_regular(&real.join(".gitignore"), 64, false).unwrap(),
            b"x\n"
        );
        assert_eq!(kind(&real).unwrap(), Some(Kind::Dir));
        assert_eq!(git::facts(&secret, false, no_env).unwrap(), shell);
    });
    assert!(shell.is_some_and(|facts| facts.ignored));
}

#[test]
fn p5_sec_07_checked_mode_ends_with_its_scope_even_on_a_panic() {
    let caught = std::panic::catch_unwind(|| checked(|| panic!("inside")));
    assert!(caught.is_err());
    assert!(!is_checked());
    // Nested, the outer scope's mode holds after the inner one ends.
    checked(|| {
        checked(|| assert!(is_checked()));
        assert!(is_checked());
    });
    assert!(!is_checked());
    let _ = Path::new("/");
}

#[test]
fn p5_sec_07_a_directory_gone_on_the_way_reads_as_nothing_there() {
    let env = TestEnv::new();
    let base = tree(&env);
    // Gone: nothing there, as the entry itself gone is.
    assert!(stat(&base.join("absent/below/file")).unwrap().is_none());
    assert!(stat(&base.join("real/absent")).unwrap().is_none());
    // A link or a file in a directory's place: changed.
    match stat(&base.join("link/package.json")) {
        Err(Unread::Changed { at }) => assert_eq!(at, base.join("link")),
        other => panic!("{other:?}"),
    }
    match stat(&base.join("real/package.json/below")) {
        Err(Unread::Changed { at }) => assert_eq!(at, base.join("real/package.json")),
        other => panic!("{other:?}"),
    }
    // The link itself is read as the link.
    assert_eq!(
        stat(&base.join("link")).unwrap().unwrap().kind,
        Kind::Symlink
    );
}

/// `base` and `depth` directories `a` below it, the deepest holding `f`.
fn chain(base: &Path, depth: usize) -> PathBuf {
    let mut dir = base.to_owned();
    for _ in 0..depth {
        dir.push("a");
    }
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("f"), b"f").unwrap();
    dir
}

#[test]
fn p5_sec_07_a_call_opens_each_directory_on_its_path_once_within_its_bound() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap().join("deep");
    let deepest = chain(&base, 200);
    let levels = deepest.components().count();
    checked(|| {
        assert!(stat(&deepest.join("f")).unwrap().is_some());
        // `/` and every directory down to the deepest, once each, under a
        // descriptor limit that lets the call keep them all.
        assert!(kept_limit() >= levels, "kept at most {}", kept_limit());
        assert_eq!(kept_len(), levels);
        // Every ancestor read again, as git and the markers read them:
        // nothing more is opened.
        for dir in deepest.ancestors() {
            assert!(!holds_file(dir, "package.json"));
            let _ = kind(&dir.join(".git")).unwrap();
        }
        let _ = git::facts(&deepest.join("f"), false, no_env).unwrap();
        assert_eq!(kept_len(), levels);
    });
    // Outside a call nothing is kept.
    assert_eq!(kept_len(), 0);
}

/// Sets [`LIMIT`] for the calls begun on this thread until dropped.
pub(crate) struct Limit;

impl Limit {
    pub(crate) fn set(limit: usize) -> Limit {
        LIMIT.set(Some(limit));
        Limit
    }
}

impl Drop for Limit {
    fn drop(&mut self) {
        LIMIT.set(None);
    }
}

#[test]
fn p5_sec_07_a_cancelled_call_reads_no_further() {
    let env = TestEnv::new();
    let base = fs::canonicalize(env.tmp_dir()).unwrap().join("deep");
    let deepest = chain(&base, 20);
    let cancel = Arc::new(AtomicBool::new(false));
    checked_until(&cancel, || {
        assert!(stat(&base.join("a")).unwrap().is_some());
        cancel.store(true, Ordering::Relaxed);
        match stat(&deepest.join("f")) {
            Err(Unread::Io { source, .. }) => {
                assert_eq!(source.kind(), std::io::ErrorKind::Interrupted);
            }
            other => panic!("{other:?}"),
        }
    });
    // A call that keeps 4: the deepest levels are kept, `/` and the levels
    // above them are not. Once the flag is set, a read opens nothing,
    // whether a directory it needs is kept or not.
    let cancel = Arc::new(AtomicBool::new(false));
    let _limit = Limit::set(4);
    checked_until(&cancel, || {
        assert_eq!(kept_limit(), 4);
        assert!(stat(&deepest.join("f")).unwrap().is_some());
        assert!(kept_len() <= 4, "kept {}", kept_len());
        assert_eq!(kept_under(&deepest), 1);
        cancel.store(true, Ordering::Relaxed);
        for path in [deepest.join("f"), base.join("a")] {
            let (read, opened, _) = counted(|| stat(&path));
            match read {
                Err(Unread::Io { source, .. }) => {
                    assert_eq!(source.kind(), std::io::ErrorKind::Interrupted, "{path:?}");
                }
                other => panic!("{path:?}: {other:?}"),
            }
            assert_eq!(opened, 0, "{path:?}");
        }
    });
}

/// A git index of version 2 listing `paths`, its checksum zeros.
fn git_index(paths: &[&str]) -> Vec<u8> {
    let mut bytes = b"DIRC".to_vec();
    bytes.extend(2u32.to_be_bytes());
    bytes.extend(u32::try_from(paths.len()).unwrap().to_be_bytes());
    for path in paths {
        let start = bytes.len();
        bytes.extend(vec![0u8; 60]);
        bytes.extend(u16::try_from(path.len()).unwrap().to_be_bytes());
        bytes.extend(path.as_bytes());
        let len = bytes.len() - start;
        bytes.resize(start + ((len + 8) & !7), 0);
    }
    bytes.extend(vec![0u8; 20]);
    bytes
}

#[test]
fn p5_sec_07_a_submodule_is_read_as_from_a_shell() {
    // `app/sub`, a submodule as `git submodule add` leaves it: its `.git`
    // a file naming `../.git/modules/sub`, which tracks `lib.txt`.
    let env = TestEnv::new();
    let app = fs::canonicalize(env.tmp_dir()).unwrap().join("app");
    let modules = app.join(".git/modules/sub");
    fs::create_dir_all(modules.join("info")).unwrap();
    fs::write(modules.join("index"), git_index(&["lib.txt"])).unwrap();
    let sub = app.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join(".git"), b"gitdir: ../.git/modules/sub\n").unwrap();
    fs::write(sub.join("lib.txt"), b"lib").unwrap();
    let shell = git::facts(&sub.join("lib.txt"), false, no_env).unwrap();
    checked(|| {
        assert_eq!(
            git::facts(&sub.join("lib.txt"), false, no_env).unwrap(),
            shell
        );
        // The descent itself still refuses a path with `..`.
        match stat(&sub.join("../sub/lib.txt")) {
            Err(Unread::Io { source, .. }) => {
                assert_eq!(source.kind(), std::io::ErrorKind::InvalidInput);
            }
            other => panic!("{other:?}"),
        }
    });
    let shell = shell.unwrap();
    assert_eq!(shell.repo_root, sub);
    assert!(shell.tracked_inside);
}

#[test]
fn p5_sec_07_an_excludes_file_named_with_dot_dot_is_read_as_from_a_shell() {
    // `core.excludesFile` naming a file of the repository through `..`.
    let env = TestEnv::new();
    let repo = fs::canonicalize(env.tmp_dir()).unwrap().join("repo");
    fs::create_dir_all(repo.join(".git/info")).unwrap();
    fs::create_dir_all(repo.join("sub")).unwrap();
    let named = repo.join("sub/../ign");
    fs::write(
        repo.join(".git/config"),
        format!("[core]\n\texcludesfile = {}\n", named.display()),
    )
    .unwrap();
    fs::write(repo.join("ign"), b"*.log\n").unwrap();
    fs::write(repo.join("b.log"), b"b").unwrap();
    let shell = git::facts(&repo.join("b.log"), false, no_env).unwrap();
    checked(|| {
        assert_eq!(
            git::facts(&repo.join("b.log"), false, no_env).unwrap(),
            shell
        );
    });
    let shell = shell.unwrap();
    assert_eq!(shell.repo_root, repo);
    assert!(shell.ignored);
}

/// The ways a repository's files name a path below its root that git's
/// lookup reads: a `.git` file's `gitdir:`, a git directory's `commondir`,
/// and the configuration's `core.excludesFile`.
#[derive(Debug, Clone, Copy)]
enum Route {
    GitDir,
    CommonDir,
    ExcludesFile,
}

/// `base/repo`, holding `sub/file` and `deep`, three levels of 100-byte
/// names; and `.git`, which names by `route` a path below `deep` longer
/// than [`MAX_PATH_BYTES`], of which the three levels exist. The repository
/// and the path.
fn long_route(base: &Path, route: Route) -> (PathBuf, PathBuf) {
    let repo = base.join("repo");
    fs::create_dir_all(repo.join("sub")).unwrap();
    fs::write(repo.join("sub/file"), b"f").unwrap();
    let name = "d".repeat(100);
    let mut long = repo.join("deep");
    for _ in 0..3 {
        long.push(&name);
    }
    fs::create_dir_all(&long).unwrap();
    while long.as_os_str().len() <= MAX_PATH_BYTES {
        long.push(&name);
    }
    let named = long.strip_prefix(&repo).unwrap();
    match route {
        Route::GitDir => {
            fs::write(repo.join(".git"), format!("gitdir: {}\n", named.display())).unwrap();
        }
        Route::CommonDir => {
            fs::create_dir_all(repo.join(".git/info")).unwrap();
            fs::write(repo.join(".git/commondir"), format!("{}\n", long.display())).unwrap();
        }
        Route::ExcludesFile => {
            fs::create_dir_all(repo.join(".git/info")).unwrap();
            fs::write(
                repo.join(".git/config"),
                format!(
                    "[core]\n\texcludesFile = {}\n",
                    long.join("ignore").display()
                ),
            )
            .unwrap();
        }
    }
    (repo, long)
}

#[test]
fn p5_sec_07_a_path_a_repository_names_past_the_cap_is_not_descended() {
    for route in [Route::GitDir, Route::CommonDir, Route::ExcludesFile] {
        let env = TestEnv::new();
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        let (repo, long) = long_route(&base, route);
        assert!(long.as_os_str().len() > MAX_PATH_BYTES);
        checked(|| {
            // The lookup fails, which `explain` reports as git facts absent
            // at low confidence; nothing at or below `deep` was opened.
            let failed = git::facts(&repo.join("sub/file"), false, no_env).unwrap_err();
            assert!(
                failed.contains(&format!("past the {MAX_PATH_BYTES}")),
                "{route:?}: {failed}"
            );
            assert_eq!(kept_under(&repo.join("deep")), 0, "{route:?}");
            assert!(kept_under(&repo) > 0, "{route:?}: the path was read");
            // Any read of the long path is refused before the descent.
            match stat(&long.join("f")) {
                Err(Unread::Io { source, .. }) => {
                    assert_eq!(source.kind(), std::io::ErrorKind::InvalidFilename);
                }
                other => panic!("{route:?}: {other:?}"),
            }
            assert_eq!(kept_under(&repo.join("deep")), 0, "{route:?}");
        });
    }
}

/// The directory the child process of
/// [`p5_sec_07_a_call_under_a_low_descriptor_limit_answers_past_what_it_keeps`]
/// reads.
const LOW_LIMIT_DIR: &str = "DUSCOPE_TEST_LOW_LIMIT_DIR";

/// The levels of `a` below `top` that leave the path of a directory `build`
/// at the bottom within the cap, a few bytes short: about 2,000.
fn levels_within_the_cap(top: &Path) -> usize {
    (MAX_PATH_BYTES - top.as_os_str().len() - "/build".len()) / 2 - 4
}

#[test]
fn p5_sec_07_a_call_under_a_low_descriptor_limit_answers_past_what_it_keeps() {
    // A repository and a directory `build` about 2,000 levels below it,
    // explained under a limit of 64 descriptors, soft and hard: the call
    // keeps 16 and opens the rest as it goes. The child process has the
    // limit: in this one, the tests running beside it keep descriptors of
    // their own.
    let env = TestEnv::new();
    let top = fs::canonicalize(env.tmp_dir()).unwrap().join("deep");
    let deep = Deep::new(&top, levels_within_the_cap(&top), "build");
    fs::create_dir_all(top.join(".git/info")).unwrap();
    assert!(deep.leaf.as_os_str().len() <= MAX_PATH_BYTES);
    let child = "live::tests::p5_sec_07_low_limit_child_process";
    let out = env
        .command("/bin/sh")
        .args(["-c", "ulimit -n 64 && exec \"$@\"", "sh"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", child, "--ignored", "--test-threads", "1"])
        .args(["--nocapture"])
        .env(LOW_LIMIT_DIR, &top)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stdout}{stderr}");
    assert!(
        stdout.contains("1 passed"),
        "the child did not run: {stdout}"
    );
    eprint!("{stderr}");
}

#[test]
#[ignore = "run in a child process by p5_sec_07_a_call_under_a_low_descriptor_limit_answers_past_what_it_keeps"]
fn p5_sec_07_low_limit_child_process() {
    let Some(top) = std::env::var_os(LOW_LIMIT_DIR).map(PathBuf::from) else {
        return;
    };
    let levels = levels_within_the_cap(&top);
    let mut build = top.clone();
    for _ in 0..levels {
        build.push("a");
    }
    build.push("build");
    let caches = Caches::vendored();
    let q = ExplainQuery {
        caches: &caches,
        env: &no_env,
    };
    checked(|| {
        assert_eq!(kept_limit(), 16);
        let stat = stat(&build).unwrap().unwrap();
        let (facts, opened, reads) = counted(|| explain_stat(&build, &stat, &q));
        // The answer, as from a shell.
        assert_eq!(facts.kind, "dir");
        assert_eq!(
            facts.git.map(|git| git.repo_root),
            top.to_str().map(str::to_owned)
        );
        assert!(kept_len() <= kept_limit(), "kept {}", kept_len());
        // `explain` reads every level more than once. A call that lets what
        // it keeps go when it holds 16 opens about depth / 16 directories a
        // read, where one that keeps the first 16 for good opens about
        // depth / 2: past depth / 4 is the second.
        eprintln!("{levels} levels: {reads} reads, {opened} directories opened");
        assert!(reads >= 2 * levels, "{reads} reads of {levels} levels");
        assert!(
            opened < reads * levels / 4,
            "{opened} directories opened in {reads} reads of {levels} levels"
        );
    });
}

/// P5-SEC-08: a link a client made that names itself and one more name
/// (`loop -> loop/loop`) adds a name each turn, so nothing but the link limit
/// ends the walk of a path through it: it answers `NotFound` at once, well
/// before the call is cancelled.
#[test]
fn p5_sec_08_a_link_loop_a_file_names_ends_at_the_link_limit() {
    let env = TestEnv::new();
    let root = env.tmp_dir().canonicalize().unwrap().join("served");
    fs::create_dir_all(&root).unwrap();
    symlink("loop/loop", root.join("loop")).unwrap();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = Arc::clone(&cancel);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(10));
        stop.store(true, Ordering::Relaxed);
    });
    let found = checked_until(&cancel, || {
        super::confine(std::slice::from_ref(&root));
        super::leads(&root.join("loop/x"), true)
    });
    assert!(!cancel.load(Ordering::Relaxed), "it ran until cancelled");
    let kind = found.map_err(|e| e.kind());
    assert_eq!(kind, Err(std::io::ErrorKind::NotFound));
}

/// `dir` in the other spelling macOS gives it, below `/System/Volumes/Data`
/// (a firmlink, which no `realpath` undoes), where that names the same
/// directory; `None` elsewhere. Only the test's own directory is named so.
fn firmlinked(dir: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let other = Path::new("/System/Volumes/Data").join(dir.strip_prefix("/").ok()?);
    let (a, b) = (fs::metadata(dir).ok()?, fs::metadata(&other).ok()?);
    ((a.dev(), a.ino()) == (b.dev(), b.ino())).then_some(other)
}

/// P5-SEC-08: a root is its directory, however a path reaches it. A walk of
/// the user's own path that passes the root's directory by another spelling
/// goes on as within the root, so a link a client made there leads nowhere
/// out of the roots, and the user's own file is still read.
#[test]
fn p5_sec_08_a_root_reached_by_another_spelling_leads_only_within_it() {
    let env = TestEnv::new();
    let base = env.tmp_dir().canonicalize().unwrap();
    let (root, out) = (base.join("served"), base.join("elsewhere"));
    fs::create_dir_all(root.join("dot")).unwrap();
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("secret"), "f\n").unwrap();
    fs::write(root.join("dot/mine"), "f\n").unwrap();
    symlink(out.join("secret"), root.join("dot/theirs")).unwrap();
    // A spelling of the root that no link makes: macOS's firmlink. Linux's
    // bind mounts and case-folding directories need root, and are proved by
    // hand.
    let Some(other) = firmlinked(&root) else {
        return;
    };
    checked(|| {
        super::confine(std::slice::from_ref(&root));
        for spelled in [&root, &other] {
            let found = super::leads(&spelled.join("dot/theirs"), false);
            let kind = found.map_err(|e| e.kind());
            assert_eq!(kind, Err(std::io::ErrorKind::NotFound), "{spelled:?}");
        }
        let mine = super::leads(&other.join("dot/mine"), false).unwrap();
        assert_eq!(mine, root.join("dot/mine"));
    });
}
