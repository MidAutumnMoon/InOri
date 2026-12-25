//! The `upwards` shell contract: stdout carries the toplevel path exactly
//! when the exit status is success.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::tests_outside_test_module,
    reason = "Tests"
)]

use std::path::Path;
use std::process::Command;
use std::process::Output;

use tempfile::TempDir;

fn upwards() -> Output {
    Command::new(env!("CARGO_BIN_EXE_derputils"))
        .arg("upwards")
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

fn plant_git_files(git_dir: &Path) {
    fs_err::create_dir_all(git_dir).unwrap();
    fs_err::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs_err::create_dir_all(git_dir.join("objects")).unwrap();
    fs_err::create_dir_all(git_dir.join("refs")).unwrap();
}

#[test]
fn output_iff_exit_success() {
    use std::env;

    // The applet reads the CWD, so the whole journey runs from one test
    // to keep the process-wide CWD transitions race-free.
    let original = env::current_dir().unwrap();
    let top = TempDir::new().unwrap();

    let plain = top.path().join("plain");
    fs_err::create_dir_all(&plain).unwrap();
    env::set_current_dir(&plain).unwrap();
    let not_found = upwards();
    assert_eq!(not_found.status.code(), Some(1));
    assert_eq!(not_found.stdout, Vec::<u8>::new());
    assert_eq!(not_found.stderr, Vec::<u8>::new());

    let repo = top.path().join("repo");
    plant_git_files(&repo.join(".git"));
    let nested = repo.join("deep/nested");
    fs_err::create_dir_all(&nested).unwrap();
    env::set_current_dir(&nested).unwrap();
    let found = upwards();
    assert!(found.status.success());
    assert_eq!(
        String::from_utf8_lossy(&found.stdout),
        format!("{}\n", repo.display())
    );

    env::set_current_dir(original).unwrap();
}
