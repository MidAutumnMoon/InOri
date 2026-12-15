#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::tests_outside_test_module,
    reason = "Integration tests"
)]

use std::path::PathBuf;
use std::process::ExitCode;

use ino_cli as cli;
use ino_cli::Choice;
use ino_cli::Command;
use ino_cli::Parser;
use ino_cli::Shell;
use ino_cli::Subcommands;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Light,
    Full,
}

impl Choice for Mode {
    const VARIANTS: &'static [(&'static str, Self)] =
        &[("light", Self::Light), ("full", Self::Full)];
}

#[derive(Debug, PartialEq)]
struct BuildOpts {
    verbose: usize,
    mode: Mode,
    output: Option<PathBuf>,
    targets: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Clipboard,
    Stdin,
}

#[derive(Debug, PartialEq)]
enum Action {
    Qr(Source),
    Build(BuildOpts),
    Empty,
    Strict { head: String, extra: Vec<String> },
}

#[test]
fn named_fields_aliases_require_equals_and_positionals() {
    let command = Command::new("demo").parser(cli::fields!(BuildOpts {
        verbose: cli::flag('v').count().help("Verbosity"),
        mode: cli::option::<Mode>("mode", "MODE")
            .default(Mode::Light)
            .alias("flavor")
            .hidden_alias("kind")
            .help("Build mode"),
        output: cli::option::<PathBuf>(('o', "out"), "PATH")
            .optional()
            .require_equals(),
        targets: cli::positional::<String>("TARGET").many(),
    }));

    let parsed = command
        .parse_args([
            "lib",
            "-vvv",
            "--flavor",
            "full",
            "-o=dist/out",
            "bin",
        ])
        .unwrap();
    assert_eq!(
        parsed,
        BuildOpts {
            verbose: 3,
            mode: Mode::Full,
            output: Some(PathBuf::from("dist/out")),
            targets: vec!["lib".to_owned(), "bin".to_owned()],
        }
    );

    // Space-separated value rejected when require_equals is set.
    let error = command.parse_args(["--out", "dist/out"]).unwrap_err();
    assert!(error.is_stderr());
    assert!(
        error.message().contains("requires `=PATH`"),
        "{}",
        error.message()
    );

    // Hidden alias still parses, omitted from help.
    let via_hidden_alias = command.parse_args(["--kind", "full"]).unwrap();
    assert_eq!(via_hidden_alias.mode, Mode::Full);

    let help = command.parse_args(["--help"]).unwrap_err();
    assert!(help.is_stdout());
    assert!(help.message().contains("--flavor"), "{}", help.message());
    assert!(!help.message().contains("--kind"), "{}", help.message());
    assert!(
        help.message().contains("[possible values: light, full]"),
        "{}",
        help.message()
    );
    assert!(
        help.message().contains("[default: light]"),
        "{}",
        help.message()
    );
}

#[test]
fn one_of_conflicts_and_qr_usage() {
    let qr_command = Command::new("qr").parser(cli::one_of([
        cli::flag(('c', "clipboard"))
            .required(Source::Clipboard)
            .help("Read from clipboard"),
        cli::flag(('s', "stdin"))
            .required(Source::Stdin)
            .help("Read from stdin"),
    ]));

    let help = qr_command.parse_args(["--help"]).unwrap_err();
    assert!(
        help.message()
            .lines()
            .any(|line| line == "Usage: qr (-c | -s)"),
        "{}",
        help.message()
    );

    assert_eq!(qr_command.parse_args(["-c"]).unwrap(), Source::Clipboard);
    assert_eq!(qr_command.parse_args(["--stdin"]).unwrap(), Source::Stdin);

    let missing_error =
        qr_command.parse_args::<[&str; 0], _>([]).unwrap_err();
    assert!(missing_error.is_stderr());

    let conflict_error = qr_command.parse_args(["-c", "-s"]).unwrap_err();
    assert!(conflict_error.is_stderr());
    assert!(
        conflict_error.message().contains("cannot be used together"),
        "{}",
        conflict_error.message()
    );
}

