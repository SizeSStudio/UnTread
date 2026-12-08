//! Release files: `SHA256SUMS` (signed), `SHA256SUMS.sig`, `VERSION`, `<bin>-<arch>-linux` (deploy/v030/RELEASE.md).

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

use crate::{Error, Result};

pub const SUMS: &str = "SHA256SUMS";
pub const SIG: &str = "SHA256SUMS.sig";
pub const VERSION: &str = "VERSION";

/// Binaries are streamed through the hash in 64 KiB chunks (G3), never read whole.
const CHUNK: usize = 64 * 1024;

/// Verified contents of `SHA256SUMS`. Only obtainable through [`Manifest::verify`].
#[derive(Debug)]
pub struct Manifest {
    entries: BTreeMap<String, [u8; 32]>,
}

impl Manifest {
    /// Strict Ed25519 over the raw bytes, then parse. Nothing in an unverified manifest is looked at.
    pub fn verify(sums: &[u8], sig: &[u8], key: &VerifyingKey) -> Result<Self> {
        let sig: &[u8; 64] = sig.try_into().map_err(|_| Error::Signature)?;
        key.verify_strict(sums, &Signature::from_bytes(sig))
            .map_err(|_| Error::Signature)?;
        let text = std::str::from_utf8(sums).map_err(|_| Error::Manifest("not UTF-8".into()))?;
        Self::parse(text)
    }

    fn parse(text: &str) -> Result<Self> {
        let mut entries = BTreeMap::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            // GNU format: `<hex>  <name>` (text mode) or `<hex> *<name>` (binary mode).
            let (hash, name) = line
                .split_once("  ")
                .or_else(|| line.split_once(" *"))
                .ok_or_else(|| Error::Manifest(format!("bad line {line:?}")))?;
            let mut raw = [0u8; 32];
            hex::decode_to_slice(hash, &mut raw)
                .map_err(|_| Error::Manifest(format!("bad hash for {name:?}")))?;
            check_name(name)?;
            if entries.insert(name.to_owned(), raw).is_some() {
                return Err(Error::Manifest(format!("{name} listed twice")));
            }
        }
        if entries.is_empty() {
            return Err(Error::Manifest("empty".into()));
        }
        Ok(Self { entries })
    }

    /// `(bin, asset)` for every `<bin>-<arch>-linux` entry.
    pub fn binaries(&self, arch: &str) -> Vec<(String, String)> {
        let suffix = format!("-{arch}-linux");
        self.entries
            .keys()
            .filter_map(|asset| {
                let bin = asset.strip_suffix(&suffix)?;
                (!bin.is_empty()).then(|| (bin.to_owned(), asset.clone()))
            })
            .collect()
    }

    /// `path` (fetched as `name`) must hash to the signed value.
    pub fn check_file(&self, name: &str, path: &Path) -> Result<()> {
        let want = self
            .entries
            .get(name)
            .ok_or_else(|| Error::Manifest(format!("{name} not listed")))?;
        if &sha256_file(path)? == want {
            Ok(())
        } else {
            Err(Error::Hash {
                file: name.to_owned(),
            })
        }
    }
}

pub fn sha256_file(path: &Path) -> Result<[u8; 32]> {
    let mut f = File::open(path).map_err(Error::io("open", path))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = f.read(&mut buf).map_err(Error::io("read", path))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

/// `VERSION`: first line is the tag (second is the commit, informational).
pub fn parse_version(text: &str) -> Result<String> {
    let tag = text.lines().next().unwrap_or("").trim();
    check_tag(tag)?;
    Ok(tag.to_owned())
}

/// A tag becomes a directory name under `releases/`, so keep it to a safe alphabet.
pub fn check_tag(tag: &str) -> Result<()> {
    let ok = (1..=64).contains(&tag.len())
        && tag.as_bytes()[0].is_ascii_alphanumeric()
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(Error::Manifest(format!("bad tag {tag:?}")))
    }
}

/// Asset names are joined onto paths and URLs: no separators, no dot-names.
fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(Error::Manifest(format!("bad file name {name:?}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    const H: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    #[test]
    fn signature_gates_parsing() {
        let sk = SigningKey::from_bytes(&[1u8; 32]);
        let sums = format!("{H}  VERSION\n{H}  ut-hub-x86_64-linux\n{H} *ut-aarch64-linux\n");
        let sig = sk.sign(sums.as_bytes()).to_bytes();
        let m = Manifest::verify(sums.as_bytes(), &sig, &sk.verifying_key()).unwrap();
        assert_eq!(
            m.binaries("x86_64"),
            vec![("ut-hub".to_owned(), "ut-hub-x86_64-linux".to_owned())]
        );
        assert_eq!(m.binaries("aarch64").len(), 1);

        let other = SigningKey::from_bytes(&[2u8; 32]).verifying_key();
        assert!(matches!(
            Manifest::verify(sums.as_bytes(), &sig, &other),
            Err(Error::Signature)
        ));
        let mut tampered = sums.clone().into_bytes();
        tampered[0] = b'1';
        assert!(matches!(
            Manifest::verify(&tampered, &sig, &sk.verifying_key()),
            Err(Error::Signature)
        ));
        assert!(matches!(
            Manifest::verify(sums.as_bytes(), &sig[..63], &sk.verifying_key()),
            Err(Error::Signature)
        ));
    }

    #[test]
    fn names_and_tags_stay_inside_their_directory() {
        for bad in ["../x", "a/b", ".hidden", ""] {
            assert!(
                Manifest::parse(&format!("{H}  {bad}\n")).is_err(),
                "{bad:?}"
            );
        }
        assert!(Manifest::parse(&format!("{H}  a\n{H}  a\n")).is_err());
        for bad in ["", "..", "-x", "a/b", "a b", &"x".repeat(65)] {
            assert!(check_tag(bad).is_err(), "{bad:?}");
        }
        assert_eq!(parse_version("ut-v0.30.0\nabc\n").unwrap(), "ut-v0.30.0");
    }
}
