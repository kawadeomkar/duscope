//! The output directory (`target/fixtures.noindex`): the tree, its build
//! record, the build lock and the registry of test processes holding the tree.
//!
//! ```text
//! target/fixtures.noindex/
//!   tree/          the reference tree tests scan
//!   record.toml    the build record (manifest hash, skipped cases)
//!   holders/<pid>  processes holding the test modes (unreadable directories),
//!                  each file locked by its process while it holds the tree
//!   .build-lock    the file whose lock (flock) serialises builds and
//!                  test-mode changes
//!   .mktree        the marker that lets a rebuild replace what is here
//! ```
//!
//! The `.noindex` suffix keeps Spotlight out of the tree on macOS. Its
//! importers read files soon after they are written, and macOS moves the
//! atime of a file that is read even when the planned atime lies in the
//! future: within four minutes of a build, 270 of 400 sampled files had
//! moved, and none below a `.noindex` directory.
//!
//! Unreadable directories are kept readable at rest, so `cargo clean`, `rm
//! -rf` and CI caches (tar) can always walk the tree, and get their test
//! mode (000, 0444) only while a test environment holds the tree.

use std::fs::{self, File, Permissions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::build::{abs, build_tree};
use crate::plan::Plan;
use crate::record::Record;
use crate::{Error, Result};

/// How long to wait for another process's build before giving up.
const LOCK_TIMEOUT: Duration = Duration::from_secs(900);

/// The build lock's file in the output directory. An earlier mktree locked
/// a directory, `.lock/`, which this one neither reads nor needs.
const LOCK: &str = ".build-lock";

/// The file that marks a directory as a mktree output directory.
const MARKER: &str = ".mktree";

/// What a holder's file says when its process keeps it locked (`flock`)
/// while it holds the tree. The lock ends with the process, however it ends,
/// so such a holder is live while the lock is held, whatever its pid has
/// come to name since. A file without it (one written where the filesystem
/// takes no lock) is live while its pid is.
const LOCKED: &[u8] = b"locked by its process while it holds the tree\n";

/// The holder files this process keeps open, and locked, while it holds a
/// tree.
static HELD: Mutex<Vec<(PathBuf, File)>> = Mutex::new(Vec::new());

fn io_err(what: &str, path: &Path, err: &io::Error) -> Error {
    Error::new(format!("{what} {}: {err}", path.display()))
}

/// The output directory of the fixture tree.
#[derive(Clone, Debug)]
pub struct OutDir {
    path: PathBuf,
    /// The directory is mktree's by its name (the workspace default), so a
    /// build may replace whatever it holds.
    reserved: bool,
}

impl OutDir {
    /// An output directory at `path`.
    pub fn new(path: impl Into<PathBuf>) -> OutDir {
        OutDir {
            path: path.into(),
            reserved: false,
        }
    }

    /// `fixtures.noindex` in cargo's target directory for this workspace:
    /// the ancestor of the running executable (mktree, or a test binary in
    /// `deps/`) that holds cargo's `CACHEDIR.TAG`, so `CARGO_TARGET_DIR`,
    /// `--target-dir` and `[build] target-dir` all count. An executable
    /// outside a target directory falls back to `$CARGO_TARGET_DIR`
    /// (relative to the workspace root), else `<workspace>/target`. `just
    /// fixtures` and the test kit both use it.
    ///
    /// It is reserved for mktree by its name, so a build replaces whatever it
    /// holds without the marker. A cache of `target/` can keep the tree and
    /// lose its files: rust-cache, before CI saves `target/`, deletes every
    /// file it does not take for a build artifact, the marker and the record
    /// with them, and keeps the directories.
    pub fn workspace_default() -> OutDir {
        let built_in = std::env::current_exe().ok().and_then(|exe| {
            exe.ancestors()
                .skip(1)
                .find(|dir| dir.join("CACHEDIR.TAG").is_file())
                .map(Path::to_path_buf)
        });
        let target = built_in.unwrap_or_else(|| {
            let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
            let workspace = manifest_dir.ancestors().nth(3).unwrap_or(manifest_dir);
            match std::env::var_os("CARGO_TARGET_DIR") {
                Some(dir) => workspace.join(dir),
                None => workspace.join("target"),
            }
        });
        OutDir {
            path: target.join("fixtures.noindex"),
            reserved: true,
        }
    }

    /// The directory itself.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The tree's root.
    pub fn tree(&self) -> PathBuf {
        self.path.join("tree")
    }

    /// The build record's path.
    pub fn record_path(&self) -> PathBuf {
        self.path.join("record.toml")
    }

    fn holders(&self) -> PathBuf {
        self.path.join("holders")
    }

    /// The record of the current build, if there is one.
    pub fn record(&self) -> Result<Option<Record>> {
        match fs::read_to_string(self.record_path()) {
            Ok(text) => Record::parse(&text).map(Some),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(io_err("read", &self.record_path(), &err)),
        }
    }

    fn lock(&self) -> Result<BuildLock> {
        fs::create_dir_all(&self.path).map_err(|err| io_err("create", &self.path, &err))?;
        BuildLock::acquire(&self.path.join(LOCK), LOCK_TIMEOUT)
    }

    /// Makes sure a build may replace what the directory holds: it is the
    /// workspace default, carries the marker, holds a build record (a
    /// directory built before the marker existed), or holds nothing but the
    /// lock. A build deletes `tree/`, `holders/` and the `.tmp-*` and `.old-*`
    /// entries below it, so `--out` naming an unrelated directory must stop
    /// here. Called under the lock.
    fn claim(&self) -> Result<()> {
        let marker = self.path.join(MARKER);
        if marker.is_file() {
            return Ok(());
        }
        let entries =
            fs::read_dir(&self.path).map_err(|err| io_err("read_dir", &self.path, &err))?;
        let empty = entries
            .flatten()
            .all(|e| e.file_name() == MARKER || e.file_name() == LOCK);
        if !self.reserved && !empty && !matches!(self.record(), Ok(Some(_))) {
            return Err(Error::new(format!(
                "{} is not a mktree output directory (it holds no {MARKER} and no \
                 record.toml, and is not empty): pass a new or empty directory",
                self.path.display()
            )));
        }
        fs::write(&marker, b"mktree output directory\n")
            .map_err(|err| io_err("write", &marker, &err))
    }

    /// Builds the tree unless the current one was built from the same
    /// manifest hash by a process that mode 000 stops as it stops this one
    /// (or `force` is set). The new tree is built beside the old one and
    /// swapped in; the record is written last, so a tree without a matching
    /// record is never mistaken for a finished one. Returns the record and
    /// whether a build ran.
    ///
    /// A build is refused while another live process holds the tree: it
    /// would change the tree under that process's tests, and forget it as a
    /// holder.
    pub fn ensure(&self, plan: &Plan, force: bool) -> Result<(Record, bool)> {
        let _lock = self.lock()?;
        self.claim()?;
        let hash = plan.hash();
        let probe = self.path.join(format!(".tmp-{}-probe", std::process::id()));
        let unreadable_effective = crate::build::mode_000_denies(&probe)?;
        let _ = fs::remove_dir(&probe);
        // A record this generator cannot read (another format) means
        // rebuild. So does one whose unreadable cases were built for another
        // kind of process (root built the tree a user tests, or the reverse):
        // they would be marked built where they cannot work, or skipped
        // where they do.
        if !force
            && let Ok(Some(record)) = self.record()
            && record.hash == hash
            && record.unreadable_effective == unreadable_effective
            && self.tree().is_dir()
        {
            return Ok((record, false));
        }
        let others = self.other_live_holders();
        if !others.is_empty() {
            return Err(Error::new(format!(
                "{} is held by {} other live test process(es) ({}): a build would change it \
                 under their tests; build again once they finish",
                self.tree().display(),
                others.len(),
                others.join(", ")
            )));
        }
        self.remove_leftovers()?;
        let pid = std::process::id();
        let tmp = self.path.join(format!(".tmp-{pid}"));
        let record = build_tree(plan, &tmp.join("tree"), &tmp.join("scratch"))?;
        let tmp_record = tmp.join("record.toml");
        fs::write(&tmp_record, record.to_toml())
            .map_err(|err| io_err("write", &tmp_record, &err))?;
        match fs::remove_file(self.record_path()) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(io_err("remove", &self.record_path(), &err)),
        }
        if fs::symlink_metadata(self.tree()).is_ok() {
            let old = self.path.join(format!(".old-{pid}"));
            fs::rename(self.tree(), &old).map_err(|err| io_err("rename", &self.tree(), &err))?;
            remove_tree(&old)?;
        }
        forget_held(&self.holders());
        remove_tree(&self.holders())?;
        fs::rename(tmp.join("tree"), self.tree()).map_err(|err| io_err("rename", &tmp, &err))?;
        fs::rename(&tmp_record, self.record_path())
            .map_err(|err| io_err("rename", &tmp_record, &err))?;
        remove_tree(&tmp)?;
        Ok((record, true))
    }

    /// Removes half-built trees left by an interrupted build.
    fn remove_leftovers(&self) -> Result<()> {
        let entries =
            fs::read_dir(&self.path).map_err(|err| io_err("read_dir", &self.path, &err))?;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(".tmp-") || name.starts_with(".old-") {
                remove_tree(&entry.path())?;
            }
        }
        Ok(())
    }

    /// Registers this process as a holder and applies the test modes. Beside
    /// another live holder the tree is armed already, so only the test modes
    /// are applied: restoring the modes at rest first, as [`arm`] does, would
    /// open the unreadable directories under that holder's tests.
    ///
    /// The holder's file, `holders/<pid>`, stays open and locked until
    /// [`release`](OutDir::release) or the end of the process.
    pub fn hold(&self, plan: &Plan) -> Result<()> {
        let _lock = self.lock()?;
        let others = self.other_live_holders();
        let holders = self.holders();
        fs::create_dir_all(&holders).map_err(|err| io_err("create", &holders, &err))?;
        let me = holders.join(std::process::id().to_string());
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        if !(held.iter().any(|(path, _)| *path == me) && me.is_file()) {
            held.retain(|(path, _)| *path != me);
            held.push((me.clone(), write_holder(&me)?));
        }
        drop(held);
        if others.is_empty() {
            arm(&self.tree(), plan)
        } else {
            apply_test_modes(&self.tree(), plan)
        }
    }

    /// Unregisters this process; restores the modes at rest when no live
    /// holder remains.
    pub fn release(&self, plan: &Plan) -> Result<()> {
        let _lock = self.lock()?;
        let me = self.holders().join(std::process::id().to_string());
        let _ = fs::remove_file(&me);
        HELD.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(path, _)| *path != me);
        if self.other_live_holders().is_empty() {
            disarm(&self.tree(), plan)?;
        }
        Ok(())
    }

    /// The live holders other than this process, by their file's name;
    /// forgets the dead ones. Called under the lock.
    fn other_live_holders(&self) -> Vec<String> {
        let me = std::process::id().to_string();
        let mut live = Vec::new();
        if let Ok(entries) = fs::read_dir(self.holders()) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == me {
                    continue;
                }
                if holder_live(&entry.path(), &name) {
                    live.push(name);
                } else {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        live.sort();
        live
    }

    /// Applies the test modes without registering a holder (`mktree --arm`).
    pub fn arm(&self, plan: &Plan) -> Result<()> {
        let _lock = self.lock()?;
        arm(&self.tree(), plan)
    }

    /// Restores the modes at rest and forgets every holder (`mktree
    /// --disarm`, for a tree left armed by a crashed test process).
    pub fn disarm(&self, plan: &Plan) -> Result<()> {
        let _lock = self.lock()?;
        forget_held(&self.holders());
        remove_tree(&self.holders())?;
        disarm(&self.tree(), plan)
    }
}

