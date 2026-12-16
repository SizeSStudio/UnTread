//! `$UT_HOME/secrets.env`: the hub's own credentials (12 §3.1). Write-only for everything but the hub.
//!
//! - Format and key names are the frozen TS hub's (`hub/src/secrets.ts`), so the §9.3 cutover copies the
//!   file unchanged: `KEY=VALUE` per line, `#` comments, optional `export `, optional matching quotes.
//! - The hub refuses to start unless the file is a regular file (not a symlink), owned by the running user
//!   and has no group/other bits (0600 or stricter): the values are the Feishu app secret and the like.
//!   Checked on the opened fd, not the path (`private_file`).
//! - Values live only in [`SecretString`]s inside this process. They never go into `std::env` (agent
//!   children and `lark-cli` start from a cleared environment anyway), logs, the event stream or MCP output:
//!   every value is registered with the MCP [`SecretRegistry`] and the Feishu [`Redactor`] at load.
//! - Errors name the file, the line number or the key, never a value.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use super::private_file::{FileError, Strictness, read_checked};
use crate::feishu::redact::{Redactor, SecretString};
use crate::mcp::redact::SecretRegistry;

/// Key names the hub reads (same names as the TS `secrets.env`; `docs/tech/v030/ut-home.md`).
pub mod keys {
    /// Feishu custom app credentials: long connection, bot OpenAPI, approval cards, CardKit.
    pub const FEISHU_APP_ID: &str = "FEISHU_APP_ID";
    pub const FEISHU_APP_SECRET: &str = "FEISHU_APP_SECRET";
    /// FCM service account (Android push, S2). Loaded and redacted now, used later.
    pub const FCM_PROJECT_ID: &str = "FCM_PROJECT_ID";
    pub const FCM_CLIENT_EMAIL: &str = "FCM_CLIENT_EMAIL";
    pub const FCM_PRIVATE_KEY: &str = "FCM_PRIVATE_KEY";
    /// Every key the TS hub knew. Others in the file are still loaded and redacted (an owner may keep
    /// more there), just not used.
    pub const KNOWN: &[&str] = &[
        FEISHU_APP_ID,
        FEISHU_APP_SECRET,
        FCM_PROJECT_ID,
        FCM_CLIENT_EMAIL,
        FCM_PRIVATE_KEY,
        "RELAY_TOKEN",
        "RELAY_REMOTE_TOKEN",
        "RUSTFS_ENDPOINT",
        "RUSTFS_ACCESS_KEY",
        "RUSTFS_SECRET_KEY",
        "UT_S3_ACCESS_KEY",
        "UT_S3_SECRET_KEY",
        "UT_VAULT_PERSONAL_KEY",
    ];
}

/// Largest `secrets.env` read; anything bigger is not a secrets file.
const MAX_BYTES: u64 = 256 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum SecretsError {
    #[error("{path} is not a regular file (symlinks are refused)")]
    NotAFile { path: PathBuf },
    #[error("{path} must be 0600 (it is {mode:o}): chmod 600 it")]
    Mode { path: PathBuf, mode: u32 },
    #[error("{path} must belong to the user running ut-hub (uid {expected}, file uid {actual})")]
    Owner {
        path: PathBuf,
        expected: u32,
        actual: u32,
    },
    #[error("{path} is larger than {MAX_BYTES} bytes")]
    TooLarge { path: PathBuf },
    #[error("{path} is not UTF-8")]
    NotUtf8 { path: PathBuf },
    #[error("reading {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// The loaded secrets. `Debug` lists key names only.
#[derive(Default, Clone)]
pub struct Secrets {
    values: BTreeMap<String, SecretString>,
    /// 1-based numbers of lines that were neither blank, comment nor `KEY=VALUE` (reported, never shown).
    skipped_lines: Vec<usize>,
    /// Text of skipped quoted multi-line values: never used, only taught to the scrubbers.
    fragments: Vec<SecretString>,
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("keys", &self.known_key_names().collect::<Vec<_>>())
            .field("others", &self.other_key_count())
            .finish()
    }
}

