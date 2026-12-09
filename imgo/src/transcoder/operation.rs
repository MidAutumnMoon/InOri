use std::collections::BTreeSet;
use std::num::NonZeroU64;
use std::path::Path;

use image::RgbaImage;

use crate::img::ImageFormat;
use crate::transcoder::tool::Tool;

/// Metadata shared by transcoders and in-process pixel operations.
pub trait Meta: Send + Sync {
    fn id(&self) -> &'static str;
    fn input_formats(&self) -> &'static [ImageFormat];
    fn output_format(&self) -> ImageFormat;
    fn default_jobs(&self) -> NonZeroU64;
}

/// What running one operation did with its output path.
#[derive(Debug)]
pub enum Outcome {
    /// `output` holds the produced bytes; the messages are operator warnings.
    Produced(Vec<String>),
    /// The operation skipped this input: `output` is untouched and must not
    /// be committed.
    Skipped(String),
}

impl Outcome {
    #[must_use]
    pub const fn produced() -> Self {
        Self::Produced(Vec::new())
    }
}

/// One recipe operation. Implementations own parameter policy and process
/// execution, so an operation may try several equivalent encodings and retain
/// the smallest.
pub trait Operation: Meta {
    /// Validate operation-specific parameters without executing it.
    ///
    /// # Errors
    ///
    /// Returns an error when the configuration contains an invalid or ignored
    /// parameter combination.
    fn validate(&self) -> rootcause::Result<()> {
        Ok(())
    }

    /// Execute the operation into `output`.
    ///
    /// # Errors
    ///
    /// Returns an error when parameters are invalid, process execution fails,
    /// or the output cannot be materialized.
    fn run(
        &self,
        input: &Path,
        output: &Path,
    ) -> rootcause::Result<Outcome>;

    fn required_tools(&self, tools: &mut BTreeSet<Tool>);
}

/// In-process pixel transcoders. The orchestrator decodes and encodes; the
/// implementation only mutates pixels.
pub trait Pixel: Meta {
    /// Mutate decoded pixels in place.
    ///
    /// # Errors
    ///
    /// Returns an error when parameters or image dimensions are invalid.
    fn transform(&self, img: &mut RgbaImage) -> rootcause::Result<()>;
}
