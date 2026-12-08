//! The release-signing public key, compiled in (G1): whoever can change what the server downloads still can't make it
//! run anything the owner did not sign.

use ed25519_dalek::VerifyingKey;

use crate::{Error, Result};

/// `deploy/v030/release-signing.pub`. The release workflow checks its signature against the same file, so a release
/// that this binary can't verify is never published.
pub const BAKED: &str = include_str!("../../release-signing.pub");

/// Blank and `#` lines are skipped; the one remaining line is 64 lowercase hex chars (same rule as the workflow).
pub fn parse(text: &str) -> Result<VerifyingKey> {
    let mut lines = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    let line = lines.next().ok_or(Error::KeyFormat("no key line"))?;
    if lines.next().is_some() {
        return Err(Error::KeyFormat("more than one key line"));
    }
    if line.starts_with("PLACEHOLDER") {
        return Err(Error::KeyPlaceholder);
    }
    if line.len() != 64 || !line.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(Error::KeyFormat("want 64 lowercase hex chars"));
    }
    let mut raw = [0u8; 32];
    hex::decode_to_slice(line, &mut raw).map_err(|_| Error::KeyFormat("bad hex"))?;
    let key =
        VerifyingKey::from_bytes(&raw).map_err(|_| Error::KeyFormat("not an Ed25519 point"))?;
    // A small-order key accepts forged signatures under non-strict checks; never trust one.
    if key.is_weak() {
        return Err(Error::KeyFormat("weak (small-order) key"));
    }
    Ok(key)
}

pub fn baked() -> Result<VerifyingKey> {
    parse(BAKED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    #[test]
    fn placeholder_is_refused_by_name() {
        // The checked-in file is either the placeholder or a real key; anything else is a bad edit.
        if let Err(e) = parse(BAKED)
            && !matches!(e, Error::KeyPlaceholder)
        {
            panic!("deploy/v030/release-signing.pub is malformed: {e}");
        }
        assert!(matches!(
            parse("# c\nPLACEHOLDER-x\n"),
            Err(Error::KeyPlaceholder)
        ));
    }

    #[test]
    fn real_key_round_trips() {
        let vk = SigningKey::from_bytes(&[7u8; 32]).verifying_key();
        let text = format!("# comment\n\n{}\n", hex::encode(vk.as_bytes()));
        assert_eq!(parse(&text).unwrap(), vk);
    }

    #[test]
    fn malformed_keys() {
        let hex = hex::encode(
            SigningKey::from_bytes(&[7u8; 32])
                .verifying_key()
                .as_bytes(),
        );
        for bad in [
            String::new(),
            hex.to_uppercase(),
            hex[..62].to_string(),
            format!("{hex}\n{hex}"),
            "00".repeat(32), // identity-ish, small order
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }
}
