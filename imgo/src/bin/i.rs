use std::process::ExitCode;

use imgo::automation::RunOpts;
use imgo::automation::run as run_automation;
use imgo::automation::run_cli;
use imgo::pipeline::SharedOpts;
use imgo::pipeline::run_pipeline_pixel;
use imgo::pipeline::run_pipeline_recipe;
use imgo::pipeline::shared_cli;
use imgo::recipe::Recipe;
use imgo::recipe::Step;
use imgo::transcoder::avif::Avif;
use imgo::transcoder::avif::cli as avif_cli;
use imgo::transcoder::jxl::Jxl;
use imgo::transcoder::jxl::cli as jxl_cli;
use imgo::transcoder::magick::CleanScan;
use imgo::transcoder::magick::Denoise;
use imgo::transcoder::magick::clean_scan_cli;
use imgo::transcoder::magick::denoise_cli;
use imgo::transcoder::tomato::Tomato;
use imgo::transcoder::tomato::cli as tomato_cli;
use imgo::wipe::Opts as WipeOpts;
use imgo::wipe::cli as wipe_cli;
use imgo::wipe::run as run_wipe;
use ino_cli as cli;
use ino_cli::Command;
use ino_cli::Subcommands;
use rlimit::Resource;
use tracing::warn;

/// Content-aware image planning, review, and batch conversion.
#[derive(Debug)]
enum CliOpts {
    /// Classify and run selected recipes (or execute/resume an existing plan).
    Run(RunOpts),

    /// Recursively remove completed `.backup/` directories.
    Wipe(WipeOpts),

    /// Directly encode discovered pictures to AVIF.
    Avif {
        transcoder: Avif,
        shared: SharedOpts,
    },

    /// Directly encode discovered pictures to mathematically lossless JXL.
    Jxl { transcoder: Jxl, shared: SharedOpts },

    /// Apply one `ImageMagick` denoise operation and emit PNG.
    Denoise {
        transcoder: Denoise,
        shared: SharedOpts,
    },

    /// Convert near-bilevel manga scans to 2-bit Floyd-Steinberg PNG.
    /// Color pages are skipped.
    CleanScan {
        transcoder: CleanScan,
        shared: SharedOpts,
    },

    /// 番茄图: scramble/descramble via a Gilbert-curve pixel permutation.
    Tomato { tomato: Tomato, shared: SharedOpts },
}

fn cli() -> Command<CliOpts> {
    let run = Command::new(('r', "run"))
        .about(
            "Classify and run selected recipes, or execute/resume an \
             existing plan.",
        )
        .parser(run_cli().map(CliOpts::Run));
    let wipe = Command::new("wipe")
        .about(
            "Recursively remove completed `.backup/` directories (skips \
             pending plans).",
        )
        .parser(wipe_cli().map(CliOpts::Wipe));
    let avif = Command::new(('a', "avif"))
        .about("Directly encode discovered pictures to AVIF.")
        .parser(cli::fields!(CliOpts::Avif {
            transcoder: avif_cli(),
            shared: shared_cli(),
        }));
    let jxl = Command::new(('j', "jxl"))
        .about(
            "Directly encode discovered pictures to mathematically \
             lossless JXL.",
        )
        .parser(cli::fields!(CliOpts::Jxl {
            transcoder: jxl_cli(),
            shared: shared_cli(),
        }));
    let denoise = Command::new(('d', "denoise"))
        .about("Apply one `ImageMagick` denoise operation and emit PNG.")
        .parser(cli::fields!(CliOpts::Denoise {
            transcoder: denoise_cli(),
            shared: shared_cli(),
        }));
    let clean_scan = Command::new(('c', "clean-scan"))
        .about(
            "Convert near-bilevel manga scans to 2-bit Floyd-Steinberg \
             PNG. Color pages are skipped.",
        )
        .parser(cli::fields!(CliOpts::CleanScan {
            transcoder: clean_scan_cli(),
            shared: shared_cli(),
        }));
    let tomato = Command::new(('t', "tomato"))
        .about(
            "番茄图: scramble/descramble via a Gilbert-curve pixel \
             permutation.",
        )
        .parser(cli::fields!(CliOpts::Tomato {
            tomato: tomato_cli(),
            shared: shared_cli(),
        }));

    Command::new("i")
        .about(
            "Content-aware image planning, review, and batch conversion.",
        )
        .version(env!("CARGO_PKG_VERSION"))
        .completion_command()
        .parser(
            Subcommands::new()
                .group("Automation", [run, wipe])
                .group("Manual", [avif, jxl, denoise, clean_scan])
                .group("Utility", [tomato]),
        )
}

