//! Where test environments are made: the system's own temporary directory,
//! the account's on macOS (`getconf DARWIN_USER_TEMP_DIR`) and `/tmp`
//! elsewhere, whatever `TMPDIR` says.
//!
//! What a test reads can depend on how long its paths are: the viewer cuts a
//! path too long for its line, and a terminal wraps one. In the system's
//! directory every environment's path is as long as the last one's, run
//! after run, so a test that passes on a machine does not fail there under
//! a longer `TMPDIR`. Where `TMPDIR` names another directory, a line on
//! stderr says once a process where the environments are.
//!
//! The directory must serve, which two things can keep it from:
//! - It lies in a git repository (a `.git` at or above it, the rule of
//!   `explain`'s lookup). `explain` reports the nearest repository above a
//!   path, so one above every test tree would change the facts a test of it
//!   reads, and the paths a golden file names.
//! - On macOS, in a run that attaches disk images (`DUSCOPE_TEST_PLATFORM=1`),
//!   it lies outside the account's own temporary directory. Spotlight keeps
//!   no volume for a disk image mounted there; mounted elsewhere,
//!   `/private/tmp` included, a browsable image is given one, as in
//!   `/Volumes`. The image tests attach their images in their environment's
//!   `TMPDIR`.
//!
//! Where the system's directory does not serve, `TMPDIR` is used if it
//! does, and the line on stderr says why. When neither serves,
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
/// When neither the system's temporary directory nor `TMPDIR` serves, with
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

/// The directory chosen, and the line for stderr unless it is the system's
/// and `TMPDIR` names it too.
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

/// The directory test environments are made in: `system`, the system's own
/// temporary directory, else `tmpdir`, resolved; each must lie outside
/// every git repository and, where `within` is given, in it. The error
/// names why neither serves and the remedy.
pub(crate) fn choose(
    tmpdir: &Path,
    system: &Path,
    within: Option<&Path>,
) -> Result<Chosen, String> {
    let refused = match serves(system, within) {
        Ok(dir) => {
            let named = fs::canonicalize(tmpdir).is_ok_and(|tmpdir| tmpdir == dir);
            let note = (!named).then(|| {
                format!(
                    "test environments are made in {}, not in TMPDIR ({}): their paths are as \
                     long there whatever TMPDIR is",
                    dir.display(),
                    tmpdir.display()
                )
            });
            return Ok(Chosen { dir, note });
        }
        Err(why) => why,
    };
    match serves(tmpdir, within) {
        Ok(dir) => Ok(Chosen {
            note: Some(format!(
                "test environments are made in TMPDIR ({}), not in {}: it {refused}",
                dir.display(),
                system.display()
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
                "no temporary directory to make test environments in: {} {refused}, and TMPDIR \
                 ({}) {also}. Set TMPDIR to a directory outside every git repository{inside}",
                system.display(),
                tmpdir.display()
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
    let out = crate::output(Command::new("/usr/bin/getconf").arg("DARWIN_USER_TEMP_DIR"))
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
    /// every other may fall back on any `TMPDIR` that serves.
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

    /// The system's directory is the one used, whatever `TMPDIR` is: a
    /// directory that would serve, one in a git repository, one outside the
    /// account's directory in a run that attaches images, or one that does
    /// not exist. The line for stderr names both.
    #[test]
    fn p5_repo_02b_the_systems_directory_is_used_whatever_tmpdir_is() {
        let env = TestEnv::new();
        let (_, in_repo, account, elsewhere) = dirs(&env);
        for tmpdir in [
            account.join("T"),
            elsewhere.clone(),
            in_repo,
            elsewhere.join("gone"),
        ] {
            for within in [None, Some(account.as_path())] {
                let chosen = choose(&tmpdir, &account, within).unwrap();
                assert_eq!(chosen.dir, account, "{}", tmpdir.display());
                let note = chosen.note.unwrap();
                assert!(
                    note.starts_with(&format!(
                        "test environments are made in {}, not in TMPDIR ({}): ",
                        account.display(),
                        tmpdir.display()
                    )),
                    "{note}"
                );
            }
        }
    }

    /// Where `TMPDIR` is the system's directory, by its own path or through
    /// a symbolic link, as macOS's `/var/folders` leads to
    /// `/private/var/folders`, nothing is said, and the path used is the
    /// resolved one.
    #[test]
    fn p5_repo_02b_nothing_is_said_where_tmpdir_is_the_systems_directory() {
        let env = TestEnv::new();
        let (_, _, account, elsewhere) = dirs(&env);
        let link = elsewhere.join("link");
        std::os::unix::fs::symlink(&account, &link).unwrap();
        for (tmpdir, system) in [(&account, &account), (&link, &account), (&account, &link)] {
            assert_eq!(
                choose(tmpdir, system, Some(&account)),
                Ok(Chosen {
                    dir: account.clone(),
                    note: None
                })
            );
        }
    }

    /// Where the system's directory lies in a git repository, a `TMPDIR`
    /// that serves is used, and the line for stderr names the repository;
    /// in a run that attaches images, not one outside the account's
    /// directory, where Spotlight gives an image a volume.
    #[test]
    fn p5_repo_02b_tmpdir_is_used_where_the_systems_directory_does_not_serve() {
        let env = TestEnv::new();
        let (repo, in_repo, account, elsewhere) = dirs(&env);
        let chosen = choose(&elsewhere, &in_repo, None).unwrap();
        assert_eq!(chosen.dir, elsewhere);
        let note = chosen.note.unwrap();
        assert!(
            note.contains(&format!("made in TMPDIR ({})", elsewhere.display()))
                && note.contains(&format!("lies in the git repository at {}", repo.display())),
            "{note}"
        );
        let why = choose(&elsewhere, &in_repo, Some(&account)).unwrap_err();
        assert!(why.contains("Spotlight gives a disk image"), "{why}");
    }

    /// Where neither the system's temporary directory nor `TMPDIR` serves,
    /// the error names the repository found and the remedy.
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
