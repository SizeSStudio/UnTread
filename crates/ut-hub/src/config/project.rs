//! Stored project configuration (`projects.config_json` / `ut-project.yaml`) helpers for KB
//! directory ingest, external source routing, and timeline alias matching.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{looks_like_internal_id, sha256_hex};

const MAX_PROJECT_ALIASES_YAML_BYTES: u64 = 512 * 1024;

/// External project routing & alias overlay loaded from `$UT_HOME/config/project-aliases.yaml`.
///
/// Entries with a `slug` already present in `ut.db` augment that project's `aliases`, `channels`,
/// and `repos`; entries with a new `slug` register standalone routable project entities without
/// requiring a `ut.db` row or hardcoding instance-specific names in the repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectAliasesConfig {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub projects: Vec<ProjectAliasEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectAliasEntry {
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channels: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<String>,
}

/// Loads `$UT_HOME/config/project-aliases.yaml` if present; returns an empty config if missing.
pub fn load_project_aliases(path: &Path) -> Result<ProjectAliasesConfig, String> {
    if !path.exists() {
        return Ok(ProjectAliasesConfig::default());
    }
    let meta = std::fs::metadata(path)
        .map_err(|e| format!("reading metadata for {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "project aliases config is not a regular file: {}",
            path.display()
        ));
    }
    if meta.len() > MAX_PROJECT_ALIASES_YAML_BYTES {
        return Err(format!(
            "project aliases config {} exceeds {} bytes",
            path.display(),
            MAX_PROJECT_ALIASES_YAML_BYTES
        ));
    }
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("reading {}: {e}", path.display()))?;
    let mut cfg: ProjectAliasesConfig = serde_yaml_ng::from_str(&raw)
        .map_err(|e| format!("parsing {}: {e}", path.display()))?;
    for entry in &mut cfg.projects {
        entry.slug = entry.slug.trim().to_ascii_lowercase();
        entry.entity_id = entry
            .entity_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        entry.name = entry
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        entry.aliases = dedup_clean_strings(&entry.aliases, true);
        entry.channels = dedup_clean_strings(&entry.channels, true);
        entry.repos = entry
            .repos
            .iter()
            .map(|r| r.trim().trim_matches('/').to_ascii_lowercase())
            .filter(|r| !r.is_empty() && r.contains('/'))
            .fold(Vec::new(), |mut acc, r| {
                if !acc.contains(&r) {
                    acc.push(r);
                }
                acc
            });
    }
    cfg.projects.retain(|e| !e.slug.is_empty());
    Ok(cfg)
}

fn dedup_clean_strings(items: &[String], drop_internal_ids: bool) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in items {
        let s = raw.trim();
        if s.is_empty()
            || (drop_internal_ids && looks_like_internal_id(s))
            || out.iter().any(|x| x.eq_ignore_ascii_case(s))
        {
            continue;
        }
        out.push(s.to_owned());
    }
    out
}

/// Extracts a leading `[Channel Name]` prefix from a chat artifact title (e.g.
/// `[Harbor Ops Group] Alice: hello` -> `Harbor Ops Group`).
pub(crate) fn extract_bracket_channel(title: &str) -> Option<&str> {
    let trimmed = title.trim();
    let rest = trimmed.strip_prefix('[')?;
    let close = rest.find(']')?;
    let channel = rest[..close].trim();
    (channel.chars().count() >= 2).then_some(channel)
}

/// Lenient projection of `ut-project.yaml` / `projects.config_json` carrying only the fields
/// needed by KB ingest and external source collectors. Unknown fields from legacy configs are
/// ignored so existing `ut.db` rows deserialize without breakage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectFile {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub dirs: Vec<DirSpec>,
    #[serde(default)]
    pub sources: Vec<SourceSpec>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirSpec {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceSpec {
    Github {
        #[serde(default)]
        id: String,
        repo: String,
    },
    Gitlab {
        #[serde(default)]
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<String>,
        project: String,
    },
    FeishuChat {
        #[serde(default)]
        id: String,
        chat: String,
    },
    EmailLabel {
        #[serde(default)]
        id: String,
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<String>,
    },
}

/// Explicit repository and source bindings declared in `ut-project.yaml` (`sources:`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProjectSourceBindings {
    /// Normalized lowercase `owner/repo` or `group/project` identifiers from `github`/`gitlab` sources.
    pub repos: Vec<String>,
    /// Trimmed chat names or email labels from `feishu_chat`/`email_label` sources.
    pub channels: Vec<String>,
}