/// Writes this process's holder file `path`, locked where the filesystem
/// takes the lock, and returns it open: the lock lasts while it is. It is
/// written beside and renamed into place, so that a holder file is never
/// found without what it says.
fn write_holder(path: &Path) -> Result<File> {
    let part = path.with_file_name(format!(".{}.part", std::process::id()));
    let mut file = File::create(&part).map_err(|err| io_err("create", &part, &err))?;
    if file.try_lock().is_ok() {
        file.write_all(LOCKED)
            .map_err(|err| io_err("write", &part, &err))?;
    }
    fs::rename(&part, path).map_err(|err| io_err("rename", &part, &err))?;
    Ok(file)
}

/// Whether the holder whose file is `path`, named `name`, is live: while
/// the file is locked, if it says it is kept locked; else while a process
/// has its name for a pid.
fn holder_live(path: &Path, name: &str) -> bool {
    if fs::read(path).is_ok_and(|text| text == LOCKED) {
        match File::open(path).map(|file| file.try_lock()) {
            Ok(Err(TryLockError::WouldBlock)) => return true,
            Ok(Ok(())) => return false,
            // A lock that cannot be tested: the pid decides.
            Ok(Err(TryLockError::Error(_))) | Err(_) => {}
        }
    }
    alive(name)
}

