//! P5-WALK-15: the calls for a program with a waiting thread of its own
//! never leave a reader waiting in `read` for a wake-up another thread took,
//! nor return one without a wake-up of its own; installing empties the pipe
//! of every wake-up no thread waited for; and two threads making a process's
//! first installation at once open one pipe. In a binary of its own, since
//! it installs a process-wide handler, and does not arm walks through the
//! process's one watcher.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use duscope_walk::{cancel_on_interrupt, stand_down_interrupt, wait_for_interrupt};

/// How many times the many waiters returned from `wait_for_interrupt`.
static RETURNED: AtomicUsize = AtomicUsize::new(0);

/// A thread waiting in `wait_for_interrupt`, whose answer arrives on the
/// channel returned.
fn waiter() -> mpsc::Receiver<bool> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let _ = tx.send(wait_for_interrupt());
    });
    rx
}

/// Installs the handler, which empties the pipe, within ten seconds.
fn install(flag: &Arc<AtomicBool>) {
    let (tx, rx) = mpsc::channel();
    let flag = Arc::clone(flag);
    thread::spawn(move || {
        let _ = tx.send(cancel_on_interrupt(&flag).unwrap());
    });
    let installed = rx
        .recv_timeout(Duration::from_secs(10))
        .expect("installing waited on the pipe");
    assert!(installed, "SIGINT is ignored here: the test proves nothing");
}

#[test]
fn p5_walk_15_waiters_take_one_wake_up_each_and_installing_empties_the_pipe() {
    let flag = Arc::new(AtomicBool::new(false));
    install(&flag);
    // Two threads wait; one stand-down wakes both in `poll`, and one of them
    // takes its byte. The other waits on, for the next.
    let waiters = [waiter(), waiter()];
    thread::sleep(Duration::from_millis(100));
    stand_down_interrupt();
    let began = Instant::now();
    let other = loop {
        if let Some(at) = waiters.iter().position(|rx| rx.try_recv().is_ok()) {
            break &waiters[1 - at];
        }
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "the stand-down woke no waiter"
        );
        thread::sleep(Duration::from_millis(1));
    };
    assert!(
        other.recv_timeout(Duration::from_millis(300)).is_err(),
        "one stand-down woke both waiters"
    );
    stand_down_interrupt();
    assert_eq!(other.recv_timeout(Duration::from_secs(10)), Ok(false));
    // Wake-ups no thread waited for, three of them: the next installation
    // empties the pipe of every one, and its waiter waits for its own.
    for _ in 0..3 {
        stand_down_interrupt();
    }
    install(&flag);
    let next = waiter();
    assert!(
        next.recv_timeout(Duration::from_millis(300)).is_err(),
        "woken by a wake-up from before the installation"
    );
    stand_down_interrupt();
    assert_eq!(next.recv_timeout(Duration::from_secs(10)), Ok(false));
    // Many waiters at once: each stand-down wakes them all in `poll`, one
    // reads the byte, and every other one, finding the pipe empty, waits
    // again. One return for each wake-up.
    let done = Arc::new(AtomicBool::new(false));
    let many: Vec<_> = (0..48)
        .map(|_| {
            let done = Arc::clone(&done);
            thread::spawn(move || {
                while !done.load(Ordering::SeqCst) {
                    let _ = wait_for_interrupt();
                    RETURNED.fetch_add(1, Ordering::SeqCst);
                }
            })
        })
        .collect();
    thread::sleep(Duration::from_millis(200));
    for wake_up in 1..=1_000 {
        stand_down_interrupt();
        let began = Instant::now();
        while RETURNED.load(Ordering::SeqCst) < wake_up {
            assert!(
                began.elapsed() < Duration::from_secs(10),
                "wake-up {wake_up} returned no waiter"
            );
            thread::yield_now();
        }
        // Time for a second waiter to return, were one to.
        thread::sleep(Duration::from_micros(300));
        assert_eq!(
            RETURNED.load(Ordering::SeqCst),
            wake_up,
            "wake-up {wake_up} returned more than one waiter"
        );
    }
    done.store(true, Ordering::SeqCst);
    for _ in &many {
        stand_down_interrupt();
    }
    for waiter in many {
        waiter.join().unwrap();
    }
}

/// The argument, beside the test's name, that has a copy of this binary
/// make the race itself.
const RACE: &str = "p5_walk_15_first_installation_race";

/// The descriptors open in this process.
fn descriptors() -> usize {
    fs::read_dir("/dev/fd").unwrap().count()
}

#[test]
fn p5_walk_15_two_first_installations_at_once_open_one_pipe() {
    const NAME: &str = "p5_walk_15_two_first_installations_at_once_open_one_pipe";
    if std::env::args().any(|arg| arg == RACE) {
        // Eight threads make this process's first installation at once.
        let before = descriptors();
        let barrier = Arc::new(Barrier::new(8));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let flag = Arc::new(AtomicBool::new(false));
                    barrier.wait();
                    cancel_on_interrupt(&flag).unwrap()
                })
            })
            .collect();
        for thread in threads {
            assert!(
                thread.join().unwrap(),
                "SIGINT is ignored here: the test proves nothing"
            );
        }
        assert_eq!(descriptors() - before, 2, "more than one pipe opened");
        return;
    }
    // Each race in a process of its own, a copy of this binary: a process
    // makes its first installation once.
    let env = TestEnv::new();
    let exe = std::env::current_exe().unwrap();
    for run in 1..=100 {
        let out = env
            .command(&exe)
            .args(["--exact", NAME, RACE, "--test-threads=1"])
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "race {run}: {stdout}"
        );
    }
}
