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
    /// Strict Ed25519 over the raw bytes under any of `keys` (two during a rotation), then parse. Nothing in an
    /// unverified manifest is looked at.
    pub fn verify(sums: &[u8], sig: &[u8], keys: &[VerifyingKey]) -> Result<Self> {
        let sig: &[u8; 64] = sig.try_into().map_err(|_| Error::Signature)?;
        let sig = Signature::from_bytes(sig);
        if !keys.iter().any(|k| k.verify_strict(sums, &sig).is_ok()) {
            return Err(Error::Signature);
        }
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

/// Server release tags: `ut-v<major>.<minor>.<patch>[-<pre>]` (RELEASE.md).
pub const TAG_PREFIX: &str = "ut-v";

/// Ordering of release tags. A `-<pre>` suffix sorts below the same numbers without one.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    nums: [u64; 3],
    release: bool,
    pre: String,
}

/// `None` for anything that is not a server release tag (client tags, typos).
pub fn version_of(tag: &str) -> Option<Version> {
    let rest = tag.strip_prefix(TAG_PREFIX)?;
    let (core, pre) = match rest.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (rest, None),
    };
    let mut parts = core.split('.');
    let mut nums = [0u64; 3];
    for n in &mut nums {
        let p = parts.next()?;
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *n = p.parse().ok()?;
    }
    if parts.next().is_some() || pre.is_some_and(str::is_empty) {
        return None;
    }
    check_tag(tag).ok()?;
    Some(Version {
        nums,
        release: pre.is_none(),
        pre: pre.unwrap_or("").to_owned(),
    })
}

impl Version {
    /// `ut-v0.31.0-rc.1`: a test build. Never picked unasked, whatever the release list says about it (RELEASE.md).
    pub fn is_prerelease(&self) -> bool {
        !self.release
    }
}

/// What the automatic mode may install, highest first: server release tags without a `-<pre>` suffix. Others (client
/// tags, test builds, junk) are ignored; only an explicit `--version` installs a test build.
pub fn candidates<'a>(tags: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut v: Vec<(Version, &str)> = tags
        .into_iter()
        .filter_map(|t| version_of(t).map(|v| (v, t)))
        .filter(|(v, _)| !v.is_prerelease())
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.dedup_by(|a, b| a.0 == b.0);
    v.into_iter().map(|(_, t)| t.to_owned()).collect()
}

/// The highest of [`candidates`].
pub fn newest<'a>(tags: impl IntoIterator<Item = &'a str>) -> Option<String> {
    candidates(tags).into_iter().next()
}

/// `VERSION`: first line is the tag (second is the commit, informational). Must be a server release tag, so it can
/// be ordered against the high-water mark.
pub fn parse_version(text: &str) -> Result<String> {
    let tag = text.lines().next().unwrap_or("").trim();
    check_tag(tag)?;
    if version_of(tag).is_none() {
        return Err(Error::Manifest(format!(
            "VERSION {tag:?} is not {TAG_PREFIX}<major>.<minor>.<patch>"
        )));
    }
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
        let m = Manifest::verify(sums.as_bytes(), &sig, &[sk.verifying_key()]).unwrap();
        assert_eq!(
            m.binaries("x86_64"),
            vec![("ut-hub".to_owned(), "ut-hub-x86_64-linux".to_owned())]
        );
        assert_eq!(m.binaries("aarch64").len(), 1);

        let other = SigningKey::from_bytes(&[2u8; 32]).verifying_key();
        assert!(matches!(
            Manifest::verify(sums.as_bytes(), &sig, &[other]),
            Err(Error::Signature)
        ));
        // Rotation: either line of the key file is enough.
        assert!(Manifest::verify(sums.as_bytes(), &sig, &[other, sk.verifying_key()]).is_ok());
        let mut tampered = sums.clone().into_bytes();
        tampered[0] = b'1';
        assert!(matches!(
            Manifest::verify(&tampered, &sig, &[sk.verifying_key()]),
            Err(Error::Signature)
        ));
        assert!(matches!(
            Manifest::verify(sums.as_bytes(), &sig[..63], &[sk.verifying_key()]),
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
        assert!(parse_version("client-v1.2.3\n").is_err());
    }

    #[test]
    fn versions_order_numerically() {
        let v = |t| version_of(t).unwrap();
        assert!(v("ut-v0.30.10") > v("ut-v0.30.9"));
        assert!(v("ut-v1.0.0") > v("ut-v0.99.99"));
        assert!(v("ut-v0.30.0-rc1") < v("ut-v0.30.0"));
        assert!(v("ut-v0.30.0-rc2") > v("ut-v0.30.0-rc1"));
        for bad in [
            "client-v0.30.0",
            "ut-v0.30",
            "ut-v0.30.0.1",
            "ut-v0.x.0",
            "ut-v0.30.0-",
            "ut-v",
        ] {
            assert!(version_of(bad).is_none(), "{bad}");
        }
        // A test build is never picked unasked, even when it is the highest.
        assert_eq!(
            candidates([
                "client-v9.9.9",
                "ut-v0.30.2",
                "ut-v0.30.10",
                "ut-v0.31.0-rc1",
                "junk",
                "ut-v0.30.2",
            ]),
            ["ut-v0.30.10", "ut-v0.30.2"]
        );
        assert_eq!(newest(["ut-v0.31.0-rc1"]), None);
        assert!(v("ut-v0.31.0-rc1").is_prerelease() && !v("ut-v0.31.0").is_prerelease());
        assert_eq!(newest(["client-v1.0.0"]), None);
    }
}