/// Closes, and so unlocks, the holder files this process keeps in
/// `holders`, which a rebuild or `mktree --disarm` removes.
fn forget_held(holders: &Path) {
    HELD.lock()
        .unwrap_or_else(PoisonError::into_inner)
        .retain(|(path, _)| !path.starts_with(holders));
}

/// Applies the test modes of `plan` to the tree at `root`: restores the
/// modes at rest from the top first (so nested entries stay reachable), then
/// applies the test modes from the bottom up.
pub fn arm(root: &Path, plan: &Plan) -> Result<()> {
    disarm(root, plan)?;
    apply_test_modes(root, plan)
}

/// Applies the test modes of `plan` from the bottom up, nothing else.
fn apply_test_modes(root: &Path, plan: &Plan) -> Result<()> {
    for e in plan.entries.iter().rev() {
        if let Some(mode) = e.test_mode {
            let path = abs(root, &e.path);
            fs::set_permissions(&path, Permissions::from_mode(mode))
                .map_err(|err| io_err("chmod", &path, &err))?;
        }
    }
    Ok(())
}

/// Restores the modes at rest of every entry that has a test mode.
pub fn disarm(root: &Path, plan: &Plan) -> Result<()> {
    for e in &plan.entries {
        if e.test_mode.is_some() {
            let path = abs(root, &e.path);
            fs::set_permissions(&path, Permissions::from_mode(e.mode))
                .map_err(|err| io_err("chmod", &path, &err))?;
        }
    }
    Ok(())
}

