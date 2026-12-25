//! P5-WALK-15: the process's one Ctrl-C watcher takes a SIGINT to the walk
//! armed when it came, and to none that stood down before. In a binary of
//! its own, since it installs a process-wide handler and signals this
//! process.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use duscope_walk::watch_interrupt;

/// How many times each walk's action was called.
static FIRST: AtomicUsize = AtomicUsize::new(0);
static SECOND: AtomicUsize = AtomicUsize::new(0);

fn first() {
    FIRST.fetch_add(1, Ordering::SeqCst);
}

fn second() {
    SECOND.fetch_add(1, Ordering::SeqCst);
}

fn calls() -> (usize, usize) {
    (FIRST.load(Ordering::SeqCst), SECOND.load(Ordering::SeqCst))
}

/// Sends this process SIGINT, as Ctrl-C does, and waits until the watcher
/// has set `flag`.
fn ctrl_c(env: &TestEnv, flag: &AtomicBool) {
    let pid = std::process::id().to_string();
    let killed = env.command("kill").args(["-INT", &pid]).status().unwrap();
    assert!(killed.success());
    let sent = Instant::now();
    while !flag.load(Ordering::SeqCst) {
        assert!(
            sent.elapsed() < Duration::from_secs(10),
            "the Ctrl-C did not reach the walk"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn p5_walk_15_a_ctrl_c_after_a_stand_down_reaches_the_next_armed_walk_and_not_the_stale_one() {
    let env = TestEnv::new();
    let (a, b) = (
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicBool::new(false)),
    );
    // A scan armed and stood down, then the next one armed, as a rescan
    // that falls back to a full scan runs them in one process.
    let watch = watch_interrupt(&a, first)
        .unwrap()
        .expect("SIGINT is ignored here: the test proves nothing");
    drop(watch);
    let watch = watch_interrupt(&b, second).unwrap().unwrap();
    ctrl_c(&env, &b);
    // The action is called just after the flag is set, under the lock a
    // stand-down takes: once the second walk stood down, it has been called.
    drop(watch);
    assert_eq!(calls(), (0, 1), "the second walk's action alone");
    assert!(
        !a.load(Ordering::SeqCst),
        "the first walk's flag is not set"
    );
    // With no walk armed, a Ctrl-C sets the flag of the walk stood down
    // last, for its save, and calls nothing.
    b.store(false, Ordering::SeqCst);
    ctrl_c(&env, &b);
    assert_eq!(calls(), (0, 1));
    assert!(!a.load(Ordering::SeqCst));
    // The walk armed next is reached as the second was, and alone.
    let watch = watch_interrupt(&a, first).unwrap().unwrap();
    b.store(false, Ordering::SeqCst);
    ctrl_c(&env, &a);
    drop(watch);
    assert_eq!(calls(), (1, 1));
    assert!(!b.load(Ordering::SeqCst));
}
