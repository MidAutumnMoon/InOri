use std::process::Command;

use rootcause::bail;
use rootcause::prelude::ResultExt as _;

/// External programs used by recipe steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tool {
    AvifEnc,
    Cjxl,
    Magick,
}

impl Tool {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::AvifEnc => "avifenc",
            Self::Cjxl => "cjxl",
            Self::Magick => "magick",
        }
    }

    #[must_use]
    pub fn command(self) -> Command {
        let program = match self {
            Self::AvifEnc => {
                std::option_env!("CFG_AVIFENC_PATH").unwrap_or("avifenc")
            }
            Self::Cjxl => {
                std::option_env!("CFG_CJXL_PATH").unwrap_or("cjxl")
            }
            Self::Magick => {
                std::option_env!("CFG_MAGICK_PATH").unwrap_or("magick")
            }
        };
        Command::new(program)
    }

    /// Proves that the configured executable can be spawned before a batch
    /// mutates any source files.
    ///
    /// # Errors
    ///
    /// Returns an error when the executable cannot be spawned or its version
    /// probe exits unsuccessfully.
    pub fn verify(self) -> rootcause::Result<()> {
        let mut command = self.command();
        command.arg(match self {
            Self::Magick => "-version",
            Self::AvifEnc | Self::Cjxl => "--version",
        });
        let output = command
            .output()
            .context_with(|| format!("spawn {}", self.name()))?;
        if !output.status.success() {
            bail!(
                "{} failed its version probe (exit {:?}):\n{}",
                self.name(),
                output.status.code(),
                String::from_utf8_lossy(&output.stderr),
            );
        }
        Ok(())
    }
}
