//! `$UT_HOME/secrets.env`: the hub's own credentials (12 §3.1). Write-only for everything but the hub.
//!
//! - Format and key names are the frozen TS hub's (`hub/src/secrets.ts`), so the §9.3 cutover copies the
//!   file unchanged: `KEY=VALUE` per line, `#` comments, optional `export `, optional matching quotes.
//! - The hub refuses to start unless the file is a regular file, owned by the running user and has no
//!   group/other bits (0600 or stricter): the values are the Feishu app secret and the like.
//! - Values live only in [`SecretString`]s inside this process. They never go into `std::env` (agent
//!   children and `lark-cli` start from a cleared environment anyway), logs, the event stream or MCP output:
//!   every value is registered with the MCP [`SecretRegistry`] and the Feishu [`Redactor`] at load.
//! - Errors name the file, the line number or the key, never a value.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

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
    #[error("{path} is not a regular file")]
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
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets")
            .field("keys", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Secrets {
    /// Loads `path`. A missing file is an empty set (fresh home; Feishu etc. stay off).
    pub fn load(path: &Path) -> Result<Self, SecretsError> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                return Err(SecretsError::Io {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        check_file(path, &meta)?;
        if meta.len() > MAX_BYTES {
            return Err(SecretsError::TooLarge {
                path: path.to_owned(),
            });
        }
        let bytes = Zeroizing::new(std::fs::read(path).map_err(|source| SecretsError::Io {
            path: path.to_owned(),
            source,
        })?);
        let text = std::str::from_utf8(&bytes).map_err(|_| SecretsError::NotUtf8 {
            path: path.to_owned(),
        })?;
        Ok(Self::parse(text))
    }

    /// Same rules as the TS `parseEnv`. Later lines win for a repeated key.
    pub fn parse(text: &str) -> Self {
        let mut out = Self::default();
        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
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

    /// Key names present (for logs and `ut status`; names are not secret).
    pub fn key_names(&self) -> impl Iterator<Item = &str> {
        self.values.keys().map(String::as_str)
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

    /// Teaches the MCP scrubber every value (values under 8 bytes are ignored there, as in TS).
    pub fn register(&self, registry: &SecretRegistry) {
        for v in self.values.values() {
            registry.register(v.expose());
        }
    }

    /// A Feishu-side redactor that also knows every value.
    pub fn redactor(&self) -> Redactor {
        Redactor::new(self.values.values().map(|v| v.expose().to_owned()))
    }

    /// Feishu app credentials, when both are set.
    pub fn feishu_app(&self) -> Option<(String, SecretString)> {
        let id = self.get(keys::FEISHU_APP_ID)?.expose().trim().to_owned();
        let secret = self.get(keys::FEISHU_APP_SECRET)?.clone();
        (!id.is_empty()).then_some((id, secret))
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

fn unquote(v: &str) -> &str {
    let b = v.as_bytes();
    if b.len() >= 2 && (b[0] == b'"' || b[0] == b'\'') && b[b.len() - 1] == b[0] {
        &v[1..v.len() - 1]
    } else {
        v
    }
}

#[cfg(unix)]
fn check_file(path: &Path, meta: &std::fs::Metadata) -> Result<(), SecretsError> {
    use std::os::unix::fs::MetadataExt;
    if !meta.file_type().is_file() {
        return Err(SecretsError::NotAFile {
            path: path.to_owned(),
        });
    }
    let mode = meta.mode() & 0o7777;
    // ※ 0400 is accepted too: stricter than 0600 is not a reason to refuse.
    if mode & 0o077 != 0 {
        return Err(SecretsError::Mode {
            path: path.to_owned(),
            mode,
        });
    }
    let expected = rustix::process::geteuid().as_raw();
    if meta.uid() != expected {
        return Err(SecretsError::Owner {
            path: path.to_owned(),
            expected,
            actual: meta.uid(),
        });
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_file(path: &Path, meta: &std::fs::Metadata) -> Result<(), SecretsError> {
    // No POSIX modes: the account's profile ACLs are the protection there.
    if !meta.file_type().is_file() {
        return Err(SecretsError::NotAFile {
            path: path.to_owned(),
        });
    }
    Ok(())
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
