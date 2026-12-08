//! Where release files come from. Nothing fetched is trusted: everything is checked against the signed manifest.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release<'a> {
    /// GitHub's newest non-prerelease. Used only for the signed manifest and `VERSION`; binaries are then fetched by
    /// the tag `VERSION` names, so a release published mid-run can't mix two versions.
    Latest,
    Tag(&'a str),
}

pub trait Source {
    fn fetch(&self, release: Release<'_>, name: &str, dest: &Path) -> Result<()>;
}

/// GitHub release downloads (`<base>/latest/download/<name>`, `<base>/download/<tag>/<name>`) via `curl`.
///
/// `curl` instead of an HTTP crate: it is on every server image, already handles redirects to the asset CDN, proxies
/// and retries, and keeps a TLS stack out of a root-run binary.
#[derive(Debug, Clone)]
pub struct Https {
    base: String,
}

impl Https {
    pub fn new(base: &str) -> Result<Self> {
        let base = base.trim_end_matches('/');
        if !base.starts_with("https://") {
            return Err(Error::Config(format!("releases URL must be https: {base}")));
        }
        Ok(Self {
            base: base.to_owned(),
        })
    }

    pub fn url(&self, release: Release<'_>, name: &str) -> String {
        match release {
            Release::Latest => format!("{}/latest/download/{name}", self.base),
            Release::Tag(tag) => format!("{}/download/{tag}/{name}", self.base),
        }
    }
}

impl Source for Https {
    fn fetch(&self, release: Release<'_>, name: &str, dest: &Path) -> Result<()> {
        let url = self.url(release, name);
        let status = Command::new("curl")
            .args([
                "-fsSL",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--tlsv1.2",
            ])
            .args([
                "--retry",
                "3",
                "--connect-timeout",
                "20",
                "--max-time",
                "600",
            ])
            .args(["--max-filesize", "268435456", "-o"])
            .arg(dest)
            .arg(&url)
            .stdin(Stdio::null())
            .status()
            .map_err(|e| Error::Fetch(format!("running curl: {e}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(Error::Fetch(format!("{url}: curl {status}")))
        }
    }
}

/// Release files on local disk: the first install (`ut-deploy --from <dir>` on a downloaded release) and tests.
#[derive(Debug, Clone)]
pub struct Dir {
    root: PathBuf,
    tree: bool,
}

impl Dir {
    /// One release, files side by side; `--version` still has to match its signed `VERSION`.
    pub fn flat(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            tree: false,
        }
    }

    /// `<root>/<tag>/<name>` and `<root>/latest/<name>`, laid out like the GitHub URLs.
    pub fn tree(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            tree: true,
        }
    }
}

impl Source for Dir {
    fn fetch(&self, release: Release<'_>, name: &str, dest: &Path) -> Result<()> {
        let from = match (self.tree, release) {
            (false, _) => self.root.join(name),
            (true, Release::Latest) => self.root.join("latest").join(name),
            (true, Release::Tag(tag)) => self.root.join(tag).join(name),
        };
        std::fs::copy(&from, dest)
            .map(|_| ())
            .map_err(|e| Error::Fetch(format!("{}: {e}", from.display())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_urls() {
        let s = Https::new("https://example.invalid/o/r/releases/").unwrap();
        assert_eq!(
            s.url(Release::Latest, "SHA256SUMS"),
            "https://example.invalid/o/r/releases/latest/download/SHA256SUMS"
        );
        assert_eq!(
            s.url(Release::Tag("ut-v1"), "VERSION"),
            "https://example.invalid/o/r/releases/download/ut-v1/VERSION"
        );
        assert!(Https::new("http://example.invalid").is_err());
    }
}
