//! Where test environments are made: a temporary directory every test holds
//! in, whatever the machine's `TMPDIR`.
//!
//! `TMPDIR` serves unless one of two things holds of it:
//! - It lies in a git repository (a `.git` at or above it, the rule of
//!   `explain`'s lookup). `explain` reports the nearest repository above a
//!   path, so one above every test tree would change the facts a test of it
//!   reads, and the paths a golden file names.
//! - On macOS, in a run that attaches disk images (`DUSCOPE_TEST_PLATFORM=1`),
//!   it lies outside the account's own temporary directory (`getconf
//!   DARWIN_USER_TEMP_DIR`). Spotlight keeps no volume for a disk image
//!   mounted there; mounted elsewhere, `/private/tmp` included, a browsable
//!   image is given one, as in `/Volumes`. The image tests attach their
//!   images in their environment's `TMPDIR`. Other runs keep the `TMPDIR`
//!   they are given.
//!
//! Otherwise the environments are made in the system's own temporary
//! directory, the account's on macOS and `/tmp` elsewhere, and a line on
//! stderr says so, once a process. When that one does not serve either,
//! [`TestEnv::new`](crate::TestEnv::new) refuses to start, naming why and
//! the remedy.

use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

/// The directory a test environment is made in, chosen once a process.
///
/// # Panics
///
/// When neither `TMPDIR` nor the system's temporary directory serves, with
/// the reasons and the remedy.
pub(crate) fn base() -> &'static Path {
    static BASE: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    let chosen = BASE.get_or_init(|| {
        let account = account_temp_dir();
        let system = account.clone().unwrap_or_else(|| PathBuf::from("/tmp"));
        let platform = std::env::var_os("DUSCOPE_TEST_PLATFORM");
        let within = keep_to(platform.as_deref(), account.as_deref());
        let chosen = choose(&std::env::temp_dir(), &system, within)?;
        if let Some(note) = chosen.note {
            // To the process's stderr itself: the test harness keeps back
            // what `eprintln!` prints in a test that passes.
            let _ = writeln!(std::io::stderr(), "duscope-testkit: {note}");
        }
        Ok(chosen.dir)
    });
    match chosen {
        Ok(dir) => dir,
        Err(why) => panic!("duscope-testkit: {why}"),
    }
}

/// The directory chosen, and the line for stderr when it is not `TMPDIR`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Chosen {
    pub(crate) dir: PathBuf,
    pub(crate) note: Option<String>,
}

/// The directory the environments must lie in for Spotlight to give a disk
/// image a test attaches no volume: the account's temporary directory
/// (`account`, macOS's alone) in a run that attaches images (`platform`,
/// the value of `DUSCOPE_TEST_PLATFORM`, is `1`); none otherwise.
fn keep_to<'a>(platform: Option<&OsStr>, account: Option<&'a Path>) -> Option<&'a Path> {
    account.filter(|_| platform.is_some_and(|value| value == "1"))
}

/// The directory test environments are made in: `tmpdir`, else `system`,
/// the system's own temporary directory, resolved; each must lie outside
/// every git repository and, where `within` is given, in it. The error
/// names why neither serves and the remedy.
pub(crate) fn choose(
    tmpdir: &Path,
    system: &Path,
    within: Option<&Path>,
) -> Result<Chosen, String> {
    let refused = match serves(tmpdir, within) {
        Ok(dir) => return Ok(Chosen { dir, note: None }),
        Err(why) => why,
    };
    match serves(system, within) {
        Ok(dir) => Ok(Chosen {
            note: Some(format!(
                "test environments are made in {}, not in TMPDIR ({}): it {refused}",
                dir.display(),
                tmpdir.display()
            )),
            dir,
        }),
        Err(also) => {
            let inside = within.map_or_else(String::new, |within| {
                format!(
                    ", within the account's temporary directory ({})",
                    within.display()
                )
            });
            Err(format!(
                "no temporary directory to make test environments in: TMPDIR ({}) {refused}, \
                 and {} {also}. Set TMPDIR to a directory outside every git repository{inside}",
                tmpdir.display(),
                system.display()
            ))
        }
    }
}

/// `dir` resolved, when test environments may be made in it; else why not.
fn serves(dir: &Path, within: Option<&Path>) -> Result<PathBuf, String> {
    let dir = fs::canonicalize(dir).map_err(|e| format!("cannot be resolved ({e})"))?;
    if let Some(repository) = dir.ancestors().find(|d| d.join(".git").exists()) {
        return Err(format!(
            "lies in the git repository at {}, which explain's git lookup would find above \
             every test tree",
            repository.display()
        ));
    }
    if let Some(within) = within
        && !dir.starts_with(within)
    {
        return Err(format!(
            "lies outside the account's temporary directory ({}), and Spotlight gives a disk \
             image the tests attach there a volume",
            within.display()
        ));
    }
    Ok(dir)
}

