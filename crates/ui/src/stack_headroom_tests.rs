//! Keeps the UI's render path well inside the stack a thread is given (#151).
//!
//! In a debug build each builder call on a `Div` leaves a `Div`-sized temporary in the caller's
//! frame, so a long render function can need a megabyte of stack on its own. libtest gives each
//! test thread 2 MiB, and a render path that came within 100 KB of it once crashed the whole
//! test binary after an unrelated two-line change. This test re-runs every other test in the
//! binary with a quarter of that stack taken away, so growth fails here, with the overflowing
//! test named, long before it can overflow a real thread.

use std::process::Command;

/// The stack every UI test must fit in: three quarters of libtest's 2 MiB default.
const HEADROOM_STACK: usize = 1_572_864;

#[test]
fn every_ui_test_fits_in_three_quarters_of_the_test_stack() {
    let exe = std::env::current_exe().expect("the test binary's own path");
    let run = Command::new(exe)
        .args(["--skip", "stack_headroom_tests::", "-q"])
        .env("RUST_MIN_STACK", HEADROOM_STACK.to_string())
        .output()
        .expect("the test binary runs again");

    let stderr = String::from_utf8_lossy(&run.stderr);
    let overflowed: Vec<&str> = stderr
        .lines()
        .filter(|line| line.contains("has overflowed its stack"))
        .collect();
    assert!(
        run.status.success(),
        "the UI tests did not all pass on a {HEADROOM_STACK}-byte stack ({status}).\n\
         Overflowed: {overflowed:?}\n\
         A render function's debug-build frame has probably grown: split it into smaller \
         helpers (see #151).\n\
         Last of the output:\n{tail}",
        status = run.status,
        tail = tail(&String::from_utf8_lossy(&run.stdout), &stderr),
    );
}

/// The last lines of the child run's output, for the failure message.
fn tail(stdout: &str, stderr: &str) -> String {
    let lines: Vec<&str> = stdout.lines().chain(stderr.lines()).collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
}
