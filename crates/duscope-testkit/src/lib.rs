//! The environment of every duscope test.
//!
//! [`TestEnv`] gives a test a private temporary `HOME`, XDG directories,
//! index directory and `TMPDIR`, and pins what output may depend on:
//! `TZ=UTC`, `LC_ALL=C.UTF-8`, an 80x24 terminal (`COLUMNS`, `LINES`) and
//! `DUSCOPE_TEST_NOW`, the fixture manifest's instant; `DUSCOPE_TEST_TRASH`
//! keeps `clean`'s Trash to what the test owns, in a debug build of
//! duscope. A build without debug assertions ignores both; there, on
//! macOS, the tests run duscope through a guard that refuses each command
//! that could move an item of the startup volume to the account's own
//! Trash (`src/guard.rs`). Every other variable
//! is cleared (so `NO_COLOR`, `TERM`, `COLORTERM`, `CLICOLOR_FORCE`,
//! `FORCE_COLOR`, `LS_COLORS`, `CI`, `CLAUDECODE` and the rest of the
//! caller's environment never leak into output); `PATH` is kept, and the
//! coverage and backtrace variables are passed through. A test that wants
//! monochrome output sets `NO_COLOR` on its command itself.
//!
//! The environment's directory is made in `TMPDIR`, unless `TMPDIR` lies in
//! a git repository or, on macOS in a run that attaches disk images
//! (`DUSCOPE_TEST_PLATFORM=1`), outside the account's temporary directory:
//! then in the system's temporary directory, and a line on stderr says so
//! (`src/base.rs`). Dropping the environment removes the directory by
//! descriptor, at any depth, without following a link (`src/remove.rs`).
//!
//! The environment applies to the commands the test environment builds
//! ([`TestEnv::cmd`] for the duscope binary, [`TestEnv::command`] for any
//! other program); the test process's own environment is never modified
//! (`set_var` is unsafe in edition 2024 and races across test threads), so
//! in-process code takes these values from the accessors instead.
//!
//! [`TestEnv::fixtures`] gives the reference tree under `target/fixtures.noindex`,
//! building it first when it is missing or was built from another manifest,
//! and applies the test modes of its unreadable directories for as long as
//! any test environment of the process holds it.
//!
//! Every integration test that runs the duscope binary or reads the fixture
//! tree constructs a `TestEnv`; a test in this crate enforces it.
//!
//! ```no_run
//! let env = duscope_testkit::TestEnv::new();
//! let tree = env.fixtures().root().to_owned();
//! let out = env.cmd().arg("top").arg(&tree).arg("--json").output().unwrap();
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::ffi::{OsStr, OsString};
use std::fs::{self, Permissions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Mutex, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

pub use mktree::{CaseRecord, Plan, Record, Status};
use mktree::{Manifest, OutDir};

mod base;
mod guard;
mod remove;

/// Variables passed through from the caller when set: coverage profiles
/// (`cargo llvm-cov`) and backtraces.
const PASS_THROUGH: &[&str] = &["LLVM_PROFILE_FILE", "RUST_BACKTRACE", "RUST_LIB_BACKTRACE"];

/// The terminal size every test sees.
pub const COLUMNS: u16 = 80;
/// The terminal size every test sees.
pub const LINES: u16 = 24;

/// The manifest's instant (RFC 3339), read once per process.
fn instant() -> &'static str {
    static INSTANT: OnceLock<String> = OnceLock::new();
    INSTANT.get_or_init(|| {
        let manifest = Manifest::embedded().unwrap_or_else(|e| panic!("duscope-testkit: {e}"));
        let secs = mktree::time::parse_instant(&manifest.instant)
            .unwrap_or_else(|e| panic!("duscope-testkit: {e}"));
        mktree::time::format_instant(secs)
    })
}

/// The value tests export as `DUSCOPE_TEST_NOW`: the fixture manifest's
/// instant, RFC 3339 UTC.
pub fn test_now() -> &'static str {
    instant()
}

/// Whether this is a CI run: `CI` set to anything but empty, `0` or
/// `false` (GitHub Actions sets it to `true`).
pub fn in_ci() -> bool {
    ci_says(std::env::var("CI").ok().as_deref())
}

fn ci_says(value: Option<&str>) -> bool {
    value.is_some_and(|v| !matches!(v, "" | "0" | "false"))
}

/// Notes on stderr that a check skips here, `why` naming what this machine
/// lacks: root, a tool, a fixture case its filesystem could not build. In
/// CI it fails the test instead: CI's runners have every prerequisite of
/// their platform, so a check CI must run cannot pass by skipping. The
/// caller returns, or leaves the part out, after it.
///
/// # Panics
///
/// In CI.
pub fn skip(why: &str) {
    skip_when(in_ci(), why);
}

fn skip_when(ci: bool, why: &str) {
    assert!(!ci, "skipped in CI, which must run this check: {why}");
    eprintln!("skipped: {why}");
}

/// The variable CI's platform job sets to the filesystems its runner's
/// kernel has no driver for, space-separated, after probing each one the
/// platform tests mount and naming those it lacks in the job's log.
pub const MISSING_FS: &str = "DUSCOPE_TEST_MISSING_FS";

/// [`skip`] for a check that could not mount a `fs_type` filesystem, `why`
/// saying what failed. Where [`MISSING_FS`] names `fs_type`, the platform
/// job found that the kernel has no driver for it and said so in its log,
/// so the check skips, in CI too. Otherwise it is [`skip`]: a mount that
/// fails in CI for any other reason fails the test.
///
/// # Panics
///
/// In CI, unless [`MISSING_FS`] names `fs_type`.
pub fn skip_fs(fs_type: &str, why: &str) {
    skip_fs_when(
        in_ci(),
        std::env::var(MISSING_FS).ok().as_deref(),
        fs_type,
        why,
    );
}

fn skip_fs_when(ci: bool, missing: Option<&str>, fs_type: &str, why: &str) {
    if missing.is_some_and(|m| m.split_ascii_whitespace().any(|f| f == fs_type)) {
        eprintln!("skipped: the kernel has no {fs_type} driver ({MISSING_FS}): {why}");
        return;
    }
    skip_when(ci, why);
}

/// The duscope binary of the current build: in the profile directory
/// (`target/debug/`), where Cargo copies the binaries it builds, whose
/// build holds the running test executable. Before Cargo 1.100 a test runs
/// from that directory's `deps/`; from 1.100 on, from
/// `build/<package>/<hash>/out/` below it (the build directory's layout of
/// 1.100).
///
/// Cargo builds that binary only when the run includes the duscope
/// package's tests (`cargo test --workspace`, `just test`, `cargo test -p
/// duscope`). A test in another crate run on its own (`cargo test -p
/// duscope-core`) finds an older build there, or none: [`TestEnv::cmd`]
/// fails on a missing binary, and such a test is run with the workspace.
///
/// On macOS, in a build without debug assertions, it is the guard in front
/// of that binary, which runs it but for a command that could move an item
/// of the startup volume to the account's own Trash (`src/guard.rs`).
///
/// # Panics
///
/// When the path of the running executable is unknown, or the guard cannot
/// be written.
pub fn duscope_bin() -> PathBuf {
    guard::bin(built_bin())
}

/// The duscope binary of the current build itself (see [`duscope_bin`]).
fn built_bin() -> PathBuf {
    let exe =
        std::env::current_exe().unwrap_or_else(|e| panic!("duscope-testkit: current_exe: {e}"));
    bin_beside(&exe)
}

/// The duscope binary of the build `exe`, a test executable, belongs to
/// (see [`duscope_bin`]); beside `exe` when it is in neither layout.
fn bin_beside(exe: &Path) -> PathBuf {
    let dir = exe.parent().unwrap_or(Path::new(""));
    let profile = if dir.ends_with("deps") {
        dir.parent()
    } else if dir.ends_with("out") {
        dir.ancestors()
            .nth(3)
            .filter(|build| build.ends_with("build"))
            .and_then(Path::parent)
    } else {
        None
    };
    profile
        .unwrap_or(dir)
        .join(format!("duscope{}", std::env::consts::EXE_SUFFIX))
}

/// Held for writing while the testkit writes a program that a test then
/// runs (the guard, and the stand-ins and fakes of the testkit's own tests),
/// from its creation until it is closed; and for reading while the testkit
/// starts a process, until the child runs its program. A child started from
/// another thread holds the program open for writing until its own `exec`,
/// and on Linux an `exec` of a file open for writing fails with "Text file
/// busy" (ETXTBSY).
static PROGRAMS: RwLock<()> = RwLock::new(());