#[test]
fn optional_group_requires_all_members() {
    let optional_pair: Parser<Option<(u32, u32)>> = cli::zip(
        cli::option::<u32>("x", "X"),
        cli::option::<u32>("y", "Y"),
    )
    .optional();
    let optional_command = Command::new("opt").parser(optional_pair);
    assert_eq!(
        optional_command.parse_args::<[&str; 0], _>([]).unwrap(),
        None
    );
    assert_eq!(
        optional_command
            .parse_args(["--x", "1", "--y", "2"])
            .unwrap(),
        Some((1, 2))
    );
    assert!(
        optional_command
            .parse_args(["--x", "1"])
            .unwrap_err()
            .is_stderr()
    );
}

#[test]
fn negative_numbers_and_strict_dash_dash() {
    let negative_command = Command::new("neg")
        .parser(cli::zip(cli::flag('f'), cli::positional::<i32>("NUM")));
    assert_eq!(
        negative_command.parse_args(["-f", "-42"]).unwrap(),
        (true, -42)
    );

    let strict_command =
        Command::new("strict").parser(cli::fields!(Action::Strict {
            head: cli::positional::<String>("HEAD").before_dash_dash(),
            extra: cli::positional::<String>("EXTRA")
                .after_dash_dash()
                .many(),
        }));
    assert_eq!(
        strict_command
            .parse_args(["main", "--", "--help", "-x"])
            .unwrap(),
        Action::Strict {
            head: "main".to_owned(),
            extra: vec!["--help".to_owned(), "-x".to_owned()],
        }
    );
}

