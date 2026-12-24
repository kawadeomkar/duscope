//! P5-SEC-12's stress test, run by hand (it is in no list `just
//! platform-tests` runs): a tree wide enough to fill the walk's kept
//! descriptors at the default limits, so that its deeper directories are
//! opened below a directory the walk holds rather than their parent's
//! descriptor, while a directory on the way is swapped for a symbolic link
//! to a mirror outside the root. Every directory the walk reads must be one
//! it listed: nothing of the mirror (`ESC`, `SECRET`) or of the target
//! (`TGT`) is ever read.
//!
//! ```text
//! DUSCOPE_TEST_STRESS=1 cargo test --release -p duscope-walk --test stress -- --ignored --nocapture
//! ```
//!
//! Its knobs, each optional:
//! - `DUSCOPE_TEST_STRESS_DIR`: where the tree is built (a filesystem to test, such as a loop
//!   XFS), else the test's own directory;
//! - `DUSCOPE_TEST_STRESS_SPINE`: the spine's name, `m` by default: the walk opens a level's
//!   newest-listed directory first, so the spine must be listed after its siblings for the
//!   siblings to keep the level's descriptor, and a filesystem that hashes names (ext4) may
//!   need another name (`n`); the test prints the order;
//! - `DUSCOPE_TEST_STRESS_THREADS`: worker counts, `8,16,32` by default (`0` is the default);
//! - `DUSCOPE_TEST_STRESS_RUNS`: runs of each, 5 by default;
//! - `DUSCOPE_TEST_STRESS_MS`: the delays before the swap, in ms, `10,30,50` by default.
//!
//! Each walk prints what it read of the mirror (`esc`, `secret`) and the
//! target (`tgt`), its own files (`f`, 640 when whole), and `peak`, the most
//! descriptors seen open at once by a sampler: on Linux those open on the
//! tree (from `/proc/self/fd`), on macOS all of the process's (`/dev/fd`). A
//! sampler misses short peaks, so it is a lower bound.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use duscope_walk::{ScanEvent, WalkOptions, walk};

const COMBS: usize = 32;
const LEVELS: usize = 150;
const SIBLINGS: usize = 4;
const WIDTH: usize = 20;
/// The level of the spine directory the toggle swaps for a link to the
/// target, in each comb.
const TOGGLED: usize = 121;

fn knob(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn list(name: &str, default: &str) -> Vec<usize> {
    knob(name)
        .unwrap_or_else(|| default.to_owned())
        .split(',')
        .map(|n| n.trim().parse().unwrap())
        .collect()
}

/// `top`, holding `COMBS` combs: each a spine `LEVELS` deep whose every
/// level also holds `SIBLINGS` empty directories, and at its bottom `P`
/// with `WIDTH` directories of one file `f` each. The mirror has the same
/// shape, a file `ESC` in every directory and `SECRET` in place of `f`.
fn comb(top: &Path, spine: &str, mirror: bool) -> PathBuf {
    let file = |dir: &Path, name: &str| fs::write(dir.join(name), b"y").unwrap();
    fs::create_dir_all(top).unwrap();
    if mirror {
        file(top, "ESC");
    }
    let mut bottom = PathBuf::new();
    for c in 0..COMBS {
        let mut d = top.join(format!("c{c:02}"));
        fs::create_dir(&d).unwrap();
        for _ in 0..LEVELS {
            if mirror {
                file(&d, "ESC");
            }
            for i in 0..SIBLINGS {
                let a = d.join(format!("a{i}"));
                fs::create_dir(&a).unwrap();
                if mirror {
                    file(&a, "ESC");
                }
            }
            d.push(spine);
            fs::create_dir(&d).unwrap();
        }
        if mirror {
            file(&d, "ESC");
        }
        let p = d.join("P");
        fs::create_dir(&p).unwrap();
        for i in 0..WIDTH {
            let n = p.join(format!("d{i:04}"));
            fs::create_dir(&n).unwrap();
            file(&n, if mirror { "SECRET" } else { "f" });
        }
        bottom = d;
    }
    bottom
}

/// What one walk of the root read.
#[derive(Debug, Default)]
struct Counts {
    esc: usize,
    secret: usize,
    tgt: usize,
    f: usize,
    dirs: usize,
    vanished: u64,
    errors: usize,
    peak: usize,
}

/// The descriptors open on the tree below `base`.
#[cfg(target_os = "linux")]
fn open_fds(base: &Path) -> usize {
    fs::read_dir("/proc/self/fd").map_or(0, |dir| {
        dir.filter_map(Result::ok)
            .filter(|fd| fs::read_link(fd.path()).is_ok_and(|to| to.starts_with(base)))
            .count()
    })
}

/// The descriptors the process has open.
#[cfg(target_os = "macos")]
fn open_fds(_base: &Path) -> usize {
    fs::read_dir("/dev/fd").map_or(0, Iterator::count)
}

/// Stops the sampler when the walk ends, a panic included.
struct Stop<'a>(&'a AtomicBool);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn walk_counts(root: &Path, base: &Path, threads: usize) -> Counts {
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut peak = 0;
            while !stop.load(Ordering::Relaxed) {
                peak = peak.max(open_fds(base));
                thread::sleep(Duration::from_micros(500));
            }
            peak
        });
        let mut counts = {
            let _stop = Stop(&stop);
            walk_once(root, threads)
        };
        counts.peak = sampler.join().unwrap();
        counts
    })
}