/// Writes `text` to `path` as a program, mode 0755, while no process starts
/// from this one ([`PROGRAMS`]).
pub(crate) fn write_program(path: &Path, text: &[u8]) -> std::io::Result<()> {
    let _writing = PROGRAMS.write().unwrap_or_else(PoisonError::into_inner);
    fs::write(path, text)?;
    fs::set_permissions(path, Permissions::from_mode(0o755))
}

/// Starts `cmd` while the testkit writes no program ([`PROGRAMS`]). A
/// program still open for writing is tried again a few times, a moment
/// apart, with a line on stderr: one written by code that does not take the
/// lock.
pub(crate) fn spawn(cmd: &mut Command) -> std::io::Result<Child> {
    let mut waits = [1, 2, 5, 10, 20, 50, 100].into_iter();
    loop {
        let started = {
            let _starting = PROGRAMS.read().unwrap_or_else(PoisonError::into_inner);
            cmd.spawn()
        };
        match (started, waits.next()) {
            (Err(e), Some(ms)) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                // To the process's stderr itself, which the test harness
                // does not keep back.
                let _ = writeln!(
                    std::io::stderr(),
                    "duscope-testkit: {} is open for writing in another process ({e}); \
                     trying again in {ms} ms",
                    Path::new(cmd.get_program()).display()
                );
                std::thread::sleep(Duration::from_millis(ms));
            }
            (started, _) => return started,
        }
    }
}

/// What `cmd` prints and how it ends, as [`Command::output`] gives it (stdin
/// closed, stdout and stderr read), the process started by [`spawn`].
pub(crate) fn output(cmd: &mut Command) -> std::io::Result<Output> {
    spawn(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?
    .wait_with_output()
}

/// Builds a copy of the reference fixture tree of its own in `dir`, for a
/// test that changes the tree or needs it on another volume (a disk image):
/// the shared tree [`TestEnv::fixtures`] holds is never changed. Returns
/// the copy's root, `dir/tree`; its unreadable directories keep their modes
/// at rest.
///
/// # Panics
///
/// When the tree cannot be built.
pub fn build_fixture_tree(dir: &Path) -> PathBuf {
    let out = OutDir::new(dir);
    let plan = Plan::embedded().unwrap_or_else(|e| panic!("duscope-testkit: {e}"));
    out.ensure(&plan, true)
        .unwrap_or_else(|e| panic!("duscope-testkit: fixture tree at {}: {e}", dir.display()));
    out.tree()
}

/// The variable that makes [`golden`] rewrite golden files instead of
/// comparing with them, when set to `1` in the test process's environment.
pub const UPDATE_GOLDEN: &str = "DUSCOPE_TEST_UPDATE_GOLDEN";

/// The directory of the golden files, `duscope/tests/golden/`.
pub fn golden_dir() -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap_or(Path::new("."));
    workspace.join("duscope/tests/golden")
}

/// Compares `actual` with the golden file `name` in [`golden_dir`]. With
/// [`UPDATE_GOLDEN`]`=1` the file is written instead; review the diff
/// before committing it.
///
/// # Panics
///
/// When `actual` differs from the file, or the file cannot be read or
/// written: it is a test assertion.
pub fn golden(name: &str, actual: &str) {
    let path = golden_dir().join(name);
    if std::env::var_os(UPDATE_GOLDEN).is_some_and(|v| v == "1") {
        fs::write(&path, actual)
            .unwrap_or_else(|e| panic!("duscope-testkit: {}: {e}", path.display()));
        return;
    }
    let expected = fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("duscope-testkit: {}: {e}", path.display()));
    assert_eq!(
        actual, expected,
        "golden {name} differs; rerun with {UPDATE_GOLDEN}=1 to regenerate"
    );
}

/// `text`, a command's output, without what differs between runs, machines
/// and releases, for a golden file: the root's path as `<root>`, the scan's
/// id, its parent's and its times (in the `next` hints too: the scan and
/// the cursor they name, and the next page's whole command, which repeats
/// the test's own), the version, every `volumes` array (sizes and free
/// space), and in a table's footer the scan's duration and the saved scan's
/// id and time.
///
/// # Panics
///
/// When `root` is not valid UTF-8.
pub fn normalize(text: &str, root: &Path) -> String {
    let root = root
        .to_str()
        .unwrap_or_else(|| panic!("duscope-testkit: {} is not UTF-8", root.display()));
    let mut text = text.replace(root, "<root>");
    for (key, placeholder) in [
        ("\"id\":\"", "<id>"),
        // A rescan's parent.
        ("\"parent_scan_id\":\"", "<id>"),
        // A page's cursor names the scan.
        ("\"next_cursor\":\"", "<cursor>"),
        ("\"started_at\":\"", "<time>"),
        ("\"finished_at\":\"", "<time>"),
        ("\"name\":\"duscope\",\"version\":\"", "<version>"),
        // Signed with the environment's own key.
        ("\"handle\":\"", "<handle>"),
    ] {
        replace_values(&mut text, key, '"', placeholder);
    }
    // The next page: the command that ran, with its cursor.
    let mut from = 0;
    while let Some(at) = text[from..].find("\"duscope ").map(|n| from + n + 1) {
        let end = text[at..].find('"').map_or(text.len(), |n| at + n);
        if text[at..end].contains(" --cursor ") {
            text.replace_range(at..end, "<next page>");
            from = at + "<next page>".len();
        } else {
            from = end;
        }
    }
    for (flag, placeholder) in [
        ("--scan ", "<id>"),
        ("--errors ", "<id>"),
        ("--cursor ", "<cursor>"),
    ] {
        let mut from = 0;
        while let Some(at) = text[from..].find(flag).map(|n| from + n + flag.len()) {
            let end = text[at..]
                .find([' ', '"', '\n'])
                .map_or(text.len(), |n| at + n);
            text.replace_range(at..end, placeholder);
            from = at + placeholder.len();
        }
    }
    let key = "\"volumes\":[";
    let mut from = 0;
    while let Some(at) = text[from..].find(key) {
        let start = from + at + key.len() - 1;
        let end = json_value_end(&text, start);
        text.replace_range(start..end, "[\"<volumes>\"]");
        from = start;
    }
    // A table's footer: `220.6 MiB allocated · … · 0.2 s, 4 threads`, with
    // `, saved as 3f9a` after a scan a query saved, or `… · saved scan 3f9a
    // from 2026-10-31 21:16` when it read one.
    if let Some(secs) = footer_secs(&text) {
        text.replace_range(secs, "<secs>");
    }
    for (marker, placeholder) in [
        (", saved as ", ", saved as <id>"),
        (" · saved scan ", " · saved scan <id> from <time>"),
    ] {
        let mut from = 0;
        while let Some(at) = text[from..].find(marker).map(|n| from + n) {
            let end = text[at..].find('\n').map_or(text.len(), |n| at + n);
            text.replace_range(at..end, placeholder);
            from = at + placeholder.len();
        }
    }
    text
}

/// The end of the JSON array or object that starts at `start` in `text`
/// (the byte after its closing bracket), its strings read as strings: a
/// bracket in a mount point or a label is no bracket of the array. The end
/// of `text` when it does not close.
fn json_value_end(text: &str, start: usize) -> usize {
    let mut depth = 0_usize;
    let mut string = false;
    let mut escaped = false;
    for (i, c) in text[start..].char_indices() {
        if string {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => string = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => string = true,
            '[' | '{' => depth += 1,
            ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 {
            return start + i + c.len_utf8();
        }
    }
    text.len()
}

/// Where the scan's duration lies in a table's footer, `… · 0.2 s, 4
/// threads`: in the last line of that shape, the number between its last
/// ` · ` and the ` s, ` after it. A row before the footer whose name holds
/// ` s, ` or ` · ` is no footer.
fn footer_secs(text: &str) -> Option<std::ops::Range<usize>> {
    let mut line_end = text.len();
    loop {
        let line_start = text[..line_end].rfind('\n').map_or(0, |n| n + 1);
        let line = &text[line_start..line_end];
        let mut before = line.len();
        while let Some(at) = line[..before].rfind(" s, ") {
            if let Some(dot) = line[..at].rfind(" · ") {
                let from = dot + " · ".len();
                if decimal(&line[from..at]) {
                    return Some(line_start + from..line_start + at);
                }
            }
            before = at;
        }
        if line_start == 0 {
            return None;
        }
        line_end = line_start - 1;
    }
}

/// Whether `text` is a decimal number, `12` or `0.21`.
fn decimal(text: &str) -> bool {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
    !whole.is_empty()
        && !fraction.is_empty()
        && whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
}

/// Replaces with `placeholder` the value after each `key` in `text`, up to
/// the next `end`.
///
/// # Panics
///
/// When a value has no `end`.
pub fn replace_values(text: &mut String, key: &str, end: char, placeholder: &str) {
    let mut from = 0;
    while let Some(at) = text[from..].find(key) {
        let start = from + at + key.len();
        let len = text[start..]
            .find(end)
            .unwrap_or_else(|| panic!("duscope-testkit: no {end:?} after {key}"));
        text.replace_range(start..start + len, placeholder);
        from = start + placeholder.len();
    }
}

/// The waits, in seconds, between the tries of [`TestEnv::hdiutil`]'s `detach`:
/// six tries over 30 seconds, for a disk still busy after the first few.
const DETACH_WAITS: [u32; 5] = [1, 2, 4, 8, 15];

/// The waits, in seconds, before each of Disk Arbitration's ejects of an
/// image's whole disk that finish a `detach` whose tries have all failed
/// ([`TestEnv::hdiutil`]): about half a minute in all, as the report's own
/// eject, some 20 seconds after the last try, has ejected disks that one
/// made at once did not.
const EJECT_WAITS: [u32; 4] = [0, 5, 10, 15];

/// The seconds `hdiutil info` is given to agree with an eject that Disk
/// Arbitration answers it has done ("Disk /dev/disk9 ejected"), asked at
/// once and once a second after ([`TestEnv::hdiutil`]), before the next eject
/// or the failure: for an `hdiutil info` that lags behind the eject.
const EJECTED_SECONDS: u32 = 10;

/// The programs a [`TestEnv::hdiutil`] call runs, and how long a second of
/// its waits lasts: macOS's own and a second ([`Tools::MACOS`]), or in this
/// crate's tests fakes and no wait.
struct Tools<'p> {
    /// Each try: `hdiutil`, or a program that always fails.
    tries: &'p str,
    /// What lists the images attached (`info`): `hdiutil`.
    hdiutil: &'p str,
    /// What ejects a whole disk and describes it (`eject`, `info`):
    /// `diskutil`.
    diskutil: &'p str,
    /// A second of the waits.
    second: Duration,
}

