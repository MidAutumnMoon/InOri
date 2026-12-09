use std::path::Path;
use std::process::Command;

use rootcause::bail;
use rootcause::prelude::ResultExt as _;

pub fn run_command(
    operation: &str,
    input: &Path,
    command: &mut Command,
) -> rootcause::Result<()> {
    let output = command
        .output()
        .context_with(|| format!("spawn {operation}"))?;
    if !output.status.success() {
        bail!(
            "{operation} failed for {} (exit {:?}):\nstdout: {}\nstderr: {}",
            input.display(),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
    Ok(())
}