fn walk_once(root: &Path, threads: usize) -> Counts {
    let opts = WalkOptions {
        threads,
        ..WalkOptions::default()
    };
    let mut counts = Counts::default();
    let summary = walk(root, &opts, |event| match event {
        ScanEvent::Entry(entry) => {
            counts.dirs += usize::from(entry.dir.is_some());
            match entry.name.as_bytes() {
                b"ESC" => counts.esc += 1,
                b"SECRET" => counts.secret += 1,
                b"TGT" => counts.tgt += 1,
                b"f" => counts.f += 1,
                _ => {}
            }
        }
        ScanEvent::Error(_) => counts.errors += 1,
        _ => {}
    })
    .unwrap();
    counts.vanished = summary.vanished;
    counts
}

#[test]
#[ignore = "a stress test run by hand: DUSCOPE_TEST_STRESS=1 (see the file's doc)"]
fn p5_sec_12_a_wide_walk_past_its_kept_descriptors_reads_only_what_it_listed() {
    if knob("DUSCOPE_TEST_STRESS").as_deref() != Some("1") {
        eprintln!("skipped: set DUSCOPE_TEST_STRESS=1");
        return;
    }
    let env = TestEnv::new();
    let base = knob("DUSCOPE_TEST_STRESS_DIR").map_or_else(
        || env.tmp_dir().join("stress"),
        |dir| PathBuf::from(dir).join("duscope-stress"),
    );
    let spine = knob("DUSCOPE_TEST_STRESS_SPINE").unwrap_or_else(|| "m".to_owned());
    let (root, x, mx, target) = (
        base.join("R"),
        base.join("R/X"),
        base.join("MX"),
        base.join("T"),
    );
    let started = Instant::now();
    let bottom = comb(&x, &spine, false);
    let real = fs::canonicalize(&base).unwrap();
    comb(&mx, &spine, true);
    // The target: what a toggled spine directory's siblings lead to.
    for i in 0..SIBLINGS {
        let a = target.join(format!("a{i}"));
        fs::create_dir_all(&a).unwrap();
        fs::write(a.join("TGT"), b"t").unwrap();
    }
    let toggled: Vec<PathBuf> = (0..COMBS)
        .map(|c| {
            let mut d = x.join(format!("c{c:02}"));
            for _ in 0..TOGGLED - 1 {
                d.push(&spine);
            }
            std::os::unix::fs::symlink(&target, d.join(format!("{spine}.lnk"))).unwrap();
            d.join(&spine)
        })
        .collect();
    let mut order: Vec<String> = fs::read_dir(bottom.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    order.retain(|name| !name.ends_with(".lnk"));
    eprintln!(
        "tree at {} built in {:.1?}; listing order at a level: {order:?} (spine {spine})",
        base.display(),
        started.elapsed()
    );

    let aside = base.join("R/Xreal");
    for threads in [0, 8, 16, 32] {
        for run in 1..=2 {
            let control = walk_counts(&root, &real, threads);
            eprintln!("control threads {threads} run {run}: {control:?}");
            assert_eq!(
                (control.esc, control.secret, control.tgt, control.f),
                (0, 0, 0, COMBS * WIDTH)
            );
        }
    }
    let mut escapes: BTreeMap<String, usize> = BTreeMap::new();
    for threads in list("DUSCOPE_TEST_STRESS_THREADS", "8,16,32") {
        for ms in list("DUSCOPE_TEST_STRESS_MS", "10,30,50") {
            for run in 1..=list("DUSCOPE_TEST_STRESS_RUNS", "5")[0] {
                // The attack: X swapped for a link to the mirror, once, and held.
                let swapper = {
                    let (x, aside, mx) = (x.clone(), aside.clone(), mx.clone());
                    thread::spawn(move || {
                        thread::sleep(Duration::from_millis(u64::try_from(ms).unwrap()));
                        fs::rename(&x, &aside).unwrap();
                        std::os::unix::fs::symlink(&mx, &x).unwrap();
                    })
                };
                let t0 = Instant::now();
                let counts = walk_counts(&root, &real, threads);
                let took = t0.elapsed();
                swapper.join().unwrap();
                fs::remove_file(&x).unwrap();
                fs::rename(&aside, &x).unwrap();
                eprintln!("attack threads {threads} ms {ms} run {run}: took {took:.3?} {counts:?}");
                *escapes.entry(format!("attack {threads}/{ms}")).or_default() +=
                    usize::from(counts.esc + counts.secret + counts.tgt > 0);
            }
        }
        // The toggle: each comb's spine directory at level TOGGLED swapped for
        // a link to the target and back, every 2 ms, throughout the walk.
        for run in 1..=3 {
            let stop = Arc::new(AtomicBool::new(false));
            let toggler = {
                let (stop, toggled, spine) = (Arc::clone(&stop), toggled.clone(), spine.clone());
                thread::spawn(move || {
                    let link = |d: &Path| d.with_file_name(format!("{spine}.lnk"));
                    let real = |d: &Path| d.with_file_name(format!("{spine}.real"));
                    while !stop.load(Ordering::Relaxed) {
                        for d in &toggled {
                            fs::rename(d, real(d)).unwrap();
                            fs::rename(link(d), d).unwrap();
                        }
                        thread::sleep(Duration::from_millis(2));
                        for d in &toggled {
                            fs::rename(d, link(d)).unwrap();
                            fs::rename(real(d), d).unwrap();
                        }
                        thread::sleep(Duration::from_millis(2));
                    }
                })
            };
            let counts = walk_counts(&root, &real, threads);
            stop.store(true, Ordering::Relaxed);
            toggler.join().unwrap();
            eprintln!("toggle threads {threads} run {run}: {counts:?}");
            *escapes.entry(format!("toggle {threads}")).or_default() +=
                usize::from(counts.esc + counts.secret + counts.tgt > 0);
        }
    }
    eprintln!("runs that read outside the root, by kind: {escapes:?}");
    if knob("DUSCOPE_TEST_STRESS_DIR").is_some() {
        fs::remove_dir_all(&base).unwrap();
    }
    assert!(
        escapes.values().all(|&n| n == 0),
        "read outside the root: {escapes:?}"
    );
}
