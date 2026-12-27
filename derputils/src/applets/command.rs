use std::process::ExitCode;

use ino_cli::Command;
use ino_cli::Subcommands;

use super::hops;
use super::qr;
use super::upwards;
use super::uuid7;
use crate::BIN_NAME;

#[derive(Debug, Clone)]
pub enum Action {
    Qr(qr::Source),
    Uuid7,
    Upwards,
    Hops(String),
}

pub fn cli() -> Command<Action> {
    let applets = Subcommands::new()
        .group(
            "Generators",
            [
                qr::cmd().map(Action::Qr),
                uuid7::cmd().map(|()| Action::Uuid7),
            ],
        )
        .group(
            "Paths",
            [
                upwards::cmd().map(|()| Action::Upwards),
                hops::cmd().map(Action::Hops),
            ],
        );

    Command::new(BIN_NAME)
        .version(env!("CARGO_PKG_VERSION"))
        .multicall()
        .help_if_empty()
        .completion_command()
        .parser(applets)
}

pub fn run(action: Action) -> anyhow::Result<ExitCode> {
    match action {
        Action::Qr(source) => qr::run(source)?,
        Action::Uuid7 => uuid7::run(),
        Action::Upwards => return upwards::run(),
        Action::Hops(program) => hops::run(&program)?,
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::*;

    #[test]
    fn help_contains_every_group_and_applet() {
        let help = cli().parse_args(["--help"]).unwrap_err();
        assert!(help.is_stdout());
        let text = help.message();

        for expected in [
            "Generators:",
            "Paths:",
            "Shell integration:",
            "qr",
            "uuid7",
            "upwards",
            "hops",
            "completion",
        ] {
            assert!(
                text.contains(expected),
                "missing {expected:?} in:\n{text}"
            );
        }
    }

    #[test]
    fn completion_subcommand_parses_shell_and_optional_applet() {
        for shell in ["bash", "zsh", "fish", "elvish"] {
            let out = cli().parse_args(["completion", shell]).unwrap_err();
            assert!(out.is_stdout(), "{shell}: {}", out.message());
            assert!(
                out.message().contains("derputils"),
                "{shell}: {}",
                out.message()
            );

            let single = cli()
                .parse_args(["completion", shell, "uuid7"])
                .unwrap_err();
            assert!(single.is_stdout(), "{shell}: {}", single.message());
            assert!(
                single.message().contains("uuid7"),
                "{shell}: {}",
                single.message()
            );
        }

        let bad_shell =
            cli().parse_args(["completion", "tcsh"]).unwrap_err();
        assert!(bad_shell.is_stderr());

        let bad_applet = cli()
            .parse_args(["completion", "bash", "nope"])
            .unwrap_err();
        assert!(bad_applet.is_stderr());
    }

    #[test]
    fn multicall_routes_via_argv0() {
        let action =
            cli().parse_args_with_argv0("qr", ["--clipboard"]).unwrap();
        assert!(matches!(action, Action::Qr(qr::Source::Clipboard)));

        let unknown = cli()
            .parse_args_with_argv0::<[&str; 0], _>("hop", [])
            .unwrap_err();
        assert!(unknown.is_stderr());
        assert!(
            unknown.message().contains("`hop`"),
            "{}",
            unknown.message()
        );
    }
}