impl Tools<'static> {
    /// macOS's `hdiutil` and `diskutil`, and seconds that last a second.
    const MACOS: Tools<'static> = Tools {
        tries: "hdiutil",
        hdiutil: "hdiutil",
        diskutil: "diskutil",
        second: Duration::from_secs(1),
    };
}

/// Held through every [`TestEnv::hdiutil`] call, so that a test binary, whose
/// tests run on threads of one process, creates, attaches and detaches one
/// image at a time.
static HDIUTIL: Mutex<()> = Mutex::new(());

/// The lines a failed `detach` keeps of each part of the disks' state, the
/// last ones.
const STATE_LINES: usize = 100;

/// The processes a failed `detach` lists, by the start of their program's
/// name: those that attach images, arbitrate disks, check volumes and index
/// them.
const DISK_WORKERS: [&str; 6] = [
    "hdiutil",
    "diskimages",
    "diskarbitrationd",
    "fsck",
    "mds",
    "mdworker",
];

/// What `cmd` prints on stdout and stderr when it ends within `limit`; it is
/// killed after that, and its output given up. The error says why there is
/// no output.
fn output_within(mut cmd: Command, limit: Duration) -> Result<String, String> {
    let mut child = spawn(
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )
    .map_err(|e| format!("could not run: {e}"))?;
    // Read on threads of their own, so a full pipe cannot stop the program,
    // and left behind if it is killed: a child of its own may keep a pipe open.
    let readers = [
        child
            .stdout
            .take()
            .map(|out| Box::new(out) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|err| Box::new(err) as Box<dyn Read + Send>),
    ]
    .map(|pipe| {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut text);
            }
            text
        })
    });
    let deadline = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("killed after {} s", limit.as_secs()));
            }
            Err(e) => return Err(format!("could not be waited for: {e}")),
        }
    }
    let mut text = String::new();
    for reader in readers {
        let out = reader.join().unwrap_or_default();
        text.push_str(&String::from_utf8_lossy(&out));
    }
    Ok(text)
}

/// A test's private environment. Dropping it removes its temporary
/// directory and releases the fixture tree. The directory goes by
/// descriptor, however deep, without following a link, and with the
/// permissions a test took from a directory given back first. A mount of
/// another device left in it stays, with what it holds and the directories
/// that lead to it; a bind mount of the same device is entered like any
/// directory. What a removal leaves is named in a line on stderr; it never
/// fails the test the environment ends.
#[derive(Debug)]
pub struct TestEnv {
    temp: Option<tempfile::TempDir>,
    root: PathBuf,
    holds_fixtures: OnceLock<()>,
}

impl Default for TestEnv {
    fn default() -> Self {
        TestEnv::new()
    }
}

impl TestEnv {
    /// A fresh environment with its directories created, in `TMPDIR` or,
    /// where a test would not hold there, in the system's temporary
    /// directory (see the crate's documentation).
    ///
    /// # Panics
    ///
    /// When a directory cannot be created: it is test support, and a test
    /// cannot run without it. When neither `TMPDIR` nor the system's
    /// temporary directory serves (one lies in a git repository, say), with
    /// what was found and the remedy.
    pub fn new() -> TestEnv {
        let temp = tempfile::Builder::new()
            .prefix("duscope-test-")
            .tempdir_in(base::base())
            .unwrap_or_else(|e| panic!("duscope-testkit: temporary directory: {e}"));
        // Resolve symlinks (macOS: /var -> /private/var) so paths printed by
        // the binary and paths built by the test compare equal.
        let root = fs::canonicalize(temp.path())
            .unwrap_or_else(|e| panic!("duscope-testkit: canonicalize: {e}"));
        let env = TestEnv {
            temp: Some(temp),
            root,
            holds_fixtures: OnceLock::new(),
        };
        for dir in [
            env.home(),
            env.xdg_cache_home(),
            env.xdg_config_home(),
            env.xdg_data_home(),
            env.xdg_state_home(),
            env.xdg_runtime_dir(),
            env.root.join("xdg/config-dirs"),
            env.root.join("xdg/data-dirs"),
            env.index_dir(),
            env.tmp_dir(),
            env.work_dir(),
        ] {
            fs::create_dir_all(&dir)
                .unwrap_or_else(|e| panic!("duscope-testkit: create {}: {e}", dir.display()));
        }
        fs::set_permissions(env.xdg_runtime_dir(), Permissions::from_mode(0o700))
            .unwrap_or_else(|e| panic!("duscope-testkit: chmod XDG_RUNTIME_DIR: {e}"));
        // As duscope makes it: a looser one is read with a warning.
        fs::set_permissions(env.index_dir(), Permissions::from_mode(0o700))
            .unwrap_or_else(|e| panic!("duscope-testkit: chmod the index directory: {e}"));
        env
    }

    /// The environment's temporary root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `HOME`.
    pub fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// `XDG_CACHE_HOME` (where the index and spill files go by default).
    pub fn xdg_cache_home(&self) -> PathBuf {
        self.root.join("xdg/cache")
    }

    /// `XDG_CONFIG_HOME`.
    pub fn xdg_config_home(&self) -> PathBuf {
        self.root.join("xdg/config")
    }

    /// `XDG_DATA_HOME` (the XDG Trash lives below it).
    pub fn xdg_data_home(&self) -> PathBuf {
        self.root.join("xdg/data")
    }

    /// `XDG_STATE_HOME`.
    pub fn xdg_state_home(&self) -> PathBuf {
        self.root.join("xdg/state")
    }

    /// `XDG_RUNTIME_DIR` (mode 0700).
    pub fn xdg_runtime_dir(&self) -> PathBuf {
        self.root.join("xdg/runtime")
    }

    /// `DUSCOPE_INDEX_DIR`.
    pub fn index_dir(&self) -> PathBuf {
        self.root.join("index")
    }

    /// `TMPDIR`.
    pub fn tmp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    /// The working directory of commands built here.
    pub fn work_dir(&self) -> PathBuf {
        self.root.join("work")
    }

