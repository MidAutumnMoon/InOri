//! The `upwards` shell contract: stdout carries the toplevel path exactly
//! when the exit status is success.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::tests_outside_test_module,
    reason = "Tests"
)]

use std::process::Command;
use std::process::Output;

use assert_fs::TempDir;
use assert_fs::fixture::ChildPath;
use assert_fs::prelude::*;

fn upwards() -> Output {
    Command::new(env!("CARGO_BIN_EXE_derputils"))
        .arg("upwards")
        .env_remove("RUST_LOG")
        .output()
        .unwrap()
}

fn plant_git_files(git_dir: &ChildPath) {
    git_dir.create_dir_all().unwrap();
    git_dir
        .child("HEAD")
        .write_str("ref: refs/heads/main\n")
        .unwrap();
    git_dir.child("objects").create_dir_all().unwrap();
    git_dir.child("refs").create_dir_all().unwrap();
}

#[test]
fn output_iff_exit_success() {
    use std::env;

    // The applet reads the CWD, so the whole journey runs from one test
    // to keep the process-wide CWD transitions race-free.
    let original = env::current_dir().unwrap();
    let top = TempDir::new().unwrap();

    let plain = top.child("plain");
    plain.create_dir_all().unwrap();
    env::set_current_dir(plain.path()).unwrap();
    let not_found = upwards();
    assert_eq!(not_found.status.code(), Some(1));
    assert_eq!(not_found.stdout, Vec::<u8>::new());
    assert_eq!(not_found.stderr, Vec::<u8>::new());

    let repo = top.child("repo");
    plant_git_files(&repo.child(".git"));
    let nested = repo.child("deep/nested");
    nested.create_dir_all().unwrap();
    env::set_current_dir(nested.path()).unwrap();
    let found = upwards();
    assert!(found.status.success());
    assert_eq!(
        String::from_utf8_lossy(&found.stdout),
        format!("{}\n", repo.path().display())
    );

    env::set_current_dir(original).unwrap();
}
