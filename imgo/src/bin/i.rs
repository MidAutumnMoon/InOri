use std::process::ExitCode;

use imgo::automation::PlanOpts;
use imgo::automation::RunOpts;
use imgo::automation::create_plan;
use imgo::automation::plan_cli;
use imgo::automation::run_cli;
use imgo::automation::run_plan;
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
use ino_cli as cli;
use ino_cli::Command;
use rlimit::Resource;
use tracing::warn;

/// Content-aware image planning, review, and batch conversion.
#[derive(Debug)]
enum CliOpts {
    /// Phase 1: classify, encode review candidates, then stop for selection.
    Plan(PlanOpts),

    /// Phase 2: apply selected recipes, reusing reviewed representative bytes.
    Run(RunOpts),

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

#[must_use]
fn cli() -> Command<CliOpts> {
    Command::new("i")
        .about("Content-aware image planning, review, and batch conversion.")
        .version(env!("CARGO_PKG_VERSION"))
        .completion_command()
        .parser(cli::subcommands([
            Command::new("plan")
                .about(
                    "Phase 1: classify, encode review candidates, then stop \
                     for selection.",
                )
                .parser(plan_cli().map(CliOpts::Plan)),
            Command::new("run")
                .about(
                    "Phase 2: apply selected recipes, reusing reviewed \
                     representative bytes.",
                )
                .parser(run_cli().map(CliOpts::Run)),
            Command::new(('a', "avif"))
                .about("Directly encode discovered pictures to AVIF.")
                .parser(cli::fields!(CliOpts::Avif {
                    transcoder: avif_cli(),
                    shared: shared_cli(),
                })),
            Command::new(('j', "jxl"))
                .about(
                    "Directly encode discovered pictures to mathematically \
                     lossless JXL.",
                )
                .parser(cli::fields!(CliOpts::Jxl {
                    transcoder: jxl_cli(),
                    shared: shared_cli(),
                })),
            Command::new(('d', "denoise"))
                .about(
                    "Apply one `ImageMagick` denoise operation and emit PNG.",
                )
                .parser(cli::fields!(CliOpts::Denoise {
                    transcoder: denoise_cli(),
                    shared: shared_cli(),
                })),
            Command::new(('c', "clean-scan"))
                .about(
                    "Convert near-bilevel manga scans to 2-bit \
                     Floyd-Steinberg PNG. Color pages are skipped.",
                )
                .parser(cli::fields!(CliOpts::CleanScan {
                    transcoder: clean_scan_cli(),
                    shared: shared_cli(),
                })),
            Command::new(('t', "tomato"))
                .about(
                    "番茄图: scramble/descramble via a Gilbert-curve pixel \
                     permutation.",
                )
                .parser(cli::fields!(CliOpts::Tomato {
                    tomato: tomato_cli(),
                    shared: shared_cli(),
                })),
        ]))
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
        CliOpts::Plan(options) => {
            create_plan(&options)?;
            Ok(())
        }
        CliOpts::Run(options) => run_plan(&options),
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
    use imgo::transcoder::avif::Chroma;

    use super::*;

    fn parse(args: &[&str]) -> Result<CliOpts, cli::EarlyExit> {
        cli().parse_args(args.iter().copied())
    }

    #[test]
    fn parses_plan_with_default_workspace() {
        let CliOpts::Plan(options) = parse(&["plan"]).unwrap() else {
            panic!("expected the plan command");
        };
        assert_eq!(options.workspace, std::path::PathBuf::from("."));
        assert!(options.output.is_none());
        assert!(!options.force);
    }

    #[test]
    fn parses_run_plan_and_default() {
        let CliOpts::Run(explicit) = parse(&["run", "foo.json"]).unwrap()
        else {
            panic!("expected the run command");
        };
        assert_eq!(explicit.plan, std::path::PathBuf::from("foo.json"));

        let CliOpts::Run(defaulted) = parse(&["run"]).unwrap() else {
            panic!("expected the run command");
        };
        assert_eq!(
            defaulted.plan,
            std::path::PathBuf::from("imgo-plan.json")
        );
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
            Some(vec![std::path::PathBuf::from("page.png")])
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