    /// `DUSCOPE_TEST_NOW`: the fixture manifest's instant, RFC 3339.
    pub fn test_now(&self) -> &'static str {
        instant()
    }

    /// The complete environment of commands built here, sorted by name.
    pub fn vars(&self) -> Vec<(OsString, OsString)> {
        let path = |p: PathBuf| p.into_os_string();
        let mut vars: Vec<(OsString, OsString)> = vec![
            ("HOME".into(), path(self.home())),
            ("XDG_CACHE_HOME".into(), path(self.xdg_cache_home())),
            ("XDG_CONFIG_HOME".into(), path(self.xdg_config_home())),
            ("XDG_DATA_HOME".into(), path(self.xdg_data_home())),
            ("XDG_STATE_HOME".into(), path(self.xdg_state_home())),
            ("XDG_RUNTIME_DIR".into(), path(self.xdg_runtime_dir())),
            (
                "XDG_CONFIG_DIRS".into(),
                path(self.root.join("xdg/config-dirs")),
            ),
            (
                "XDG_DATA_DIRS".into(),
                path(self.root.join("xdg/data-dirs")),
            ),
            ("DUSCOPE_INDEX_DIR".into(), path(self.index_dir())),
            ("TMPDIR".into(), path(self.tmp_dir())),
            ("TZ".into(), "UTC".into()),
            ("LC_ALL".into(), "C.UTF-8".into()),
            ("COLUMNS".into(), COLUMNS.to_string().into()),
            ("LINES".into(), LINES.to_string().into()),
            ("DUSCOPE_TEST_NOW".into(), instant().into()),
            // clean's Trash takes only what it can move into a Trash of the
            // test's own: on macOS nothing of the startup volume, whose items
            // go to the account's Trash whatever HOME says.
            ("DUSCOPE_TEST_TRASH".into(), "guard".into()),
        ];
        if let Some(p) = std::env::var_os("PATH") {
            vars.push(("PATH".into(), p));
        }
        for name in PASS_THROUGH {
            if let Some(v) = std::env::var_os(name) {
                vars.push(((*name).into(), v));
            }
        }
        vars.sort();
        vars
    }

    /// Clears `cmd`'s environment, applies [`TestEnv::vars`] and sets its
    /// working directory to [`TestEnv::work_dir`].
    pub fn apply<'c>(&self, cmd: &'c mut Command) -> &'c mut Command {
        cmd.env_clear()
            .envs(self.vars())
            .current_dir(self.work_dir())
    }

    /// A command for any program under this environment.
    pub fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut cmd = Command::new(program);
        self.apply(&mut cmd);
        cmd
    }

    /// Runs macOS's `hdiutil` with `args` under this environment, trying
    /// three times, two seconds apart: on GitHub's macOS runners a `create`
    /// or an `attach` now and then fails with "Resource busy" and passes on
    /// the next try. A `create` that may run again passes `-ov`, so a
    /// half-made image from a failed try is overwritten.
    ///
    /// A `detach` can unmount the volume and then fail to eject its disk
    /// ("couldn't eject ... - Resource busy"), or report an error and detach
    /// all the same; the JDK's jpackage tests met the same, JDK-8250646. Its
    /// mount point then names nothing, and every later try by that path
    /// answers "No such file or directory". So a `detach` looks up the image
    /// its target (the mount point or `/dev` node, its last argument) belongs
    /// to. A try that fails is done once `hdiutil info` no longer lists that
    /// image at its whole disk, or, when nothing was listed there to begin
    /// with, once nothing is there after the try: no image listed at the
    /// target, and the target no mount point and no `/dev` node. Otherwise the
    /// next try names the image's whole disk, which stays valid, or the target
    /// again, and an image still attached after the last try fails as before.
    ///
    /// A disk can stay busy for longer than two tries' wait: on a runner every
    /// try of a `detach -force` over four seconds has met "couldn't eject ... -
    /// Resource busy". So a `detach` is tried six times over about half a
    /// minute (`DETACH_WAITS`), and one that still fails says what `lsof`
    /// finds holding the image's `/dev` nodes and mount points open, and the
    /// state of the disks then.
    ///
    /// Six tries have not outlasted the hold either, and in those failures
    /// `lsof`, run as root, named nothing holding the image: the hold is on
    /// the disk, not a file. Every failure was in a test binary attaching
    /// images in tests running at once, so every call holds one lock
    /// (`HDIUTIL`) and a binary's images are made, attached and detached one
    /// at a time.
    ///
    /// Before most of those failures a burst of Spotlight's `mdworker_shared`
    /// had started, and `mds` takes part in every unmount's approval. But
    /// `mds` keeps no volume, and so no store to index into or close, for an
    /// image mounted below the test's temporary directory (`/var/folders`),
    /// browsable or not, nor for one attached with `-nobrowse` anywhere: a
    /// platform test checks it where the image tests mount theirs.
    ///
    /// In six of eight such failures on the runners, the last step of the
    /// failure's report, Disk Arbitration's eject of the image's whole disk
    /// (`diskutil eject`), ejected it at once ("Disk /dev/disk7 ejected"),
    /// where every one of the six `hdiutil detach` tries over the half
    /// minute before had met "Resource busy"; the test failed all the same.
    /// So once every try has failed and the image is still attached, a
    /// `detach` asks for that eject, each cut short after 30 seconds as the
    /// report's commands are, and asks again over about half a minute
    /// (`EJECT_WAITS`): an eject made at once has failed where the report's,
    /// some 20 seconds later, ejected the disk. When `hdiutil info` lists the
    /// image at its whole disk no more, the detach is done, and one line on
    /// stderr says so, so that the log of a run that passed still shows the
    /// tries failed. An image still attached fails as before, with every
    /// eject's answer, and the report's own `diskutil eject`, which names the
    /// process that refuses the eject when there is one.
    ///
    /// In run 44254785047 the last of those ejects answered "Disk /dev/disk9
    /// ejected", and the test failed all the same: `lsof` found none of the
    /// image's `/dev` nodes after it, and `hdiutil info` no longer listed
    /// `disk9`, but it listed the image file attached a second time, at
    /// `/dev/disk7`, unmounted: an attachment an earlier `detach` of the same
    /// test had left. So a `detach` looks for the attachment it detaches, the
    /// image at its whole disk, and not for the image alone, which another
    /// attachment keeps listed. And once Disk Arbitration answers that it
    /// has ejected the disk, `hdiutil info` is asked at once and once a
    /// second for ten seconds (`EJECTED_SECONDS`) before the next eject, in
    /// case it lags behind. Only the whole disk is ejected: there its eject
    /// took the APFS container synthesized from its partition (`/dev/disk10`)
    /// along, as `lsof` found none of the container's nodes either.
    ///
    /// # Panics
    ///
    /// When every try fails, and for a `detach` when Disk Arbitration's eject
    /// leaves the image attached too: with each try's output, and for a
    /// `detach` what holds the image.
    pub fn hdiutil(&self, args: &[&dyn AsRef<OsStr>]) {
        if let Some(note) = self.run_hdiutil(&Tools::MACOS, args) {
            // To the process's stderr itself: the test harness keeps back
            // what `eprintln!` prints in a test that passes, and this line is
            // for the log of a run that passed.
            let _ = writeln!(std::io::stderr(), "{note}");
        }
    }

    /// [`TestEnv::hdiutil`], with the programs and seconds of `tools`:
    /// macOS's own, or in this crate's tests a program that always fails for
    /// the tries, or fakes of `hdiutil` and `diskutil` and no wait. Returns
    /// the line for stderr when Disk Arbitration's eject finished a
    /// `detach`, `None` when a try did.
    fn run_hdiutil(&self, tools: &Tools, args: &[&dyn AsRef<OsStr>]) -> Option<String> {
        let _one = HDIUTIL.lock().unwrap_or_else(PoisonError::into_inner);
        let shown: Vec<String> = args
            .iter()
            .map(|a| a.as_ref().to_string_lossy().into_owned())
            .collect();
        // For a `detach`: the image its target belongs to and that image's
        // `/dev` nodes and mount points, its whole disk first, `Some(None)`
        // when nothing is attached there, `None` when that cannot be told.
        let target = match (shown.first().map(String::as_str), args.last()) {
            (Some("detach"), Some(target)) => {
                let target = Path::new(target.as_ref());
                Some(fs::canonicalize(target).unwrap_or_else(|_| target.to_owned()))
            }
            _ => None,
        };
        let detaching = target.as_ref().map(|target| {
            self.images(tools).map(|images| {
                images
                    .into_iter()
                    .find(|(_, places)| places.contains(target))
                    .filter(|(_, places)| !places.is_empty())
            })
        });
        let waits: &[u32] = if detaching.is_some() {
            &DETACH_WAITS
        } else {
            &[2, 2]
        };
        let program = tools.tries;
        let mut tried: Vec<&dyn AsRef<OsStr>> = args.to_vec();
        let mut failures = Vec::new();
        for tries in 1..=waits.len() + 1 {
            let out = output(self.command(program).args(&tried))
                .unwrap_or_else(|e| panic!("duscope-testkit: run {program}: {e}"));
            if out.status.success() {
                return None;
            }
            let named = tried.last().map_or_else(String::new, |last| {
                last.as_ref().to_string_lossy().into_owned()
            });
            failures.push(format!(
                "try {tries} on {named} ({}): {}{}",
                out.status,
                String::from_utf8_lossy(&out.stdout).trim_end(),
                String::from_utf8_lossy(&out.stderr).trim_end()
            ));
            match (&detaching, &target) {
                (Some(Some(None)), Some(target)) => {
                    if self.unattached(tools, target) {
                        return None;
                    }
                }
                (Some(Some(Some((image, places)))), _) => {
                    if let Some(disk) = places.first() {
                        if self.detached(tools, image, disk) {
                            return None;
                        }
                        if let Some(last) = tried.last_mut() {
                            *last = disk;
                        }
                    }
                }
                _ => {}
            }
            if let Some(wait) = waits.get(tries - 1) {
                std::thread::sleep(tools.second * *wait);
            }
        }
        let mut ejects = Vec::new();
        if let Some(Some(Some((image, places)))) = &detaching
            && let Some(disk) = places.first()
            && self.eject(tools, image, disk, &mut ejects)
        {
            return Some(format!(
                "duscope-testkit: hdiutil {} failed {} times; diskutil eject ejected {}",
                shown.join(" "),
                failures.len(),
                disk.display()
            ));
        }
        let held = match &detaching {
            Some(Some(Some((_, places)))) => format!(
                "\n--- diskutil eject after the tries:\n{}{}{}",
                ejects.join("\n"),
                self.holders(places),
                self.disk_state(tools, places)
            ),
            _ => String::new(),
        };
        panic!(
            "hdiutil {} failed {} times:\n{}{held}",
            shown.join(" "),
            failures.len(),
            failures.join("\n")
        );
    }

    /// Disk Arbitration's eject of `disk`, the whole disk `image` is attached
    /// at, for a `detach` whose tries have all failed: tried after each of
    /// `EJECT_WAITS`, each cut short as the report's commands are. Whether it
    /// ejected is read from whether `hdiutil info` still lists the image
    /// there, for `EJECTED_SECONDS` when the eject answers that it has ejected
    /// the disk; each answer is kept in `ejects` for the report. Returns
    /// whether the image is detached.
    fn eject(&self, tools: &Tools, image: &str, disk: &Path, ejects: &mut Vec<String>) -> bool {
        let ejected = format!("Disk {} ejected", disk.display());
        for (tries, wait) in EJECT_WAITS.iter().enumerate() {
            std::thread::sleep(tools.second * *wait);
            let mut eject = self.command(tools.diskutil);
            eject.arg("eject").arg(disk);
            let answer = output_within(eject, Duration::from_secs(30)).unwrap_or_else(|e| e);
            let answer = answer.trim_end();
            let seconds = if answer.lines().any(|line| line.trim() == ejected) {
                EJECTED_SECONDS
            } else {
                0
            };
            for waited in 0..=seconds {
                if waited > 0 {
                    std::thread::sleep(tools.second);
                }
                if self.detached(tools, image, disk) {
                    return true;
                }
            }
            let listed = if seconds > 0 {
                format!(" (hdiutil info still listed the image there {seconds} s later)")
            } else {
                String::new()
            };
            ejects.push(format!(
                "eject {} after {wait} s: {answer}{listed}",
                tries + 1
            ));
        }
        false
    }

    /// What `lsof` lists holding `places` open, an image's `/dev` nodes and
    /// mount points (a mount point stands for every file open on its volume),
    /// as the last lines of a failed `detach`'s message.
    fn holders(&self, places: &[PathBuf]) -> String {
        let shown: Vec<String> = places.iter().map(|p| p.display().to_string()).collect();
        let mut lsof = self.command("lsof");
        lsof.args(["-n", "-P", "-w"]).args(places);
        match output_within(lsof, Duration::from_secs(20)) {
            Err(e) => format!("\nlsof {e}"),
            Ok(out) if out.trim().is_empty() => {
                format!("\nlsof lists nothing holding {} open", shown.join(" "))
            }
            Ok(out) => format!(
                "\nheld open, as lsof lists {}:\n{}",
                shown.join(" "),
                out.trim_end()
            ),
        }
    }

    /// The disks' state when a `detach` of the image at `places` (its whole
    /// disk first) has failed every try: the images attached, the volumes
    /// mounted, the whole disk as `diskutil` reads it, the processes at work
    /// on disks ([`DISK_WORKERS`]), and what `diskutil eject` of the whole
    /// disk answers, `hdiutil` and `diskutil` those of `tools`. Each part is
    /// cut short after its time limit.
    fn disk_state(&self, tools: &Tools, places: &[PathBuf]) -> String {
        let mut info = self.command(tools.hdiutil);
        info.arg("info");
        let mut parts = vec![
            ("hdiutil info", info, None),
            ("mount", self.command("mount"), None),
        ];
        if let Some(disk) = places.first() {
            let mut diskutil = self.command(tools.diskutil);
            diskutil.arg("info").arg(disk);
            parts.push(("diskutil info", diskutil, None));
        }
        let mut ps = self.command("ps");
        ps.args(["-axo", "pid,ppid,etime,command"]);
        parts.push(("processes at work on disks", ps, Some(&DISK_WORKERS[..])));
        // Disk Arbitration's eject names the process that refuses it ("dissented
        // by PID"), where hdiutil says "Resource busy" alone. The detach has
        // tried it once, and the image stayed attached: this second answer is
        // the one the message keeps. Last, as it may eject the disk after all.
        if let Some(disk) = places.first() {
            let mut eject = self.command(tools.diskutil);
            eject.arg("eject").arg(disk);
            parts.push(("diskutil eject", eject, None));
        }
        let mut state = Vec::new();
        for (title, cmd, only) in parts {
            let text = match output_within(cmd, Duration::from_secs(30)) {
                Err(e) => e,
                Ok(out) => {
                    // `ps`'s header, and its lines whose program, the fourth
                    // column, is one of `only`.
                    let lines: Vec<&str> = out
                        .lines()
                        .enumerate()
                        .filter(|(n, line)| {
                            only.is_none_or(|names: &[&str]| {
                                let program = line.split_whitespace().nth(3).unwrap_or_default();
                                let program = program.rsplit('/').next().unwrap_or_default();
                                *n == 0 || names.iter().any(|name| program.starts_with(name))
                            })
                        })
                        .map(|(_, line)| line)
                        .collect();
                    lines[lines.len().saturating_sub(STATE_LINES)..].join("\n")
                }
            };
            state.push(format!("\n--- {title}:\n{text}"));
        }
        state.concat()
    }

    /// Whether nothing is attached at `target`, the mount point or `/dev`
    /// node of a `detach` whose try failed, where `hdiutil info` (that of
    /// `tools`) listed nothing before the first try: it lists no image
    /// there now, and `target` is gone, or is a directory on the device of
    /// the one above it, no mount point. A try finished by an earlier one
    /// that reported an error meets that; a target spelled otherwise than
    /// `hdiutil info` lists the image's places, or a listing read amiss,
    /// does not, and fails as an image left attached does.
    fn unattached(&self, tools: &Tools, target: &Path) -> bool {
        let listed = self.images(tools).is_none_or(|images| {
            images
                .iter()
                .any(|(_, places)| places.iter().any(|place| place == target))
        });
        if listed {
            return false;
        }
        let Ok(meta) = fs::metadata(target) else {
            return true;
        };
        let above = target.parent().and_then(|dir| fs::metadata(dir).ok());
        !target.starts_with("/dev/")
            && meta.is_dir()
            && above.is_some_and(|a| a.dev() == meta.dev())
    }

    /// Whether `hdiutil info` (that of `tools`) lists `image` attached at the
    /// whole disk `disk` no more; not when it cannot be read. Not whether it
    /// lists `image` at all: an image file can be attached twice, and an
    /// attachment that an earlier `detach` left keeps it listed.
    fn detached(&self, tools: &Tools, image: &str, disk: &Path) -> bool {
        self.images(tools).is_some_and(|images| {
            !images
                .iter()
                .any(|(i, places)| i == image && places.iter().any(|p| p == disk))
        })
    }

    /// The images `hdiutil info` (that of `tools`) lists: each one's
    /// `image-path`, with the `/dev` nodes and mount points under it, its
    /// whole disk first; `None` when it cannot be read. An image attached
    /// twice is listed twice.
    fn images(&self, tools: &Tools) -> Option<Vec<(String, Vec<PathBuf>)>> {
        let out = output(self.command(tools.hdiutil).arg("info")).ok()?;
        if !out.status.success() {
            return None;
        }
        let mut images: Vec<(String, Vec<PathBuf>)> = Vec::new();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            if let Some(path) = line
                .strip_prefix("image-path")
                .and_then(|rest| rest.trim_start().strip_prefix(':'))
            {
                images.push((path.trim().to_owned(), Vec::new()));
            } else if line.starts_with("/dev/")
                && let Some((_, places)) = images.last_mut()
            {
                places.extend(
                    line.split('\t')
                        .map(|field| PathBuf::from(field.trim()))
                        .filter(|field| field.is_absolute()),
                );
            }
        }
        Some(images)
    }

    /// A command for the duscope binary under this environment: the
    /// program [`duscope_bin`] names.
    ///
    /// # Panics
    ///
    /// When the binary has not been built (see [`duscope_bin`]).
    pub fn cmd(&self) -> Command {
        let bin = built_bin();
        assert!(
            bin.is_file(),
            "duscope-testkit: no duscope binary at {}: cargo builds it only when the run \
             includes the duscope package's tests, so run this test with --workspace",
            bin.display()
        );
        self.command(guard::bin(bin))
    }

    /// The reference fixture tree, built first if it is missing or stale.
    /// From the first call until this environment is dropped, its
    /// unreadable directories carry their test modes.
    ///
    /// # Panics
    ///
    /// When the tree cannot be built or its test modes applied.
    pub fn fixtures(&self) -> &'static Fixtures {
        let fixtures = Fixtures::shared();
        self.holds_fixtures.get_or_init(|| fixtures.hold());
        fixtures
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        if self.holds_fixtures.get().is_some() {
            Fixtures::shared().release();
        }
        if let Some(temp) = self.temp.take() {
            let path = temp.keep();
            if let Some(note) = remove::note(&path, &remove::remove_tree(&path)) {
                // To the process's stderr itself, as for `hdiutil`: the
                // harness keeps back what a test that passes prints.
                let _ = writeln!(std::io::stderr(), "{note}");
            }
        }
    }
}

