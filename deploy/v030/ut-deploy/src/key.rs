//! The release-signing public keys, compiled in (G1): whoever can change what the server downloads still can't make
//! it run anything the owner did not sign.

use ed25519_dalek::VerifyingKey;

use crate::{Error, Result};

/// `deploy/v030/release-signing.pub`. The release workflow checks its signature against the same file, so a release
/// that this binary can't verify is never published.
///
/// Tests that run the real binary end to end (`deploy/v030/test/`) build it with `UT_DEPLOY_TEST_KEYS=<hex>` to bake a
/// throwaway key instead. Compile time only, and **debug builds only**: a release build always bakes the `.pub`
/// file, whatever the environment (or a `.cargo/config.toml` `[env]`) says, so a test key can never reach a release.
#[cfg(debug_assertions)]
pub const BAKED: &str = match option_env!("UT_DEPLOY_TEST_KEYS") {
    Some(k) => k,
    None => include_str!("../../release-signing.pub"),
};
#[cfg(not(debug_assertions))]
pub const BAKED: &str = include_str!("../../release-signing.pub");

/// Two lines at most: the current key and, during a rotation, the next one (RELEASE.md「换钥」).
pub const MAX_KEYS: usize = 2;

/// Blank and `#` lines are skipped; one or two lines remain, each 64 lowercase hex chars (same rule as the workflow).
pub fn parse(text: &str) -> Result<Vec<VerifyingKey>> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    if lines.iter().any(|l| l.starts_with("PLACEHOLDER")) {
        return Err(Error::KeyPlaceholder);
    }
    if lines.is_empty() {
        return Err(Error::KeyFormat("no key line"));
    }
    if lines.len() > MAX_KEYS {
        return Err(Error::KeyFormat("more than two key lines"));
    }
    let keys = lines
        .into_iter()
        .map(parse_line)
        .collect::<Result<Vec<_>>>()?;
    if keys.len() == 2 && keys[0] == keys[1] {
        return Err(Error::KeyFormat("the same key twice"));
    }
    Ok(keys)
}

fn parse_line(line: &str) -> Result<VerifyingKey> {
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

pub fn baked() -> Result<Vec<VerifyingKey>> {
    parse(BAKED)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn hex_of(seed: u8) -> String {
        hex::encode(
            SigningKey::from_bytes(&[seed; 32])
                .verifying_key()
                .as_bytes(),
        )
    }

    #[test]
    fn placeholder_is_refused_by_name() {
        // The checked-in file is either the placeholder or real keys; anything else is a bad edit.
        if let Err(e) = parse(BAKED)
            && !matches!(e, Error::KeyPlaceholder)
        {
            panic!("deploy/v030/release-signing.pub is malformed: {e}");
        }
        assert!(matches!(
            parse("# c\nPLACEHOLDER-x\n"),
            Err(Error::KeyPlaceholder)
        ));
        assert!(matches!(
            parse(&format!("{}\nPLACEHOLDER-x\n", hex_of(7))),
            Err(Error::KeyPlaceholder)
        ));
    }

    #[test]
    fn one_or_two_keys() {
        let vk = SigningKey::from_bytes(&[7u8; 32]).verifying_key();
        let next = SigningKey::from_bytes(&[8u8; 32]).verifying_key();
        assert_eq!(
            parse(&format!("# comment\n\n{}\n", hex_of(7))).unwrap(),
            [vk]
        );
        assert_eq!(
            parse(&format!("{}\n# next\n{}\n", hex_of(7), hex_of(8))).unwrap(),
            [vk, next]
        );
    }

    #[test]
    fn malformed_keys() {
        let h = hex_of(7);
        for bad in [
            String::new(),
            h.to_uppercase(),
            h[..62].to_string(),
            format!("{h}\n{h}"),
            format!("{h}\n{}\n{}", hex_of(8), hex_of(9)),
            "00".repeat(32), // identity-ish, small order
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }
}
