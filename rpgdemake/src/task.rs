use anyhow::Context as _;
use indicatif::ProgressBar;
use indicatif::ProgressStyle;

use crate::lore::DecryptAction;
use crate::lore::ENCRYPTED_PART_LEN;
use crate::lore::EncryptedAsset;
use crate::lore::PNG_HEADER;
use crate::lore::RPG_HEADER;
use crate::lore::RPG_HEADER_LEN;

/// Decrypt a single RPG Maker encrypted file.
///
/// - `DecryptAction::Light`: stamps the known PNG header over the
///   encrypted bytes. Only valid for PNG assets.
/// - `DecryptAction::Full`: XORs the first 16 bytes after the RPG
///   header with the key. Valid for all asset kinds.
#[tracing::instrument(skip_all)]
pub fn decrypt(
    asset: &EncryptedAsset,
    method: &DecryptAction,
) -> anyhow::Result<()> {
    if matches!(method, DecryptAction::Light) && !asset.is_png() {
        anyhow::bail!(
            "light mode only supports PNG, got {:?}",
            asset.kind()
        );
    }

    let mut content = fs_err::read(asset.path())?;

    anyhow::ensure!(
        content.len() >= RPG_HEADER_LEN + ENCRYPTED_PART_LEN,
        "Insufficient data to decode"
    );
    anyhow::ensure!(
        content
            .get(..RPG_HEADER_LEN)
            .is_some_and(|header| header == RPG_HEADER),
        "RPG Maker header mismatch"
    );

    // Strip RPG header; the rest is the original file content
    // with its first 16 bytes XOR'd by the key.
    content.drain(..RPG_HEADER_LEN);

    match method {
        DecryptAction::Full(key) => {
            for (byte, cell) in key.value.iter().zip(content.iter_mut()) {
                *cell ^= byte;
            }
        }
        DecryptAction::Light => {
            // Stamp the known PNG header over the XOR'd bytes
            #[expect(
                clippy::expect_used,
                reason = "length was already validated"
            )]
            content
                .get_mut(..ENCRYPTED_PART_LEN)
                .expect("length validated above")
                .copy_from_slice(&PNG_HEADER);
        }
    }

    let target = asset.decrypted_path();

    fs_err::write(&target, content)?;

    Ok(())
}

/// Run decryption over all assets in parallel.
#[tracing::instrument(skip_all)]
pub fn run(
    assets: &[EncryptedAsset],
    method: &DecryptAction,
) -> anyhow::Result<()> {
    use anstyle::AnsiColor;
    use anstyle::Style;
    use rayon::prelude::*;

    const ERROR_STYLE: Style = AnsiColor::Red.on_default();

    let pb = ProgressBar::new(assets.len() as u64);
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.blue} {pos}/{len} [{wide_bar:.cyan/blue}] {msg}",
        )
        .context("invalid progress template")?
        .progress_chars("█▓░"),
    );

    let failed = assets
        .par_iter()
        .filter(|asset| {
            let result = decrypt(asset, method);
            pb.inc(1);
            match result {
                Ok(()) => {
                    pb.set_message(
                        asset.decrypted_path().display().to_string(),
                    );
                    false
                }
                Err(err) => {
                    pb.suspend(|| {
                        anstream::eprintln!(
                            "{ERROR_STYLE}(err) {}: {err:#}{ERROR_STYLE:#}",
                            asset.path().display()
                        );
                    });
                    true
                }
            }
        })
        .count();

    if failed == 0 {
        pb.finish_with_message("done");
        Ok(())
    } else {
        pb.finish_and_clear();
        anyhow::bail!(
            "{failed} of {} file(s) failed to decrypt",
            assets.len()
        )
    }
}