/// The reference tree and what is known about it.
#[derive(Debug)]
pub struct Fixtures {
    out: OutDir,
    plan: Plan,
    record: Record,
    unreadable_effective: bool,
    holders: Mutex<usize>,
}

impl Fixtures {
    /// The process-wide fixture tree, built on first use.
    fn shared() -> &'static Fixtures {
        static SHARED: OnceLock<Fixtures> = OnceLock::new();
        SHARED.get_or_init(|| {
            Fixtures::open(OutDir::workspace_default()).unwrap_or_else(|e| panic!("{e}"))
        })
    }

    fn open(out: OutDir) -> Result<Fixtures, String> {
        let fail = |e: mktree::Error| {
            format!(
                "duscope-testkit: fixture tree at {}: {e}",
                out.path().display()
            )
        };
        let plan = Plan::embedded().map_err(fail)?;
        // ensure rebuilds a tree recorded for another kind of process, so
        // the record's flag holds for this one.
        let (record, _) = out.ensure(&plan, false).map_err(fail)?;
        Ok(Fixtures {
            out,
            plan,
            unreadable_effective: record.unreadable_effective,
            record,
            holders: Mutex::new(0),
        })
    }

    fn hold(&self) {
        let mut holders = self.holders.lock().unwrap_or_else(PoisonError::into_inner);
        if *holders == 0 {
            self.out
                .hold(&self.plan)
                .unwrap_or_else(|e| panic!("duscope-testkit: arming the fixture tree: {e}"));
        }
        *holders += 1;
    }

    fn release(&self) {
        let mut holders = self.holders.lock().unwrap_or_else(PoisonError::into_inner);
        *holders = holders.saturating_sub(1);
        if *holders == 0 {
            // Errors here would only leave the tree armed; the next build or
            // `mktree --disarm` restores it.
            let _ = self.out.release(&self.plan);
        }
    }

    /// The tree's root, `target/fixtures.noindex/tree`.
    pub fn root(&self) -> PathBuf {
        self.out.tree()
    }

    /// The path of a tree-relative path.
    pub fn path(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.out.tree().join(rel)
    }

    /// The root directory of a case, by name.
    ///
    /// # Panics
    ///
    /// When the manifest has no such case.
    pub fn case_root(&self, name: &str) -> PathBuf {
        let (_, case) = self
            .plan
            .case(name)
            .unwrap_or_else(|| panic!("duscope-testkit: no fixture case {name:?}"));
        mktree::build::abs(&self.out.tree(), &case.root)
    }

    /// A case's build outcome: built, or skipped here with the reason and
    /// what stands in for it.
    ///
    /// # Panics
    ///
    /// When the manifest has no such case.
    pub fn case(&self, name: &str) -> &CaseRecord {
        self.record
            .case(name)
            .unwrap_or_else(|| panic!("duscope-testkit: no fixture case {name:?}"))
    }

    /// Whether a case was built as specified on this platform.
    ///
    /// # Panics
    ///
    /// When the manifest has no such case.
    pub fn built(&self, name: &str) -> bool {
        self.case(name).status == Status::Built
    }

    /// The cases skipped on this platform or filesystem.
    pub fn skipped(&self) -> impl Iterator<Item = &CaseRecord> {
        self.record.skipped()
    }

    /// Whether mode 000 denies this process access (false under root): tests
    /// of unreadable directories skip when it does not.
    pub fn unreadable_effective(&self) -> bool {
        self.unreadable_effective
    }

    /// The manifest hash the tree was built from.
    pub fn hash(&self) -> &str {
        &self.record.hash
    }

    /// The manifest's instant (RFC 3339), as exported in `DUSCOPE_TEST_NOW`.
    pub fn instant(&self) -> &str {
        &self.record.instant
    }

    /// The expanded manifest.
    pub fn plan(&self) -> &Plan {
        &self.plan
    }

    /// The build record.
    pub fn record(&self) -> &Record {
        &self.record
    }
}