/// Whether a directory whose device is `dev`, below one whose device is
/// `above` (the tree's, or its parent's), is a mount point: the one answer
/// every remover of test trees and the test kit give. A directory on another
/// device is a mount, a test's that a failed `umount` or `hdiutil detach` left
/// behind, which can be the system's own (a second mount of `devtmpfs` is the
/// machine's `/dev`), or a btrfs subvolume, which has a device number of its
/// own. A bind mount of the same device is not one.
pub fn mount_point<D: PartialEq + Copy>(dev: D, above: D) -> bool {
    dev != above
}

/// Removes a tree, giving the owner `rwx` first on each directory that
/// denies it (an armed fixture tree, a test's unreadable directory).
///
/// The removal never leaves the device `path` is on: `rm -rf` would delete
/// what a mount holds. A directory that is a [`mount_point`] is left in place
/// with the directories that lead to it, everything else is removed, and the
/// error names each directory left. A bind mount of the same device is
/// entered like any directory.
pub fn remove_tree(path: &Path) -> Result<()> {
    remove_tree_on(path, &|_, meta| meta.dev())
}

/// [`remove_tree`], with the device of each directory as `device` gives it.
fn remove_tree_on(path: &Path, device: &dyn Fn(&Path, &fs::Metadata) -> u64) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(io_err("stat", path, &err)),
    };
    if !meta.is_dir() {
        return removed(fs::remove_file(path)).map_err(|err| io_err("remove", path, &err));
    }
    let mut left = Vec::new();
    remove_dir_on(path, &meta, device(path, &meta), device, &mut left)?;
    if left.is_empty() {
        return Ok(());
    }
    let left: Vec<String> = left.iter().map(|dir| dir.display().to_string()).collect();
    Err(Error::new(format!(
        "remove {}: left in place, on another device than the tree (a mount): {}",
        path.display(),
        left.join(", ")
    )))
}

/// Removes the directory `dir`, whose metadata is `meta`, and everything
/// under it on the device `dev`. A directory on another device is added to
/// `left` and kept, and so is each directory above it.
fn remove_dir_on(
    dir: &Path,
    meta: &fs::Metadata,
    dev: u64,
    device: &dyn Fn(&Path, &fs::Metadata) -> u64,
    left: &mut Vec<PathBuf>,
) -> Result<()> {
    if meta.mode() & 0o700 != 0o700 {
        fs::set_permissions(dir, Permissions::from_mode(meta.mode() & 0o7777 | 0o700))
            .map_err(|err| io_err("chmod", dir, &err))?;
    }
    // Listed whole before anything is removed: a directory read while it
    // shrinks may skip entries.
    let entries = fs::read_dir(dir)
        .and_then(Iterator::collect::<io::Result<Vec<_>>>)
        .map_err(|err| io_err("read_dir", dir, &err))?;
    let kept = left.len();
    for entry in entries {
        let path = entry.path();
        let is_dir = entry
            .file_type()
            .map_err(|err| io_err("stat", &path, &err))?
            .is_dir();
        if !is_dir {
            removed(fs::remove_file(&path)).map_err(|err| io_err("remove", &path, &err))?;
            continue;
        }
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(io_err("stat", &path, &err)),
        };
        if mount_point(device(&path, &meta), dev) {
            left.push(path);
        } else {
            remove_dir_on(&path, &meta, dev, device, left)?;
        }
    }
    if left.len() == kept {
        removed(fs::remove_dir(dir)).map_err(|err| io_err("remove", dir, &err))?;
    }
    Ok(())
}

