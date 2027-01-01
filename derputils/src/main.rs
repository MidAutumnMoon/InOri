use std::process::ExitCode;

mod applets;

const BIN_NAME: &str = "derputils";

fn main() -> anyhow::Result<ExitCode> {
    let action = applets::command::cli().parse_or_exit();
    let _log_guard = ino_tracing::init_tracing_subscriber();

    applets::command::run(action)
}
