use std::fmt;
use std::io;
use std::path::Path;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    /// `release-signing.pub` still holds the placeholder: refuse rather than trust nothing.
    KeyPlaceholder,
    KeyFormat(&'static str),
    /// `SHA256SUMS.sig` verifies under none of the compiled-in keys.
    Signature,
    Manifest(String),
    Hash {
        file: String,
    },
    /// `--version X` (or the release list says X) but the signed `VERSION` says otherwise.
    TagMismatch {
        wanted: String,
        got: String,
    },
    /// Lower than the highest release that ever went live here, without `--allow-downgrade`.
    Downgrade {
        tag: String,
        high: String,
    },
    /// The unit is not one this deployer installed (e.g. the TS hub of the same name): never stop it.
    NotOurs {
        unit: String,
        exec: String,
    },
    /// Something in a directory the hub's account can write is not what it should be (a link, a hard link, a
    /// directory): root does not follow it.
    Unsafe(String),
    Space(String),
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
            Self::Downgrade { tag, high } => write!(
                f,
                "{tag} is older than {high}, the highest release that went live here; \
                 use --version {tag} --allow-downgrade to go back on purpose"
            ),
            Self::NotOurs { unit, exec } => write!(
                f,
                "{unit} is not a v0.30 unit (ExecStart {exec:?}, no managed-by line); not touching it \
                 (cut over with deploy/v030/install.sh --replace-ts)"
            ),
            Self::Unsafe(why) => write!(f, "refusing: {why}"),
            Self::Space(why) => write!(f, "disk space: {why}"),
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
