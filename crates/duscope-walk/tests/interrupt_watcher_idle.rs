//! P5-WALK-15: the process's one Ctrl-C watcher waits for a Ctrl-C without
//! spending the processor. In a binary of its own, so that no other test
//! runs while it measures.

#![cfg(any(target_os = "linux", target_os = "macos"))]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::Duration;

use duscope_testkit::TestEnv;
use duscope_walk::watch_interrupt;

/// This process's processor time, user and system: Linux's
/// `/proc/self/stat` counts it in ticks of 1/100 s (fields 14 and 15);
/// macOS's `ps -o time=` prints it as `[hours:]minutes:seconds.hundredths`.
fn cpu(env: &TestEnv) -> Duration {
    if let Ok(stat) = fs::read_to_string("/proc/self/stat") {
        let after_name = &stat[stat.rfind(')').unwrap() + 1..];
        let fields: Vec<&str> = after_name.split_whitespace().collect();
        let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
        return Duration::from_millis(ticks * 10);
    }
    let pid = std::process::id().to_string();
    let out = env
        .command("ps")
        .args(["-o", "time=", "-p", &pid])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let seconds = String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .split(':')
        .fold(0.0, |total, part| {
            total * 60.0 + part.parse::<f64>().unwrap()
        });
    Duration::from_secs_f64(seconds)
}

fn nothing() {}

#[test]
fn p5_walk_15_the_watcher_waits_without_spinning() {
    let env = TestEnv::new();
    let flag = Arc::new(AtomicBool::new(false));
    let watch = watch_interrupt(&flag, nothing)
        .unwrap()
        .expect("SIGINT is ignored here: the test proves nothing");
    // A second of a walk armed with no Ctrl-C: a watcher that waited by
    // reading the pipe over and over would spend most of it.
    let before = cpu(&env);
    thread::sleep(Duration::from_secs(1));
    let spent = cpu(&env).saturating_sub(before);
    drop(watch);
    assert!(
        spent < Duration::from_millis(500),
        "the watcher spent {spent:?} of a second's wait"
    );
}
