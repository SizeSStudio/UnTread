//! Where release files come from. Nothing fetched is trusted: everything is checked against the signed manifest,
//! and a tag a source names is checked against the signed `VERSION`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::release::TAG_PREFIX;
use crate::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release<'a> {
    /// The highest server release tag the source lists (not GitHub's "latest", which client releases also claim).
    Newest,
    Tag(&'a str),
}

pub trait Source {
    /// Tags of published releases that may be installed unasked: not drafts, not prereleases, `ut-v` only. `None`:
    /// the source is one unnamed release (`--from <dir>`), which [`Source::fetch`] serves for any tag.
    fn tags(&self) -> Result<Option<Vec<String>>>;
    /// `tag` is `None` only for a source whose [`Source::tags`] is `None`.
    fn fetch(&self, tag: Option<&str>, name: &str, dest: &Path) -> Result<()>;
}

/// GitHub releases via `curl`: the list from the REST API, files from `<base>/download/<tag>/<name>`.
///
/// `curl` instead of an HTTP crate: it is on every server image, already handles redirects to the asset CDN, proxies
/// and retries, and keeps a TLS stack out of a root-run binary.
#[derive(Debug, Clone)]
pub struct Https {
    base: String,
    api: String,
    curl: PathBuf,
}

/// Releases per API page (the maximum) and pages read: client releases share the list.
const PER_PAGE: usize = 100;
const MAX_PAGES: usize = 5;

impl Https {
    /// `base` is `https://github.com/<owner>/<repo>/releases`; the API URL is derived from it.
    pub fn new(base: &str) -> Result<Self> {
        let base = https(base)?;
        let repo = base
            .strip_prefix("https://github.com/")
            .and_then(|r| r.strip_suffix("/releases"))
            .filter(|r| r.split('/').count() == 2 && r.split('/').all(|p| !p.is_empty()))
            .ok_or_else(|| {
                Error::Config(format!(
                    "can't derive the API URL from {base}; set UT_DEPLOY_RELEASES_API"
                ))
            })?;
        Ok(Self {
            api: format!("https://api.github.com/repos/{repo}/releases"),
            base,
            curl: PathBuf::from("curl"),
        })
    }

    /// Both URLs given (a mirror, tests).
    pub fn with_urls(base: &str, api: &str) -> Result<Self> {
        Ok(Self {
            base: https(base)?,
            api: https(api)?,
            curl: PathBuf::from("curl"),
        })
    }

    /// The `curl` to run (tests put a stand-in here).
    pub fn with_curl(mut self, curl: impl Into<PathBuf>) -> Self {
        self.curl = curl.into();
        self
    }

    pub fn url(&self, tag: &str, name: &str) -> String {
        format!("{}/download/{tag}/{name}", self.base)
    }

    fn curl(&self) -> Command {
        let mut c = Command::new(&self.curl);
        c.args([
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "--retry",
            "3",
            "--connect-timeout",
            "20",
        ])
        .stdin(Stdio::null());
        c
    }
}

fn https(url: &str) -> Result<String> {
    let url = url.trim_end_matches('/');
    if url.starts_with("https://") {
        Ok(url.to_owned())
    } else {
        Err(Error::Config(format!("releases URL must be https: {url}")))
    }
}

impl Source for Https {
    fn tags(&self) -> Result<Option<Vec<String>>> {
        let mut tags = Vec::new();
        for page in 1..=MAX_PAGES {
            let url = format!("{}?per_page={PER_PAGE}&page={page}", self.api);
            let out = crate::exec::output(
                self.curl()
                    .args(["--max-time", "60", "--max-filesize", "16777216"])
                    .args(["-H", "Accept: application/vnd.github+json"])
                    .args(["-H", "X-GitHub-Api-Version: 2022-11-28"])
                    .arg(&url)
                    .stderr(Stdio::inherit()),
            )
            .map_err(|e| Error::Fetch(format!("running curl: {e}")))?;
            if !out.status.success() {
                return Err(Error::Fetch(format!("{url}: curl {}", out.status)));
            }
            let list: serde_json::Value = serde_json::from_slice(&out.stdout)
                .map_err(|e| Error::Fetch(format!("{url}: not JSON: {e}")))?;
            let list = list
                .as_array()
                .ok_or_else(|| Error::Fetch(format!("{url}: not a list")))?;
            for r in list {
                let flag = |k: &str| r.get(k).and_then(serde_json::Value::as_bool);
                // A missing flag counts as set: only releases known to be published and final are candidates.
                if flag("draft") != Some(false) || flag("prerelease") != Some(false) {
                    continue;
                }
                if let Some(t) = r.get("tag_name").and_then(serde_json::Value::as_str)
                    && t.starts_with(TAG_PREFIX)
                {
                    tags.push(t.to_owned());
                }
            }
            if list.len() < PER_PAGE {
                break;
            }
        }
        Ok(Some(tags))
    }

    fn fetch(&self, tag: Option<&str>, name: &str, dest: &Path) -> Result<()> {
        let tag = tag.ok_or_else(|| Error::Fetch(format!("{name}: no tag to fetch from")))?;
        let url = self.url(tag, name);
        let status = crate::exec::status(
            self.curl()
                .args(["--max-time", "600", "--max-filesize", "268435456", "-o"])
                .arg(dest)
                .arg(&url),
        )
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
    /// One release, files side by side; a tag asked for still has to match its signed `VERSION`.
    pub fn flat(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            tree: false,
        }
    }

    /// `<root>/<tag>/<name>`, laid out like the GitHub download URLs; every subdirectory is a published release.
    pub fn tree(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            tree: true,
        }
    }
}

impl Source for Dir {
    fn tags(&self) -> Result<Option<Vec<String>>> {
        if !self.tree {
            return Ok(None);
        }
        let rd = std::fs::read_dir(&self.root)
            .map_err(|e| Error::Fetch(format!("{}: {e}", self.root.display())))?;
        Ok(Some(
            rd.flatten()
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|t| t.starts_with(TAG_PREFIX))
                .collect(),
        ))
    }

    fn fetch(&self, tag: Option<&str>, name: &str, dest: &Path) -> Result<()> {
        let from = match (self.tree, tag) {
            (false, _) => self.root.join(name),
            (true, Some(tag)) => self.root.join(tag).join(name),
            (true, None) => return Err(Error::Fetch(format!("{name}: no tag to fetch from"))),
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
        let s = Https::new("https://github.com/o/r/releases/").unwrap();
        assert_eq!(
            s.url("ut-v1.0.0", "VERSION"),
            "https://github.com/o/r/releases/download/ut-v1.0.0/VERSION"
        );
        assert_eq!(s.api, "https://api.github.com/repos/o/r/releases");
        assert!(Https::new("http://github.com/o/r/releases").is_err());
        assert!(Https::new("https://example.invalid/releases").is_err());
        assert!(
            Https::with_urls("https://example.invalid/r", "https://example.invalid/api").is_ok()
        );
        assert!(
            Https::with_urls("https://example.invalid/r", "http://example.invalid/api").is_err()
        );
    }
}
