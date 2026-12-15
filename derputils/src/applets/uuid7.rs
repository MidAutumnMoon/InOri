use std::process::ExitCode;

use ino_cli::Command;

const NAME: &str = "uuid7";
const SUMMARY: &str = "Print a freshly generated UUIDv7";

pub fn cmd() -> Command<()> {
    Command::new(NAME).about(SUMMARY)
}

pub fn run() -> ExitCode {
    println!("{}", uuid::Uuid::now_v7());
    ExitCode::SUCCESS
}
