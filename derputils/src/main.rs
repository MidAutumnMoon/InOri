use std::process::ExitCode;

mod applets;

const BIN_NAME: &str = "derputils";

fn main() -> ExitCode {
    let _log_guard = ino_tracing::init_tracing_subscriber();

    let action = match applets::command::cli().parse_process() {
        Ok(action) => action,
        Err(early) => return early.emit(),
    };

    match applets::command::run(action) {
        Ok(code) => code,
        #[expect(
            clippy::use_debug,
            reason = "eros renders context frames only via Debug"
        )]
        Err(error) => {
            eprintln!("{error:#?}");
            ExitCode::FAILURE
        }
    }
}
