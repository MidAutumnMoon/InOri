//! The `hops` shell contract: a failure keeps the hops already walked,
//! error reports carry only the real cause, and an absent start path
//! fails without output.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::tests_outside_test_module,
    reason = "Tests"
)]

use std::path::Path;
use std::process::Command;
use std::process::Output;

use fs_err::os::unix::fs::symlink;
use tempfile::TempDir;

fn hops(program: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_derputils"))
        .args(["hops"])
        .arg(program)
        .output()
        .unwrap()
}

#[test]
fn loop_failure_keeps_the_walked_chain() {
    let tmp = TempDir::new().unwrap();
    let link_a = tmp.path().join("loop-a");
    let link_b = tmp.path().join("loop-b");
    symlink(&link_b, &link_a).unwrap();
    symlink(&link_a, &link_b).unwrap();

    let output = hops(&link_a);
    assert_eq!(output.status.code(), Some(1));

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("loop-a"), "{stdout}");
    assert!(stdout.contains("loop-b"), "{stdout}");

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Symlink loop detected"), "{stderr}");
    // No generic wrapper layer around the real cause.
    assert!(!stderr.contains("Unable to walk through"), "{stderr}");
}

#[test]
fn missing_start_path_fails_without_output() {
    let tmp = TempDir::new().unwrap();
    let output = hops(&tmp.path().join("absent"));

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, Vec::<u8>::new());

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("does not exist"), "{stderr}");
}