#[test]
fn multicall_grouped_subcommands_globals_and_completions() {
    #[derive(Debug, PartialEq)]
    struct Root {
        trace: bool,
        action: Action,
    }

    let build_command =
        Command::new(('b', "build")).about("Build project").parser(
            cli::fields!(BuildOpts {
                verbose: cli::flag('v').count(),
                mode: cli::option::<Mode>("mode", "MODE")
                    .default(Mode::Light),
                output: cli::option::<PathBuf>("out", "PATH").optional(),
                targets: cli::positional::<String>("TARGET").many(),
            })
            .map(Action::Build),
        );

    let qr_command = Command::new("qr").about("QR helper").parser(
        cli::one_of([
            cli::flag(('c', "clipboard")).required(Source::Clipboard),
            cli::flag(('s', "stdin")).required(Source::Stdin),
        ])
        .map(Action::Qr),
    );

    let empty_command = Command::new("empty")
        .about("Do nothing")
        .map(|()| Action::Empty);

    let root = Command::new("tool")
        .version("1.2.3")
        .multicall()
        .help_if_empty()
        .completion_command()
        .parser(cli::fields!(Root {
            trace: cli::flag("trace").global(),
            action: Subcommands::new()
                .group("Core", [build_command, qr_command])
                .group("Misc", [empty_command]),
        }));

    // Empty root prints help with groups and exit 0.
    let empty_help = root.parse_args::<[&str; 0], _>([]).unwrap_err();
    assert_eq!(empty_help.exit_code(), ExitCode::SUCCESS);
    assert!(
        empty_help.message().contains("Core:"),
        "{}",
        empty_help.message()
    );
    assert!(
        empty_help.message().contains("Misc:"),
        "{}",
        empty_help.message()
    );
    assert!(
        empty_help.message().contains("Shell integration:"),
        "{}",
        empty_help.message()
    );

    // Global flag works before and after subcommand.
    let after_subcommand =
        root.parse_args(["b", "--trace", "--mode", "full"]).unwrap();
    assert!(after_subcommand.trace);
    assert!(matches!(
        after_subcommand.action,
        Action::Build(BuildOpts {
            mode: Mode::Full,
            ..
        })
    ));

    // Multicall argv[0] selects applet directly and keeps its name in usage.
    let qr_help = root
        .parse_args_with_argv0("/usr/bin/qr", ["--help"])
        .unwrap_err();
    assert!(
        qr_help
            .message()
            .lines()
            .any(|line| line == "Usage: qr (-c | -s)"),
        "{}",
        qr_help.message()
    );

    let qr_missing_error = root.parse_args(["qr"]).unwrap_err();
    assert!(qr_missing_error.is_stderr());
    assert_eq!(
        qr_missing_error.message(),
        indoc::indoc! {"
            Error: expected one of `--clipboard`, `--stdin`

            Usage: tool qr (-c | -s)
            Try `tool qr --help` for more information.
        "}
    );

    let unknown_argv0 = root
        .parse_args_with_argv0::<[&str; 0], _>("/tmp/hop", [])
        .unwrap_err();
    assert!(unknown_argv0.is_stderr());
    assert_eq!(
        unknown_argv0.message(),
        indoc::indoc! {"
            Error: unknown command `hop`

            Try `tool --help` for more information.
        "}
    );

    // Built-in completion subcommand emits a shell script.
    for shell in [Shell::Bash, Shell::Zsh, Shell::Fish, Shell::Elvish] {
        let output =
            root.parse_args(["completion", shell.as_str()]).unwrap_err();
        assert!(output.is_stdout());
        assert!(output.message().contains("tool"), "{}", output.message());
        assert!(output.message().contains("qr"), "{}", output.message());
    }

    let single_subcommand =
        root.parse_args(["completion", "fish", "qr"]).unwrap_err();
    assert!(single_subcommand.is_stdout());
    assert!(single_subcommand.message().contains("complete -f -c qr"));

    let unknown_subcommand =
        root.parse_args(["completion", "fish", "nope"]).unwrap_err();
    assert!(unknown_subcommand.is_stderr());

    // Typo suggestions.
    let typo_command = root.parse_args(["qrr"]).unwrap_err();
    assert!(
        typo_command.message().contains("did you mean `qr`?"),
        "{}",
        typo_command.message()
    );

    // Runtime candidate completion.
    let command_candidates = root.complete("tool", [""]);
    assert!(
        command_candidates
            .iter()
            .any(|candidate| candidate.value == "build")
    );
    assert!(
        command_candidates
            .iter()
            .any(|candidate| candidate.value == "completion")
    );

    let mode_candidates = root.complete("tool", ["build", "--mode", "f"]);
    assert_eq!(mode_candidates.len(), 1);
    assert_eq!(mode_candidates.first().unwrap().value, "full");

    let equals_candidates = root.complete("tool", ["build", "--mode="]);
    let equals_values: Vec<&str> = equals_candidates
        .iter()
        .map(|candidate| candidate.value.as_str())
        .collect();
    assert_eq!(equals_values, ["--mode=light", "--mode=full"]);
}

#[test]
fn accumulates_multiple_decode_errors() {
    let command = Command::new("nums").parser(cli::zip(
        cli::option::<u32>("alpha", "N"),
        cli::option::<u32>("beta", "N"),
    ));
    let error = command
        .parse_args(["--alpha", "bad", "--beta", "worse"])
        .unwrap_err();
    assert!(error.is_stderr());
    assert!(error.message().contains("`--alpha`"), "{}", error.message());
    assert!(error.message().contains("`--beta`"), "{}", error.message());
}

#[test]
fn env_boolean_and_presence_semantics() {
    let command = Command::new("env-test").parser(cli::zip(
        cli::flag("ask").env_bool("INO_CLI_TEST_ASK"),
        cli::flag("no-color").env_present("INO_CLI_TEST_NO_COLOR"),
    ));

    // SAFETY: unique test-only environment variable names.
    unsafe {
        std::env::set_var("INO_CLI_TEST_ASK", "false");
    }
    // SAFETY: unique test-only environment variable names.
    unsafe {
        std::env::set_var("INO_CLI_TEST_NO_COLOR", "0");
    }
    let parsed = command.parse_args::<[&str; 0], _>([]).unwrap();
    assert_eq!(parsed, (false, true));

    // SAFETY: unique test-only environment variable names.
    unsafe {
        std::env::set_var("INO_CLI_TEST_ASK", "YES");
    }
    assert_eq!(
        command.parse_args::<[&str; 0], _>([]).unwrap(),
        (true, true)
    );

    // SAFETY: unique test-only environment variable names.
    unsafe {
        std::env::set_var("INO_CLI_TEST_ASK", "maybe");
    }
    let invalid_error =
        command.parse_args::<[&str; 0], _>([]).unwrap_err();
    assert!(invalid_error.is_stderr());
    assert!(
        invalid_error.message().contains("INO_CLI_TEST_ASK"),
        "{}",
        invalid_error.message()
    );

    // SAFETY: unique test-only environment variable names.
    unsafe {
        std::env::remove_var("INO_CLI_TEST_ASK");
    }
    // SAFETY: unique test-only environment variable names.
    unsafe {
        std::env::remove_var("INO_CLI_TEST_NO_COLOR");
    }
}

#[test]
fn pre_subcommand_errors_help_and_version_are_preserved() {
    let qr_command = Command::new("qr").parser(cli::flag('c'));
    let root = Command::new("tool").version("1.2.3").parser(cli::zip(
        cli::flag("trace").global(),
        Subcommands::new().command(qr_command),
    ));

    let bogus = root.parse_args(["--bogus", "qr", "-c"]).unwrap_err();
    assert!(bogus.is_stderr());
    assert!(bogus.message().contains("--bogus"), "{}", bogus.message());

    let duplicate = root
        .parse_args(["--trace", "--trace", "qr", "-c"])
        .unwrap_err();
    assert!(duplicate.is_stderr());
    assert!(
        duplicate
            .message()
            .contains("cannot be passed more than once"),
        "{}",
        duplicate.message()
    );

    let help = root.parse_args(["--help", "qr", "-c"]).unwrap_err();
    assert!(help.is_stdout());
    assert!(help.message().contains("Usage: tool"), "{}", help.message());

    let version = root.parse_args(["--version", "qr", "-c"]).unwrap_err();
    assert!(version.is_stdout());
    assert_eq!(version.message(), "tool 1.2.3\n");
}

#[test]
fn completion_handles_builtin_subcommand_short_flags_and_clusters() {
    let build_command = Command::new(('b', "build"))
        .parser(cli::zip(
            cli::flag('v'),
            cli::zip(
                cli::option::<Mode>(('m', "mode"), "MODE")
                    .default(Mode::Light),
                cli::positional::<String>("TARGET")
                    .complete(|prefix| {
                        ["alpha", "beta"]
                            .into_iter()
                            .filter(|item| item.starts_with(prefix))
                            .map(str::to_owned)
                            .collect::<Vec<_>>()
                    })
                    .many(),
            ),
        ))
        .map(|_| ());
    let qr_command = Command::new("qr");
    let root = Command::new("tool").completion_command().parser(cli::zip(
        cli::flag('v'),
        Subcommands::new()
            .command(build_command)
            .command(qr_command),
    ));

    let shell_candidates = root.complete("tool", ["completion", "fi"]);
    let shell_values: Vec<&str> = shell_candidates
        .iter()
        .map(|candidate| candidate.value.as_str())
        .collect();
    assert_eq!(shell_values, ["fish"]);

    let applet_candidates =
        root.complete("tool", ["completion", "fish", "q"]);
    let applet_values: Vec<&str> = applet_candidates
        .iter()
        .map(|candidate| candidate.value.as_str())
        .collect();
    assert_eq!(applet_values, ["qr"]);

    let after_root_short_flag = root.complete("tool", ["-v", "b"]);
    assert!(
        after_root_short_flag
            .iter()
            .any(|candidate| candidate.value == "build"),
        "{after_root_short_flag:?}"
    );

    let after_subcommand_short_flag =
        root.complete("tool", ["build", "-v", ""]);
    let target_values: Vec<&str> = after_subcommand_short_flag
        .iter()
        .map(|candidate| candidate.value.as_str())
        .collect();
    assert_eq!(target_values, ["alpha", "beta"]);

    let after_short_cluster = root.complete("tool", ["build", "-vm", "f"]);
    let mode_values: Vec<&str> = after_short_cluster
        .iter()
        .map(|candidate| candidate.value.as_str())
        .collect();
    assert_eq!(mode_values, ["full"]);
}

#[test]
fn strict_before_dash_dash_and_completion_index_after_dash_dash() {
    let non_strict_only = Command::new("non-strict")
        .parser(cli::positional::<String>("HEAD").before_dash_dash());
    let rejected = non_strict_only
        .parse_args(["main", "--", "extra"])
        .unwrap_err();
    assert!(rejected.is_stderr());
    assert!(
        rejected.message().contains("unexpected argument"),
        "{}",
        rejected.message()
    );

    let two_positionals = Command::new("pair").parser(cli::zip(
        cli::positional::<Mode>("FIRST"),
        cli::positional::<String>("SECOND").complete(|prefix| {
            ["alpha", "beta"]
                .into_iter()
                .filter(|item| item.starts_with(prefix))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        }),
    ));
    let completed = two_positionals.complete("pair", ["light", "--", ""]);
    let values: Vec<&str> = completed
        .iter()
        .map(|candidate| candidate.value.as_str())
        .collect();
    assert_eq!(values, ["alpha", "beta"]);
}

#[test]
fn one_of_with_branch_positionals() {
    #[derive(Debug, PartialEq)]
    enum Branch {
        Alpha(String),
        Beta(String),
    }

    let command = Command::new("branch").parser(cli::one_of([
        cli::zip(cli::flag('a'), cli::positional::<String>("A"))
            .map(|(_, value)| Branch::Alpha(value)),
        cli::zip(cli::flag('b'), cli::positional::<String>("B"))
            .map(|(_, value)| Branch::Beta(value)),
    ]));

    assert_eq!(
        command.parse_args(["-b", "hello"]).unwrap(),
        Branch::Beta("hello".to_owned())
    );
    let conflict = command.parse_args(["-a", "-b", "hello"]).unwrap_err();
    assert!(conflict.is_stderr());
    assert!(
        conflict.message().contains("cannot be used together"),
        "{}",
        conflict.message()
    );
}

#[test]
fn help_formatting_aliases_overrides_version_value_and_optional_summary() {
    let build_command =
        Command::new(('b', "build")).about("Build project");
    let root = Command::new("tool").version("1.0.0").parser(cli::zip(
        cli::zip(cli::flag('h'), cli::flag('V')),
        Subcommands::new().command(build_command),
    ));
    let help = root.parse_args(["--help"]).unwrap_err();
    let text = help.message();
    assert!(text.contains("    build, b"), "{text}");
    assert!(!text.contains("build, -b"), "{text}");
    assert!(!text.contains("-h, --help"), "{text}");
    assert!(!text.contains("-V, --version"), "{text}");
    assert!(text.contains("    --help"), "{text}");
    assert!(text.contains("    --version"), "{text}");

    let no_version =
        Command::new("no-version")
            .parser(cli::option::<String>("name", "NAME"));
    assert_eq!(no_version.parse_args(["--name", "-V"]).unwrap(), "-V");

    let optional_three = Command::new("optional-group").parser(
        cli::zip(
            cli::zip(
                cli::option::<u8>("a", "A"),
                cli::option::<u8>("b", "B"),
            ),
            cli::option::<u8>("c", "C"),
        )
        .optional(),
    );
    let optional_help = optional_three.parse_args(["--help"]).unwrap_err();
    assert!(
        optional_help
            .message()
            .lines()
            .any(|line| line == "Usage: optional-group [OPTIONS]"),
        "{}",
        optional_help.message()
    );
}

#[test]
fn unknown_subcommand_stops_cascading_errors_and_completions() {
    let avif_command =
        Command::new("avif").parser(cli::flag('q')).map(|_| ());
    let root = Command::new("i")
        .completion_command()
        .parser(Subcommands::new().command(avif_command));

    let error = root.parse_args(["aviff", "-q", "page.png"]).unwrap_err();
    assert!(error.is_stderr());
    assert_eq!(
        error.message(),
        indoc::indoc! {"
            Error: unknown command `aviff`; did you mean `avif`?

            Usage: i <COMMAND> [ARGS]...
            Try `i --help` for more information.
        "}
    );

    assert_eq!(
        root.complete("i", ["aviff", ""]),
        Vec::<cli::Candidate>::new()
    );
}