/// Extracts explicit repo/channel source bindings from a stored `projects.config_json`.
pub(crate) fn project_source_bindings(config_json: &str) -> ProjectSourceBindings {
    let Ok(file) = serde_json::from_str::<ProjectFile>(config_json) else {
        return ProjectSourceBindings::default();
    };
    let mut out = ProjectSourceBindings::default();
    for s in file.sources {
        match s {
            SourceSpec::Github { repo, .. } => {
                let norm = repo.trim().trim_matches('/').to_ascii_lowercase();
                if !norm.is_empty() && !out.repos.contains(&norm) {
                    out.repos.push(norm);
                }
            }
            SourceSpec::Gitlab { project, .. } => {
                let norm = project.trim().trim_matches('/').to_ascii_lowercase();
                if !norm.is_empty() && !out.repos.contains(&norm) {
                    out.repos.push(norm);
                }
            }
            SourceSpec::FeishuChat { chat, .. } => {
                let c = chat.trim();
                if !c.is_empty()
                    && !looks_like_internal_id(c)
                    && !out.channels.iter().any(|x| x.eq_ignore_ascii_case(c))
                {
                    out.channels.push(c.to_owned());
                }
            }
            SourceSpec::EmailLabel { label, .. } => {
                let l = label.trim();
                if !l.is_empty() && !out.channels.iter().any(|x| x.eq_ignore_ascii_case(l)) {
                    out.channels.push(l.to_owned());
                }
            }
        }
    }
    out
}

/// `aliases` of a stored project file (`projects.config_json`), trimmed, internal-id-shaped ones dropped.
pub(crate) fn project_aliases(config_json: &str) -> Vec<String> {
    serde_json::from_str::<ProjectFile>(config_json)
        .map(|f| {
            let mut out: Vec<String> = Vec::new();
            for a in f.aliases {
                let a = a.trim();
                if !a.is_empty()
                    && !looks_like_internal_id(a)
                    && !out.iter().any(|o| o.eq_ignore_ascii_case(a))
                {
                    out.push(a.to_owned());
                }
            }
            out
        })
        .unwrap_or_default()
}

/// Whether `text` mentions `alias`, case-insensitively. An alias that starts (ends) with an ASCII letter
/// or digit must not sit right after (before) another one, so `port` does not hit `report` and `PRJ-9001`
/// does not hit `PRJ-90011`, while underscore-delimited tokens like `Report_POF` still match `POF`;
/// CJK has no word gaps, so a CJK edge matches anywhere.
pub(crate) fn mentions_alias(text: &str, alias: &str) -> bool {
    alias_matches(text, alias, false)
}

/// Like [`mentions_alias`], but ignores a match that is part of an `@name` token.
#[cfg(test)]
pub(crate) fn mentions_alias_outside_at_name(text: &str, alias: &str) -> bool {
    alias_matches(text, alias, true)
}

fn alias_matches(text: &str, alias: &str, exclude_at_names: bool) -> bool {
    let alias = alias.trim().to_lowercase();
    if alias.is_empty() {
        return false;
    }
    let text = text.to_lowercase();
    let word = |c: char| c.is_ascii_alphanumeric();
    let head_word = alias.chars().next().is_some_and(word);
    let tail_word = alias.chars().next_back().is_some_and(word);
    text.match_indices(alias.as_str()).any(|(i, m)| {
        let before_ok = !head_word || !text[..i].chars().next_back().is_some_and(word);
        let after_ok = !tail_word || !text[i + m.len()..].chars().next().is_some_and(word);
        before_ok && after_ok && (!exclude_at_names || !inside_at_name(&text, i))
    })
}

fn inside_at_name(text: &str, match_start: usize) -> bool {
    let mut start = match_start;
    while start > 0 {
        let Some((prev, ch)) = text[..start].char_indices().next_back() else {
            break;
        };
        if ch.is_alphanumeric() || ch == '_' {
            start = prev;
        } else {
            break;
        }
    }
    start > 0
        && text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c == '@' || c == '＠')
}