/// A removal's result, with an entry already gone counted as removed.
fn removed(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Whether a process id is alive: `kill -0`, or, where that is refused (a
/// process of another user), `ps`.
fn alive(pid: &str) -> bool {
    pid.parse::<u32>().is_ok()
        && Command::new("sh")
            .args([
                "-c",
                "kill -0 \"$1\" 2>/dev/null || ps -p \"$1\" >/dev/null 2>&1",
                "sh",
                pid,
            ])
            .status()
            .is_ok_and(|s| s.success())
}

/// The build lock: its file, which this process keeps open and locked
/// (`flock`) while it builds or changes the test modes. The lock is the open
/// file's, not the process's, so two threads of one process, each opening
/// the file, wait for each other as two processes do. It ends with the
/// process, however it ends: a lock left by a process that is gone holds
/// nothing, whatever its pid has come to name since. The file stays, for the
/// next lock.
struct BuildLock {
    _file: File,
}

impl BuildLock {
    /// Locks the file at `path`, made if it is missing, waiting up to
    /// `timeout` while another holds it. It is opened to read, so a process
    /// may lock the file another account made (root's, before a test run as
    /// the user).
    fn acquire(path: &Path, timeout: Duration) -> Result<BuildLock> {
        let file = match File::open(path) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                File::options().append(true).create(true).open(path)
            }
            opened => opened,
        }
        .map_err(|err| io_err("open", path, &err))?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(BuildLock { _file: file }),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(TryLockError::WouldBlock) => {
                    return Err(Error::new(format!(
                        "timed out waiting for {}, which another build or test process \
                         holds locked",
                        path.display()
                    )));
                }
                Err(TryLockError::Error(err)) => return Err(io_err("lock", path, &err)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Manifest;

    fn small_plan() -> Plan {
        let text = r#"
format = 1
hash = ""
instant = "2030-01-01T00:00:00Z"
words = ["alpha"]
[defaults]
dir_mode = 0o755
file_mode = 0o644
age = "30d"
[extensions]
code = ["rs"]
[[case]]
name = "c"
about = "a file and a symlink in nested directories"
root = "cases/c"
entries = [
  { path = "a/b/file", file = "4K" },
  { path = "link", symlink = "a/b/file" },
]
"#;
        Plan::new(&Manifest::parse(text).unwrap()).unwrap()
    }

    /// Deletes every regular file below `dir` and keeps the directories and
    /// symlinks, as rust-cache cleans `target/` before CI saves it.
    fn strip_files(dir: &Path) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                strip_files(&entry.path());
            } else if kind.is_file() {
                fs::remove_file(entry.path()).unwrap();
            }
        }
    }

    #[test]
    fn p0_test_01_workspace_default_rebuilds_a_tree_stripped_of_its_files() {
        let plan = small_plan();
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("fixtures.noindex");
        let (first, built) = OutDir::new(&path).ensure(&plan, false).unwrap();
        assert!(built);
        let listing = crate::listing(&path.join("tree")).unwrap();

        strip_files(&path);
        assert!(!path.join(MARKER).exists());
        assert!(!path.join("record.toml").exists());
        assert!(path.join("tree/cases/c/a/b").is_dir());

        // Named by `--out`, the directory is refused: it could be anyone's.
        let err = OutDir::new(&path).ensure(&plan, false).unwrap_err();
        assert!(
            err.to_string().contains("is not a mktree output directory"),
            "{err}"
        );

        // As the workspace default it is mktree's, and is built again.
        let reserved = OutDir {
            path: path.clone(),
            reserved: true,
        };
        let (second, built) = reserved.ensure(&plan, false).unwrap();
        assert!(built);
        assert_eq!(second.hash, first.hash);
        assert_eq!(crate::listing(&reserved.tree()).unwrap(), listing);
        assert!(path.join(MARKER).is_file());
    }

    #[test]
    fn p0_test_01_only_the_workspace_default_is_reserved() {
        assert!(OutDir::workspace_default().reserved);
        assert!(!OutDir::new(OutDir::workspace_default().path()).reserved);
    }

    #[test]
    fn p0_test_01_workspace_default_lies_in_cargos_target_directory() {
        let path = OutDir::workspace_default().path().to_path_buf();
        let target = path.parent().unwrap();
        assert_eq!(path.file_name().unwrap(), "fixtures.noindex");
        assert!(
            target.join("CACHEDIR.TAG").is_file(),
            "{}",
            target.display()
        );
        let exe = std::env::current_exe().unwrap();
        assert!(
            exe.starts_with(target),
            "{} is not where this test was built ({})",
            path.display(),
            exe.display()
        );
    }

    /// Two directories that close while a test holds the tree.
    fn armed_plan() -> Plan {
        let text = r#"
format = 1
hash = ""
instant = "2030-01-01T00:00:00Z"
words = ["alpha"]
[defaults]
dir_mode = 0o755
file_mode = 0o644
age = "30d"
[extensions]
code = ["rs"]
[[case]]
name = "c"
about = "two directories with a test mode"
root = "cases/c"
entries = [
  { path = "a", dir = true, test_mode = 0o000 },
  { path = "b", dir = true, test_mode = 0o000 },
]
"#;
        Plan::new(&Manifest::parse(text).unwrap()).unwrap()
    }

    /// A process other than this one, alive until dropped.
    struct OtherProcess(std::process::Child);

    impl Drop for OtherProcess {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn p0_test_01_holding_beside_a_live_holder_never_restores_the_modes() {
        let plan = armed_plan();
        let temp = tempfile::tempdir().unwrap();
        let out = OutDir::new(temp.path().join("out"));
        out.ensure(&plan, false).unwrap();
        let other = OtherProcess(Command::new("sleep").arg("60").spawn().unwrap());
        fs::create_dir_all(out.holders()).unwrap();
        fs::write(out.holders().join(other.0.id().to_string()), b"").unwrap();
        arm(&out.tree(), &plan).unwrap();

        // With b gone, applying the modes fails part way: a pass restoring
        // the modes at rest would already have opened a under the other
        // holder.
        fs::remove_dir(out.tree().join("cases/c/b")).unwrap();
        assert!(out.hold(&plan).is_err());
        let a = out.tree().join("cases/c/a");
        assert_eq!(fs::symlink_metadata(&a).unwrap().mode() & 0o7777, 0o000);
        drop(other);
        remove_tree(out.path()).unwrap();
    }

    /// Whether each entry of `plan` with a test mode carries it.
    fn armed(out: &OutDir, plan: &Plan) -> bool {
        plan.entries
            .iter()
            .filter(|e| e.test_mode.is_some())
            .all(|e| {
                let path = abs(&out.tree(), &e.path);
                fs::symlink_metadata(path).unwrap().mode() & 0o7777 == e.test_mode.unwrap()
            })
    }

    /// Whether each entry of `plan` with a test mode carries its mode at
    /// rest.
    fn at_rest(out: &OutDir, plan: &Plan) -> bool {
        plan.entries
            .iter()
            .filter(|e| e.test_mode.is_some())
            .all(|e| {
                let path = abs(&out.tree(), &e.path);
                fs::symlink_metadata(path).unwrap().mode() & 0o7777 == e.mode
            })
    }

    /// A holder file for `name` that says it is kept locked, and the file
    /// open and locked when `locked`, as another process's would be.
    fn other_holder(out: &OutDir, name: &str, locked: bool) -> File {
        fs::create_dir_all(out.holders()).unwrap();
        let path = out.holders().join(name);
        fs::write(&path, LOCKED).unwrap();
        let file = File::open(&path).unwrap();
        if locked {
            file.try_lock().unwrap();
        }
        file
    }

    /// Whether `step` holds within five seconds, tried every 10 ms. A lock
    /// this process lets go of can outlast it for a moment: a process another
    /// test is starting holds a copy of each descriptor until its exec closes
    /// those marked close-on-exec, and with it the lock.
    fn eventually(mut step: impl FnMut() -> bool) -> bool {
        for _ in 0..500 {
            if step() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// A process id that names no process.
    fn dead_pid() -> String {
        let mut dead = Command::new("true").spawn().unwrap();
        dead.wait().unwrap();
        dead.id().to_string()
    }

    /// A holder killed without unwinding leaves its file; its pid can name
    /// another process by the next release. Its lock went with it, so it is
    /// forgotten and the modes at rest return.
    #[test]
    fn p5_test_07_a_holder_whose_pid_names_another_process_now_is_forgotten() {
        let plan = armed_plan();
        let temp = tempfile::tempdir().unwrap();
        let out = OutDir::new(temp.path().join("out"));
        out.ensure(&plan, false).unwrap();
        let recycled = OtherProcess(Command::new("sleep").arg("60").spawn().unwrap());
        let pid = recycled.0.id().to_string();
        drop(other_holder(&out, &pid, false));
        out.hold(&plan).unwrap();
        assert!(armed(&out, &plan));
        out.release(&plan).unwrap();
        assert!(at_rest(&out, &plan), "released under a holder that is gone");
        assert!(!out.holders().join(&pid).exists());
        drop(recycled);
        remove_tree(out.path()).unwrap();
    }

    /// A holder is live while its file is locked, whatever its pid names: a
    /// process of another user, which `kill -0` cannot signal, or none.
    #[test]
    fn p5_test_07_a_holder_that_keeps_its_file_locked_is_live_whatever_its_pid() {
        let plan = armed_plan();
        let temp = tempfile::tempdir().unwrap();
        let out = OutDir::new(temp.path().join("out"));
        out.ensure(&plan, false).unwrap();
        let other = other_holder(&out, &dead_pid(), true);
        out.hold(&plan).unwrap();
        out.release(&plan).unwrap();
        assert!(armed(&out, &plan), "released under a live holder");
        drop(other);
        assert!(eventually(|| {
            out.hold(&plan).unwrap();
            out.release(&plan).unwrap();
            at_rest(&out, &plan)
        }));
        assert_eq!(fs::read_dir(out.holders()).unwrap().count(), 0);
        remove_tree(out.path()).unwrap();
    }

    /// This process's holder file says it is kept locked, and is, until the
    /// release removes it.
    #[test]
    fn p5_test_07_a_holder_keeps_its_file_locked_until_it_releases() {
        let plan = armed_plan();
        let temp = tempfile::tempdir().unwrap();
        let out = OutDir::new(temp.path().join("out"));
        out.ensure(&plan, false).unwrap();
        out.hold(&plan).unwrap();
        let me = out.holders().join(std::process::id().to_string());
        assert_eq!(fs::read(&me).unwrap(), LOCKED);
        let probe = File::open(&me).unwrap();
        assert!(matches!(probe.try_lock(), Err(TryLockError::WouldBlock)));
        assert!(holder_live(&me, "0"));
        // Held twice, it stays one holder.
        out.hold(&plan).unwrap();
        out.release(&plan).unwrap();
        assert!(!me.exists());
        assert!(eventually(|| probe.try_lock().is_ok()), "still locked");
        assert!(at_rest(&out, &plan));
        let names: Vec<_> = fs::read_dir(out.holders()).unwrap().collect();
        assert!(names.is_empty(), "{names:?}");
        remove_tree(out.path()).unwrap();
    }

    /// A rebuild while another process holds the tree would change it under
    /// that process's tests and forget the holder: it is refused, and runs
    /// once the holder is gone.
    #[test]
    fn p5_test_07_a_rebuild_is_refused_while_another_process_holds_the_tree() {
        let plan = armed_plan();
        let temp = tempfile::tempdir().unwrap();
        let out = OutDir::new(temp.path().join("out"));
        out.ensure(&plan, false).unwrap();
        let other = other_holder(&out, &dead_pid(), true);
        arm(&out.tree(), &plan).unwrap();
        let inode = fs::metadata(out.tree()).unwrap().ino();
        let err = out.ensure(&plan, true).unwrap_err();
        assert!(
            err.to_string()
                .contains("is held by 1 other live test process(es)"),
            "{err}"
        );
        assert_eq!(fs::metadata(out.tree()).unwrap().ino(), inode);
        assert!(armed(&out, &plan));
        assert_eq!(fs::read_dir(out.holders()).unwrap().count(), 1);
        // An up-to-date tree is still handed out beside the holder.
        assert!(!out.ensure(&plan, false).unwrap().1);
        drop(other);
        assert!(eventually(|| match out.ensure(&plan, true) {
            Ok((_, built)) => built,
            Err(err) if err.to_string().contains("is held by") => false,
            Err(err) => panic!("{err}"),
        }));
        assert!(!out.holders().exists());
        remove_tree(out.path()).unwrap();
    }

    /// A process `kill -0` may not signal, another user's, is alive.
    #[test]
    fn p5_test_07_a_process_of_another_user_is_alive() {
        assert!(alive("1"));
        assert!(alive(&std::process::id().to_string()));
        assert!(!alive(&dead_pid()));
        assert!(!alive("not a pid"));
    }

    #[test]
    fn p0_test_01_ensure_rebuilds_a_tree_recorded_under_other_privileges() {
        let plan = small_plan();
        let temp = tempfile::tempdir().unwrap();
        let out = OutDir::new(temp.path().join("out"));
        let (first, built) = out.ensure(&plan, false).unwrap();
        assert!(built);
        assert!(!out.ensure(&plan, false).unwrap().1);

        // As if root had built the tree this process tests, or the reverse.
        let text = fs::read_to_string(out.record_path()).unwrap();
        let flag = |v: bool| format!("unreadable_effective = {v}");
        let flipped = text.replace(
            &flag(first.unreadable_effective),
            &flag(!first.unreadable_effective),
        );
        assert_ne!(flipped, text);
        fs::write(out.record_path(), flipped).unwrap();
        let (second, built) = out.ensure(&plan, false).unwrap();
        assert!(
            built,
            "a record that disagrees with this process was reused"
        );
        assert_eq!(second.unreadable_effective, first.unreadable_effective);
    }

    /// A build lock held is never taken over: another acquirer, in this
    /// process or another, waits for it, past its own timeout, and takes it
    /// once it is let go.
    #[test]
    fn p0_test_01_a_held_file_lock_is_never_taken_over() {
        let temp = tempfile::tempdir().unwrap();
        let lock = temp.path().join(LOCK);
        let held = BuildLock::acquire(&lock, Duration::ZERO).unwrap();
        let started = Instant::now();
        let err = BuildLock::acquire(&lock, Duration::from_millis(300))
            .err()
            .unwrap();
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(err.to_string().contains("timed out waiting for"), "{err}");
        // The waiter's attempts leave the lock with its holder.
        let probe = File::open(&lock).unwrap();
        assert!(matches!(probe.try_lock(), Err(TryLockError::WouldBlock)));
        drop(held);
        let _held = BuildLock::acquire(&lock, Duration::from_secs(5)).unwrap();
        assert!(matches!(probe.try_lock(), Err(TryLockError::WouldBlock)));
    }

    /// A build lock left by a process that is gone holds no build, whatever
    /// its pid names now: here pid 1, a process of another user that never
    /// ends, as a reused pid would be. The lock ended with its process.
    #[test]
    fn p5_test_08a_a_lock_left_by_a_process_that_is_gone_does_not_hold_the_build() {
        let temp = tempfile::tempdir().unwrap();
        let lock = temp.path().join(LOCK);
        fs::write(&lock, "1\n").unwrap();
        assert!(alive("1"));
        let started = Instant::now();
        let held = BuildLock::acquire(&lock, Duration::from_secs(5));
        assert!(
            held.is_ok(),
            "{:?} after {:?}",
            held.err(),
            started.elapsed()
        );
    }

    /// A directory on another device than the tree's, as a mount left by a
    /// failed `umount` is, is kept with what it holds and the directories
    /// above it; the rest goes, an unreadable directory and a link to the
    /// kept one among it, and the error names the directory kept.
    #[test]
    fn p5_test_01_a_tree_removal_stops_at_a_directory_on_another_device() {
        let temp = tempfile::tempdir().unwrap();
        let tree = temp.path().join("tree");
        let mount = tree.join("a/mnt");
        fs::create_dir_all(mount.join("deeper")).unwrap();
        fs::write(mount.join("inside"), b"mounted").unwrap();
        fs::write(tree.join("a/beside"), b"beside").unwrap();
        fs::create_dir_all(tree.join("b/closed")).unwrap();
        fs::write(tree.join("b/closed/file"), b"closed").unwrap();
        fs::set_permissions(tree.join("b/closed"), Permissions::from_mode(0o000)).unwrap();
        std::os::unix::fs::symlink(&mount, tree.join("link")).unwrap();
        fs::write(tree.join("top"), b"top").unwrap();

        // The mount's device as a stat of its directory gives it: the
        // directories below it are on its device too.
        let other =
            |path: &Path, meta: &fs::Metadata| meta.dev() + u64::from(path.starts_with(&mount));
        let err = remove_tree_on(&tree, &other).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!(
                "remove {}: left in place, on another device than the tree (a mount): {}",
                tree.display(),
                mount.display()
            )
        );
        assert_eq!(fs::read(mount.join("inside")).unwrap(), b"mounted");
        assert!(mount.join("deeper").is_dir());
        let mut kept: Vec<String> = fs::read_dir(&tree)
            .unwrap()
            .chain(fs::read_dir(tree.join("a")).unwrap())
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        kept.sort();
        assert_eq!(kept, ["a", "mnt"]);

        // Once it is unmounted, the rest goes.
        remove_tree(&tree).unwrap();
        assert!(!tree.exists());
    }
}