#[cfg(test)]
mod tests {
    use super::{bin_beside, ci_says, normalize, skip_fs_when, skip_when};
    use std::path::Path;

    /// The footer's duration is masked in the footer, the last line of its
    /// shape, wherever an earlier row holds ` s, ` or ` · `.
    #[test]
    fn p5_test_07_the_footer_duration_is_masked_in_the_footer_alone() {
        let root = Path::new("/r");
        let table = "SIZE  NAME\n\
                     1 KiB  Ann s, notes\n\
                     2 KiB  a · 3 s, b\n\
                     3 KiB  x · 1.5 s, y z\n\
                     220.6 MiB allocated · 43,137 files · 8,129 dirs · 0.21 s, 4 threads\n";
        let masked = normalize(table, root);
        assert_eq!(
            masked,
            "SIZE  NAME\n\
             1 KiB  Ann s, notes\n\
             2 KiB  a · 3 s, b\n\
             3 KiB  x · 1.5 s, y z\n\
             220.6 MiB allocated · 43,137 files · 8,129 dirs · <secs> s, 4 threads\n"
        );
        // Saved, and with no newline at the end.
        assert_eq!(
            normalize(
                "1 B apparent · 1 files · 1 dirs · 12.0 s, 2 threads, saved as 3f9a",
                root
            ),
            "1 B apparent · 1 files · 1 dirs · <secs> s, 2 threads, saved as <id>"
        );
        for text in [
            "",
            "\n",
            "no footer · here",
            "· 1 s, ",
            "a ·  s, b",
            "a · 1. s, b",
        ] {
            assert_eq!(normalize(text, root), text);
        }
    }

