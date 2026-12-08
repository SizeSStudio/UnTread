use std::fmt;
use std::io;
use std::path::Path;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    /// `release-signing.pub` still holds the placeholder: refuse rather than trust nothing.
    KeyPlaceholder,
    KeyFormat(&'static str),
    /// `SHA256SUMS.sig` does not verify under the compiled-in key.
    Signature,
    Manifest(String),
    Hash {
        file: String,
    },
    /// `--version X` but the signed `VERSION` says otherwise (a different signed release served under X's name).
    TagMismatch {
        wanted: String,
        got: String,
    },
    Fetch(String),
    Service(String),
    /// Another `ut-deploy` holds the lock.
    Locked,
    Config(String),
    Io {
        what: String,
        err: io::Error,
    },
}

impl Error {
    pub(crate) fn io(what: impl fmt::Display, path: &Path) -> impl FnOnce(io::Error) -> Self {
        let what = format!("{what} {}", path.display());
        move |err| Self::Io { what, err }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyPlaceholder => write!(
                f,
                "release public key is still the placeholder; see deploy/v030/RELEASE.md (签名密钥)"
            ),
            Self::KeyFormat(why) => write!(f, "release public key: {why}"),
            Self::Signature => write!(f, "SHA256SUMS signature does not verify"),
            Self::Manifest(why) => write!(f, "SHA256SUMS: {why}"),
            Self::Hash { file } => write!(f, "{file}: sha256 does not match the signed SHA256SUMS"),
            Self::TagMismatch { wanted, got } => {
                write!(f, "asked for {wanted} but the signed VERSION is {got}")
            }
            Self::Fetch(why) => write!(f, "fetch: {why}"),
            Self::Service(why) => write!(f, "service: {why}"),
            Self::Locked => write!(f, "another ut-deploy is running"),
            Self::Config(why) => write!(f, "config: {why}"),
            Self::Io { what, err } => write!(f, "{what}: {err}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { err, .. } => Some(err),
            _ => None,
        }
    }
}
