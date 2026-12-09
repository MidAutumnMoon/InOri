use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::path::Path;

use rootcause::bail;
use rootcause::option_ext::OptionExt as _;
use rootcause::prelude::ResultExt as _;
use serde::Deserialize;
use serde::Serialize;
use tempfile::Builder;
use tempfile::NamedTempFile;

use crate::img::ImageFormat;
use crate::transcoder::avif::Avif;
use crate::transcoder::jxl::Jxl;
use crate::transcoder::magick::CleanScan;
use crate::transcoder::magick::Denoise;
use crate::transcoder::magick::FlattenSandTone;
use crate::transcoder::operation::Meta as _;
use crate::transcoder::operation::Operation as _;
use crate::transcoder::operation::Outcome;
use crate::transcoder::tool::Tool;

/// A serializable operation in a recipe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "options",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
pub enum Step {
    Avif(Avif),
    Jxl(Jxl),
    Denoise(Denoise),
    FlattenSandTone(FlattenSandTone),
    CleanScan(CleanScan),
}

impl Step {
    #[must_use]
    pub fn id(&self) -> &'static str {
        match self {
            Self::Avif(step) => step.id(),
            Self::Jxl(step) => step.id(),
            Self::Denoise(step) => step.id(),
            Self::FlattenSandTone(step) => step.id(),
            Self::CleanScan(step) => step.id(),
        }
    }

    #[must_use]
    pub fn input_formats(&self) -> &'static [ImageFormat] {
        match self {
            Self::Avif(step) => step.input_formats(),
            Self::Jxl(step) => step.input_formats(),
            Self::Denoise(step) => step.input_formats(),
            Self::FlattenSandTone(step) => step.input_formats(),
            Self::CleanScan(step) => step.input_formats(),
        }
    }

    #[must_use]
    pub fn output_format(&self) -> ImageFormat {
        match self {
            Self::Avif(step) => step.output_format(),
            Self::Jxl(step) => step.output_format(),
            Self::Denoise(step) => step.output_format(),
            Self::FlattenSandTone(step) => step.output_format(),
            Self::CleanScan(step) => step.output_format(),
        }
    }

    #[must_use]
    pub fn default_jobs(&self) -> NonZeroU64 {
        match self {
            Self::Avif(step) => step.default_jobs(),
            Self::Jxl(step) => step.default_jobs(),
            Self::Denoise(step) => step.default_jobs(),
            Self::FlattenSandTone(step) => step.default_jobs(),
            Self::CleanScan(step) => step.default_jobs(),
        }
    }

    fn validate(&self) -> rootcause::Result<()> {
        match self {
            Self::Avif(step) => step.validate(),
            Self::Jxl(step) => step.validate(),
            Self::Denoise(step) => step.validate(),
            Self::FlattenSandTone(step) => step.validate(),
            Self::CleanScan(step) => step.validate(),
        }
    }

    fn run(
        &self,
        input: &Path,
        output: &Path,
    ) -> rootcause::Result<Outcome> {
        match self {
            Self::Avif(step) => step.run(input, output),
            Self::Jxl(step) => step.run(input, output),
            Self::Denoise(step) => step.run(input, output),
            Self::FlattenSandTone(step) => step.run(input, output),
            Self::CleanScan(step) => step.run(input, output),
        }
    }

    fn required_tools(&self, tools: &mut BTreeSet<Tool>) {
        match self {
            Self::Avif(step) => step.required_tools(tools),
            Self::Jxl(step) => step.required_tools(tools),
            Self::Denoise(step) => step.required_tools(tools),
            Self::FlattenSandTone(step) => step.required_tools(tools),
            Self::CleanScan(step) => step.required_tools(tools),
        }
    }
}

/// An ordered, format-checked sequence of preprocessing and encoding steps.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recipe {
    steps: Vec<Step>,
}

impl Recipe {
    #[must_use]
    pub fn single(step: Step) -> Self {
        Self { steps: vec![step] }
    }

    #[must_use]
    pub fn pair(first: Step, second: Step) -> Self {
        Self {
            steps: vec![first, second],
        }
    }

