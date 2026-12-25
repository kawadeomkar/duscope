//! P5-WALK-15: arming Ctrl-C for walk after walk starts one watcher
//! thread, with the first walk, and no other. In a binary of its own, so
//! that no other test's threads come and go while it counts.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use duscope_walk::watch_interrupt;

/// This process's threads: Linux lists them in `/proc/self/task`; macOS's
/// `ps -M` prints one a line, under a header.
fn threads(env: &TestEnv) -> usize {
    if let Ok(tasks) = fs::read_dir("/proc/self/task") {
        return tasks.count();
    }
    let pid = std::process::id().to_string();
    let out = env.command("ps").args(["-M", "-p", &pid]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8_lossy(&out.stdout).lines().count() - 1
}

/// This process's threads once those that ended are gone: a thread joined
/// may still be ending in the kernel, so the count is read again for up to
/// ten seconds while it is above `want`.
fn threads_settled(env: &TestEnv, want: usize) -> usize {
    let began = Instant::now();
    loop {
        let now = threads(env);
        if now <= want || began.elapsed() > Duration::from_secs(10) {
            return now;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn nothing() {}

#[test]
fn p5_walk_15_the_thread_count_does_not_grow_with_the_walks_armed() {
    let env = TestEnv::new();
    let before = threads(&env);
    let flag = Arc::new(AtomicBool::new(false));
    // Scan after scan, as a rescan that falls back or the viewer's `r`
    // runs them.
    for _ in 0..200 {
        let watch = watch_interrupt(&flag, nothing)
            .unwrap()
            .expect("SIGINT is ignored here: the test proves nothing");
        drop(watch);
    }
    assert_eq!(
        threads_settled(&env, before + 1),
        before + 1,
        "one watcher, started by the first walk armed"
    );
    // Scans at once, as parallel tests run them, on threads of their own
    // that end.
    let walks: Vec<_> = (0..8)
        .map(|_| {
            thread::spawn(|| {
                let flag = Arc::new(AtomicBool::new(false));
                for _ in 0..200 {
                    drop(watch_interrupt(&flag, nothing).unwrap().unwrap());
                }
            })
        })
        .collect();
    for walk in walks {
        walk.join().unwrap();
    }
    assert_eq!(
        threads_settled(&env, before + 1),
        before + 1,
        "still the one watcher"
    );
}