    /// A bracket or a quote in a string of a `volumes` item, a mount point or
    /// a label, neither ends the array early nor keeps it open.
    #[test]
    fn p5_test_07_volumes_are_masked_whole_whatever_their_strings_hold() {
        let root = Path::new("/r");
        let json = r#"{"volumes":[{"mount_point":"/Volumes/a]}","label":"b\"[{","free":1},{"mount_point":"/c\\","label":"}"}],"after":["kept]"]}"#;
        assert_eq!(
            normalize(json, root),
            r#"{"volumes":["<volumes>"],"after":["kept]"]}"#
        );
        let two = r#"{"a":{"volumes":[]},"b":{"volumes":[{"label":"x"}]}}"#;
        assert_eq!(
            normalize(two, root),
            r#"{"a":{"volumes":["<volumes>"]},"b":{"volumes":["<volumes>"]}}"#
        );
        // An array that does not close is masked to the end.
        assert_eq!(
            normalize(r#"{"volumes":[{"label":"]"#, root),
            r#"{"volumes":["<volumes>"]"#
        );
    }

    #[test]
    fn p0_test_04_the_binary_is_found_from_either_cargo_layout() {
        let bin = format!("duscope{}", std::env::consts::EXE_SUFFIX);
        for (exe, profile) in [
            // Before Cargo 1.100.
            (
                "/w/target/debug/deps/agent-0123456789abcdef",
                "/w/target/debug",
            ),
            (
                "/w/target/release/deps/smoke-0123456789abcdef",
                "/w/target/release",
            ),
            // From 1.100 on.
            (
                "/w/target/debug/build/duscope/0123456789abcdef/out/agent-0123456789abcdef",
                "/w/target/debug",
            ),
            (
                "/w/target/x86_64-unknown-linux-musl/release/build/duscope-core/0123456789abcdef/out/duscope_core-0123456789abcdef",
                "/w/target/x86_64-unknown-linux-musl/release",
            ),
            // Elsewhere, and an `out/` that is not in a build directory: beside it.
            ("/w/bin/agent", "/w/bin"),
            ("/w/out/agent", "/w/out"),
            ("/w/a/b/c/out/agent", "/w/a/b/c/out"),
        ] {
            assert_eq!(
                bin_beside(Path::new(exe)),
                Path::new(profile).join(&bin),
                "{exe}"
            );
        }
    }

    #[test]
    fn p1_test_01_ci_is_any_value_but_empty_0_or_false() {
        for value in ["true", "1", "yes"] {
            assert!(ci_says(Some(value)), "{value}");
        }
        for value in [None, Some(""), Some("0"), Some("false")] {
            assert!(!ci_says(value), "{value:?}");
        }
    }

    #[test]
    fn p1_test_01_a_skip_outside_ci_returns() {
        skip_when(false, "nothing to check here");
    }

    #[test]
    #[should_panic(expected = "skipped in CI, which must run this check: no exFAT")]
    fn p1_test_01_a_skip_in_ci_fails_the_test() {
        skip_when(true, "no exFAT");
    }

    #[test]
    fn p5_walk_02_a_filesystem_ci_found_no_driver_for_skips_in_ci() {
        skip_fs_when(
            true,
            Some("ntfs3"),
            "ntfs3",
            "mount: unknown filesystem type",
        );
        skip_fs_when(
            true,
            Some("exfat ntfs3"),
            "ntfs3",
            "mount: unknown filesystem type",
        );
        skip_fs_when(false, None, "btrfs", "mkfs.btrfs: not found");
    }

    #[test]
    #[should_panic(expected = "skipped in CI, which must run this check: no btrfs")]
    fn p5_walk_02_a_mount_failing_in_ci_for_another_reason_fails_the_test() {
        // ntfs3 lacks a driver; btrfs has one, so its failure is real.
        skip_fs_when(true, Some("ntfs3"), "btrfs", "no btrfs");
    }

    #[test]
    #[should_panic(expected = "skipped in CI, which must run this check: no NTFS")]
    fn p5_walk_02_a_missing_driver_ci_did_not_name_fails_the_test() {
        skip_fs_when(true, None, "ntfs3", "no NTFS");
    }

    /// Every try of a `detach` fails, each one running `false` in place of
    /// `hdiutil`, and nothing holds the image: Disk Arbitration's eject of
    /// its whole disk detaches it, and the detach is done, with the line
    /// for stderr that says how.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
    fn p0_test_03_macos_an_image_hdiutil_cannot_detach_is_ejected() {
        use super::{TestEnv, Tools};
        use std::fs;
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let env = TestEnv::new();
        if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
            eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
            return;
        }
        let work = fs::canonicalize(env.tmp_dir()).unwrap().join("image");
        let mount = work.join("mnt");
        fs::create_dir_all(&mount).unwrap();
        let image = work.join("image.dmg");
        env.hdiutil(&[
            &"create",
            &"-ov",
            &"-size",
            &"16m",
            &"-fs",
            &"APFS",
            &"-volname",
            &"EJECT",
            &image,
        ]);
        env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
        let attached = || {
            env.images(&Tools::MACOS)
                .unwrap()
                .into_iter()
                .find(|(_, places)| places.contains(&mount))
        };
        let disk = attached()
            .expect("the image is not attached at its mount")
            .1[0]
            .clone();
        let fails = Tools {
            tries: "false",
            ..Tools::MACOS
        };
        let ejected = catch_unwind(AssertUnwindSafe(|| {
            env.run_hdiutil(&fails, &[&"detach", &mount])
        }));
        let left = attached();
        if left.is_some() {
            env.hdiutil(&[&"detach", &"-force", &mount]);
        }
        let note = ejected.expect("the eject did not finish the detach");
        assert!(left.is_none(), "still attached: {left:?}");
        assert_eq!(
            note,
            Some(format!(
                "duscope-testkit: hdiutil detach {} failed 6 times; diskutil eject ejected {}",
                mount.display(),
                disk.display()
            ))
        );
    }

    /// Fakes of `hdiutil` and `diskutil`, in a test's temporary directory,
    /// for the `detach` of an image attached at `/dev/disk909` and mounted at
    /// `mount`: numbers far above a Mac's own disks, so that nothing real is
    /// named. Every try of a `detach` is "Resource busy", as on the runners;
    /// the first `eject` answers as Disk Arbitration does when it has ejected
    /// the disk, and a later one as when the disk is gone; `info` lists the
    /// image at `/dev/disk909` until `listed` of its calls after the first
    /// eject have, and with `earlier` lists it throughout at `/dev/disk907`
    /// too, unmounted, as run 44254785047's report listed it at `/dev/disk7`.
    struct Fakes {
        hdiutil: String,
        diskutil: String,
        mount: std::path::PathBuf,
        /// The disk each `eject` names, one a line.
        ejects: std::path::PathBuf,
    }

    impl Fakes {
        fn new(env: &super::TestEnv, listed: u32, earlier: bool) -> Fakes {
            use std::fs::{self, Permissions};
            use std::os::unix::fs::PermissionsExt;

            let dir = env.tmp_dir();
            // Not made, so that `lsof` has nothing to look through.
            let mount = dir.join("mnt");
            let ejects = dir.join("ejects");
            let checks = dir.join("checks");
            let image = dir.join("image.dmg");
            let attached = |disk: u32, mounted: &Path| {
                [
                    "echo '================================================'".to_owned(),
                    format!("echo 'image-path      : {}'", image.display()),
                    format!("printf '/dev/disk{disk}\\tGUID_partition_scheme\\t\\n'"),
                    format!(
                        "printf '/dev/disk{disk}s1\\t7C3457EF-0000-11AA-AA11-00306543ECAC\\t\\n'"
                    ),
                    format!(
                        "printf '/dev/disk{}\\tEF57347C-0000-11AA-AA11-00306543ECAC\\t\\n'",
                        disk + 1
                    ),
                    format!(
                        "printf '/dev/disk{}s1\\t41504653-0000-11AA-AA11-00306543ECAC\\t%s\\n' '{}'",
                        disk + 1,
                        mounted.display()
                    ),
                ]
                .join("\n")
            };
            let hdiutil = [
                "#!/bin/sh".to_owned(),
                "if [ \"$1\" != info ]; then".to_owned(),
                r#"  echo "hdiutil: couldn't eject \"disk909\" - Resource busy" >&2"#.to_owned(),
                "  exit 16".to_owned(),
                "fi".to_owned(),
                "echo 'framework       : 683.160.3.702.1'".to_owned(),
                if earlier {
                    attached(907, Path::new(""))
                } else {
                    String::new()
                },
                format!("if [ -e '{}' ]; then", ejects.display()),
                format!(
                    "  checks=$(($(cat '{}' 2>/dev/null || echo 0) + 1))",
                    checks.display()
                ),
                format!("  echo \"$checks\" > '{}'", checks.display()),
                format!("  [ \"$checks\" -gt {listed} ] && exit 0"),
                "fi".to_owned(),
                attached(909, &mount),
                String::new(),
            ]
            .join("\n");
            let diskutil = [
                "#!/bin/sh",
                "if [ \"$1\" != eject ]; then",
                "  echo \"Could not find disk: $2\"",
                "  exit 1",
                "fi",
                &format!("echo \"$2\" >> '{}'", ejects.display()),
                &format!("if [ $(wc -l < '{}') -gt 1 ]; then", ejects.display()),
                "  echo \"Failed to find disk $2\"",
                "  exit 1",
                "fi",
                "echo \"Disk $2 ejected\"",
                "",
            ]
            .join("\n");
            let programs = [dir.join("hdiutil"), dir.join("diskutil")];
            for (program, script) in programs.iter().zip([hdiutil, diskutil]) {
                fs::write(program, script).unwrap();
                fs::set_permissions(program, Permissions::from_mode(0o755)).unwrap();
            }
            let [hdiutil, diskutil] = programs.map(|p| p.to_str().unwrap().to_owned());
            Fakes {
                hdiutil,
                diskutil,
                mount,
                ejects,
            }
        }

        /// `detach -force` of the mount point, every step by the fakes and
        /// none waiting: the line for stderr, or the panic's message.
        fn detach(&self, env: &super::TestEnv) -> Result<Option<String>, String> {
            use std::panic::{AssertUnwindSafe, catch_unwind};

            let tools = super::Tools {
                tries: &self.hdiutil,
                hdiutil: &self.hdiutil,
                diskutil: &self.diskutil,
                second: std::time::Duration::ZERO,
            };
            catch_unwind(AssertUnwindSafe(|| {
                env.run_hdiutil(&tools, &[&"detach", &"-force", &self.mount])
            }))
            .map_err(|panic| *panic.downcast::<String>().unwrap())
        }