impl Secrets {
    /// Loads `path`. A missing file is an empty set (fresh home; Feishu etc. stay off). Opened once and
    /// checked on the open fd (`private_file`), so nothing can be swapped in between check and read.
    pub fn load(path: &Path) -> Result<Self, SecretsError> {
        let bytes = match read_checked(path, MAX_BYTES, Strictness::Private) {
            Ok(Some(b)) => b,
            Ok(None) => return Ok(Self::default()),
            Err(e) => return Err(e.into()),
        };
        let text = std::str::from_utf8(&bytes).map_err(|_| SecretsError::NotUtf8 {
            path: path.to_owned(),
        })?;
        Ok(Self::parse(text))
    }

    /// Same rules as the TS `parseEnv`, plus two safety cases. Later lines win for a repeated key.
    ///
    /// - A leading UTF-8 BOM is dropped (TS `trim` does; Rust's does not, and the first key would vanish).
    /// - A value that opens a quote and does not close it on its line (a pasted multi-line PEM) is skipped
    ///   up to the line that closes it: its continuation lines would otherwise parse as `KEY=` lines whose
    ///   "key" is a piece of the private key. Those lines are kept only for redaction.
    pub fn parse(text: &str) -> Self {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut out = Self::default();
        let mut open_quote: Option<u8> = None;
        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if let Some(q) = open_quote {
                out.skipped_lines.push(i + 1);
                out.fragments
                    .push(SecretString::new(line.trim_matches(q as char)));
                if line.as_bytes().last() == Some(&q) {
                    open_quote = None;
                }
                continue;
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line
                .strip_prefix("export")
                .filter(|rest| rest.starts_with(char::is_whitespace))
                .map_or(line, str::trim_start);
            let Some((k, v)) = line.split_once('=') else {
                out.skipped_lines.push(i + 1);
                continue;
            };
            let k = k.trim_end();
            if !valid_key(k) {
                out.skipped_lines.push(i + 1);
                continue;
            }
            let v = v.trim_start();
            if let Some(q) = unclosed_quote(v) {
                // Only treat it as a block when a closing line exists; otherwise just this line goes.
                if text
                    .lines()
                    .skip(i + 1)
                    .any(|l| l.trim_end().as_bytes().last() == Some(&q))
                {
                    open_quote = Some(q);
                }
                out.skipped_lines.push(i + 1);
                out.fragments.push(SecretString::new(&v[1..]));
                continue;
            }
            let v = unquote(v);
            out.values.insert(k.to_owned(), SecretString::new(v));
        }
        out
    }

    pub fn get(&self, key: &str) -> Option<&SecretString> {
        self.values.get(key).filter(|v| !v.is_empty())
    }

    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Key names present that the hub knows ([`keys::KNOWN`]). Only these are ever logged: an unknown
    /// "key" can be a piece of a value that was split across lines.
    pub fn known_key_names(&self) -> impl Iterator<Item = &str> {
        self.values
            .keys()
            .map(String::as_str)
            .filter(|k| keys::KNOWN.contains(k))
    }

