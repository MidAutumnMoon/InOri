use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::ExitCode;

use eros::Context as _;
use ino_cli as cli;
use tracing::debug;

const NAME: &str = "qr";
const SUMMARY: &str =
    "Generate a QR code from stdin or the clipboard and open it";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Clipboard,
    Stdin,
}

pub fn cmd() -> cli::Command<Source> {
    cli::Command::new(NAME).about(SUMMARY).parser(cli::one_of([
        cli::flag(('c', "clipboard"))
            .required(Source::Clipboard)
            .help("Use the content of the clipboard as the QR code"),
        cli::flag(('s', "stdin"))
            .required(Source::Stdin)
            .help("Read standard input as the QR code"),
    ]))
}

pub fn run(source: Source) -> eros::Result<ExitCode> {
    debug!("read data for QR code");
    let data = match source {
        Source::Clipboard => read_clipboard()?,
        Source::Stdin => read_stdin()?,
    };
    debug!(?data);

    debug!("generate QR code image");
    let svg = render_svg(&data)?;

    debug!("saving QR code to tempfile");
    let svg_path = write_tempfile(&svg)?;
    debug!(?svg_path);

    debug!("showing generated QR code");
    open_viewer(&svg_path)?;

    eprintln!("QR code opened: {}", svg_path.display());
    Ok(ExitCode::SUCCESS)
}

/// Reads the clipboard via `wl-paste`, so this works only under Wayland.
fn read_clipboard() -> eros::Result<String> {
    debug!("data source is clipboard");
    let output = Command::new("wl-paste")
        .arg("--no-newline")
        .output()
        .context("Unable to execute wl-paste")?;
    eros::ensure!(
        output.status.success(),
        "wl-paste exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)
        .context("Clipboard content is not valid UTF-8")?)
}

fn read_stdin() -> eros::Result<String> {
    use std::io::read_to_string;
    use std::io::stdin;
    debug!("data source is stdin");
    // Blocks until EOF, so the user can type a message and press Ctrl-D.
    Ok(read_to_string(stdin().lock())
        .context("Unable to read from stdin")?)
}

fn render_svg(data: &str) -> eros::Result<String> {
    use qrcode::QrCode;
    use qrcode::render::svg;
    let code =
        QrCode::new(data).context("Unable to encode the QR code")?;
    Ok(code
        .render()
        .min_dimensions(128, 128)
        .dark_color(svg::Color("#000000"))
        .light_color(svg::Color("#ffffff"))
        .build())
}

/// Temp files are intentionally left behind. `UUIDv7` names avoid
/// collisions and sort nicely.
fn write_tempfile(svg: &str) -> eros::Result<PathBuf> {
    let filename = format!("{NAME}:{}.svg", uuid::Uuid::now_v7());
    let path = std::env::temp_dir().join(filename);
    fs_err::write(&path, svg)?;
    Ok(path)
}

fn open_viewer(svg_path: &Path) -> eros::Result<()> {
    let status = Command::new("xdg-open")
        .arg(svg_path)
        .status()
        .context("Unable to execute xdg-open")?;
    eros::ensure!(status.success(), "xdg-open exited with {status}");
    Ok(())
}

#[cfg(test)]
mod test {
    use std::assert_matches;

    use super::*;

    fn parse(items: &[&str]) -> Result<Source, cli::EarlyExit> {
        cmd().parse_args(items.iter().copied())
    }

    #[test]
    fn exactly_one_source_is_required() {
        assert_matches!(parse(&["--clipboard"]), Ok(Source::Clipboard));
        assert_matches!(parse(&["-s"]), Ok(Source::Stdin));
        assert!(parse(&[]).is_err_and(|early| early.is_stderr()));
        assert!(
            parse(&["-c", "-s"]).is_err_and(|early| early.is_stderr())
        );
    }
}
