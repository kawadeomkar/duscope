//! The Trash in a build without debug assertions, on macOS.
//!
//! `NSFileManager` moves an item of the startup volume into the account's
//! own Trash, whatever `HOME` says. A debug build of duscope keeps a test's
//! items out of it: the test environment sets `DUSCOPE_TEST_TRASH`, and the
//! binary then moves nothing of the startup volume. A build without debug
//! assertions (`cargo test --release`, `--profile dist`) ignores that
//! variable by design, so there a test's `clean --yes` would put its files
//! in the account's Trash. In such a build on macOS, the binary the tests
//! run ([`duscope_bin`](crate::duscope_bin)) is a guard in front of
//! duscope: a shell script beside the build (`duscope-testkit/duscope` in
//! its profile directory) that runs duscope with the arguments it is given,
//! but refuses a command that could move an item of the startup volume to
//! the Trash, with exit status [`REFUSED`] and a line on stderr, and runs
//! nothing. Such a command is known by the options that make it move,
//! whatever the verb:
//!
//! - one told to move, by `--yes` (`clean`'s), or `clean` with a terminal on
//!   its stdin, where a typed yes acts; neither with `--permanent` nor with
//!   `--dry-run`, which move nothing to the Trash. It is refused when it
//!   names an item by a handle (`--from`), whose path the guard cannot read,
//!   or an item whose folder lies on the startup volume;
//! - a server allowed to delete, by `--allow-delete` (`mcp`'s), unless it
//!   names a root and each lies elsewhere;
//! - the interactive viewer, which moves what is marked in it, however it is
//!   opened: `view`, or `scan`'s `-i` alone, among other short flags
//!   (`-qi`), long (`--interactive`) or before any verb (`duscope -i`);
//!   unless it names a tree and each lies elsewhere.
//!
//! The options are read up to `--`; every argument after it is a path.
//!
//! The startup volume is that of `/` and `/System/Volumes/Data`, the two
//! mount points the walk's own guard names, by device; a path whose device
//! cannot be read counts as on it. Every other command runs as it is given:
//! the platform tests that move items on a disk image they attached, and
//! every test of another verb, run in such a build as in a debug one.
//!
//! The rule is the script's, so it is tested on every OS: there with the
//! devices a test names in place of the startup volume's.

use std::fmt::Write as _;
use std::fs::{self, Permissions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The exit status of a command the guard refuses.
pub(crate) const REFUSED: i32 = 86;

/// Whether the tests run duscope through the guard in a build for macOS or
/// another OS, with debug assertions or without: on macOS, without.
const fn guarded(macos: bool, debug_assertions: bool) -> bool {
    macos && !debug_assertions
}

/// Whether the tests run duscope through the guard in this build. Cargo
/// builds the tests and the binary they run with one profile, and no profile
/// of the workspace sets debug assertions per package, so this build's flag
/// is the binary's.
const ACTIVE: bool = guarded(cfg!(target_os = "macos"), cfg!(debug_assertions));

/// The mount points of the startup volume, as the walk's guard names them.
const STARTUP: [&str; 2] = ["/", "/System/Volumes/Data"];

/// The program the tests run for `real`, the duscope binary of the build:
/// the guard in front of it where [`ACTIVE`], written once a process;
/// otherwise `real` itself.
///
/// # Panics
///
/// When the guard cannot be written.
pub(crate) fn bin(real: PathBuf) -> PathBuf {
    static GUARD: OnceLock<PathBuf> = OnceLock::new();
    if !ACTIVE {
        return real;
    }
    GUARD
        .get_or_init(|| {
            let dir = real
                .parent()
                .unwrap_or(Path::new("."))
                .join("duscope-testkit");
            let guard = install(&dir, &real, &startup_devices()).unwrap_or_else(|e| {
                panic!("duscope-testkit: the Trash guard in {}: {e}", dir.display())
            });
            // To the process's stderr itself: the test harness keeps back
            // what `eprintln!` prints in a test that passes.
            let _ = writeln!(
                std::io::stderr(),
                "duscope-testkit: a build without debug assertions, whose duscope ignores \
                 DUSCOPE_TEST_TRASH: the tests run it through {}, which refuses, with exit \
                 status {REFUSED}, each command that could move an item of the startup volume \
                 to the account's own Trash",
                guard.display()
            );
            guard
        })
        .clone()
}

/// The devices of the startup volume's mount points that exist here.
pub(crate) fn startup_devices() -> Vec<u64> {
    let mut devices: Vec<u64> = STARTUP
        .iter()
        .filter_map(|mount| fs::metadata(mount).ok())
        .map(|meta| meta.dev())
        .collect();
    devices.sort_unstable();
    devices.dedup();
    devices
}

/// Writes the guard of `real` as `dir/duscope`, `startup` the devices it
/// refuses, and returns its path. Written beside and renamed into place,
/// so that a test process starting it never finds it half written; one
/// already there with the same text is kept.
pub(crate) fn install(dir: &Path, real: &Path, startup: &[u64]) -> std::io::Result<PathBuf> {
    let text = script(real, startup);
    let guard = dir.join("duscope");
    if fs::read(&guard).is_ok_and(|there| there == text) {
        return Ok(guard);
    }
    fs::create_dir_all(dir)?;
    let part = dir.join(format!(".duscope-{}", std::process::id()));
    fs::write(&part, &text)?;
    fs::set_permissions(&part, Permissions::from_mode(0o755))?;
    fs::rename(&part, &guard)?;
    Ok(guard)
}

/// `text` quoted for the shell, between single quotes.
fn quoted(text: &[u8]) -> Vec<u8> {
    let mut out = vec![b'\''];
    for &byte in text {
        if byte == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(byte);
        }
    }
    out.push(b'\'');
    out
}

