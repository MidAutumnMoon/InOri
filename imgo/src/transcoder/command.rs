use std::path::Path;
use std::process::Command;

use anyhow::Context as _;

pub fn run_command(
    operation: &str,
    input: &Path,
    command: &mut Command,
) -> anyhow::Result<()> {
    let output = command
        .output()
        .with_context(|| format!("spawn {operation}"))?;
    anyhow::ensure!(
        output.status.success(),
        "{operation} failed for {} (exit {:?}):\nstdout: {}\nstderr: {}",
        input.display(),
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(())
}
