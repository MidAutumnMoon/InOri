use anyhow::Context as _;
use tracing::debug;

use crate::lore::ENCRYPTED_PART_LEN;

/// Length of encryption key.
/// Since the encryption method is a naive XOR,
/// the key length should equal to the length of the encrypted part.
pub const KEY_LEN: usize = ENCRYPTED_PART_LEN;

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// The per-project key used to encrypt assets.
#[derive(Debug, Clone)]
pub struct Key {
    pub value: [u8; KEY_LEN],
}

impl Key {
    /// Decode a hex-encoded encryption key string.
    fn from_hex(raw_key: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            raw_key.len() == 2 * KEY_LEN,
            "\"{raw_key}\" is not a valid encryption key. \
             Maybe it's fake, obfuscated or broken."
        );

        let (chunks, _) = raw_key.as_bytes().as_chunks::<2>();
        let mut value = [0_u8; KEY_LEN];
        for (out, &[high, low]) in value.iter_mut().zip(chunks) {
            let (Some(high), Some(low)) =
                (hex_nibble(high), hex_nibble(low))
            else {
                anyhow::bail!(
                    "\"{raw_key}\" is not a valid encryption key. \
                     It contains non-hex characters."
                );
            };
            *out = (high << 4) | low;
        }

        Ok(Self { value })
    }

    #[tracing::instrument(skip_all)]
    pub fn parse_json(json: &str) -> anyhow::Result<Option<Self>> {
        use serde_json::Value;

        debug!("try find encryption key in JSON");

        let fields: Value = serde_json::from_str(json).context(
            "Unable to parse JSON, maybe the System.json itself \
             is encrypted or contains BOM?",
        )?;

        let Some(Value::String(key)) = fields.get("encryptionKey") else {
            return Ok(None);
        };

        debug!(key, "found key");

        Ok(Some(Self::from_hex(key)?))
    }
}

#[cfg(test)]
#[expect(clippy::unwrap_used, reason = "Tests")]
mod tests {

    use super::*;
    const JSON: &str = include_str!("../tests/fixture/System.json");
    const EMPTY_JSON: &str = "{}";
    const KEY_STR: &str = "bb145893824d809dcab45febae756d2b";
    const KEY_STR_INVALID: &str = "wow";
    const EXPECTED_KEY: &[u8] = &[
        187, 20, 88, 147, 130, 77, 128, 157, 202, 180, 95, 235, 174, 117,
        109, 43,
    ];

    #[test]
    fn from_hex() {
        let key = Key::from_hex(KEY_STR).unwrap();
        assert_eq!(key.value, EXPECTED_KEY);
    }

    #[test]
    fn from_hex_invalid() {
        Key::from_hex(KEY_STR_INVALID).unwrap_err();
    }

    #[test]
    fn parse_json() {
        let key = Key::parse_json(JSON).unwrap().unwrap();
        assert_eq!(key.value, EXPECTED_KEY);
    }

    #[test]
    fn parse_json_no_key() {
        assert!(Key::parse_json(EMPTY_JSON).unwrap().is_none());
    }
}
