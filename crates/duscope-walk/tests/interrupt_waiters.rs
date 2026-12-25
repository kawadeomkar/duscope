//! P5-WALK-15: the calls for a program with a waiting thread of its own
//! never leave a reader waiting in `read` for a wake-up another thread took,
//! and installing empties the pipe of every wake-up no thread waited for. In
//! a binary of its own, since it installs a process-wide handler, and does
//! not arm walks through the process's one watcher.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use duscope_walk::{cancel_on_interrupt, stand_down_interrupt, wait_for_interrupt};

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
}
