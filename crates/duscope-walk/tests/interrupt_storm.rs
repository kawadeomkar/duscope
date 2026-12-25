//! P5-WALK-15: SIGINT over and over, at the threads that arm and stand down
//! walks, often while one of them holds the lock of the walks armed: no thread
//! stalls, since the handler only records the Ctrl-C and writes a byte, and the
//! watcher then still takes a Ctrl-C to the walk armed. Every signal is for the
//! whole process, on both systems: on Linux the storm gives kill(2) the arming
//! threads' ids, but kill given a thread's id signals that thread's process
//! (only tgkill(2) names a thread), as the pid does on macOS; either kernel
//! gives each signal to a thread of its choice not already in the handler,
//! often an arming one. The storm runs in a copy of this binary, which the test
//! ends if it has not finished in a minute: were a thread to wait in the
//! handler for a lock, every thread of that process would end up waiting there,
//! none left to fail the test. In a binary of its own, since the copy installs
//! a process-wide handler.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::io::Read;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use duscope_testkit::TestEnv;
use duscope_walk::watch_interrupt;

/// How many times a walk's action was called.
static CALLS: AtomicUsize = AtomicUsize::new(0);

fn counted() {
    CALLS.fetch_add(1, Ordering::SeqCst);
}

/// The calling thread's id, `None` where there is no `/proc`. Linux's kill(2)
/// takes it, but signals the thread's process with it, not the thread.
fn thread_id() -> Option<String> {
    let link = fs::read_link("/proc/thread-self").ok()?;
    Some(link.file_name()?.to_str()?.to_owned())
}

/// A shell sending SIGINT to each of its targets in turn, as fast as it
/// can, until it is killed, or a target is gone.
struct Storm(Child);

impl Storm {
    fn start(env: &TestEnv, targets: &[String]) -> Storm {
        let child = env
            .command("sh")
            .args(["-c", "while kill -INT \"$@\"; do :; done", "storm"])
            .args(targets)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        Storm(child)
    }
}

impl Drop for Storm {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The argument, beside the test's name, that has a copy of this binary
/// run the storm itself.
const STORM: &str = "p5_walk_15_storm";

#[test]
fn p5_walk_15_a_sigint_storm_on_the_arming_threads_stalls_none() {
    const NAME: &str = "p5_walk_15_a_sigint_storm_on_the_arming_threads_stalls_none";
    let env = TestEnv::new();
    if std::env::args().any(|arg| arg == STORM) {
        storm(&env);
        return;
    }
    let mut child = env
        .command(std::env::current_exe().unwrap())
        .args(["--exact", NAME, STORM, "--test-threads=1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let began = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if began.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "the storm's process had not finished after a minute: a thread waits in the handler"
            );
        }
        thread::sleep(Duration::from_millis(20));
    };
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    assert!(status.success() && stdout.contains("1 passed"), "{stdout}");
}

/// The storm, in the copy of this binary the test starts.
fn storm(env: &TestEnv) {
    // The first walk armed installs the handler, for the rest of the
    // process: no signal below meets SIGINT's default action.
    let first = Arc::new(AtomicBool::new(false));
    drop(
        watch_interrupt(&first, counted)
            .unwrap()
            .expect("SIGINT is ignored here: the test proves nothing"),
    );
    // Eight threads, each arming two walks at once and standing them down,
    // round after round.
    let stop = Arc::new(AtomicBool::new(false));
    let rounds: Arc<[AtomicUsize; 8]> = Arc::default();
    let (tx, rx) = mpsc::channel();
    let arming: Vec<_> = (0..8)
        .map(|i| {
            let (stop, rounds, tx) = (Arc::clone(&stop), Arc::clone(&rounds), tx.clone());
            thread::spawn(move || {
                let _ = tx.send(thread_id());
                let flag = Arc::new(AtomicBool::new(false));
                while !stop.load(Ordering::SeqCst) {
                    let a = watch_interrupt(&flag, counted).unwrap().unwrap();
                    let b = watch_interrupt(&flag, counted).unwrap().unwrap();
                    drop(a);
                    drop(b);
                    rounds[i].fetch_add(1, Ordering::SeqCst);
                }
            })
        })
        .collect();
    let mut targets: Vec<String> = rx.iter().take(8).flatten().collect();
    targets.push(std::process::id().to_string());
    let mut storm = Storm::start(env, &targets);
    // For three seconds, every arming thread goes on: none waits five
    // seconds for a round.
    let mut seen = [(0, Instant::now()); 8];
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(3) {
        for (i, (last, since)) in seen.iter_mut().enumerate() {
            let now = rounds[i].load(Ordering::SeqCst);
            if now != *last {
                (*last, *since) = (now, Instant::now());
            }
            assert!(
                since.elapsed() < Duration::from_secs(5),
                "arming thread {i} stalled after {now} rounds"
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        storm.0.try_wait().unwrap().is_none(),
        "the storm ended before the test stopped it"
    );
    drop(storm);
    stop.store(true, Ordering::SeqCst);
    for thread in arming {
        thread.join().unwrap();
    }
    assert!(
        CALLS.load(Ordering::SeqCst) > 0,
        "no SIGINT reached an armed walk"
    );
    // The storm over, its last signals taken, a Ctrl-C still reaches the
    // walk armed.
    thread::sleep(Duration::from_millis(200));
    let last = Arc::new(AtomicBool::new(false));
    let watch = watch_interrupt(&last, counted).unwrap().unwrap();
    let before = CALLS.load(Ordering::SeqCst);
    let pid = std::process::id().to_string();
    let killed = env.command("kill").args(["-INT", &pid]).status().unwrap();
    assert!(killed.success());
    let sent = Instant::now();
    while !last.load(Ordering::SeqCst) {
        assert!(
            sent.elapsed() < Duration::from_secs(10),
            "the Ctrl-C did not reach the walk"
        );
        thread::sleep(Duration::from_millis(1));
    }
    drop(watch);
    assert!(CALLS.load(Ordering::SeqCst) > before);
}