/// The guard's text: a POSIX shell script that runs `real` with its
/// arguments, but refuses what the module's documentation lists, `startup`
/// being the startup volume's devices.
fn script(real: &Path, startup: &[u64]) -> Vec<u8> {
    // BSD's stat on macOS; GNU's, which this module's tests use, elsewhere.
    let device = if cfg!(target_os = "macos") {
        "stat -L -f %d"
    } else {
        "stat -L -c %d"
    };
    let devices = startup.iter().fold(String::new(), |mut all, dev| {
        let _ = write!(all, " {dev}");
        all
    });
    let mut text = b"#!/bin/sh\n".to_vec();
    text.extend_from_slice(b"bin=");
    text.extend(quoted(real.as_os_str().as_bytes()));
    text.extend_from_slice(
        format!(
            r#"
startup='{devices} '
# Written by duscope-testkit (crates/duscope-testkit/src/guard.rs) for a build
# without debug assertions, whose duscope ignores DUSCOPE_TEST_TRASH: it runs
# duscope, but refuses a command that could move an item of the startup volume
# to the account's own Trash, and runs nothing.
refuse() {{
  printf 'duscope-testkit: refused: %s. A build without debug assertions ignores DUSCOPE_TEST_TRASH, and the move would go to the account'\''s own Trash: run the tests in a debug build, or on a disk image (DUSCOPE_TEST_PLATFORM=1)\n' "$1" >&2
  exit {REFUSED}
}}
# Whether $1 lies on the startup volume, or its device cannot be read.
on_startup() {{
  dev=$({device} -- "$1" 2>/dev/null) || return 0
  case $startup in *" $dev "*) return 0 ;; esac
  return 1
}}
# What the command may do, read from its options up to `--`; after it every
# argument is a path. The viewer opens for `view` and for scan's `-i`, alone,
# among other short flags (`-qi`), long (`--interactive`) or before any verb.
clean= view= yes= keep= handle= mcp=
for arg do
  case $arg in
    --) break ;;
    clean) clean=1 ;;
    view | --interactive) view=1 ;;
    --yes) yes=1 ;;
    --permanent | --dry-run) keep=1 ;;
    --from | --from=*) handle=1 ;;
    --allow-delete) mcp=1 ;;
    --*) ;;
    -*i*) view=1 ;;
  esac