fn main() -> ExitCode {
    let _log_guard = ino_tracing::init_tracing_subscriber();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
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

fn run() -> eros::Result<()> {
    let options = cli().parse_or_exit();

    match Resource::NOFILE.get() {
        Ok((_, hard)) => {
            if let Err(error) = Resource::NOFILE.set(hard, hard) {
                warn!(%error, "Failed to raise the open-file limit");
            }
        }
        Err(error) => warn!(%error, "Failed to query the open-file limit"),
    }

    match options {
        CliOpts::Run(options) => run_automation(&options),
        CliOpts::Wipe(options) => {
            run_wipe(&options)?;
            Ok(())
        }
        CliOpts::Avif { transcoder, shared } => {
            run_pipeline_recipe(
                &shared,
                Recipe::single(Step::Avif(transcoder)),
            )?;
            Ok(())
        }
        CliOpts::Jxl { transcoder, shared } => {
            run_pipeline_recipe(
                &shared,
                Recipe::single(Step::Jxl(transcoder)),
            )?;
            Ok(())
        }
        CliOpts::Denoise { transcoder, shared } => {
            run_pipeline_recipe(
                &shared,
                Recipe::single(Step::Denoise(transcoder)),
            )?;
            Ok(())
        }
        CliOpts::CleanScan { transcoder, shared } => {
            run_pipeline_recipe(
                &shared,
                Recipe::single(Step::CleanScan(transcoder)),
            )?;
            Ok(())
        }
        CliOpts::Tomato { tomato, shared } => {
            run_pipeline_pixel(&shared, &tomato)?;
            Ok(())
        }
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, clippy::panic, reason = "test assertions")]
mod tests {
    use std::path::PathBuf;

    use imgo::automation::RunMode;
    use imgo::transcoder::avif::Chroma;

    use super::*;

    fn parse(args: &[&str]) -> Result<CliOpts, cli::EarlyExit> {
        cli().parse_args(args.iter().copied())
    }

    #[test]
    fn parses_run_and_wipe() {
        let CliOpts::Run(defaulted) = parse(&["run"]).unwrap() else {
            panic!("expected the run command");
        };
        assert_eq!(defaulted.target, PathBuf::from("."));
        assert_eq!(defaulted.mode, RunMode::Execute { no_backup: false });

        let CliOpts::Run(planned) =
            parse(&["r", "-p", "--force", "book"]).unwrap()
        else {
            panic!("expected the run command");
        };
        assert_eq!(planned.target, PathBuf::from("book"));
        assert_eq!(planned.mode, RunMode::Plan { force: true });

        let CliOpts::Run(no_backup) = parse(&["run", "-N"]).unwrap() else {
            panic!("expected the run command");
        };
        assert_eq!(no_backup.mode, RunMode::Execute { no_backup: true });

        for invalid in [&["run", "-p", "-N"][..], &["run", "--force"][..]] {
            assert!(
                parse(invalid).is_err_and(|early| early.is_stderr()),
                "{invalid:?}"
            );
        }

        let CliOpts::Wipe(wipe) =
            parse(&["wipe", "-n", "-R", "--all", "dir1"]).unwrap()
        else {
            panic!("expected the wipe command");
        };
        assert!(wipe.dry_run);
        assert!(wipe.no_recursive);
        assert!(wipe.all);
        assert_eq!(wipe.targets, vec![PathBuf::from("dir1")]);
    }

    #[test]
    fn parses_transcoder_options() {
        let CliOpts::Avif { transcoder, shared } =
            parse(&["avif", "-q", "70", "--chroma", "420", "page.png"])
                .unwrap()
        else {
            panic!("expected the avif command");
        };
        assert_eq!(transcoder.quality, 70);
        assert_eq!(transcoder.chroma, Chroma::Yuv420);
        assert_eq!(
            shared.manual_selection,
            Some(vec![PathBuf::from("page.png")])
        );

        let CliOpts::Jxl {
            transcoder: jxl_transcoder,
            ..
        } = parse(&["jxl", "--no-optimize"]).unwrap()
        else {
            panic!("expected the jxl command");
        };
        assert!(!jxl_transcoder.optimize);
    }

    #[test]
    fn manual_selection_is_optional() {
        let CliOpts::Denoise { shared, .. } = parse(&["denoise"]).unwrap()
        else {
            panic!("expected the denoise command");
        };
        assert!(shared.manual_selection.is_none());
    }

    #[test]
    fn parses_command_short_aliases() {
        let CliOpts::CleanScan { transcoder, .. } = parse(&["c"]).unwrap()
        else {
            panic!("expected the clean-scan command");
        };
        assert_eq!(transcoder.black_threshold, 2);
        assert_eq!(transcoder.white_threshold, 98);

        let CliOpts::CleanScan {
            transcoder: custom, ..
        } = parse(&[
            "clean-scan",
            "--black-threshold",
            "0",
            "--white-threshold",
            "96",
        ])
        .unwrap()
        else {
            panic!("expected the clean-scan command");
        };
        assert_eq!(custom.black_threshold, 0);
        assert_eq!(custom.white_threshold, 96);

        assert!(
            parse(&["clean-scan", "--threshold", "55"])
                .is_err_and(|early| early.is_stderr())
        );
        assert!(
            parse(&["clean-scan", "--no-sharpen"])
                .is_err_and(|early| early.is_stderr())
        );
    }

    #[test]
    fn emits_completion_scripts() {
        for shell in ["bash", "zsh", "fish", "elvish"] {
            let out = parse(&["completion", shell]).unwrap_err();
            assert!(out.is_stdout(), "{shell}: {}", out.message());
            assert!(
                out.message().contains('i'),
                "{shell}: {}",
                out.message()
            );
        }

        let sub = parse(&["completion", "fish", "avif"]).unwrap_err();
        assert!(sub.is_stdout(), "{}", sub.message());
        assert!(sub.message().contains("avif"), "{}", sub.message());
    }

    #[test]
    fn completes_shared_paths_for_transcoder_subcommands() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fs_err::create_dir_all(root.join("nested")).unwrap();
        fs_err::write(root.join("page.png"), b"png").unwrap();
        let root_prefix = format!("{}/", root.display());
        let file_prefix = format!("{root_prefix}pa");
        let directory_prefix = format!("{root_prefix}ne");
        let page_path = format!("{root_prefix}page.png");
        let nested_path = format!("{root_prefix}nested/");

        for subcommand in ["avif", "jxl"] {
            let file_candidates =
                cli().complete("i", [subcommand, file_prefix.as_str()]);
            assert_eq!(
                file_candidates
                    .iter()
                    .map(|candidate| candidate.value.as_str())
                    .collect::<Vec<_>>(),
                vec![page_path.as_str()]
            );

            let directory_candidates = cli()
                .complete("i", [subcommand, directory_prefix.as_str()]);
            assert_eq!(
                directory_candidates
                    .iter()
                    .map(|candidate| candidate.value.as_str())
                    .collect::<Vec<_>>(),
                vec![nested_path.as_str()]
            );

            let workspace_candidates = cli().complete(
                "i",
                [subcommand, "-W", directory_prefix.as_str()],
            );
            assert_eq!(
                workspace_candidates
                    .iter()
                    .map(|candidate| candidate.value.as_str())
                    .collect::<Vec<_>>(),
                vec![nested_path.as_str()]
            );

            let workspace_file_candidates = cli()
                .complete("i", [subcommand, "-W", file_prefix.as_str()]);
            assert_eq!(
                workspace_file_candidates,
                Vec::<cli::Candidate>::new()
            );
        }
    }

    #[test]
    fn rejects_unknown_flags_and_shells() {
        assert!(
            parse(&["avif", "--nope"])
                .is_err_and(|early| early.is_stderr())
        );
        assert!(
            parse(&["completion", "tcsh"])
                .is_err_and(|early| early.is_stderr())
        );
        assert!(parse(&[]).is_err_and(|early| early.is_stderr()));
    }
}
