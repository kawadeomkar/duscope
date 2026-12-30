//! P5-MCP-05: a save armed for SIGINT, SIGTERM and SIGHUP goes through the
//! process's one watcher, beside the walks armed for Ctrl-C: each signal
//! reaches the save's flag and the armed walk's, and once the save stands
//! down a walk armed later still gets its Ctrl-C. In a binary of its own,
//! since it installs process-wide handlers and signals this process.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use duscope_walk::{Ending, watch_interrupt, watch_save};

/// How many times a walk's action was called.
static CALLS: AtomicUsize = AtomicUsize::new(0);

fn counted() {
    CALLS.fetch_add(1, Ordering::SeqCst);
}

fn flag() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

/// Sends this process `signal` (`INT`, `TERM`, `HUP`) and waits until the
/// watcher has set every flag of `flags`.
fn send(env: &TestEnv, signal: &str, flags: &[&AtomicBool]) {
    let pid = std::process::id().to_string();
    let sent = env
        .command("kill")
        .args([&format!("-{signal}"), &pid])
        .status()
        .unwrap();
    assert!(sent.success());
    let at = Instant::now();
    while !flags.iter().all(|flag| flag.load(Ordering::SeqCst)) {
        assert!(
            at.elapsed() < Duration::from_secs(10),
            "SIG{signal} did not reach every flag"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn p5_mcp_05_each_signal_reaches_the_save_and_the_walk_and_a_later_walk_gets_its_ctrl_c() {
    let env = TestEnv::new();
    let (walk, save) = (flag(), flag());
    let walking = watch_interrupt(&walk, counted)
        .unwrap()
        .expect("SIGINT is ignored here: the test proves nothing");
    let saving = watch_save(&save).unwrap().unwrap();
    for signal in ["INT", "TERM", "HUP"] {
        walk.store(false, Ordering::SeqCst);
        save.store(false, Ordering::SeqCst);
        send(&env, signal, &[&walk, &save]);
    }
    // The walk's action is SIGINT's alone: SIGTERM and SIGHUP set its flag
    // and call nothing. The action is called under the lock a stand-down
    // takes, so once the walk stood down it has been called.
    drop(walking);
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    // The save keeps the first signal that reached it.
    assert_eq!(saving.stand_down(), Some(Ending::Interrupt));
    // A walk armed after the save stood down gets its Ctrl-C, and its
    // action is called, as before any save was armed.
    let later = flag();
    let walking = watch_interrupt(&later, counted).unwrap().unwrap();
    send(&env, "INT", &[&later]);
    drop(walking);
    assert_eq!(CALLS.load(Ordering::SeqCst), 2);
    // A save armed again records what reaches it now, its first SIGTERM.
    let again = flag();
    let saving = watch_save(&again).unwrap().unwrap();
    send(&env, "TERM", &[&again]);
    send(&env, "INT", &[&again]);
    assert_eq!(saving.stand_down(), Some(Ending::Terminate));
}