        /// The line for stderr of a detach Disk Arbitration's eject finished.
        fn note(&self) -> String {
            format!(
                "duscope-testkit: hdiutil detach -force {} failed 6 times; diskutil eject \
                 ejected /dev/disk909",
                self.mount.display()
            )
        }

        /// The disk each `eject` named, in order.
        fn ejects(&self) -> Vec<String> {
            std::fs::read_to_string(&self.ejects)
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    /// Every try of a `detach` fails, and Disk Arbitration's first eject
    /// answers that it has ejected the image's whole disk while `hdiutil
    /// info` lists the image there for five checks more, as fakes of both:
    /// the detach is done at the sixth check, five seconds on, with the line
    /// for stderr and no second eject.
    #[test]
    fn p0_test_03_an_eject_hdiutil_info_sees_late_finishes_the_detach() {
        let env = super::TestEnv::new();
        let fakes = Fakes::new(&env, 5, false);
        assert_eq!(fakes.detach(&env), Ok(Some(fakes.note())));
        assert_eq!(fakes.ejects(), ["/dev/disk909"]);
    }

    /// The image file attached twice, as in run 44254785047: Disk
    /// Arbitration's eject of the whole disk the detach is for finishes it,
    /// though `hdiutil info` still lists the image at the whole disk of the
    /// other attachment, one an earlier detach left.
    #[test]
    fn p0_test_03_an_eject_finishes_the_detach_beside_an_earlier_attachment_of_the_image() {
        let env = super::TestEnv::new();
        let fakes = Fakes::new(&env, 0, true);
        assert_eq!(fakes.detach(&env), Ok(Some(fakes.note())));
        assert_eq!(fakes.ejects(), ["/dev/disk909"]);
    }

    /// An image `hdiutil info` lists at its whole disk however long after an
    /// eject that answers it has ejected the disk: the detach fails as
    /// before, with each try's output, every eject's answer, the first's with
    /// the seconds `hdiutil info` was given, and the disks' state.
    #[test]
    fn p0_test_03_an_image_still_listed_after_an_eject_fails_with_the_report() {
        let env = super::TestEnv::new();
        let fakes = Fakes::new(&env, u32::MAX, false);
        let message = fakes
            .detach(&env)
            .expect_err("a detach left attached passed");
        for each in [
            " failed 6 times:\n",
            "\ntry 6 on /dev/disk909 (",
            "Resource busy",
            "\n--- diskutil eject after the tries:\n\
             eject 1 after 0 s: Disk /dev/disk909 ejected \
             (hdiutil info still listed the image there 10 s later)\n\
             eject 2 after 5 s: Failed to find disk /dev/disk909\n",
            "\neject 4 after 15 s: Failed to find disk /dev/disk909\n",
            "\n--- hdiutil info:\n",
            "\n--- diskutil info:\nCould not find disk: /dev/disk909\n",
            "\n--- diskutil eject:\nFailed to find disk /dev/disk909",
        ] {
            assert!(message.contains(each), "{each:?} not in: {message}");
        }
        assert_eq!(fakes.ejects().len(), 5, "four ejects and the report's");
    }

    /// A fake `hdiutil` whose every `detach` fails as one after a detach
    /// that finished does, "No such file or directory", counting its tries
    /// in `tries`, and whose `info` lists one image, mounted at `mounted`:
    /// the `detach` of `target` by it, none waiting, and the tries it made.
    fn detach_unlisted(target: &Path, mounted: &Path) -> (Result<Option<String>, String>, u32) {
        use std::panic::{AssertUnwindSafe, catch_unwind};

        let env = super::TestEnv::new();
        let dir = env.tmp_dir();
        let tries = dir.join("tries");
        let hdiutil = dir.join("hdiutil");
        super::write_program(
            &hdiutil,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" != info ]; then\n\
                 \x20 echo x >> '{}'\n\
                 \x20 echo \"hdiutil: detach failed - No such file or directory\" >&2\n\
                 \x20 exit 1\n\
                 fi\n\
                 echo 'image-path      : /nowhere/image.dmg'\n\
                 printf '/dev/disk909\\tGUID_partition_scheme\\t\\n'\n\
                 printf '/dev/disk909s1\\t41504653-0000-11AA-AA11-00306543ECAC\\t%s\\n' '{}'\n",
                tries.display(),
                mounted.display()
            )
            .as_bytes(),
        )
        .unwrap();
        let hdiutil = hdiutil.to_str().unwrap();
        let tools = super::Tools {
            tries: hdiutil,
            hdiutil,
            diskutil: "false",
            second: std::time::Duration::ZERO,
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            env.run_hdiutil(&tools, &[&"detach", &"-force", &target])
        }))
        .map_err(|panic| *panic.downcast::<String>().unwrap());
        let made = std::fs::read_to_string(&tries)
            .unwrap_or_default()
            .lines()
            .count();
        (outcome, u32::try_from(made).unwrap())
    }

    /// A `detach` of a directory that `hdiutil info` lists no image at, and
    /// that is no mount point, is done at its first failed try: an earlier
    /// try detached it while reporting an error.
    #[test]
    fn p5_test_07_a_detach_of_what_is_no_mount_point_is_done() {
        let env = super::TestEnv::new();
        let plain = std::fs::canonicalize(env.tmp_dir()).unwrap();
        assert_eq!(
            detach_unlisted(&plain, Path::new("/nowhere/mnt")),
            (Ok(None), 1)
        );
        assert_eq!(
            detach_unlisted(&plain.join("gone"), Path::new("/nowhere/mnt")),
            (Ok(None), 1)
        );
    }

    /// A `detach` whose failed try leaves its target a mount point, which
    /// `hdiutil info` lists under another spelling or not at all, is not
    /// done: every try runs, and the detach fails with their output.
    #[test]
    fn p5_test_07_a_detach_that_leaves_a_mount_point_is_not_done() {
        use std::os::unix::fs::MetadataExt;

        // `/dev` is a mount point on macOS and Linux alike; the fake acts
        // on nothing.
        let mount = Path::new("/dev");
        assert_ne!(
            std::fs::metadata(mount).unwrap().dev(),
            std::fs::metadata("/").unwrap().dev()
        );
        let (outcome, tries) = detach_unlisted(mount, Path::new("/nowhere/mnt"));
        let message = outcome.expect_err("a detach that left a mount point passed");
        assert_eq!(tries, 6);
        assert!(message.contains(" failed 6 times:\n"), "{message}");
        assert!(message.contains("No such file or directory"), "{message}");
        // So is a `/dev` node `hdiutil info` lists no image at.
        let node = Path::new("/dev/null");
        let (outcome, tries) = detach_unlisted(node, Path::new("/nowhere/mnt"));
        assert!(outcome.is_err());
        assert_eq!(tries, 6);
    }

    /// An image left attached in a test's directory, as a failed `hdiutil
    /// detach` or `umount` leaves one: dropping the test's environment
    /// removes everything else and leaves the mounted volume, with what it
    /// holds, and the directories that lead to it.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
    fn p5_test_01_macos_an_image_left_attached_in_a_test_directory_is_kept() {
        use super::TestEnv;
        use std::fs;

        // Holds the image, and detaches it once the other is dropped.
        let holder = TestEnv::new();
        if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
            eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
            return;
        }
        let image = holder.tmp_dir().join("image.dmg");
        holder.hdiutil(&[
            &"create",
            &"-ov",
            &"-size",
            &"16m",
            &"-fs",
            &"APFS",
            &"-volname",
            &"KEPT",
            &image,
        ]);
        let env = TestEnv::new();
        let root = env.root().to_owned();
        let mount = env.tmp_dir().join("mnt");
        fs::create_dir_all(&mount).unwrap();
        fs::write(env.tmp_dir().join("beside"), b"beside").unwrap();
        holder.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
        fs::write(mount.join("inside"), b"inside").unwrap();

        drop(env);
        let inside = fs::read(mount.join("inside")).ok();
        let mut kept: Vec<String> = [root.clone(), root.join("tmp")]
            .iter()
            .flat_map(|dir| fs::read_dir(dir).into_iter().flatten())
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        kept.sort();
        holder.hdiutil(&[&"detach", &"-force", &mount]);
        let rest = mktree::remove_tree(&root);
        assert_eq!(inside.as_deref(), Some(&b"inside"[..]));
        assert_eq!(kept, ["mnt", "tmp"]);
        rest.unwrap();
        assert!(!root.exists());
    }
}