done
# A move without a person: told yes; or with one: a typed yes.
acts=
if [ -z "$keep" ] && {{ [ -n "$yes" ] || {{ [ -n "$clean" ] && [ -t 0 ]; }}; }}; then
  acts=1
fi
verb="the viewer"
[ -n "$view" ] || verb="mcp --allow-delete"
if [ -n "$acts$view$mcp" ]; then
  if [ -n "$acts" ] && [ -n "$handle" ]; then
    refuse "clean names an item by a handle (--from), whose path the test environment cannot check"
  fi
  # Every argument but the options, their values and the verb is a path;
  # after `--`, every one.
  named= skip= seen= rest=
  for arg do
    if [ -n "$skip" ]; then
      skip=
      continue
    fi
    if [ -z "$rest" ]; then
      case $arg in
        --) rest=1; continue ;;
        --config | --index-dir | --scan | --trust | -o | --output) skip=1; continue ;;
        -*) continue ;;
        clean | view | mcp | scan) if [ -z "$seen" ]; then seen=1; continue; fi ;;
      esac
    fi
    [ -e "$arg" ] || [ -L "$arg" ] || continue
    named=1
    if [ -n "$acts" ] && on_startup "$(dirname -- "$arg")"; then
      refuse "clean could move $arg, which lies on the startup volume, to the Trash"
    fi
    if [ -n "$view$mcp" ] && on_startup "$arg"; then
      refuse "$verb could move what lies under $arg, on the startup volume, to the Trash"
    fi
  done
  if [ -z "$named" ] && [ -n "$view$mcp" ]; then
    refuse "$verb names no tree that is there, and what it could move to the Trash may lie on the startup volume"
  fi
fi
exec "$bin" "$@"
"#
        )
        .as_bytes(),
    );
    text
}

#[cfg(test)]
mod tests {
    use super::{REFUSED, guarded, install};
    use crate::TestEnv;
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::process::{Output, Stdio};

