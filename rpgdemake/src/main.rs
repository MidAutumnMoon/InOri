use std::path::Path;
use std::path::PathBuf;

use anyhow::Context as _;
use hex::FromHex as _;
use ino_cli as cli;
use ino_cli::Choice;
use ino_cli::Command;
use tracing::debug;

const RPG_HEADER_LEN: usize = 16;
const KEY_LEN: usize = 16;

#[rustfmt::skip]
const RPG_HEADER: [u8; RPG_HEADER_LEN] = [
    0x52, 0x50, 0x47, 0x4d, 0x56, // "RPGMV", SIGNATURE in rpg_core.js
    0x00, 0x00, 0x00, // padding
    0x00, 0x03, 0x01, // version -- VER in rpg_core.js
    0x00, 0x00, 0x00, 0x00, 0x00, // padding
];

/// First 16 bytes of every valid PNG file:
/// 8-byte PNG signature + 4-byte IHDR chunk length (13) + "IHDR".
#[rustfmt::skip]
const PNG_HEADER: [u8; KEY_LEN] = [
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
    0x00, 0x00, 0x00, 0x0D, // IHDR chunk length (always 13)
    0x49, 0x48, 0x44, 0x52, // "IHDR"
];

/// Asset restoration mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Restore PNG images only, without needing the encryption key.
    Png,
    /// Restore all assets using the encryption key from System.json.
    All,
}

impl Choice for Mode {
    const VARIANTS: &'static [(&'static str, Self)] =
        &[("png", Self::Png), ("all", Self::All)];
}

/// A simple CLI tool for batch restoring RPG Maker MV/MZ assets.
#[derive(Debug)]
struct CliOpts {
    /// Asset restoration mode.
    mode: Mode,

    /// Directories to scan for encrypted assets.
    game_dirs: Vec<PathBuf>,
}

fn main() -> anyhow::Result<()> {
    let _log_guard = ino_tracing::init_tracing_subscriber();

    let mut options = Command::new("rpgdemake")
        .about("A simple CLI tool for batch restoring RPG Maker MV/MZ assets")
        .version(env!("CARGO_PKG_VERSION"))
        .completion_command()
        .parser(cli::fields!(CliOpts {
            mode: cli::option::<Mode>("mode", "MODE")
                .help("Restore mode: `png` restores PNG headers only, `all` decrypts all assets using the key")
                .default(Mode::Png),
            game_dirs: cli::positional::<PathBuf>("GAME_DIR")
                .many()
                .help("Directories to scan for encrypted assets (defaults to current directory)"),
        }))
        .parse_or_exit();

    if options.game_dirs.is_empty() {
        options.game_dirs.push(PathBuf::from("."));
    }

    debug!(?options);

    for game_dir in &options.game_dirs {
        anyhow::ensure!(
            game_dir.is_dir(),
            "{} is not a directory",
            game_dir.display()
        );

        let assets = walkdir::WalkDir::new(game_dir)
            .into_iter()
            .filter_map(Result::ok)
            .filter(|entry| !entry.file_type().is_dir())
            .filter_map(|entry| {
                let source = entry.into_path();
                let target_ext =
                    restored_extension(source.extension()?.to_str()?)?;
                if options.mode == Mode::Png && target_ext != "png" {
                    return None;
                }
                let target = source.with_extension(target_ext);
                Some((source, target))
            })
            .collect::<Vec<_>>();

        debug!(?assets, "found encrypted assets");

        match options.mode {
            Mode::Png => process_assets(&assets, restore_png)?,
            Mode::All => {
                let key = read_key(game_dir).with_context(|| {
                    format!(
                        "failed to read key for {}",
                        game_dir.display()
                    )
                })?;
                process_assets(&assets, |source, target| {
                    decrypt_with_key(source, target, &key)
                })?;
            }
        }
    }

    Ok(())
}