    #[must_use]
    pub fn first_input_formats(&self) -> Option<&'static [ImageFormat]> {
        self.steps.first().map(Step::input_formats)
    }

    pub fn required_tools(&self, tools: &mut BTreeSet<Tool>) {
        for step in &self.steps {
            step.required_tools(tools);
        }
    }

    /// Validate parameters and every format transition for a concrete input.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty recipe, invalid step parameters, or an
    /// incompatible input/output format transition.
    pub fn validate_for(
        &self,
        input_format: ImageFormat,
    ) -> rootcause::Result<ImageFormat> {
        if self.steps.is_empty() {
            bail!("recipe has no steps");
        }
        let mut format = input_format;
        for step in &self.steps {
            step.validate()
                .context_with(|| format!("invalid {} step", step.id()))?;
            if !step.input_formats().contains(&format) {
                bail!(
                    "{} does not accept {:?} input produced before it",
                    step.id(),
                    format
                );
            }
            format = step.output_format();
        }
        Ok(format)
    }

    #[must_use]
    pub fn default_jobs(&self) -> NonZeroU64 {
        self.steps
            .last()
            .map_or(NonZeroU64::MIN, Step::default_jobs)
    }

    /// Execute the complete recipe without touching the source. Intermediate
    /// products live in temporary files; only `output` receives the final
    /// encoded bytes.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid recipe, temporary-file failure, or any
    /// failed preprocessing/encoding step.
    pub fn execute(
        &self,
        input: &Path,
        input_format: ImageFormat,
        output: &Path,
    ) -> rootcause::Result<Outcome> {
        self.validate_for(input_format)?;

        let mut current: Option<NamedTempFile> = None;
        let mut last = Outcome::produced();

        for (index, step) in self.steps.iter().enumerate() {
            let is_final = index + 1 == self.steps.len();
            let input_path =
                current.as_ref().map_or(input, |temp| temp.path());
            let produced = if is_final {
                None
            } else {
                let extension =
                    step.output_format()
                        .primary_extension()
                        .context("step output format has no extension")?;
                Some(
                    Builder::new()
                        .suffix(&format!(".{extension}"))
                        .tempfile()
                        .context_with(|| {
                            format!(
                                "create intermediate output for {}",
                                step.id()
                            )
                        })?,
                )
            };
            let target =
                produced.as_ref().map_or(output, |temp| temp.path());
            match step
                .run(input_path, target)
                .context_with(|| format!("run {}", step.id()))?
            {
                Outcome::Skipped(reason) => {
                    return Ok(Outcome::Skipped(reason));
                }
                Outcome::Produced(warnings) => {
                    last = Outcome::Produced(warnings);
                }
            }
            current = produced;
        }

        Ok(last)
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "test verifies rejected recipes")]
mod tests {
    use super::*;
    use crate::transcoder::magick::Mode;

    #[test]
    fn validates_every_format_transition() {
        let valid = Recipe {
            steps: vec![
                Step::Denoise(Denoise::default()),
                Step::Avif(Avif::default()),
            ],
        };
        assert!(matches!(
            valid.validate_for(ImageFormat::JPG),
            Ok(ImageFormat::AVIF)
        ));

        let invalid = Recipe {
            steps: vec![
                Step::Avif(Avif::default()),
                Step::Jxl(Jxl::default()),
            ],
        };
        invalid.validate_for(ImageFormat::PNG).unwrap_err();
        (Recipe { steps: Vec::new() })
            .validate_for(ImageFormat::PNG)
            .unwrap_err();
    }

    #[test]
    #[expect(clippy::panic_in_result_fn, reason = "test assertions")]
    fn a_declining_step_stops_the_recipe() -> rootcause::Result<()> {
        let directory = tempfile::tempdir()?;
        let source = directory.path().join("color.png");
        let output = directory.path().join("out.jxl");
        image::RgbaImage::from_pixel(
            32,
            32,
            image::Rgba([220, 40, 80, 255]),
        )
        .save(&source)?;

        let recipe = Recipe::pair(
            Step::CleanScan(CleanScan::default()),
            Step::Jxl(Jxl::default()),
        );
        let outcome =
            recipe.execute(&source, ImageFormat::PNG, &output)?;

        assert!(matches!(outcome, Outcome::Skipped(_)));
        assert!(!output.exists());
        Ok(())
    }

    #[test]
    fn operation_owns_parameter_validation() {
        Recipe::single(Step::Avif(Avif {
            quality: 101,
            ..Avif::default()
        }))
        .validate_for(ImageFormat::PNG)
        .unwrap_err();

        Recipe::single(Step::Denoise(Denoise {
            mode: Mode::Despeckle,
            strength: Some("ignored".to_owned()),
        }))
        .validate_for(ImageFormat::PNG)
        .unwrap_err();

        Recipe::single(Step::CleanScan(CleanScan {
            black_threshold: 50,
            white_threshold: 50,
            ..CleanScan::default()
        }))
        .validate_for(ImageFormat::PNG)
        .unwrap_err();

        Recipe::single(Step::CleanScan(CleanScan {
            black_threshold: 2,
            white_threshold: 101,
            ..CleanScan::default()
        }))
        .validate_for(ImageFormat::PNG)
        .unwrap_err();
    }
}
