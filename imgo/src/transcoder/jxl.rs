use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::path::Path;

use bpaf::Parser;
use bpaf::construct;
use bpaf::long;
use rootcause::prelude::ResultExt as _;
use serde::Deserialize;
use serde::Serialize;

use crate::img::ImageFormat;
use crate::transcoder::command::run_command;
use crate::transcoder::operation::Meta;
use crate::transcoder::operation::Operation;
use crate::transcoder::operation::Outcome;
use crate::transcoder::tool::Tool;

/// Mathematically lossless JPEG XL encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
#[derive(Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Jxl {
    /// Try two lossless modular strategies and retain the smaller output. This
    /// costs an extra encode but avoids content-specific expert settings
    /// making some bilevel pages larger.
    pub optimize: bool,
}

/// CLI parser for [`Jxl`]. `--no-optimize` inverts the default.
#[must_use]
pub fn cli() -> impl Parser<Jxl> {
    let no_optimize = long("no-optimize").switch().help(
        "Skip the second expert lossless strategy and use effort 9 only",
    );
    let optimize = no_optimize.map(|no_optimize| !no_optimize);
    construct!(Jxl { optimize })
}

impl Default for Jxl {
    fn default() -> Self {
        Self { optimize: true }
    }
}

impl Meta for Jxl {
    fn id(&self) -> &'static str {
        "cjxl"
    }

    fn input_formats(&self) -> &'static [ImageFormat] {
        &[ImageFormat::PNG, ImageFormat::JPG, ImageFormat::GIF]
    }

    fn output_format(&self) -> ImageFormat {
        ImageFormat::JXL
    }

    fn default_jobs(&self) -> NonZeroU64 {
        // SAFETY: It's literally 2.
        unsafe { NonZeroU64::new_unchecked(2) }
    }
}

impl Operation for Jxl {
    fn run(
        &self,
        input: &Path,
        output: &Path,
    ) -> rootcause::Result<Outcome> {
        let directory =
            tempfile::tempdir().context("create JXL work directory")?;
        let standard_path = directory.path().join("standard.jxl");
        encode_standard(input, &standard_path)?;

        let selected = if self.optimize {
            let expert_path = directory.path().join("expert.jxl");
            encode_expert(input, &expert_path)?;
            let standard_len = std::fs::metadata(&standard_path)
                .context("read standard JXL output metadata")?
                .len();
            let expert_len = std::fs::metadata(&expert_path)
                .context("read expert JXL output metadata")?
                .len();
            if expert_len < standard_len {
                expert_path
            } else {
                standard_path
            }
        } else {
            standard_path
        };

        std::fs::copy(&selected, output).context_with(|| {
            format!("copy selected JXL output to {}", output.display())
        })?;
        Ok(Outcome::produced())
    }

    fn required_tools(&self, tools: &mut BTreeSet<Tool>) {
        tools.insert(Tool::Cjxl);
    }
}

fn encode_standard(input: &Path, output: &Path) -> rootcause::Result<()> {
    let mut command = Tool::Cjxl.command();
    command.args(["--distance", "0"]);
    command.args(["--effort", "9"]);
    command.args(["--num_threads", "-1"]);
    command.args([input, output]);
    run_command("cjxl lossless", input, &mut command)
}

fn encode_expert(input: &Path, output: &Path) -> rootcause::Result<()> {
    let mut command = Tool::Cjxl.command();
    command.arg("--allow_expert_options");
    command.args(["--effort", "8"]);
    command.args(["--modular", "1"]);
    command.args(["--patches", "1"]);
    command.args(["--lossless_jpeg", "1"]);
    command.args(["--distance", "0"]);
    // command.args(["--iterations", "100"]);
    // command.args(["--modular_nb_prev_channels", "6"]);
    command.args(["--modular_group_size", "2"]);
    // command.args(["--modular_predictor", "15"]);
    command.args(["--num_threads", "-1"]);
    command.args([input, output]);
    run_command("cjxl expert lossless", input, &mut command)
}