/// MV uses `.rpgmvp`/`.rpgmvo`/`.rpgmvm`,
/// MZ uses `.png_`/`.ogg_`/`.m4a_`.
#[inline]
fn restored_extension(encrypted_ext: &str) -> Option<&'static str> {
    match encrypted_ext {
        "rpgmvp" | "png_" => Some("png"),
        "rpgmvo" | "ogg_" => Some("ogg"),
        "rpgmvm" | "m4a_" => Some("m4a"),
        _ => None,
    }
}

fn read_key(game_dir: &Path) -> anyhow::Result<[u8; KEY_LEN]> {
    let system_json_path = ["www/data/System.json", "data/System.json"]
        .into_iter()
        .map(|path| game_dir.join(path))
        .find(|path| path.is_file())
        .context("System.json not found in game directory")?;
    debug!(?system_json_path, "read encryption key from System.json");

    let json = fs_err::read_to_string(system_json_path)?;
    let fields: serde_json::Value = serde_json::from_str(&json).context(
        "Unable to parse JSON, maybe the System.json itself \
         is encrypted or contains BOM?",
    )?;
    let raw_key = fields
        .get("encryptionKey")
        .and_then(serde_json::Value::as_str)
        .context(
            "System.json does not contain encryption key, \
             maybe assets are not encrypted?",
        )?;

    <[u8; KEY_LEN]>::from_hex(raw_key).with_context(|| {
        format!("\"{raw_key}\" is not a valid encryption key")
    })
}

/// Read an encrypted asset, validate and strip its RPG Maker header.
fn read_body(source: &Path) -> anyhow::Result<Vec<u8>> {
    let mut body = fs_err::read(source)?;

    anyhow::ensure!(
        body.len() >= RPG_HEADER_LEN + KEY_LEN,
        "Insufficient data to decode"
    );
    anyhow::ensure!(
        body.starts_with(&RPG_HEADER),
        "RPG Maker header mismatch"
    );

    body.drain(..RPG_HEADER_LEN);
    Ok(body)
}

fn restore_png(source: &Path, target: &Path) -> anyhow::Result<()> {
    let mut body = read_body(source)?;
    for (body_byte, header_byte) in body.iter_mut().zip(&PNG_HEADER) {
        *body_byte = *header_byte;
    }

    fs_err::write(target, body)?;
    Ok(())
}

fn decrypt_with_key(
    source: &Path,
    target: &Path,
    key: &[u8; KEY_LEN],
) -> anyhow::Result<()> {
    let mut body = read_body(source)?;
    for (body_byte, key_byte) in body.iter_mut().zip(key) {
        *body_byte ^= key_byte;
    }

    fs_err::write(target, body)?;
    Ok(())
}

fn process_assets(
    assets: &[(PathBuf, PathBuf)],
    operation: impl Fn(&Path, &Path) -> anyhow::Result<()> + Sync,
) -> anyhow::Result<()> {
    use anstyle::AnsiColor;
    use anstyle::Style;
    use indicatif::ProgressBar;
    use indicatif::ProgressStyle;
    use rayon::prelude::*;

    const ERROR_STYLE: Style = AnsiColor::Red.on_default();

    let progress = ProgressBar::new(assets.len() as u64);
    
    progress.set_style(
        ProgressStyle::with_template(
            "{spinner:.blue} {pos}/{len} [{wide_bar:.cyan/blue}] {msg}",
        )
        .context("invalid progress template")?
        .progress_chars("█▓░"),
    );

    let report_error = |source: &Path, error: &anyhow::Error| {
        progress.suspend(|| {
            anstream::eprintln!(
                "{ERROR_STYLE}(err) {}: {error:#}{ERROR_STYLE:#}",
                source.display()
            );
        });
    };

    let failed = assets
        .par_iter()
        .filter(|(source, target)| {
            let result = operation(source, target);
            progress.inc(1);
            if let Err(error) = result {
                report_error(source, &error);
                true
            } else {
                progress.set_message(target.display().to_string());
                false
            }
        })
        .count();

    if failed > 0 {
        progress.finish_and_clear();
        anyhow::bail!(
            "{failed} of {} file(s) failed to restore",
            assets.len()
        );
    }

    progress.finish_with_message("done");
    Ok(())
}
