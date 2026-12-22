//! The Linux Trash's tests that mount a filesystem: root, and
//! `DUSCOPE_TEST_PLATFORM=1`.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};

use duscope_testkit::TestEnv;

use super::super::trash_to;
use super::{chmod, ident, names, recorded};
use crate::platform::posix;
use crate::platform::posix::unlink::hook;

/// Mounts `args` (`mount`'s), as root.
fn mount(env: &TestEnv, args: &[&str]) {
    let out = env.command("mount").args(args).output().unwrap();
    assert!(
        out.status.success(),
        "mount {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Unmounts its path when dropped.
struct Unmount<'a>(&'a TestEnv, PathBuf);

impl Drop for Unmount<'_> {
    fn drop(&mut self) {
        let _ = self.0.command("umount").arg(&self.1).output();
    }
}

#[test]
#[ignore = "mounts a tmpfs; root; DUSCOPE_TEST_PLATFORM=1"]
fn p5_walk_11_linux_an_item_on_a_mount_goes_to_the_trash_at_its_top_held_from_the_walk() {
    let env = TestEnv::new();
    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1")
        || posix::system::effective_uid() != 0
    {
        eprintln!("skipped: run as root with DUSCOPE_TEST_PLATFORM=1");
        return;
    }
    let base = fs::canonicalize(env.tmp_dir()).unwrap();
    // The home Trash, the test's, on the temporary directory's
    // filesystem; a tmpfs mounted below it, the item's volume.
    let home = env.xdg_data_home().join("Trash");
    let mnt = base.join("mnt");
    fs::create_dir_all(&mnt).unwrap();
    mount(&env, &["-t", "tmpfs", "-o", "size=4m", "tmpfs", utf8(&mnt)]);
    let _unmount = Unmount(&env, mnt.clone());
    let victim = base.join("victim");
    let place = |name: &str| {
        fs::create_dir_all(mnt.join("s/Documents")).unwrap();
        fs::create_dir_all(victim.join("Documents")).unwrap();
        let file = mnt.join("s/Documents").join(name);
        fs::write(&file, b"planned").unwrap();
        file
    };
    let trash = mnt.join(".Trash-0");

    // The volume's top is the mount point: `.Trash-0` there, the item's
    // `Path` relative to it, and nothing in the home Trash.
    let file = place("a.bin");
    trash_to(&file, ident(&file), false, Some(home.clone())).unwrap();
    assert_eq!(fs::read(trash.join("files/a.bin")).unwrap(), b"planned");
    assert_eq!(
        recorded(&trash.join("info/a.bin.trashinfo")),
        "s/Documents/a.bin"
    );
    assert!(!home.exists());

    // A directory above the item swapped for a link to another
    // filesystem's directory once the walk has passed it: the Trash is
    // still the one at the top the walk held, and nothing is made where
    // the link leads.
    let file = place("b.bin");
    let expect = ident(&file);
    let (at, away, to) = (mnt.join("s"), mnt.join("s.away"), victim.clone());
    let mut once = Some(mnt.join("s/Documents"));
    let swap = hook::on_step(move |path| {
        if once.as_deref() == Some(path) {
            once = None;
            fs::rename(&at, &away).unwrap();
            symlink(&to, &at).unwrap();
        }
    });
    trash_to(&file, expect, false, Some(home.clone())).unwrap();
    drop(swap);
    assert_eq!(fs::read(trash.join("files/b.bin")).unwrap(), b"planned");
    assert!(names(&victim.join("Documents")).is_empty());
    assert!(!victim.join(".Trash-0").exists());
    fs::remove_file(mnt.join("s")).unwrap();
    fs::rename(mnt.join("s.away"), mnt.join("s")).unwrap();

    // An administrator's sticky `.Trash` at the top: `.Trash/0`.
    fs::create_dir(mnt.join(".Trash")).unwrap();
    chmod(&mnt.join(".Trash"), 0o1777);
    let file = place("c.bin");
    trash_to(&file, ident(&file), false, Some(home.clone())).unwrap();
    assert_eq!(
        fs::read(mnt.join(".Trash/0/files/c.bin")).unwrap(),
        b"planned"
    );

    // Where the environment names no home Trash, the volume's own is
    // used all the same.
    let file = place("d.bin");
    trash_to(&file, ident(&file), false, None).unwrap();
    assert_eq!(
        fs::read(mnt.join(".Trash/0/files/d.bin")).unwrap(),
        b"planned"
    );
    assert!(!home.exists());
}

fn utf8(path: &Path) -> &str {
    path.to_str().unwrap()
}
