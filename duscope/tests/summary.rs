//! P2-QRY-03: `summary` on the fixture tree (a golden), clones as `du`
//! counts them, a path inside a saved scan, and `unaccounted_bytes` on a
//! mounted image (platform tests, which mount and attach images). P5-WALK-14:
//! what is not found leaves out the blocks held back for root (Linux) and
//! counts one APFS container once (macOS).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use duscope_testkit::{TestEnv, golden, replace_values};
use serde_json::Value;

fn run(env: &TestEnv, args: &[&str]) -> Output {
    env.cmd().args(args).output().unwrap()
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

fn summary(env: &TestEnv, path: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["summary", path.to_str().unwrap(), "--json"];
    args.extend(extra);
    ok(&run(env, &args))
}

#[test]
fn p2_qry_03_golden_on_the_fixture_tree() {
    let env = TestEnv::new();
    let home = fs::canonicalize(env.fixtures().path("home")).unwrap();
    let os = std::env::consts::OS;
    let out = run(
        &env,
        &[
            "summary",
            home.to_str().unwrap(),
            "--json",
            "--threads",
            "4",
            "--no-save",
        ],
    );
    ok(&out);
    let mut text = duscope_testkit::normalize(&String::from_utf8(out.stdout).unwrap(), &home);
    replace_values(&mut text, "\"duration_ms\":", ',', "<ms>");
    golden(&format!("summary_json_home@{os}.snap"), &text);
    // The totals are the scan's, and the one volume holds them all.
    let facts = summary(&env, &home, &["--no-save"]);
    let result = &facts["result"];
    assert_eq!(
        result["allocated_bytes"],
        facts["scan"]["total_allocated_bytes"]
    );
    assert!(result["unaccounted_bytes"].is_null());
    let volumes = result["volumes"].as_array().unwrap();
    let held: u64 = volumes
        .iter()
        .map(|v| v["allocated_bytes"].as_u64().unwrap())
        .sum();
    assert_eq!(held, result["allocated_bytes"].as_u64().unwrap());
}

#[test]
fn p2_qry_03_clones_count_each_time_as_du_counts_them() {
    let env = TestEnv::new();
    let clones = fs::canonicalize(env.fixtures().path("cases/clones")).unwrap();
    let result = summary(&env, &clones, &["--no-save"])["result"].clone();
    let allocated = result["allocated_bytes"].as_u64().unwrap();
    let du = result["du_compatible_bytes"].as_u64().unwrap();
    if env.fixtures().built("clones") && cfg!(target_os = "macos") {
        // Three members of one clone group: du counts the blocks three
        // times, the scan once.
        assert!(du > allocated, "{du} > {allocated}");
    } else {
        assert_eq!(du, allocated);
    }
}

#[test]
fn p2_qry_03_a_path_inside_a_saved_scan_is_its_subtree() {
    let env = TestEnv::new();
    let home = fs::canonicalize(env.fixtures().path("home")).unwrap();
    let saved = ok(&run(
        &env,
        &["scan", home.to_str().unwrap(), "--save", "--json"],
    ));
    let library = home.join("Library");
    let facts = summary(&env, &library, &["--no-scan"]);
    assert_eq!(facts["scan"]["id"], saved["scan"]["id"]);
    let result = &facts["result"];
    assert_eq!(result["path"], library.to_str().unwrap());
    assert!(result["unaccounted_bytes"].is_null());
    let top = ok(&run(
        &env,
        &["top", home.to_str().unwrap(), "--json", "--no-scan"],
    ));
    let row = top["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["path"] == library.to_str().unwrap())
        .unwrap();
    assert_eq!(result["allocated_bytes"], row["allocated_bytes"]);
    assert_eq!(result["file_count"], row["file_count"]);
}

#[test]
fn p2_qry_03_errors_under_a_path_count_its_entries_too() {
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
    // What explain --errors lists under cases/, directories and entries.
    let errors = ok(&run(&env, &["explain", "--errors", id, "--json"]));
    let cases = root.join("cases");
    let under = errors["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| Path::new(e["path"].as_str().unwrap()).starts_with(&cases))
        .count() as u64;
    assert!(under > 0);
    let facts = summary(&env, &cases, &["--no-scan"]);
    assert_eq!(facts["result"]["error_count"], under);
}

/// Whether the platform tests run (`DUSCOPE_TEST_PLATFORM=1`).
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
fn platform_tests() -> bool {
    let on = std::env::var_os("DUSCOPE_TEST_PLATFORM").is_some_and(|v| v == "1");
    if !on {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
    }
    on
}

/// Runs a command of the test environment, failing the test on an error
/// (macOS's test runs `hdiutil` through [`TestEnv::hdiutil`]).
#[cfg(target_os = "linux")]
fn system(env: &TestEnv, program: &str, args: &[&dyn AsRef<std::ffi::OsStr>]) {
    let out = env.command(program).args(args).output().unwrap();
    assert!(
        out.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Unmounts the image a test mounted, however the test ends.
struct Mounted<'a> {
    env: &'a TestEnv,
    point: PathBuf,
}

impl Drop for Mounted<'_> {
    fn drop(&mut self) {
        let mut cmd = if cfg!(target_os = "macos") {
            let mut cmd = self.env.command("hdiutil");
            cmd.args(["detach", "-force"]);
            cmd
        } else {
            self.env.command("umount")
        };
        let _ = cmd.arg(&self.point).output();
    }
}

/// What the volume at `mount` uses, as `unaccounted_bytes` counts it: its
/// blocks less its free blocks, the blocks held back for root (ext4's
/// reserve) counted free, as `df` counts them (`stat -f`).
#[cfg(target_os = "linux")]
fn used_bytes(env: &TestEnv, mount: &Path, _volume: &Value) -> u64 {
    let out = env
        .command("stat")
        .args(["-f", "-c", "%b %f %S"])
        .arg(mount)
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8(out.stdout).unwrap();
    let read: Vec<u64> = text
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    (read[0] - read[1]) * read[2]
}

/// What the volume `volume` reports uses, as `unaccounted_bytes` counts
/// it: an APFS volume's container's size less its free space.
#[cfg(target_os = "macos")]
fn used_bytes(_env: &TestEnv, _mount: &Path, volume: &Value) -> u64 {
    volume["total_bytes"].as_u64().unwrap() - volume["free_bytes"].as_u64().unwrap()
}

/// `summary` of a freshly mounted volume at `mount` holding a file:
/// `unaccounted_bytes` is what the volume uses that the scan did not find
/// (its own metadata), an integer.
fn unaccounted_on_a_mount(env: &TestEnv, mount: &Path) {
    fs::write(mount.join("data.bin"), vec![7u8; 1 << 20]).unwrap();
    let mount = fs::canonicalize(mount).unwrap();
    let facts = summary(env, &mount, &["--no-save"]);
    let result = &facts["result"];
    let unaccounted = result["unaccounted_bytes"].as_u64();
    assert!(unaccounted.is_some(), "{result}");
    let volume = &result["volumes"][0];
    assert_eq!(volume["mount_point"], mount.to_str().unwrap());
    let used = used_bytes(env, &mount, volume);
    assert_eq!(
        unaccounted.unwrap(),
        used.saturating_sub(volume["allocated_bytes"].as_u64().unwrap()),
        "{result}"
    );
    assert!(result["allocated_bytes"].as_u64().unwrap() >= 1 << 20);
    // A saved scan of the mount point keeps the figure in its index.
    let saved = ok(&run(
        env,
        &["scan", mount.to_str().unwrap(), "--save", "--json"],
    ));
    let id = saved["scan"]["id"].as_str().unwrap();
    let listed = ok(&run(env, &["scans", "--json"]));
    let file = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap()["index_path"]
        .as_str()
        .unwrap()
        .to_owned();
    let db = rusqlite::Connection::open(file).unwrap();
    let stored: Option<i64> = db
        .query_row(
            "SELECT value FROM scan_meta WHERE key = 'unaccounted_bytes'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(stored.is_some());
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "mounts an ext4 image; DUSCOPE_TEST_PLATFORM=1, as root"]
fn p2_qry_03_linux_a_mounted_image_has_unaccounted_bytes() {
    let env = TestEnv::new();
    if !platform_tests() {
        return;
    }
    let work = env.tmp_dir().join("ext4");
    let mount = work.join("mnt");
    fs::create_dir_all(&mount).unwrap();
    let image = work.join("ext4.img");
    system(&env, "truncate", &[&"-s", &"32M", &image]);
    system(&env, "mkfs.ext4", &[&"-q", &"-F", &image]);
    system(&env, "mount", &[&"-o", &"loop", &image, &mount]);
    let _mounted = Mounted {
        env: &env,
        point: mount.clone(),
    };
    unaccounted_on_a_mount(&env, &mount);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
fn p2_qry_03_macos_a_mounted_image_has_unaccounted_bytes() {
    let env = TestEnv::new();
    if !platform_tests() {
        return;
    }
    let work = env.tmp_dir().join("hfs");
    let mount = work.join("mnt");
    fs::create_dir_all(&mount).unwrap();
    let image = work.join("image.dmg");
    env.hdiutil(&[
        &"create",
        &"-ov",
        &"-size",
        &"32m",
        &"-fs",
        &"APFS",
        &"-volname",
        &"DUSCOPE",
        &image,
    ]);
    env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
    let _mounted = Mounted {
        env: &env,
        point: mount.clone(),
    };
    unaccounted_on_a_mount(&env, &mount);
}

/// The index file a saved scan `id` was written to (`scans --json`).
fn index_file(env: &TestEnv, id: &str) -> PathBuf {
    let listed = ok(&run(env, &["scans", "--json"]));
    let file = listed["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap()["index_path"]
        .as_str()
        .unwrap()
        .to_owned();
    PathBuf::from(file)
}

/// `scan_volumes.used_bytes` of a saved scan of `root`, one per volume in
/// the scan's order, and its `unaccounted_bytes`.
fn saved_used_bytes(env: &TestEnv, root: &Path) -> (Vec<Option<i64>>, Option<i64>) {
    let saved = ok(&run(
        env,
        &["scan", root.to_str().unwrap(), "--save", "--json"],
    ));
    let id = saved["scan"]["id"].as_str().unwrap();
    let db = rusqlite::Connection::open(index_file(env, id)).unwrap();
    let mut stmt = db
        .prepare("SELECT used_bytes FROM scan_volumes ORDER BY rowid")
        .unwrap();
    let used = stmt
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let unaccounted = db
        .query_row(
            "SELECT value FROM scan_meta WHERE key = 'unaccounted_bytes'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    (used, unaccounted)
}

/// On Linux "not found" is what the filesystem counts as used, as `df`
/// does (`f_blocks - f_bfree`), less what the scan found: ext4's blocks
/// held back for root, free to root alone, are no bytes in use, and the
/// index keeps the used bytes. Free space stays what anyone can write.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "mounts an ext4 image; DUSCOPE_TEST_PLATFORM=1, as root"]
fn p5_walk_14_linux_the_blocks_held_back_for_root_are_not_missing() {
    let env = TestEnv::new();
    if !platform_tests() {
        return;
    }
    let work = env.tmp_dir().join("ext4-reserved");
    let mount = work.join("mnt");
    fs::create_dir_all(&mount).unwrap();
    let image = work.join("ext4.img");
    system(&env, "truncate", &[&"-s", &"64M", &image]);
    system(&env, "mkfs.ext4", &[&"-q", &"-F", &"-m", &"5", &image]);
    system(&env, "mount", &[&"-o", &"loop", &image, &mount]);
    let _mounted = Mounted {
        env: &env,
        point: mount.clone(),
    };
    fs::write(mount.join("data.bin"), vec![7u8; 1 << 20]).unwrap();
    system(&env, "sync", &[]);
    let mount = fs::canonicalize(&mount).unwrap();
    // The blocks, free blocks, blocks free to anyone and the block size,
    // as `df` reads them.
    let statfs = || -> [u64; 4] {
        let out = env
            .command("stat")
            .args(["-f", "-c", "%b %f %a %S"])
            .arg(&mount)
            .output()
            .unwrap();
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        let read: Vec<u64> = text
            .split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect();
        read.try_into().unwrap()
    };
    let before = statfs();
    let facts = summary(&env, &mount, &["--no-save"]);
    let (saved, stored) = saved_used_bytes(&env, &mount);
    assert_eq!(statfs(), before, "the volume changed while it was read");
    let [blocks, bfree, bavail, unit] = before;
    let used = (blocks - bfree) * unit;
    let held_back = (bfree - bavail) * unit;
    let result = &facts["result"];
    let volume = &result["volumes"][0];
    assert_eq!(volume["total_bytes"], blocks * unit, "{result}");
    assert_eq!(volume["free_bytes"], bavail * unit, "{result}");
    let found = volume["allocated_bytes"].as_u64().unwrap();
    assert!(found >= 1 << 20, "{result}");
    let unaccounted = result["unaccounted_bytes"].as_u64().unwrap();
    assert_eq!(unaccounted, used.saturating_sub(found), "{result}");
    // What is not found is within a few blocks: 1 (4,096 bytes) measured
    // on Linux 6.8 with e2fsprogs 1.47.0, at 64 MiB and at 1 GiB; 16 leave
    // room. 5 % of the blocks and more are held back (ext4 keeps some for
    // itself too), which the volume's size less its free space counted as
    // used and not found.
    assert!(unaccounted <= 16 * unit, "{unaccounted}: {result}");
    assert!(held_back >= blocks * unit / 20, "{held_back}");
    let used = i64::try_from(used).unwrap();
    assert_eq!(saved, [Some(used)]);
    assert_eq!(stored, Some(i64::try_from(unaccounted).unwrap()));
}

/// On macOS the volumes of one APFS container share its space, and each
/// reports all of it: a scan that enters two of them reads the container
/// once, and "not found" is its used bytes less what the scan found on
/// both, the second volume's file found and not missing. The index keeps
/// the one reading for each.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "attaches a disk image; DUSCOPE_TEST_PLATFORM=1"]
#[allow(clippy::too_many_lines)] // one image, a second volume in it, and the scan of both
fn p5_walk_14_macos_two_volumes_of_one_container_are_one_space() {
    let env = TestEnv::new();
    if !platform_tests() {
        return;
    }
    let work = env.tmp_dir().join("apfs");
    let mount = work.join("mnt");
    fs::create_dir_all(&mount).unwrap();
    // Sparse, and 1 GiB: a container of 256 MiB takes no second volume.
    env.hdiutil(&[
        &"create",
        &"-ov",
        &"-size",
        &"1g",
        &"-type",
        &"SPARSE",
        &"-fs",
        &"APFS",
        &"-volname",
        &"DUSCOPE",
        &work.join("image"),
    ]);
    let image = work.join("image.sparseimage");
    env.hdiutil(&[&"attach", &"-nobrowse", &"-mountpoint", &mount, &image]);
    // Detaching the first volume's mount ejects the image, both volumes.
    let _mounted = Mounted {
        env: &env,
        point: mount.clone(),
    };
    // Each call within a minute, three tries: a `diskutil mount` of the
    // second volume once waited on Disk Arbitration for ten minutes. An
    // `apfs addVolume` gets one: a try killed late may have made the
    // volume, and another would make a third.
    let diskutil = |args: &[&dyn AsRef<std::ffi::OsStr>]| -> String {
        let mut tries = Vec::new();
        let adds = args.first().is_some_and(|a| a.as_ref() == "apfs");
        for _ in 0..if adds { 1 } else { 3 } {
            let mut child = env
                .command("diskutil")
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while child.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if child.try_wait().unwrap().is_none() {
                let _ = child.kill();
                let _ = child.wait();
                tries.push("killed after 60 s".to_owned());
                eprintln!("diskutil try {}: killed after 60 s", tries.len());
                continue;
            }
            let out = child.wait_with_output().unwrap();
            if out.status.success() {
                return String::from_utf8(out.stdout).unwrap();
            }
            tries.push(format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        panic!("diskutil failed: {tries:?}");
    };
    let info = diskutil(&[&"info", &mount]);
    let container = info
        .lines()
        .find_map(|l| l.trim().strip_prefix("APFS Container:"))
        .unwrap()
        .trim()
        .to_owned();
    diskutil(&[
        &"apfs",
        &"addVolume",
        &container,
        &"APFS",
        &"DUSCOPE2",
        &"-nomount",
    ]);
    let inner = mount.join("inner");
    fs::create_dir(&inner).unwrap();
    let second = format!("{container}s2");
    diskutil(&[&"mount", &"nobrowse", &"-mountPoint", &inner, &second]);
    fs::write(mount.join("data.bin"), vec![7u8; 1 << 20]).unwrap();
    // More on the second volume than the container's metadata, so that
    // its bytes not counted found would show.
    fs::write(inner.join("data.bin"), vec![7u8; 16 << 20]).unwrap();
    let out = env.command("sync").output().unwrap();
    assert!(out.status.success());
    let mount = fs::canonicalize(&mount).unwrap();
    // The arena logs the reading it gives the second volume in place of its
    // own: the container is read once.
    let out = env
        .cmd()
        .args(["summary", mount.to_str().unwrap(), "--json", "--no-save"])
        .env("DUSCOPE_LOG", "duscope_core::arena=debug")
        .output()
        .unwrap();
    let facts = ok(&out);
    let log = String::from_utf8_lossy(&out.stderr);
    let shared = format!(
        "{} shares {} with {}: keeps its reading",
        inner.canonicalize().unwrap().display(),
        container.trim_start_matches("/dev/"),
        mount.display()
    );
    let line = log
        .lines()
        .find(|l| l.contains(&shared))
        .unwrap_or_else(|| panic!("no {shared:?} in {log}"));
    eprintln!("{line}");
    let result = &facts["result"];
    let volumes = result["volumes"].as_array().unwrap();
    assert_eq!(volumes.len(), 2, "{result}");
    assert!(volumes.iter().all(|v| v["entered"] == true), "{result}");
    // One reading of the container for both.
    let (total, free) = (&volumes[0]["total_bytes"], &volumes[0]["free_bytes"]);
    assert_eq!(&volumes[1]["total_bytes"], total, "{result}");
    assert_eq!(&volumes[1]["free_bytes"], free, "{result}");
    let used = total.as_u64().unwrap() - free.as_u64().unwrap();
    let found: u64 = volumes
        .iter()
        .map(|v| v["allocated_bytes"].as_u64().unwrap())
        .sum();
    assert!(
        volumes
            .iter()
            .all(|v| v["allocated_bytes"].as_u64().unwrap() >= 1 << 20),
        "{result}"
    );
    let unaccounted = result["unaccounted_bytes"].as_u64().unwrap();
    assert_eq!(unaccounted, used.saturating_sub(found), "{result}");
    // The container's own metadata and the volumes' are what is not
    // found, 3.2 MiB measured on macOS 27.2 for this image (8 MiB leaves
    // room); the second volume's 16 MiB file is found.
    assert!(unaccounted < 8 << 20, "{unaccounted}: {result}");
    let (saved, _) = saved_used_bytes(&env, &mount);
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[0], saved[1]);
    assert!(saved[0].is_some());
}
