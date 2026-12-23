//! P5-CORE-20: a volume mounted, since the scan, on a directory below the
//! root, and one the scan entered that is no longer mounted. Mounting or
//! unmounting a volume changes no directory of the volume that holds the
//! mount point, so the history reports nothing, and the mount point's
//! parent, its times unchanged, would be taken from the saved scan whole.
//!
//! The platform test mounts a real volume (Linux, as root): Linux keeps no
//! change history, so a scripted one that reports nothing, as `FSEvents`
//! reports nothing for a mount on the covering volume, stands in for it,
//! and the plan and the merge run with the Linux provider and its mount
//! table. macOS's, on a disk image and the real history, is
//! `duscope/tests/incremental.rs`.

#[cfg(target_os = "linux")]
mod linux {
    use std::fs;
    use std::path::{Path, PathBuf};

    use duscope_testkit::TestEnv;
    use duscope_walk::fsevents::Replay;

    use super::super::{assert_same, file, full, incremental, script, settled_ns};

    /// Whether the platform tests run here as root, as mounting needs; notes
    /// why not otherwise (`duscope_testkit::skip`, which fails in CI).
    fn as_root(env: &TestEnv) -> bool {
        if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
            eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
            return false;
        }
        let uid = env.command("id").arg("-u").output().unwrap();
        if String::from_utf8_lossy(&uid.stdout).trim() != "0" {
            duscope_testkit::skip("mounting needs root");
            return false;
        }
        true
    }

    /// Runs `program` with `args` in the test environment, failing the test
    /// on an error.
    fn run(env: &TestEnv, program: &str, args: &[&dyn AsRef<std::ffi::OsStr>]) {
        let out = env.command(program).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{program}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Unmounts its point however the test ends.
    struct Mounted<'a>(&'a TestEnv, PathBuf);

    impl Drop for Mounted<'_> {
        fn drop(&mut self) {
            let _ = self.0.command("umount").arg(&self.1).output();
        }
    }

    /// The rows of `index`'s files named `name`.
    fn named(index: &crate::index::Index, name: &str) -> i64 {
        index
            .db()
            .query_row(
                "SELECT count(*) FROM files WHERE name = ?1",
                [name.as_bytes()],
                |row| row.get(0),
            )
            .unwrap()
    }

    /// A tree of 10,101 directories, an ext4 image mounted after its scan
    /// on `d10/s10`, two levels below the root, and nothing else changed:
    /// the rescan reads the volume and equals a full scan. Then the volume
    /// is unmounted, and the rescan of the full scan that entered it reads
    /// the directory it covered instead. The post-check reads 1,000 of the
    /// directories taken from the saved scan, a tenth, so it seldom finds
    /// the covered one in the rescan's place.
    #[test]
    #[ignore = "mounts an ext4 image as root; DUSCOPE_TEST_PLATFORM=1"]
    fn p5_core_20_linux_a_volume_mounted_below_the_root_is_read() {
        let env = TestEnv::new();
        if !as_root(&env) {
            return;
        }
        let base = fs::canonicalize(env.tmp_dir()).unwrap();
        let root = base.join("tree");
        for d in 0..100 {
            for s in 0..100 {
                fs::create_dir_all(root.join(format!("d{d:02}/s{s:02}"))).unwrap();
            }
        }
        for d in [0, 10, 20, 30] {
            file(&root.join(format!("d{d:02}/file.txt")), 300);
        }
        let covered = root.join("d10/s10");
        let index = base.join("index");
        let (parent, _) = full(&root, &index, "parent", settled_ns(), "{}");

        let image = base.join("ext4.img");
        run(&env, "truncate", &[&"-s", &"32M", &image]);
        run(&env, "mkfs.ext4", &[&"-q", &"-F", &image]);
        run(&env, "mount", &[&"-o", &"loop", &image, &covered]);
        let mounted = Mounted(&env, covered.clone());
        file(&covered.join("sub/payload.bin"), 2 << 20);
        let quiet = |under: &Path| {
            Ok(Replay {
                root: under.to_owned(),
                history_done: true,
                ..Replay::default()
            })
        };

        let (merged, done) =
            incremental(&parent, &root, &base.join("mounted"), &script(&quiet)).unwrap();
        let (fresh, _) = full(&root, &index, "fresh", settled_ns(), "{}");
        assert_same(&merged, &fresh);
        assert_eq!(named(&merged, "payload.bin"), 1);
        assert!(
            done.rescanned_dirs < 100,
            "{} directories read",
            done.rescanned_dirs
        );

        drop(mounted);
        let (unmounted, _) =
            incremental(&fresh, &root, &base.join("unmounted"), &script(&quiet)).unwrap();
        let (uncovered, _) = full(&root, &index, "uncovered", settled_ns(), "{}");
        assert_same(&unmounted, &uncovered);
        assert_eq!(named(&unmounted, "payload.bin"), 0);
    }
}