/// Derives a valid slug (`1..=64` of `a-z`, `0-9`, `-`) from an arbitrary project name.
pub fn slug_from_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        format!("p-{}", &sha256_hex(name.as_bytes())[..8])
    } else {
        out.chars()
            .take(64)
            .collect::<String>()
            .trim_end_matches('-')
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_mentions_respect_ascii_word_edges() {
        assert!(mentions_alias("Re: prj-9001 交付清单", "PRJ-9001"));
        assert!(mentions_alias("（PRJ-9001）", "PRJ-9001"));
        assert!(!mentions_alias("PRJ-90011 is another one", "PRJ-9001"));
        assert!(!mentions_alias("weekly report", "port"));
        assert!(mentions_alias("port 3 is closed", "port"));
        assert!(mentions_alias("关于码头甲二期的排班", "码头甲"));
        assert!(mentions_alias("Dock-Alpha码头", "dock-alpha"));
        assert!(mentions_alias("Analytics_POF daily report", "POF"));
        assert!(mentions_alias("AT_CHECKPOINT_AQCT_20261219", "AQCT"));
        assert!(!mentions_alias("Analytics_POF2 daily report", "POF"));
        assert!(!mentions_alias("anything", "  "));
        assert!(!mentions_alias_outside_at_name("@林晨星，今天确认", "晨星"));
        assert!(!mentions_alias_outside_at_name("＠林晨星（已读）", "晨星"));
        assert!(mentions_alias_outside_at_name("请晨星项目今天确认", "晨星"));
        assert!(mentions_alias_outside_at_name(
            "@林晨，晨星项目已更新",
            "晨星"
        ));
        let cfg = serde_json::json!({
            "version": 1, "name": "x",
            "aliases": [" PRJ-9001 ", "prj-9001", "oc_0123456789abcdef", ""]
        })
        .to_string();
        assert_eq!(project_aliases(&cfg), vec!["PRJ-9001"]);
        assert!(project_aliases("not json").is_empty());
    }

    #[test]
    fn slug_derivation_handles_ascii_and_cjk() {
        assert_eq!(slug_from_name("Harbor Roster v2!"), "harbor-roster-v2");
        let s = slug_from_name("港口排班");
        assert!(s.starts_with("p-") && s.len() == 10, "{s}");
        assert_eq!(slug_from_name("港口排班"), s);
    }

    #[test]
    fn lenient_project_file_ignores_legacy_execution_fields() {
        let legacy_json = serde_json::json!({
            "version": 1,
            "name": "Alpha",
            "aliases": ["ALPHA-1"],
            "dirs": [{ "path": "docs", "kind": "docs", "branch": "main" }],
            "sources": [
                { "kind": "github", "id": "gh", "repo": "Example/Alpha", "issues": { "state": "open" } },
                { "kind": "feishu_chat", "id": "fc", "chat": "Alpha 交付群" }
            ],
            "patrol": { "every": "2h" },
            "actions": [{ "id": "build", "title": "Build" }],
            "outbound": []
        })
        .to_string();
        let file: ProjectFile = serde_json::from_str(&legacy_json).unwrap();
        assert_eq!(file.dirs.len(), 1);
        assert_eq!(file.dirs[0].path, "docs");
        let bindings = project_source_bindings(&legacy_json);
        assert_eq!(bindings.repos, vec!["example/alpha"]);
        assert_eq!(bindings.channels, vec!["Alpha 交付群"]);
    }

    #[test]
    fn extract_bracket_channel_and_project_aliases_yaml_loader() {
        assert_eq!(
            extract_bracket_channel("[Alpha Ops Group] Alice: status update"),
            Some("Alpha Ops Group")
        );
        assert_eq!(
            extract_bracket_channel("[【内部】Harbor 交付群] Bob: done"),
            Some("【内部】Harbor 交付群")
        );
        assert_eq!(extract_bracket_channel("Plain subject line"), None);

        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("project-aliases.yaml");
        assert!(load_project_aliases(&path).unwrap().projects.is_empty());

        std::fs::write(
            &path,
            r#"
version: 1
projects:
  - slug: Harbor-South
    name: Harbor South Operations
    aliases: ["Harbor South", "HS-OPS", "harbor south", "oc_0123456789abcdef"]
    channels: ["Harbor South Sync"]
    repos: ["Acme/Harbor-South", "acme/harbor-south"]
"#,
        )
        .unwrap();
        let loaded = load_project_aliases(&path).unwrap();
        assert_eq!(loaded.projects.len(), 1);
        let p = &loaded.projects[0];
        assert_eq!(p.slug, "harbor-south");
        assert_eq!(p.aliases, vec!["Harbor South", "HS-OPS"]);
        assert_eq!(p.channels, vec!["Harbor South Sync"]);
        assert_eq!(p.repos, vec!["acme/harbor-south"]);
    }
}