    /// How many keys are present that [`keys::KNOWN`] does not list (counted, never named).
    pub fn other_key_count(&self) -> usize {
        self.values.len() - self.known_key_names().count()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn skipped_lines(&self) -> &[usize] {
        &self.skipped_lines
    }

    /// Every value, plus the pieces of skipped multi-line values and any unknown key long enough to be
    /// such a piece: what the scrubbers must know.
    fn scrub_list(&self) -> impl Iterator<Item = &str> {
        self.values
            .values()
            .chain(&self.fragments)
            .map(SecretString::expose)
            .chain(
                self.values
                    .keys()
                    .map(String::as_str)
                    .filter(|k| !keys::KNOWN.contains(k)),
            )
    }

    /// Teaches the MCP scrubber every value (values under 8 bytes are ignored there, as in TS).
    pub fn register(&self, registry: &SecretRegistry) {
        for v in self.scrub_list() {
            registry.register(v);
        }
    }

    /// A Feishu-side redactor that also knows every value.
    pub fn redactor(&self) -> Redactor {
        Redactor::new(self.scrub_list().map(str::to_owned))
    }

    /// Feishu app credentials, when both are set.
    pub fn feishu_app(&self) -> Option<(String, SecretString)> {
        let id = self.get(keys::FEISHU_APP_ID)?.expose().trim().to_owned();
        let secret = self.get(keys::FEISHU_APP_SECRET)?.clone();
        (!id.is_empty()).then_some((id, secret))
    }

    /// Whether all three FCM service-account credentials are present and non-empty in `secrets.env`.
    pub fn has_fcm_credentials(&self) -> bool {
        self.has(keys::FCM_PROJECT_ID)
            && self.has(keys::FCM_CLIENT_EMAIL)
            && self.has(keys::FCM_PRIVATE_KEY)
    }

    /// Test helper: secrets from pairs.
    #[cfg(test)]
    pub(crate) fn from_pairs(pairs: &[(&str, &str)]) -> Self {
        let mut out = Self::default();
        for (k, v) in pairs {
            out.values.insert((*k).to_owned(), SecretString::new(*v));
        }
        out
    }
}

fn valid_key(k: &str) -> bool {
    let mut chars = k.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The quote a value opens and does not close on the same line.
fn unclosed_quote(v: &str) -> Option<u8> {
    let b = v.as_bytes();
    let q = *b.first().filter(|c| matches!(c, b'"' | b'\''))?;
    (b.len() < 2 || b[b.len() - 1] != q).then_some(q)
}

fn unquote(v: &str) -> &str {
    let b = v.as_bytes();
    if b.len() >= 2 && (b[0] == b'"' || b[0] == b'\'') && b[b.len() - 1] == b[0] {
        &v[1..v.len() - 1]
    } else {
        v
    }
}

impl From<FileError> for SecretsError {
    fn from(e: FileError) -> Self {
        match e {
            FileError::NotAFile { path } => Self::NotAFile { path },
            FileError::Mode { path, mode, .. } => Self::Mode { path, mode },
            FileError::Owner {
                path,
                expected,
                actual,
            } => Self::Owner {
                path,
                expected,
                actual,
            },
            FileError::TooLarge { path, .. } => Self::TooLarge { path },
            FileError::Io { path, source } => Self::Io { path, source },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAKE_SECRET: &str = "fake-secret-value-0123456789";

    #[test]
    fn parses_like_the_ts_hub() {
        let s = Secrets::parse(
            "# comment\n\nFEISHU_APP_ID=cli_fake_app\nexport FEISHU_APP_SECRET=\"fake-secret-value-0123456789\"\n\
             QUOTED='a b c'\n  SPACED = x=y \nnot a line\n1BAD=x\nexporter=1\n",
        );
        assert_eq!(s.get("FEISHU_APP_ID").unwrap().expose(), "cli_fake_app");
        assert_eq!(s.get("FEISHU_APP_SECRET").unwrap().expose(), FAKE_SECRET);
        assert_eq!(s.get("QUOTED").unwrap().expose(), "a b c");
        assert_eq!(s.get("SPACED").unwrap().expose(), "x=y");
        assert_eq!(s.get("exporter").unwrap().expose(), "1");
        assert_eq!(s.skipped_lines(), &[7, 8]);
        let (id, secret) = s.feishu_app().unwrap();
        assert_eq!(id, "cli_fake_app");
        assert_eq!(secret.expose(), FAKE_SECRET);
    }

    #[test]
    fn debug_and_errors_never_show_values() {
        let s = Secrets::from_pairs(&[(keys::FEISHU_APP_SECRET, FAKE_SECRET)]);
        let dbg = format!("{s:?}");
        assert!(dbg.contains("FEISHU_APP_SECRET"));
        assert!(!dbg.contains(FAKE_SECRET));
        let r = s.redactor();
        assert!(
            !r.redact(&format!("x {FAKE_SECRET} y"))
                .contains(FAKE_SECRET)
        );
        let reg = SecretRegistry::new();
        s.register(&reg);
        assert!(reg.contains_secret(&format!("leak:{FAKE_SECRET}")));
    }

    #[test]
    fn bom_is_dropped() {
        let s = Secrets::parse("\u{feff}FEISHU_APP_ID=cli_fake_app\n");
        assert!(s.has(keys::FEISHU_APP_ID));
        assert!(s.skipped_lines().is_empty());
    }

    #[test]
    fn pem_continuation_lines_are_never_key_names() {
        // Fake base64: a continuation line that ends in `=` and is all alphanumerics looks like `KEY=`.
        let text = "FEISHU_APP_ID=cli_fake_app\nFCM_PRIVATE_KEY=\"-----BEGIN FAKE KEY-----\n\
                    FakeBase64ContinuationLineAbc0123=\n-----END FAKE KEY-----\"\nFEISHU_APP_SECRET=x\n";
        let s = Secrets::parse(text);
        let dbg = format!("{s:?}");
        assert!(!dbg.contains("FakeBase64"), "{dbg}");
        assert_eq!(s.other_key_count(), 0);
        assert!(!s.has(keys::FCM_PRIVATE_KEY));
        assert!(
            s.has(keys::FEISHU_APP_SECRET),
            "lines after the block still parse"
        );
        assert_eq!(s.skipped_lines(), &[2, 3, 4]);
        assert!(
            !s.redactor()
                .redact("x FakeBase64ContinuationLineAbc0123= y")
                .contains("FakeBase64")
        );
        // An unknown key that is a lone continuation line (no opening quote): counted, not named, scrubbed.
        let s = Secrets::parse("FakeBase64LoneLineXyz987=\n");
        assert_eq!(s.other_key_count(), 1);
        assert!(!format!("{s:?}").contains("FakeBase64"));
        let reg = SecretRegistry::new();
        s.register(&reg);
        assert!(reg.contains_secret("FakeBase64LoneLineXyz987"));
        // Unclosed quote with no closing line anywhere: only that line is skipped.
        let s = Secrets::parse("A=\"oops\nFEISHU_APP_ID=cli_fake_app\n");
        assert!(s.has(keys::FEISHU_APP_ID));
        assert_eq!(s.skipped_lines(), &[1]);
    }

    #[test]
    fn empty_values_count_as_unset() {
        let s = Secrets::parse("FEISHU_APP_ID=\nFEISHU_APP_SECRET=x\n");
        assert!(!s.has(keys::FEISHU_APP_ID));
        assert!(s.feishu_app().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_loose_modes_and_accepts_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let p = dir.path().join("secrets.env");
        assert!(Secrets::load(&p).unwrap().is_empty(), "missing = empty");
        std::fs::write(&p, format!("FEISHU_APP_SECRET={FAKE_SECRET}\n")).unwrap();
        for mode in [0o644, 0o640, 0o604, 0o660] {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            let err = Secrets::load(&p).unwrap_err();
            assert!(matches!(err, SecretsError::Mode { .. }), "{mode:o}");
            assert!(!err.to_string().contains(FAKE_SECRET));
        }
        for mode in [0o600, 0o400] {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(Secrets::load(&p).unwrap().has(keys::FEISHU_APP_SECRET));
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_and_directories() {
        let dir = tempfile::TempDir::new().unwrap();
        let real = dir.path().join("real");
        std::fs::write(&real, "A=b\n").unwrap();
        let link = dir.path().join("secrets.env");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(matches!(
            Secrets::load(&link),
            Err(SecretsError::NotAFile { .. })
        ));
        assert!(matches!(
            Secrets::load(dir.path()),
            Err(SecretsError::NotAFile { .. })
        ));
    }
}