/// The account's temporary directory on macOS, as `getconf` prints it
/// (`confstr(_CS_DARWIN_USER_TEMP_DIR)`), resolved; `None` elsewhere, or
/// when `getconf` cannot tell.
fn account_temp_dir() -> Option<PathBuf> {
    if std::env::consts::OS != "macos" {
        return None;
    }
    let out = Command::new("/usr/bin/getconf")
        .arg("DARWIN_USER_TEMP_DIR")
        .output()
        .ok()
        .filter(|out| out.status.success())?;
    let text = String::from_utf8(out.stdout).ok()?;
    fs::canonicalize(text.trim_end()).ok()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use std::ffi::OsStr;

    use super::{Chosen, choose, keep_to};
    use crate::TestEnv;

    /// The nearest directory at or above `dir` that holds `.git`, as
    /// `explain`'s lookup finds it.
    fn repository_above(dir: &Path) -> Option<PathBuf> {
        dir.ancestors()
            .find(|d| d.join(".git").exists())
            .map(Path::to_owned)
    }

    /// Directories under the test's own: a repository (`repo/.git`) holding
    /// `repo/tmp`, and `account` and `elsewhere` outside it.
    fn dirs(env: &TestEnv) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let top = fs::canonicalize(env.tmp_dir()).unwrap();
        for dir in ["repo/.git", "repo/tmp", "account/T", "elsewhere"] {
            fs::create_dir_all(top.join(dir)).unwrap();
        }
        (
            top.join("repo"),
            top.join("repo/tmp"),
            top.join("account"),
            top.join("elsewhere"),
        )
    }

    /// Whatever `TMPDIR` is, no git repository lies above a test's
    /// directory: `explain`'s lookup finds none for the paths of its tree.
    #[test]
    fn p5_test_05_no_git_repository_lies_above_a_test_environment() {
        let env = TestEnv::new();
        assert_eq!(
            repository_above(env.root()),
            None,
            "{}",
            env.root().display()
        );
    }

    /// Only a run that attaches disk images (`DUSCOPE_TEST_PLATFORM=1`) on
    /// macOS keeps its environments to the account's temporary directory;
    /// every other keeps the `TMPDIR` it is given.
    #[test]
    fn p5_test_05_only_a_run_that_attaches_images_keeps_to_the_accounts_directory() {
        let account = Path::new("/var/folders/xy/abc/T");
        let one = Some(OsStr::new("1"));
        assert_eq!(keep_to(one, Some(account)), Some(account));
        assert_eq!(keep_to(None, Some(account)), None);
        assert_eq!(keep_to(Some(OsStr::new("0")), Some(account)), None);
        assert_eq!(keep_to(Some(OsStr::new("")), Some(account)), None);
        assert_eq!(keep_to(one, None), None, "off macOS");
    }

    /// A `TMPDIR` that serves is the one used, with nothing said.
    #[test]
    fn p5_test_05_a_tmpdir_that_serves_is_used() {
        let env = TestEnv::new();
        let (_, _, account, elsewhere) = dirs(&env);
        let inside = account.join("T");
        assert_eq!(
            choose(&inside, &account, Some(&account)),
            Ok(Chosen {
                dir: inside,
                note: None
            })
        );
        // Outside the account's directory, in a run that attaches no image.
        assert_eq!(
            choose(&elsewhere, &account, None),
            Ok(Chosen {
                dir: elsewhere,
                note: None
            })
        );
    }

    /// A `TMPDIR` in a git repository gives way to the system's temporary
    /// directory, and the line for stderr names the repository.
    #[test]
    fn p5_test_05_a_tmpdir_in_a_git_repository_gives_way_to_the_systems() {
        let env = TestEnv::new();
        let (repo, tmp, account, _) = dirs(&env);
        for within in [None, Some(account.as_path())] {
            assert_eq!(choose(&tmp, &account, within).unwrap().dir, account);
        }
        let chosen = choose(&tmp, &account, None).unwrap();
        let note = chosen.note.unwrap();
        assert!(
            note.contains(&format!("lies in the git repository at {}", repo.display())),
            "{note}"
        );
        assert!(
            note.contains(&format!("not in TMPDIR ({})", tmp.display())),
            "{note}"
        );
    }

    /// On macOS, in a run that attaches images, a `TMPDIR` outside the
    /// account's temporary directory, as `/private/tmp` is, gives way to the
    /// account's, and the line says why.
    #[test]
    fn p5_test_05_a_tmpdir_outside_the_accounts_gives_way_to_it() {
        let env = TestEnv::new();
        let (_, _, account, elsewhere) = dirs(&env);
        let chosen = choose(&elsewhere, &account, Some(&account)).unwrap();
        assert_eq!(chosen.dir, account);
        let note = chosen.note.unwrap();
        assert!(note.contains("Spotlight gives a disk image"), "{note}");
    }

    /// Where the system's temporary directory does not serve either, the
    /// error names the repository found and the remedy.
    #[test]
    fn p5_test_05_no_directory_that_serves_refuses_with_the_remedy() {
        let env = TestEnv::new();
        let (repo, tmp, _, _) = dirs(&env);
        let why = choose(&tmp, &repo, Some(&repo)).unwrap_err();
        assert!(
            why.contains(&format!("lies in the git repository at {}", repo.display())),
            "{why}"
        );
        assert!(
            why.ends_with(&format!(
                "Set TMPDIR to a directory outside every git repository, within the \
                 account's temporary directory ({})",
                repo.display()
            )),
            "{why}"
        );
    }
}