    /// A guard in `env`'s directory in front of a program that writes the
    /// arguments it was given, one a line, to `ran` and exits 3; `startup`
    /// stands for the startup volume's devices.
    struct Guarded<'e> {
        env: &'e TestEnv,
        guard: PathBuf,
        ran: PathBuf,
    }

    impl<'e> Guarded<'e> {
        fn new(env: &'e TestEnv, startup: &[u64]) -> Guarded<'e> {
            let dir = env.tmp_dir().join("bin");
            fs::create_dir_all(&dir).unwrap();
            let ran = env.tmp_dir().join("ran");
            let real = dir.join("real duscope");
            fs::write(
                &real,
                format!(
                    "#!/bin/sh\nfor arg do printf '%s\\n' \"$arg\"; done > '{}'\nexit 3\n",
                    ran.display()
                ),
            )
            .unwrap();
            fs::set_permissions(&real, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
            let guard = install(&env.root().join("guard"), &real, startup).unwrap();
            Guarded { env, guard, ran }
        }

        /// The guard run with `args` in the environment's working
        /// directory, stdin closed.
        fn run(&self, args: &[&str]) -> Output {
            let _ = fs::remove_file(&self.ran);
            self.env
                .command(&self.guard)
                .args(args)
                .stdin(Stdio::null())
                .output()
                .unwrap()
        }

        /// Whether `args` were refused: the status, a line naming the
        /// refusal, and the program not run.
        fn refuses(&self, args: &[&str]) -> String {
            let out = self.run(args);
            let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
            assert_eq!(out.status.code(), Some(REFUSED), "{args:?}: {stderr}");
            assert!(stderr.starts_with("duscope-testkit: refused: "), "{stderr}");
            assert!(!self.ran.exists(), "{args:?} ran");
            stderr
        }

        /// Whether `args` ran, every one as given, with the program's own
        /// exit status.
        fn runs(&self, args: &[&str]) {
            let out = self.run(args);
            assert_eq!(
                out.status.code(),
                Some(3),
                "{args:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let ran = fs::read_to_string(&self.ran).unwrap();
            let expected: String = args.iter().flat_map(|arg| [arg, "\n"]).collect();
            assert_eq!(ran, expected);
        }
    }

    /// The device the environment's directories lie on, standing for the
    /// startup volume's.
    fn device(env: &TestEnv) -> u64 {
        fs::metadata(env.root()).unwrap().dev()
    }

    fn text(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    #[test]
    fn p5_test_07_a_clean_that_may_move_an_item_of_the_startup_volume_is_refused() {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let file = env.work_dir().join("a.bin");
        fs::write(&file, b"kept").unwrap();
        let said = guarded.refuses(&["clean", text(&file), "--yes", "--json"]);
        assert!(
            said.contains(&format!("clean could move {}, which", file.display())),
            "{said}"
        );
        // Named relative to the working directory, after a global flag.
        guarded.refuses(&["-q", "clean", "--yes", "a.bin"]);
        // By a handle, whose item the guard cannot see.
        guarded.refuses(&["clean", "--from", "0123abcd", "--yes"]);
        guarded.refuses(&["clean", "--from=0123abcd", "--yes"]);
        assert_eq!(fs::read(&file).unwrap(), b"kept");
        // A plan only, a permanent removal, a dry run, and a path that is
        // not there: none moves anything to the Trash.
        guarded.runs(&["clean", text(&file), "--json"]);
        guarded.runs(&["clean", text(&file), "--yes", "--permanent"]);
        guarded.runs(&["clean", text(&file), "--dry-run"]);
        guarded.runs(&["clean", "gone.bin", "--yes"]);
        // The path of the saved scan or the index is no item.
        guarded.runs(&["clean", "--scan", text(&file), "gone.bin", "--yes"]);
        // An item named like an option, after `--`, or like the verb.
        fs::write(env.work_dir().join("-n"), b"kept").unwrap();
        guarded.refuses(&["clean", "--yes", "--", "-n"]);
        fs::write(env.work_dir().join("clean"), b"kept").unwrap();
        guarded.refuses(&["clean", "clean", "--yes"]);
        // After `--` an argument is a path, whatever it is spelled.
        fs::write(env.work_dir().join("--dry-run"), b"kept").unwrap();
        guarded.refuses(&["clean", "--yes", "--", "--dry-run"]);
    }

    /// The viewer moves what is marked in it, however it is opened: `view`,
    /// or `scan`'s `-i`, spelled long, in a cluster of short flags, or
    /// before any verb, as `duscope -i` scans.
    #[test]
    fn p5_test_07_every_way_into_the_viewer_is_refused_on_the_startup_volume() {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let tree = env.work_dir();
        let tree = text(&tree);
        for args in [
            &["view", tree][..],
            &["scan", "-i", tree],
            &["scan", "--interactive", tree],
            &["scan", "-i", "--save", tree],
            &["scan", "--interactive", "--save", tree],
            &["scan", tree, "-qi"],
            &["-i", tree],
            &["-i", "--save", tree],
            &[tree, "-i"],
            &["-x", "-ri", tree],
            &["--interactive", tree],
            &["-i"],
            &["scan", "-i", "--save"],
        ] {
            let said = guarded.refuses(args);
            assert!(said.contains(": the viewer "), "{args:?}: {said}");
        }
        // No viewer: a scan without `-i`, long flags that hold an i, and an
        // `-i` after `--`, which is a path.
        guarded.runs(&["scan", tree, "-x", "--save"]);
        guarded.runs(&["scan", tree, "--index-dir", tree, "--json"]);
        guarded.runs(&["scan", "--", "-i"]);
    }

    #[test]
    fn p5_test_07_the_viewer_and_a_server_that_moves_are_refused_on_the_startup_volume() {
        let env = TestEnv::new();
        let guarded = Guarded::new(&env, &[device(&env)]);
        let tree = env.work_dir();
        let said = guarded.refuses(&["view", text(&tree)]);
        assert!(
            said.contains(&format!(
                "the viewer could move what lies under {},",
                tree.display()
            )),
            "{said}"
        );
        guarded.refuses(&["view"]);
        guarded.refuses(&["view", "--scan", "latest"]);
        guarded.refuses(&["mcp", "--roots", text(&tree), "--allow-delete"]);
        guarded.refuses(&["mcp", "--allow-delete", "--roots", "/nowhere"]);
        // A server that offers no deletion, and the other verbs.
        guarded.runs(&["mcp", "--roots", text(&tree)]);
        guarded.runs(&["scan", text(&tree), "--save"]);
        guarded.runs(&["explain", text(&tree), "--json"]);
        guarded.runs(&["schema", "clean", "--yes"]);
    }

    #[test]
    fn p5_test_07_off_the_startup_volume_every_command_runs_with_its_arguments() {
        let env = TestEnv::new();
        // A device no directory here lies on.
        let guarded = Guarded::new(&env, &[device(&env).wrapping_add(1)]);
        let tree = env.work_dir();
        let file = tree.join("a.bin");
        fs::write(&file, b"kept").unwrap();
        guarded.runs(&["clean", text(&file), "--yes", "--json"]);
        guarded.runs(&["view", text(&tree)]);
        guarded.runs(&["mcp", "--roots", text(&tree), "--allow-delete"]);
        // Each argument as it was given, quotes, spaces and patterns kept.
        guarded.runs(&["top", "a b", "'q'", "\"$HOME\"", "*", "x\ny", ""]);
        guarded.runs(&[]);
    }

    /// The tests run duscope through the guard in a build without debug
    /// assertions on macOS, and in no other.
    #[test]
    fn p5_test_07_the_guard_is_on_in_a_build_without_debug_assertions_on_macos_alone() {
        for (macos, debug_assertions, on) in [
            (true, false, true),
            (true, true, false),
            (false, false, false),
            (false, true, false),
        ] {
            assert_eq!(
                guarded(macos, debug_assertions),
                on,
                "macOS {macos}, debug assertions {debug_assertions}"
            );
        }
        let on = cfg!(target_os = "macos") && !cfg!(debug_assertions);
        assert_eq!(super::ACTIVE, on);
        let (real, bin) = (crate::built_bin(), crate::duscope_bin());
        if on {
            assert_eq!(bin, real.with_file_name("duscope-testkit").join("duscope"));
            let script = String::from_utf8(fs::read(&bin).unwrap()).unwrap();
            assert!(
                script.contains(&format!("\nbin='{}'\n", real.display())),
                "{script}"
            );
        } else {
            assert_eq!(bin, real);
        }
    }

    #[test]
    fn p5_test_07_a_guard_already_written_is_kept_and_another_replaced() {
        let env = TestEnv::new();
        let dir = env.root().join("guard");
        let real = Path::new("/nowhere/duscope");
        let first = install(&dir, real, &[1, 2]).unwrap();
        let written = fs::metadata(&first).unwrap();
        assert_eq!(written.mode() & 0o777, 0o755);
        assert_eq!(install(&dir, real, &[1, 2]).unwrap(), first);
        assert_eq!(fs::metadata(&first).unwrap().ino(), written.ino());
        install(&dir, real, &[3]).unwrap();
        assert_ne!(fs::metadata(&first).unwrap().ino(), written.ino());
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["duscope"]);
    }

    /// The startup volume's devices are those of `/` and of the data volume
    /// beside it, and a guard written with them refuses a clean of a test's
    /// own file where, and only where, the file lies on one of them: on a Mac
    /// whose TMPDIR lies on the startup volume, as it does by default, every
    /// test's.
    #[cfg(target_os = "macos")]
    #[test]
    fn p5_test_07_macos_the_guard_refuses_what_lies_on_the_startup_volume() {
        let env = TestEnv::new();
        let startup = super::startup_devices();
        for mount in super::STARTUP {
            let dev = fs::metadata(mount).unwrap().dev();
            assert!(startup.contains(&dev), "{mount}: {startup:?}");
        }
        let guarded = Guarded::new(&env, &startup);
        let file = env.work_dir().join("a.bin");
        fs::write(&file, b"kept").unwrap();
        let args = ["clean", text(&file), "--yes"];
        if startup.contains(&device(&env)) {
            guarded.refuses(&args);
        } else {
            guarded.runs(&args);
        }
    }
}
