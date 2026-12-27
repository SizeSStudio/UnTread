//! The one place external source items are written: `ut-kb.sqlite` (artifact + chunks + FTS + event)
//! and, for work items tied to one project, that project's timeline in `ut.db`.
//!
//! Rules every collector gets for free:
//! - Idempotent: artifacts by `id`, KB events by `event_key = src:<id>`, project events by a hash of `id`.
//!   An unchanged item writes nothing.
//! - Domain isolation: a `personal` item is always `personal:*` + `private_self`, never attributed to a
//!   project, never on a timeline, so `WorkOnly` scopes cannot see it.
//! - Anti-laundering: nothing here touches KB `claims`. A mail or a PR is evidence of what someone said,
//!   not a fact the KB asserts.

use std::collections::BTreeSet;
use std::path::Path;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use ut_kb::model::Sensitivity;
use ut_kb::store::{
    Store as KbStore, StoreError as KbStoreError, index_chunk_fts, unindex_chunk_fts,
};

use super::SourceError;
use super::config::{EventSinkConfig, SourceDomain};
use super::digest::{self, ArchiveDocument};
use super::event_sink::{self, MAX_EVENT_TEXT_BYTES, SinkEvent, SinkOp, truncate_utf8_bytes};
use super::hubdb::HubDb;
use crate::config::project::{
    ProjectAliasesConfig, ProjectSourceBindings, extract_bracket_channel, load_project_aliases,
    mentions_alias, project_aliases, project_source_bindings,
};
use crate::store::{ChangeOp, EntityKind, entity_str};

/// Body text kept per item in KB chunks/FTS; lossless copies are archived on disk.
pub const MAX_BODY_BYTES: usize = 32 * 1024;
const MAX_TITLE_CHARS: usize = 200;
const MAX_SUMMARY_CHARS: usize = 280;
const MAX_QUOTE_CHARS: usize = 1600;
const PROJECT_EVENT_CATEGORIES: [&str; 6] = [
    "decision",
    "blocker",
    "progress",
    "milestone",
    "note",
    "other",
];

/// One normalized item from any collector.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceItem {
    /// Stable, namespaced id (`feishu:mail:<id>`, `github:pr:<repo>#<n>`, `plugin:<p>:<id>`): the KB
    /// artifact id and the `src:<id>` event key.
    pub id: String,
    /// `feishu_mail`, `git_pr`, `git_issue`, `git_activity`, `git_commit`, `external_item`, …
    pub kind: String,
    pub title: String,
    pub summary: String,
    /// Empty = event only (no artifact, no chunks).
    pub body: String,
    pub url: Option<String>,
    /// Unix ms; `None` = now.
    pub ts_ms: Option<i64>,
    pub domain: SourceDomain,
    /// A project id, slug, name or alias, or free text mentioning one.
    pub project_hint: Option<String>,
    /// `decision | blocker | progress | milestone | note | other`; anything else is dropped.
    pub category: Option<String>,
    /// Also put it on the matched project's timeline (`ut.db` `project_events`).
    pub emit_project_event: bool,
    /// Optional explicit sensitivity (`private_self` | `standard` | `public_work`).
    /// `SourceDomain::Personal` and `chat_type == "p2p"` always enforce `PrivateSelf`.
    pub sensitivity: Option<Sensitivity>,
    /// Optional conversation/chat identifier (e.g. Feishu `oc_...`).
    pub chat_id: Option<String>,
    /// Optional conversation kind (`p2p`, `group`, or empty).
    pub chat_type: Option<String>,
    /// Optional sender identifier (e.g. Feishu `ou_...`).
    pub sender_id: Option<String>,
    /// Optional human-readable sender name.
    pub sender_name: Option<String>,
    /// Optional upstream message identifier (e.g. Feishu `om_...` or mail id).
    pub message_id: Option<String>,
    /// Optional incremental text for `event_sink` (falls back to `raw_body`/`summary`).
    pub sink_text: Option<String>,
    /// Whether to emit a real-time `SinkEvent` (default `true`; `Some(false)` still persists to KB).
    pub emit_sink_event: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WriteReport {
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
    /// Items attributed to a project.
    pub attributed: u64,
    pub project_events: u64,
}

impl WriteReport {
    pub fn add(&mut self, o: &Self) {
        self.added += o.added;
        self.updated += o.updated;
        self.unchanged += o.unchanged;
        self.attributed += o.attributed;
        self.project_events += o.project_events;
    }
}

/// An active project as attribution sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectRef {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub aliases: Vec<String>,
    pub root_path: String,
    pub config_json: Option<String>,
    /// Optional explicit KB entity ID (defaults to `ent:proj:<slug>` when `None`).
    pub entity_id: Option<String>,
    /// Extra `owner/repo` bindings merged from `$UT_HOME/config/project-aliases.yaml`.
    pub extra_repos: Vec<String>,
    /// Extra channel/chat names merged from `$UT_HOME/config/project-aliases.yaml`.
    pub extra_channels: Vec<String>,
}

/// Short 2–3 character ASCII words that are too generic to match free text as project acronyms.
const SHORT_ASCII_STOPWORDS: &[&str] = &[
    "to", "in", "on", "at", "by", "is", "it", "or", "as", "an", "of", "be", "do", "no", "so", "up",
    "we", "he", "me", "us", "if", "my", "re", "fw", "cc", "am", "pm", "ok", "id", "pr", "mr", "go",
    "vs", "the", "and", "for", "are", "but", "not", "you", "all", "can", "was", "one", "our",
    "out", "new", "now", "see", "via", "per", "api", "ops", "dev", "doc", "fix", "add", "log",
    "run", "set", "web", "app", "src", "git", "bot", "job", "key", "url", "pdf", "ppt", "csv",
    "xml", "sql", "env", "tmp", "var",
];

/// Long enough to mean something in free text. Allows 2–3 char ASCII project acronyms/codes
/// (e.g. `PoF`, `PNC`, `PSA`, `TLD`, `AA`, `CHI`, `CRA`, `EY`, `EL4`) at word boundaries while
/// rejecting pure numeric slugs (e.g. `"20"`) and common stopwords.
fn distinctive(key: &str) -> bool {
    let k = key.trim();
    let n = k.chars().count();
    if !k.is_ascii() {
        return n >= 2;
    }
    if n < 2 {
        return false;
    }
    if !k.bytes().any(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    if n >= 4 {
        return true;
    }
    !SHORT_ASCII_STOPWORDS.contains(&k.to_ascii_lowercase().as_str())
}

/// True for structured project code aliases such as `PRJ-01`, `PRJ-9001`, `PRJ25077`, `RZ-4412`,
/// `BO2600303` (ASCII identifier >= 4 chars containing both letters and digits).
fn is_structured_project_code(key: &str) -> bool {
    let k = key.trim();
    k.len() >= 4
        && k.is_ascii()
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && k.bytes().any(|b| b.is_ascii_alphabetic())
        && k.bytes().any(|b| b.is_ascii_digit())
}

fn normalize_repo_ref(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) || !trimmed.contains('/') {
        return None;
    }
    let parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    Some(parts.join("/").to_ascii_lowercase())
}

impl ProjectRef {
    /// Canonical KB entity ID (`ent:proj:<slug>` unless explicitly overridden in alias config).
    pub fn kb_entity_id(&self) -> String {
        self.entity_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("ent:proj:{}", self.slug))
    }

    fn source_bindings(&self) -> ProjectSourceBindings {
        let mut out = self
            .config_json
            .as_deref()
            .map(project_source_bindings)
            .unwrap_or_default();
        for r in &self.extra_repos {
            let norm = r.trim().trim_matches('/').to_ascii_lowercase();
            if !norm.is_empty() && !out.repos.contains(&norm) {
                out.repos.push(norm);
            }
        }
        for c in &self.extra_channels {
            let trimmed = c.trim();
            if !trimmed.is_empty() && !out.channels.iter().any(|x| x.eq_ignore_ascii_case(trimmed))
            {
                out.channels.push(trimmed.to_owned());
            }
        }
        out
    }
    fn id_or_slug_keys(&self) -> [&str; 2] {
        [self.id.as_str(), self.slug.as_str()]
    }
    fn name_and_alias_keys(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.name.as_str()).chain(self.aliases.iter().map(String::as_str))
    }
    fn code_and_slug_keys(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.slug.as_str())
            .filter(|k| distinctive(k))
            .chain(
                self.aliases
                    .iter()
                    .map(String::as_str)
                    .filter(|k| is_structured_project_code(k)),
            )
    }
    fn text_keys(&self) -> impl Iterator<Item = &str> {
        [self.slug.as_str(), self.name.as_str()]
            .into_iter()
            .chain(self.aliases.iter().map(String::as_str))
            .filter(|k| distinctive(k))
    }
}

#[derive(Debug, Clone, Default)]
pub struct ProjectIndex {
    pub projects: Vec<ProjectRef>,
}

enum TierMatch<'a> {
    None,
    One(&'a ProjectRef),
    Tie,
}

fn pick_unique<'a>(hits: Vec<&'a ProjectRef>) -> TierMatch<'a> {
    match hits.as_slice() {
        [] => TierMatch::None,
        [one] => TierMatch::One(one),
        _ => TierMatch::Tie,
    }
}

impl ProjectIndex {
    /// Active projects from `ut.db`; an older database without `projects` is an empty index.
    pub fn load(c: &Connection) -> rusqlite::Result<Self> {
        let exists: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='projects')",
            [],
            |r| r.get(0),
        )?;
        if !exists {
            return Ok(Self::default());
        }
        let mut st = c.prepare(
            "SELECT id, slug, name, root_path, config_json FROM projects
             WHERE archived_at IS NULL ORDER BY slug",
        )?;
        let projects = st
            .query_map([], |r| {
                let config_json: Option<String> = r.get(4)?;
                Ok(ProjectRef {
                    id: r.get(0)?,
                    slug: r.get(1)?,
                    name: r.get(2)?,
                    aliases: config_json
                        .as_deref()
                        .map(project_aliases)
                        .unwrap_or_default(),
                    root_path: r.get(3)?,
                    config_json,
                    entity_id: None,
                    extra_repos: Vec::new(),
                    extra_channels: Vec::new(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Self { projects })
    }

    /// Merges external project routing & alias definitions (`$UT_HOME/config/project-aliases.yaml`)
    /// into this index. Entries matching an existing `slug` augment its aliases/channels/repos;
    /// new slugs become standalone routable projects (works even without `ut.db`).
    pub fn merge_aliases_config(&mut self, cfg: &ProjectAliasesConfig) {
        for entry in &cfg.projects {
            let slug = entry.slug.trim().to_ascii_lowercase();
            if slug.is_empty() {
                continue;
            }
            if let Some(existing) = self
                .projects
                .iter_mut()
                .find(|p| p.slug.eq_ignore_ascii_case(&slug))
            {
                if existing.entity_id.is_none() && entry.entity_id.is_some() {
                    existing.entity_id = entry.entity_id.clone();
                }
                if existing.name.trim().is_empty()
                    && let Some(name) = &entry.name
                {
                    existing.name = name.clone();
                }
                for a in &entry.aliases {
                    if !existing.aliases.iter().any(|x| x.eq_ignore_ascii_case(a)) {
                        existing.aliases.push(a.clone());
                    }
                }
                for c in &entry.channels {
                    if !existing
                        .extra_channels
                        .iter()
                        .any(|x| x.eq_ignore_ascii_case(c))
                    {
                        existing.extra_channels.push(c.clone());
                    }
                }
                for r in &entry.repos {
                    if !existing
                        .extra_repos
                        .iter()
                        .any(|x| x.eq_ignore_ascii_case(r))
                    {
                        existing.extra_repos.push(r.clone());
                    }
                }
            } else {
                let name = entry.name.clone().unwrap_or_else(|| slug.clone());
                self.projects.push(ProjectRef {
                    id: format!("alias:{slug}"),
                    slug,
                    name,
                    aliases: entry.aliases.clone(),
                    root_path: String::new(),
                    config_json: None,
                    entity_id: entry.entity_id.clone(),
                    extra_repos: entry.repos.clone(),
                    extra_channels: entry.channels.clone(),
                });
            }
        }
    }

    /// Loads active projects from `ut.db` (if present) and overlays `$UT_HOME/config/project-aliases.yaml`
    /// plus an optional explicit alias file path.
    pub fn load_for_home(
        home: &Path,
        hub: Option<&HubDb>,
        extra_aliases: Option<&Path>,
    ) -> Result<Self, String> {
        let mut idx = match hub {
            Some(h) => h
                .read(Self::load)
                .map_err(|e| format!("reading projects from ut.db: {e}"))?,
            None => Self::default(),
        };
        let default_aliases = home.join("config").join("project-aliases.yaml");
        if default_aliases.exists() {
            let cfg = load_project_aliases(&default_aliases)?;
            idx.merge_aliases_config(&cfg);
        }
        if let Some(extra) = extra_aliases
            && extra != default_aliases
        {
            if !extra.exists() {
                return Err(format!("project aliases file not found: {}", extra.display()));
            }
            let cfg = load_project_aliases(extra)?;
            idx.merge_aliases_config(&cfg);
        }
        Ok(idx)
    }

    /// Resolves a single project using priority tiers:
    /// 1. Explicit repo/source binding (`sources:` `github`/`gitlab`/`feishu_chat`/`email_label`);
    /// 2. Exact project id/slug > exact name/alias > repo basename of `owner/repo` hint;
    /// 3. Free-text mention in `hint` (code/slug > distinctive alias);
    /// 4. Mention in `title` (code/slug > distinctive alias);
    /// 5. Mention in `body` (code/slug > distinctive alias, only when `title` had no matches).
    ///
    /// Genuine ties at the winning tier return `None` so callers fall back to `work:main`.
    pub fn resolve(&self, hint: Option<&str>, text: &str) -> Option<&ProjectRef> {
        let (title, body) = text.split_once('\n').unwrap_or((text, ""));
        self.resolve_parts(hint, title, body)
    }

    /// Structured form of [`Self::resolve`] keeping `title` and `body` separate for disambiguation.
    pub fn resolve_parts(
        &self,
        hint: Option<&str>,
        title: &str,
        body: &str,
    ) -> Option<&ProjectRef> {
        if self.projects.is_empty() {
            return None;
        }
        let bindings: Vec<ProjectSourceBindings> = self
            .projects
            .iter()
            .map(ProjectRef::source_bindings)
            .collect();
        let hint = hint.map(str::trim).filter(|h| !h.is_empty());

        // Tier 1: Explicit repo / source binding from `ut-project.yaml` (`sources:`) or
        // `$UT_HOME/config/project-aliases.yaml` (`channels:` / `repos:`).
        if let Some(h) = hint {
            let h_repo = normalize_repo_ref(h);
            let matched: Vec<&ProjectRef> = self
                .projects
                .iter()
                .zip(&bindings)
                .filter(|(_, b)| {
                    h_repo
                        .as_deref()
                        .is_some_and(|r| b.repos.iter().any(|br| br == r))
                        || b.channels.iter().any(|c| c.eq_ignore_ascii_case(h))
                })
                .map(|(p, _)| p)
                .collect();
            match pick_unique(matched) {
                TierMatch::One(p) => return Some(p),
                TierMatch::Tie => return None,
                TierMatch::None => {}
            }
        }
        if let Some(channel) = extract_bracket_channel(title) {
            let matched: Vec<&ProjectRef> = self
                .projects
                .iter()
                .zip(&bindings)
                .filter(|(_, b)| b.channels.iter().any(|c| c.eq_ignore_ascii_case(channel)))
                .map(|(p, _)| p)
                .collect();
            match pick_unique(matched) {
                TierMatch::One(p) => return Some(p),
                TierMatch::Tie => return None,
                TierMatch::None => {}
            }
        }
        for field in [title, body] {
            let field = field.trim();
            if field.is_empty() {
                continue;
            }
            let matched: Vec<&ProjectRef> = self
                .projects
                .iter()
                .zip(&bindings)
                .filter(|(_, b)| b.repos.iter().any(|r| mentions_alias(field, r)))
                .map(|(p, _)| p)
                .collect();
            match pick_unique(matched) {
                TierMatch::One(p) => return Some(p),
                TierMatch::Tie => return None,
                TierMatch::None => {}
            }
        }

        // Tier 2: Exact id/slug/kb_entity_id, exact name/alias, or repo segment of `owner/repo` in `hint`.
        if let Some(h) = hint {
            match pick_unique(
                self.projects
                    .iter()
                    .filter(|p| {
                        p.id_or_slug_keys()
                            .into_iter()
                            .any(|k| !k.trim().is_empty() && k.trim().eq_ignore_ascii_case(h))
                            || p.kb_entity_id().eq_ignore_ascii_case(h)
                    })
                    .collect(),
            ) {
                TierMatch::One(p) => return Some(p),
                TierMatch::Tie => return None,
                TierMatch::None => {}
            }
            match pick_unique(
                self.projects
                    .iter()
                    .filter(|p| {
                        p.name_and_alias_keys()
                            .any(|k| !k.trim().is_empty() && k.trim().eq_ignore_ascii_case(h))
                    })
                    .collect(),
            ) {
                TierMatch::One(p) => return Some(p),
                TierMatch::Tie => return None,
                TierMatch::None => {}
            }
            // For `owner/repo` hints (e.g. `SizeSStudio/UnTread`), match the repo segment first so
            // an org alias on another project (`sizesstudio`) never collides and drops the item.
            if let Some(norm_repo) = normalize_repo_ref(h)
                && let Some(repo_name) = norm_repo.rsplit('/').next()
            {
                match pick_unique(
                    self.projects
                        .iter()
                        .filter(|p| {
                            p.id_or_slug_keys().into_iter().any(|k| {
                                !k.trim().is_empty() && k.trim().eq_ignore_ascii_case(repo_name)
                            })
                        })
                        .collect(),
                ) {
                    TierMatch::One(p) => return Some(p),
                    TierMatch::Tie => return None,
                    TierMatch::None => {}
                }
                match pick_unique(
                    self.projects
                        .iter()
                        .filter(|p| {
                            p.name_and_alias_keys().any(|k| {
                                !k.trim().is_empty() && k.trim().eq_ignore_ascii_case(repo_name)
                            })
                        })
                        .collect(),
                ) {
                    TierMatch::One(p) => return Some(p),
                    TierMatch::Tie => return None,
                    TierMatch::None => {}
                }
            }
        }

        // Tiers 3 -> 4 -> 5: mention in `hint`, then `title`, then `body`.
        // Within each field, exact project code/slug outranks general aliases.
        for field in [hint.unwrap_or(""), title, body] {
            let field = field.trim();
            if field.is_empty() {
                continue;
            }
            match pick_unique(
                self.projects
                    .iter()
                    .filter(|p| p.code_and_slug_keys().any(|k| mentions_alias(field, k)))
                    .collect(),
            ) {
                TierMatch::One(p) => return Some(p),
                TierMatch::Tie => return None,
                TierMatch::None => {}
            }
            match pick_unique(
                self.projects
                    .iter()
                    .filter(|p| p.text_keys().any(|k| mentions_alias(field, k)))
                    .collect(),
            ) {
                TierMatch::One(p) => return Some(p),
                TierMatch::Tie => return None,
                TierMatch::None => {}
            }
        }
        None
    }
}

/// Where an item goes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Placement {
    domain: String,
    sensitivity: Sensitivity,
    project: Option<ProjectRef>,
}

fn personal_domain(kind: &str) -> &'static str {
    let low = kind.trim().to_ascii_lowercase();
    if low.contains("mail") {
        "personal:mail"
    } else if low == "wechat_article" {
        "archive:wechat_article"
    } else if low == "wechat_intel" {
        "personal:wechat_intel"
    } else if low.starts_with("wechat") {
        "personal:wechat"
    } else if low == "personal_context" {
        "personal:context"
    } else if matches!(
        low.as_str(),
        "personal_wiki" | "personal_case" | "personal_writing" | "personal_doc"
    ) {
        "personal:wiki"
    } else if matches!(low.as_str(), "personal_me" | "personal_profile") {
        "personal:profile"
    } else if matches!(low.as_str(), "alma_xiaomi_memory" | "alma_xiaomi_session") {
        "personal:xiaomi"
    } else if matches!(low.as_str(), "alma_memory" | "alma_bot_memory" | "alma_note") {
        "personal:alma_memory"
    } else if matches!(
        low.as_str(),
        "alma_activity_summary" | "alma_activity_session"
    ) {
        "personal:activity"
    } else if low == "alma_room_decision" {
        "personal:room_decision"
    } else if low == "local_session" {
        "personal:sessions"
    } else {
        "personal:source"
    }
}

fn is_local_disk_origin(item: &SourceItem) -> bool {
    let has_file_url = item
        .url
        .as_deref()
        .is_some_and(|u| u.trim().starts_with("file://"));
    if !has_file_url {
        return false;
    }
    let low = item.kind.trim().to_ascii_lowercase();
    low.starts_with("personal_") || low == "alma_note"
}

fn place(item: &SourceItem, projects: &ProjectIndex) -> Placement {
    match item.domain {
        // Never attributed, never `work:*`, whatever the hint or sensitivity says.
        SourceDomain::Personal => Placement {
            domain: personal_domain(&item.kind).to_owned(),
            sensitivity: Sensitivity::PrivateSelf,
            project: None,
        },
        SourceDomain::Work => {
            // Hard isolation invariant: 1:1 P2P messages and all WeChat DMs always remain
            // `private_self` so `AccessScope::WorkOnly` can never read them.
            let kind_low = item.kind.trim().to_ascii_lowercase();
            let is_wechat_dm = kind_low == "wechat_dm";
            let is_wechat = kind_low.starts_with("wechat");
            let is_p2p = item.chat_type.as_deref().is_some_and(|t| {
                matches!(
                    t.trim().to_ascii_lowercase().as_str(),
                    "p2p" | "dm" | "private"
                )
            });
            let sensitivity = if is_p2p || is_wechat_dm {
                Sensitivity::PrivateSelf
            } else {
                item.sensitivity.unwrap_or(Sensitivity::Standard)
            };
            // Fail-closed isolation for private Feishu docs, all WeChat DMs, and any private
            // WeChat group/intel/article items: keep them in `personal:*` with `entity_id = NULL`.
            if is_wechat_dm
                || (sensitivity == Sensitivity::PrivateSelf
                    && (kind_low == "feishu_doc" || is_wechat))
            {
                return Placement {
                    domain: personal_domain(&item.kind).to_owned(),
                    sensitivity: Sensitivity::PrivateSelf,
                    project: None,
                };
            }
            let body_for_routing = if item.summary.trim().is_empty() {
                item.body.as_str()
            } else {
                item.summary.as_str()
            };
            // High-volume `wechat_intel` groups configured as work stay in `work:intel:wechat`
            // without auto-polluting P0 project boards unless an explicit `project_hint` is set.
            let project = if kind_low == "wechat_intel" && item.project_hint.is_none() {
                None
            } else {
                projects
                    .resolve_parts(item.project_hint.as_deref(), &item.title, body_for_routing)
                    .cloned()
            };
            let domain = project.as_ref().map_or_else(
                || {
                    if kind_low == "wechat_article" || kind_low == "wechat_intel" {
                        "work:intel:wechat".to_owned()
                    } else {
                        "work:main".to_owned()
                    }
                },
                |p| format!("work:project:{}", p.slug),
            );
            Placement {
                domain,
                sensitivity,
                project,
            }
        }
    }
}

fn clip(s: &str, max_chars: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn clip_bytes(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n\n…(truncated)", &s[..end])
}

fn category(item: &SourceItem) -> Option<String> {
    item.category
        .as_deref()
        .map(|c| c.trim().to_ascii_lowercase())
        .filter(|c| PROJECT_EVENT_CATEGORIES.contains(&c.as_str()))
}

fn iso(ms: i64) -> String {
    jiff::Timestamp::from_millisecond(ms).map_or_else(|_| ms.to_string(), |t| t.to_string())
}

fn sha_hex(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p.as_bytes());
        h.update([0x1f]);
    }
    hex::encode(h.finalize())
}

/// Strips volatile poll/snapshot heartbeat lines (e.g. `数据快照时间：...`) when computing the
/// content-deduplication hash so periodic heartbeats do not cause full rewrites when substantive
/// content is unchanged.
fn dedupe_body(body: &str) -> String {
    body.lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.starts_with("数据快照时间：") && !trimmed.starts_with("数据快照时间:")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Deterministic `project_events.id` for a source item.
pub fn project_event_id(item_id: &str) -> String {
    format!("pe_src_{}", &sha_hex(&[item_id])[..16])
}

fn mount_id(kind: &str) -> String {
    match kind.trim().to_ascii_lowercase().as_str() {
        "personal_context" => "personal-context".to_owned(),
        "personal_wiki" => "personal-wiki".to_owned(),
        _ => format!("source:{kind}"),
    }
}

/// Opens (creating if needed) `kb_db`, resolves projects from `hub` and writes `items`. One KB transaction
/// for the batch, then one `ut.db` transaction for the project events it produced.
pub fn upsert_source_records(
    kb_db: &Path,
    hub: Option<&HubDb>,
    items: &[SourceItem],
) -> Result<WriteReport, SourceError> {
    upsert_source_records_with_sink(kb_db, hub, items, None)
}

/// Same as [`upsert_source_records`], plus optional "Single Capture, Dual Consumers" `event_sink`.
/// Only genuinely `added` or substantively `updated` items emit sink events (never `unchanged` or
/// skipped items), and sink failures log `tracing::warn!` without rolling back or failing ingestion.
pub fn upsert_source_records_with_sink(
    kb_db: &Path,
    hub: Option<&HubDb>,
    items: &[SourceItem],
    event_sink: Option<&EventSinkConfig>,
) -> Result<WriteReport, SourceError> {
    if items.is_empty() {
        return Ok(WriteReport::default());
    }
    let projects = if items.iter().any(|i| i.domain == SourceDomain::Work) {
        let mut idx = match hub {
            Some(h) => h.read(ProjectIndex::load)?,
            None => ProjectIndex::default(),
        };
        if let Some(home) = kb_db.parent() {
            let aliases_path = home.join("config").join("project-aliases.yaml");
            match load_project_aliases(&aliases_path) {
                Ok(cfg) if !cfg.projects.is_empty() => idx.merge_aliases_config(&cfg),
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(
                        path = %aliases_path.display(),
                        error = %err,
                        "loading project-aliases.yaml failed; continuing with ut.db projects only"
                    );
                }
            }
        }
        idx
    } else {
        ProjectIndex::default()
    };
    let kb = open_or_create_kb(kb_db)?;
    let KbUpsertOutcome {
        mut report,
        timeline,
        removed,
        emitted,
    } = upsert_into_kb(kb_db, &kb, &projects, items)?;
    if let Some(h) = hub
        && (!timeline.is_empty() || !removed.is_empty())
    {
        report.project_events = h.write(move |c, now| {
            let added = write_project_events(c, now, &timeline)?;
            let deleted = delete_project_events(c, now, &removed)?;
            Ok(added + deleted)
        })?;
    }
    if let Some(sink) = event_sink.filter(|s| s.is_active())
        && !emitted.is_empty()
    {
        event_sink::emit_events(sink, &emitted);
    }
    Ok(report)
}

/// Single-item form of [`upsert_source_records`].
pub fn upsert_source_record(
    kb_db: &Path,
    hub: Option<&HubDb>,
    item: &SourceItem,
) -> Result<WriteReport, SourceError> {
    upsert_source_records(kb_db, hub, std::slice::from_ref(item))
}

/// Single-item form of [`upsert_source_records_with_sink`].
pub fn upsert_source_record_with_sink(
    kb_db: &Path,
    hub: Option<&HubDb>,
    item: &SourceItem,
    event_sink: Option<&EventSinkConfig>,
) -> Result<WriteReport, SourceError> {
    upsert_source_records_with_sink(kb_db, hub, std::slice::from_ref(item), event_sink)
}

pub(crate) fn open_or_create_kb(kb_db: &Path) -> Result<KbStore, SourceError> {
    match KbStore::open(kb_db) {
        Ok(s) => Ok(s),
        Err(KbStoreError::Missing(_)) => Ok(KbStore::create(kb_db)?),
        Err(e) => Err(e.into()),
    }
}

/// A project event to write after the KB commit.
#[derive(Debug, Clone)]
struct TimelineRow {
    id: String,
    project_id: String,
    category: String,
    title: String,
    summary: String,
    source: String,
    quote: Option<String>,
    source_path: Option<String>,
    source_url: Option<String>,
    occurred_at: i64,
    /// When the KB item itself was unchanged, keep any existing `occurred_at` on conflict so
    /// polling timestamp drift does not churn `project_events` or `change_log`.
    preserve_existing_occurred_at: bool,
}

struct KbUpsertOutcome {
    report: WriteReport,
    timeline: Vec<TimelineRow>,
    removed: BTreeSet<String>,
    emitted: Vec<SinkEvent>,
}

fn upsert_into_kb(
    kb_db: &Path,
    kb: &KbStore,
    projects: &ProjectIndex,
    items: &[SourceItem],
) -> Result<KbUpsertOutcome, SourceError> {
    let now_ms = crate::store::now_ms();
    let mut timeline = Vec::new();
    let mut removed = BTreeSet::new();
    let mut emitted = Vec::new();
    let report = kb.transaction(|tx| {
        let mut report = WriteReport::default();
        let mut mounts = BTreeSet::new();
        for item in items {
            if item.id.trim().is_empty() || item.title.trim().is_empty() {
                continue;
            }
            let p = place(item, projects);
            let entity = match &p.project {
                Some(proj) => Some(upsert_entity(tx, proj, now_ms)?),
                None => None,
            };
            if p.project.is_some() {
                report.attributed += 1;
            }
            let ts = item.ts_ms.unwrap_or(now_ms);
            let mtime_secs = ts.div_euclid(1000);
            let title = clip(&item.title, MAX_TITLE_CHARS);
            let raw_body = item.body.trim();
            let summary = if !raw_body.is_empty()
                && digest::needs_distillation(&item.summary, &title)
            {
                digest::distill_summary(&title, raw_body, &item.summary, MAX_SUMMARY_CHARS)
            } else if item.summary.trim().is_empty() {
                title.clone()
            } else {
                clip(&item.summary, MAX_SUMMARY_CHARS)
            };
            let quote = if raw_body.is_empty() {
                None
            } else {
                digest::distill_excerpt(&title, raw_body, MAX_QUOTE_CHARS)
            };
            let body = clip_bytes(raw_body, MAX_BODY_BYTES);
            let cat = category(item);
            let event_kind = cat.clone().unwrap_or_else(|| item.kind.clone());
            // Exclude observation/heartbeat `ts` and volatile snapshot-time headers from the
            // deduplication hash: only substantive content/title/routing changes trigger rewrites.
            let hash_body = dedupe_body(&body);
            let hash = sha_hex(&[
                &p.domain,
                p.sensitivity.as_str(),
                entity.as_deref().unwrap_or(""),
                &item.kind,
                &title,
                &summary,
                &hash_body,
                item.url.as_deref().unwrap_or(""),
                &event_kind,
            ]);
            let mount = mount_id(&item.kind);
            let artifact_id = (!body.is_empty()).then(|| item.id.clone());
            let (state, existing_mtime) = match &artifact_id {
                Some(id) => upsert_artifact(
                    tx,
                    &ArtifactRow {
                        id,
                        kind: &item.kind,
                        domain: &p.domain,
                        entity: entity.as_deref(),
                        mount: &mount,
                        uri: item
                            .url
                            .clone()
                            .unwrap_or_else(|| format!("source://{}", item.id)),
                        title: &title,
                        summary: &summary,
                        body: &body,
                        mtime: mtime_secs,
                        hash: &hash,
                        sensitivity: p.sensitivity,
                    },
                )?,
                None => (event_state(tx, &item.id, &hash)?, None),
            };
            let archive_mtime_secs = if state == RowState::Unchanged {
                existing_mtime.unwrap_or(mtime_secs)
            } else {
                mtime_secs
            };
            let source_path = if raw_body.is_empty() {
                None
            } else if is_local_disk_origin(item) {
                item.url
                    .as_deref()
                    .map(|u| u.trim().trim_start_matches("file://").to_owned())
            } else if state == RowState::Unchanged {
                let candidate = digest::archive_file_path(
                    kb_db,
                    &p.domain,
                    &item.kind,
                    archive_mtime_secs,
                    &item.id,
                    &title,
                );
                if candidate.is_file() {
                    Some(candidate.to_string_lossy().into_owned())
                } else {
                    match digest::write_source_archive(&ArchiveDocument {
                        kb_db,
                        domain: &p.domain,
                        kind: &item.kind,
                        mtime_secs: archive_mtime_secs,
                        item_id: &item.id,
                        title: &title,
                        url: item.url.as_deref(),
                        raw_body,
                    }) {
                        Ok(path) => Some(path.to_string_lossy().into_owned()),
                        Err(err) => {
                            tracing::warn!(
                                item_id = %item.id,
                                error = %err,
                                "writing lossless source archive failed"
                            );
                            None
                        }
                    }
                }
            } else {
                match digest::write_source_archive(&ArchiveDocument {
                    kb_db,
                    domain: &p.domain,
                    kind: &item.kind,
                    mtime_secs: archive_mtime_secs,
                    item_id: &item.id,
                    title: &title,
                    url: item.url.as_deref(),
                    raw_body,
                }) {
                    Ok(path) => Some(path.to_string_lossy().into_owned()),
                    Err(err) => {
                        tracing::warn!(
                            item_id = %item.id,
                            error = %err,
                            "writing lossless source archive failed"
                        );
                        None
                    }
                }
            };
            if let Some(id)=&artifact_id {
                ut_kb::curation::apply_record_override(tx,id)?;
            } else {
                // A source can retract its body while retaining an event.
                tx.execute("UPDATE artifacts SET lifecycle='legacy', lifecycle_source='ingest_missing',superseded_by=NULL,content_sha256='' WHERE id=? AND category='external_source'",[&item.id])?;
            }
            mounts.insert(mount.clone());
            let event_summary = if summary.eq_ignore_ascii_case(&title) {
                title.clone()
            } else {
                clip(
                    &format!("{title} — {summary}"),
                    MAX_TITLE_CHARS + MAX_SUMMARY_CHARS,
                )
            };
            match state {
                RowState::Unchanged => {
                    report.unchanged += 1;
                }
                RowState::Added | RowState::Updated => {
                    let op = if state == RowState::Added {
                        report.added += 1;
                        SinkOp::Added
                    } else {
                        report.updated += 1;
                        SinkOp::Updated
                    };
                    let ts_iso = iso(ts);
                    tx.execute(
                        "INSERT INTO events(event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity,source_version)
                         VALUES(?,?,?,?,?,?,?,?,?,?)
                         ON CONFLICT(event_key) DO UPDATE SET kind=excluded.kind, domain=excluded.domain,
                           entity_id=excluded.entity_id, ts=excluded.ts, agent=excluded.agent,
                           summary=excluded.summary, artifact_id=excluded.artifact_id,
                           sensitivity=excluded.sensitivity,source_version=excluded.source_version",
                        params![
                            format!("src:{}", item.id),
                            event_kind,
                            p.domain,
                            entity,
                            ts_iso,
                            format!("{mount}#{hash}"),
                            event_summary,
                            artifact_id,
                            p.sensitivity.as_str(),
                            artifact_id.as_ref().map(|_| &hash)
                        ],
                    )?;
                    if item.emit_sink_event != Some(false) {
                        let sink_text_src = item
                            .sink_text
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(if raw_body.is_empty() {
                                summary.as_str()
                            } else {
                                raw_body
                            });
                        emitted.push(SinkEvent {
                            source_kind: item.kind.clone(),
                            chat_id: item.chat_id.as_deref().unwrap_or("").trim().to_owned(),
                            chat_type: item.chat_type.as_deref().unwrap_or("").trim().to_owned(),
                            sender_id: item.sender_id.as_deref().unwrap_or("").trim().to_owned(),
                            sender_name: item.sender_name.as_deref().unwrap_or("").trim().to_owned(),
                            message_id: item.message_id.as_deref().unwrap_or("").trim().to_owned(),
                            title: title.clone(),
                            text: truncate_utf8_bytes(sink_text_src, MAX_EVENT_TEXT_BYTES),
                            ts: ts_iso,
                            sensitivity: p.sensitivity.as_str().to_owned(),
                            domain: p.domain.clone(),
                            entity_id: entity.clone(),
                            artifact_id: artifact_id.clone(),
                            op,
                        });
                    }
                }
            }
            // Re-checked here although `place` never attributes personal items: the timeline is work-only.
            if item.domain == SourceDomain::Work
                && item.emit_project_event
                && !item.kind.eq_ignore_ascii_case("sdlc_item")
                && let Some(proj) = &p.project
                && tx.query_row(&format!("SELECT EXISTS(SELECT 1 FROM events e WHERE e.event_key=? AND {})",ut_kb::search::event_filter(ut_kb::AccessScope::WorkOnly,"e",false)),[format!("src:{}",item.id)],|row|row.get::<_,bool>(0))?
            {
                let id = project_event_id(&item.id);
                removed.remove(&id);
                timeline.push(TimelineRow {
                    id,
                    project_id: proj.id.clone(),
                    category: cat.clone().unwrap_or_else(|| "external".into()),
                    title: title.clone(),
                    summary: summary.clone(),
                    source: item.kind.clone(),
                    quote,
                    source_path,
                    source_url: item.url.clone(),
                    occurred_at: ts,
                    preserve_existing_occurred_at: state == RowState::Unchanged,
                });
            } else {
                removed.insert(project_event_id(&item.id));
            }
        }
        let now = now_ms.div_euclid(1000).to_string();
        for m in mounts {
            tx.execute(
                "INSERT INTO freshness(id,last_source_seen_at,last_ingested_at,last_successful_sync_at,last_indexed_at,stale_reason,migration_epoch)
                 VALUES(?1,?2,?2,?2,?2,NULL,'rust-v030')
                 ON CONFLICT(id) DO UPDATE SET last_source_seen_at=excluded.last_source_seen_at,
                   last_ingested_at=excluded.last_ingested_at, last_successful_sync_at=excluded.last_successful_sync_at,
                   last_indexed_at=excluded.last_indexed_at, stale_reason=NULL",
                params![m, now],
            )?;
        }
        Ok(report)
    })?;
    Ok(KbUpsertOutcome {
        report,
        timeline,
        removed,
        emitted,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowState {
    Added,
    Updated,
    Unchanged,
}

struct ArtifactRow<'a> {
    id: &'a str,
    kind: &'a str,
    domain: &'a str,
    entity: Option<&'a str>,
    mount: &'a str,
    uri: String,
    title: &'a str,
    summary: &'a str,
    body: &'a str,
    mtime: i64,
    hash: &'a str,
    sensitivity: Sensitivity,
}

fn upsert_artifact(
    c: &Connection,
    a: &ArtifactRow<'_>,
) -> Result<(RowState, Option<i64>), KbStoreError> {
    let old: Option<(String, i64, String)> = c
        .query_row(
            "SELECT content_sha256, mtime, mount_id FROM artifacts WHERE id=?",
            [a.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    if let Some((old_hash, old_mtime, old_mount)) = &old
        && old_hash == a.hash
        && old_mount == a.mount
    {
        return Ok((RowState::Unchanged, Some(*old_mtime)));
    }
    c.execute(
        "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,source_size,
                               content_sha256,sensitivity,doc_class,classification_source,lifecycle,lifecycle_source)
         VALUES(?,?,'external_source',?,?,?,?,?,?,?,?,?,?,'external','source_sync','canonical','source_sync')
         ON CONFLICT(id) DO UPDATE SET kind=excluded.kind, domain=excluded.domain, entity_id=excluded.entity_id,
           mount_id=excluded.mount_id, uri=excluded.uri, title=excluded.title, summary=excluded.summary,
           mtime=excluded.mtime, source_size=excluded.source_size, content_sha256=excluded.content_sha256,
           sensitivity=excluded.sensitivity, lifecycle='canonical', lifecycle_source='source_sync',
           superseded_by=NULL",
        params![
            a.id,
            a.kind,
            a.domain,
            a.entity,
            a.mount,
            a.uri,
            a.title,
            a.summary,
            a.mtime,
            a.body.len() as i64,
            a.hash,
            a.sensitivity.as_str()
        ],
    )?;
    // Old chunks leave the index with the tokens they were indexed with, then new ones go in.
    let old_chunks: Vec<(i64, String, String)> = c
        .prepare("SELECT id, heading, raw_text FROM chunks WHERE artifact_id=?")?
        .query_map([a.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (id, heading, text) in &old_chunks {
        unindex_chunk_fts(c, *id, heading, text)?;
    }
    c.execute("DELETE FROM chunks WHERE artifact_id=?", [a.id])?;
    for (ordinal, (heading, text)) in ut_kb::ingest::split_document(a.body)
        .into_iter()
        .enumerate()
    {
        let heading = if heading.is_empty() {
            a.title.to_owned()
        } else {
            heading
        };
        c.execute(
            "INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES(?,?,?,?,?,?,?)",
            params![
                a.id,
                a.domain,
                a.entity,
                ordinal as i64,
                heading,
                text,
                ut_kb::search::estimate_tokens(&text)
            ],
        )?;
        index_chunk_fts(c, c.last_insert_rowid(), &heading, &text)?;
    }
    Ok((
        if old.is_some() {
            RowState::Updated
        } else {
            RowState::Added
        },
        None,
    ))
}

/// For event-only items the content hash rides in `agent` (`<mount>#<hash>`).
fn event_state(c: &Connection, id: &str, hash: &str) -> Result<RowState, KbStoreError> {
    let agent: Option<String> = c
        .query_row(
            "SELECT agent FROM events WHERE event_key=?",
            [format!("src:{id}")],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match agent {
        None => RowState::Added,
        Some(a) if a.ends_with(&format!("#{hash}")) => RowState::Unchanged,
        Some(_) => RowState::Updated,
    })
}

/// `ent:proj:<slug>` (or explicit `entity_id` from `project-aliases.yaml`).
pub(crate) fn upsert_project_entity(
    c: &Connection,
    p: &ProjectRef,
    now_ms: i64,
) -> Result<String, KbStoreError> {
    let id = p.kb_entity_id();
    let aliases = serde_json::to_string(&p.aliases).unwrap_or_else(|_| "[]".into());
    c.execute(
        "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at)
         VALUES(?1,'project',?2,?3,'',?4,?5)
         ON CONFLICT(id) DO UPDATE SET name=excluded.name, aliases_json=excluded.aliases_json,
           updated_at=excluded.updated_at
         WHERE entities.name IS NOT excluded.name OR entities.aliases_json IS NOT excluded.aliases_json",
        params![
            id,
            format!("work:project:{}", p.slug),
            p.name,
            aliases,
            iso(now_ms)
        ],
    )?;
    Ok(id)
}

fn upsert_entity(c: &Connection, p: &ProjectRef, now_ms: i64) -> Result<String, KbStoreError> {
    upsert_project_entity(c, p, now_ms)
}

/// Upserts `rows` into `project_events` and emits one `project` change per touched project. Returns how
/// many rows were inserted or changed.
fn write_project_events(c: &Connection, now: i64, rows: &[TimelineRow]) -> rusqlite::Result<u64> {
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='project_events')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(0);
    }
    let mut touched = BTreeSet::new();
    let mut n = 0;
    for r in rows {
        // Only live projects (one may have been archived since attribution read the list).
        let live: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id = ?1 AND archived_at IS NULL)",
            [&r.project_id],
            |x| x.get(0),
        )?;
        if !live {
            continue;
        }
        let changed = c.execute(
            "INSERT INTO project_events(
                id, project_id, category, title, summary, source, quote, source_path, source_url, occurred_at, created_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(id) DO UPDATE SET project_id = excluded.project_id, category = excluded.category,
               title = excluded.title, summary = excluded.summary, quote = excluded.quote,
               source_path = excluded.source_path, source_url = excluded.source_url,
               occurred_at = CASE WHEN ?12 THEN project_events.occurred_at ELSE excluded.occurred_at END
             WHERE project_events.project_id IS NOT excluded.project_id
                OR project_events.category IS NOT excluded.category
                OR project_events.title IS NOT excluded.title
                OR project_events.summary IS NOT excluded.summary
                OR project_events.quote IS NOT excluded.quote
                OR project_events.source_path IS NOT excluded.source_path
                OR project_events.source_url IS NOT excluded.source_url
                OR (NOT ?12 AND project_events.occurred_at IS NOT excluded.occurred_at)",
            params![
                r.id,
                r.project_id,
                r.category,
                r.title,
                r.summary,
                r.source,
                r.quote,
                r.source_path,
                r.source_url,
                r.occurred_at,
                now,
                r.preserve_existing_occurred_at
            ],
        )?;
        if changed > 0 {
            n += 1;
            touched.insert(r.project_id.clone());
        }
    }
    // Same row `WriteTx::emit` writes, so subscribed desktop dossiers refresh at once.
    for p in touched {
        c.execute(
            "INSERT INTO change_log(ts, entity, ref, op) VALUES (?1, ?2, ?3, ?4)",
            params![
                now,
                entity_str(EntityKind::Project),
                p,
                ChangeOp::Upsert.as_str()
            ],
        )?;
    }
    Ok(n)
}

/// Revoke only the projection for the observed source when it stops qualifying for work.
fn delete_project_events(
    c: &Connection,
    now: i64,
    ids: &BTreeSet<String>,
) -> rusqlite::Result<u64> {
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='project_events')",
        [],
        |r| r.get(0),
    )?;
    if ids.is_empty() || !exists {
        return Ok(0);
    }
    let mut delete = c.prepare("DELETE FROM project_events WHERE id=? RETURNING project_id")?;
    let mut touched = BTreeSet::new();
    let mut deleted = 0;
    for id in ids {
        if let Some(project) = delete
            .query_row([id], |r| r.get::<_, Option<String>>(0))
            .optional()?
        {
            deleted += 1;
            touched.insert(project);
        }
    }
    for project in touched {
        c.execute(
            "INSERT INTO change_log(ts,entity,ref,op) VALUES (?,?,?,?)",
            params![
                now,
                entity_str(EntityKind::Project),
                project,
                ChangeOp::Upsert.as_str()
            ],
        )?;
    }
    Ok(deleted)
}

/// Which of `ids` already exist as KB artifacts (read-only; a missing KB has none).
pub fn existing_artifact_ids(kb_db: &Path, ids: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if ids.is_empty() || !kb_db.is_file() {
        return out;
    }
    let Ok(pool) = ut_kb::store::ReadPool::open(kb_db) else {
        return out;
    };
    let Ok(conn) = pool.connection() else {
        return out;
    };
    let Ok(mut st) = conn.prepare("SELECT 1 FROM artifacts WHERE id = ?1") else {
        return out;
    };
    for id in ids {
        if st.exists([id]).unwrap_or(false) {
            out.insert(id.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::testutil::{hub_with_projects, kb_count};
    use ut_kb::model::AccessScope;
    use ut_kb::search;

    fn work(id: &str, title: &str) -> SourceItem {
        SourceItem {
            id: id.into(),
            kind: "external_item".into(),
            title: title.into(),
            summary: String::new(),
            body: format!("# {title}\n\nharbor roster details"),
            emit_project_event: true,
            ..Default::default()
        }
    }

    #[test]
    fn resolve_is_unique_and_word_edged() {
        let idx = ProjectIndex {
            projects: vec![
                ProjectRef {
                    id: "pj_a".into(),
                    slug: "harbor-roster".into(),
                    name: "Harbor Roster".into(),
                    aliases: vec!["PRJ-9001".into()],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
                ProjectRef {
                    id: "pj_b".into(),
                    slug: "dock-board".into(),
                    name: "Dock Board".into(),
                    aliases: vec![],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
            ],
        };
        assert_eq!(idx.resolve(Some("pj_b"), "").unwrap().id, "pj_b");
        assert_eq!(idx.resolve(Some("prj-9001"), "").unwrap().id, "pj_a");
        assert_eq!(
            idx.resolve(None, "Re: PRJ-9001 handover").unwrap().id,
            "pj_a"
        );
        assert!(idx.resolve(None, "PRJ-90011 is someone else").is_none());
        assert!(idx.resolve(None, "Harbor Roster vs Dock Board").is_none());
        assert!(idx.resolve(None, "weekly report").is_none());
    }

    #[tokio::test]
    async fn work_items_attribute_search_and_timeline_without_claims() {
        let (dir, hub) = hub_with_projects().await;
        let kb_db = dir.path().join("ut-kb.sqlite");
        let item = SourceItem {
            ts_ms: Some(1_765_000_000_000),
            ..work("plugin:t:1", "PRJ-9001 acceptance passed")
        };
        let h = hub.clone();
        let kb = kb_db.clone();
        let it = item.clone();
        let r = tokio::task::spawn_blocking(move || upsert_source_record(&kb, Some(&h), &it))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((r.added, r.attributed, r.project_events), (1, 1, 1));

        // Searchable in work scope, attributed to the project's domain and entity.
        let pool = ut_kb::store::ReadPool::open(&kb_db).unwrap();
        let hits =
            search::search(&pool, AccessScope::WorkOnly, "roster details", None, 10, 0).unwrap();
        assert_eq!(hits.hits[0].domain, "work:project:harbor-roster");
        let c = pool.connection().unwrap();
        let ent: String = c
            .query_row(
                "SELECT entity_id FROM artifacts WHERE id='plugin:t:1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(ent, "ent:proj:harbor-roster");
        assert_eq!(kb_count(&kb_db, "claims"), 0);

        // On the timeline, with filtered summary, quote, archive source path and a project change.
        let (title, summary, src, quote, source_path): (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
        ) = hub
            .read(|c| {
                c.query_row(
                    "SELECT title, summary, source, quote, source_path FROM project_events WHERE id = ?1 AND project_id = 'pj_harbor'",
                    [project_event_id("plugin:t:1")],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
            })
            .unwrap();
        assert_eq!(
            (title.as_str(), src.as_str()),
            ("PRJ-9001 acceptance passed", "external_item")
        );
        assert!(summary.contains("harbor roster details"), "{summary}");
        assert!(
            quote
                .as_deref()
                .is_some_and(|q| q.contains("harbor roster details")),
            "{quote:?}"
        );
        let archive_path = std::path::PathBuf::from(source_path.expect("source_path"));
        assert!(archive_path.is_file(), "{}", archive_path.display());
        assert!(
            std::fs::read_to_string(&archive_path)
                .unwrap()
                .contains("harbor roster details")
        );
        let changes: i64 = hub
            .read(|c| {
                c.query_row(
                    "SELECT count(*) FROM change_log WHERE entity='project' AND ref='pj_harbor'",
                    [],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(changes, 1);

        // Idempotent: the same item again writes nothing.
        let h = hub.clone();
        let kb = kb_db.clone();
        let r = tokio::task::spawn_blocking(move || upsert_source_record(&kb, Some(&h), &item))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((r.added, r.unchanged, r.project_events), (0, 1, 0));
        assert_eq!(kb_count(&kb_db, "artifacts"), 1);
        assert_eq!(kb_count(&kb_db, "events"), 1);
        assert_eq!(kb_count(&kb_db, "claims"), 0);
    }

    #[tokio::test]
    async fn reobserved_source_revokes_projection_and_sync_never_recaptures_it() {
        let (dir, hub) = hub_with_projects().await;
        tokio::task::spawn_blocking(move || {
            let path = dir.path().join("ut-kb.sqlite");
            let mut item = work("plugin:sample", "PRJ-9001 acceptance");
            assert_eq!(upsert_source_record(&path,Some(&hub),&item).unwrap().project_events,1);
            assert_eq!(crate::kb::sync_project_events_into_kb(dir.path(), &path).unwrap().synced,0);
            let pool = ut_kb::store::ReadPool::open(&path).unwrap();
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("INSERT INTO human_overrides(target_key,target_kind,verdict) VALUES('doc:plugin:sample','artifact','noise');
              UPDATE freshness SET stale_reason='test';").unwrap();
            for n in 0..2 {
                if n==1 { item.body.push_str(" updated"); }
                let report = upsert_source_record(&path,Some(&hub),&item).unwrap();
                assert_eq!(report.unchanged,1-n);
                let docs = search::overview(&pool,AccessScope::WorkOnly).unwrap();
                assert_eq!((docs.events, docs.artifacts),(0,0));
                assert_eq!(hub.read(|c| c.query_row("SELECT count(*) FROM project_events",[],|r|r.get::<_,i64>(0))).unwrap(),0);
                assert!(conn.query_row("SELECT stale_reason IS NULL FROM freshness",[],|r|r.get::<_,bool>(0)).unwrap());
            }
            conn.execute("DELETE FROM human_overrides",[]).unwrap();
            upsert_source_record(&path,Some(&hub),&item).unwrap();
            assert_eq!(search::overview(&pool,AccessScope::WorkOnly).unwrap().events,1);
            item.body.clear();
            upsert_source_record(&path,Some(&hub),&item).unwrap();
            let visible = search::overview(&pool,AccessScope::WorkOnly).unwrap();
            assert_eq!((visible.artifacts,visible.events),(0,1));
        }).await.unwrap();
    }

    #[tokio::test]
    async fn personal_items_never_reach_work_scope_or_projects() {
        let (dir, hub) = hub_with_projects().await;
        let kb_db = dir.path().join("ut-kb.sqlite");
        let item = SourceItem {
            kind: "feishu_mail".into(),
            domain: SourceDomain::Personal,
            project_hint: Some("pj_harbor".into()),
            ..work("feishu:mail:p1", "PRJ-9001 dinner plans")
        };
        let h = hub.clone();
        let kb = kb_db.clone();
        let r = tokio::task::spawn_blocking(move || upsert_source_record(&kb, Some(&h), &item))
            .await
            .unwrap()
            .unwrap();
        assert_eq!((r.added, r.attributed, r.project_events), (1, 0, 0));
        let pool = ut_kb::store::ReadPool::open(&kb_db).unwrap();
        assert!(
            search::search(&pool, AccessScope::WorkOnly, "roster details", None, 10, 0)
                .unwrap()
                .hits
                .is_empty()
        );
        let owner =
            search::search(&pool, AccessScope::Owner, "roster details", None, 10, 0).unwrap();
        assert_eq!(owner.hits[0].domain, "personal:mail");
        let c = pool.connection().unwrap();
        let (sens, ent): (String, Option<String>) = c
            .query_row(
                "SELECT sensitivity, entity_id FROM artifacts WHERE id='feishu:mail:p1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((sens.as_str(), ent), ("private_self", None));
        let n: i64 = hub
            .read(|c| c.query_row("SELECT count(*) FROM project_events", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(n, 0);
        assert_eq!(kb_count(&kb_db, "claims"), 0);
    }

    #[tokio::test]
    async fn changed_body_replaces_chunks_and_fts() {
        let dir = tempfile::TempDir::new().unwrap();
        let kb_db = dir.path().join("ut-kb.sqlite");
        let mut item = work("plugin:t:2", "Quay crane note");
        item.body = "alpha-token appears here".into();
        upsert_source_record(&kb_db, None, &item).unwrap();
        item.body = "bravo-token replaces it".into();
        let r = upsert_source_record(&kb_db, None, &item).unwrap();
        assert_eq!(r.updated, 1);
        let pool = ut_kb::store::ReadPool::open(&kb_db).unwrap();
        let find = |q: &str| {
            search::search(&pool, AccessScope::WorkOnly, q, None, 10, 0)
                .unwrap()
                .hits
                .len()
        };
        assert_eq!(find("alpha-token"), 0);
        assert_eq!(find("bravo-token"), 1);
        assert_eq!(kb_count(&kb_db, "chunks"), 1);
        // Unattributed work goes to work:main.
        let d: String = pool
            .connection()
            .unwrap()
            .query_row("SELECT domain FROM artifacts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(d, "work:main");
    }

    #[test]
    fn identical_content_with_different_ts_is_noop_and_preserves_mtime() {
        let dir = tempfile::TempDir::new().unwrap();
        let kb_db = dir.path().join("ut-kb.sqlite");
        let first_ts = 1_797_800_000_000i64;
        let second_ts = first_ts + 1_800_000; // +30m heartbeat

        let mut item = SourceItem {
            id: "plugin:sdlc_8580:proj:pof".into(),
            kind: "sdlc_item".into(),
            title: "[8580] PoF：B (78.0)".into(),
            summary: "SDLC B (78.0) · 提交 12".into(),
            body: "# [8580] PoF\n\n数据快照时间：2026-12-21 10:00（来源：8580 实时看板索引）\n健康度：B (78.0) · 提交数：12".into(),
            url: Some("http://10.66.64.79:8580/#proj/pof".into()),
            ts_ms: Some(first_ts),
            domain: SourceDomain::Work,
            project_hint: None,
            category: Some("progress".into()),
            emit_project_event: false,
            ..Default::default()
        };
        let r1 = upsert_source_record(&kb_db, None, &item).unwrap();
        assert_eq!((r1.added, r1.updated, r1.unchanged), (1, 0, 0));

        // Same content with a newer ts_ms -> noop, mtime stays at first_ts/1000.
        item.ts_ms = Some(second_ts);
        let r2 = upsert_source_record(&kb_db, None, &item).unwrap();
        assert_eq!((r2.added, r2.updated, r2.unchanged), (0, 0, 1));

        // Newer ts_ms AND updated volatile `数据快照时间：` header line -> still noop.
        item.ts_ms = Some(second_ts + 1_800_000);
        item.body = "# [8580] PoF\n\n数据快照时间：2026-12-21 11:00（来源：8580 实时看板索引）\n健康度：B (78.0) · 提交数：12".into();
        let r3 = upsert_source_record(&kb_db, None, &item).unwrap();
        assert_eq!((r3.added, r3.updated, r3.unchanged), (0, 0, 1));

        let conn = ut_kb::store::ReadPool::open(&kb_db)
            .unwrap()
            .connection()
            .unwrap();
        let mtime_before: i64 = conn
            .query_row(
                "SELECT mtime FROM artifacts WHERE id='plugin:sdlc_8580:proj:pof'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mtime_before, first_ts / 1000);

        // Substantive content change -> updates artifact and refreshes mtime.
        let third_ts = second_ts + 3_600_000;
        item.ts_ms = Some(third_ts);
        item.body = "# [8580] PoF\n\n数据快照时间：2026-12-21 11:30（来源：8580 实时看板索引）\n健康度：A (85.0) · 提交数：18".into();
        let r4 = upsert_source_record(&kb_db, None, &item).unwrap();
        assert_eq!((r4.added, r4.updated, r4.unchanged), (0, 1, 0));
        let mtime_after: i64 = conn
            .query_row(
                "SELECT mtime FROM artifacts WHERE id='plugin:sdlc_8580:proj:pof'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(mtime_after, third_ts / 1000);
    }

    #[test]
    fn resolve_handles_repo_bindings_org_collisions_short_acronyms_and_priority_tiers() {
        let idx =
            ProjectIndex {
                projects: vec![
                ProjectRef {
                    id: "proj_tradition-tools".into(),
                    slug: "tradition-tools".into(),
                    name: "Size's Studio & 传统修学工具".into(),
                    aliases: vec!["sizesstudio".into(), "zhouyi-site".into()],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
                ProjectRef {
                    id: "proj_untread".into(),
                    slug: "untread".into(),
                    name: "UnTread v0.30".into(),
                    aliases: vec!["UnTread".into(), "SStudioBot".into()],
                    root_path: String::new(),
                    config_json: Some(
                        serde_json::json!({
                            "version": 1,
                            "name": "UnTread v0.30",
                            "sources": [
                                {"kind": "github", "id": "gh", "repo": "SizeSStudio/UnTread"}
                            ]
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                },
                ProjectRef {
                    id: "proj_sstudiotv".into(),
                    slug: "sstudiotv".into(),
                    name: "SStudioTV".into(),
                    aliases: vec!["SStudioTV".into(), "tvbox-ui".into()],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
                ProjectRef {
                    id: "proj_reewell-v2".into(),
                    slug: "reewell-v2".into(),
                    name: "ReeWell 2.0".into(),
                    aliases: vec!["PRJ-03".into(), "Hymala".into(), "LOSA".into()],
                    root_path: String::new(),
                    config_json: Some(
                        serde_json::json!({
                            "version": 1,
                            "name": "ReeWell 2.0",
                            "sources": [
                                {"kind": "gitlab", "id": "gl", "project": "reewell/reewell-share"}
                            ]
                        })
                        .to_string(),
                    ),
                    ..Default::default()
                },
                ProjectRef {
                    id: "proj_pof-uk".into(),
                    slug: "pof-uk".into(),
                    name: "英国 Felixstowe (PoF)".into(),
                    aliases: vec!["Felixstowe".into(), "PoF".into()],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
                ProjectRef {
                    id: "proj_busan-pnc".into(),
                    slug: "busan-pnc".into(),
                    name: "韩国釜山 PNC".into(),
                    aliases: vec!["PNC".into(), "釜山PNC".into()],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
                ProjectRef {
                    id: "proj_psa".into(),
                    slug: "psa".into(),
                    name: "PSA 新加坡招标".into(),
                    aliases: vec!["PSA".into(), "BO2600303".into()],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
                ProjectRef {
                    id: "proj_compliance-cra".into(),
                    slug: "compliance-cra".into(),
                    name: "安全与合规".into(),
                    aliases: vec!["Compliance".into(), "CRA".into(), "PSA".into(), "合规".into()],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
                ProjectRef {
                    id: "proj_tld-cooperation".into(),
                    slug: "tld-cooperation".into(),
                    name: "TLD 战略合作".into(),
                    aliases: vec!["TLD".into()],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
                ProjectRef {
                    id: "proj_aa-aet-cargo".into(),
                    slug: "aa-aet-cargo".into(),
                    name: "香港 AA 机场".into(),
                    aliases: vec!["PRJ25077".into(), "AA".into(), "AET-Cargo".into()],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
                ProjectRef {
                    id: "pj_jinan".into(),
                    slug: "20".into(),
                    name: "济南机场20台无人驾驶牵引车项目".into(),
                    aliases: vec!["济南机场".into()],
                    root_path: String::new(),
                    config_json: None,
                    ..Default::default()
                },
            ],
            };

        // 1. Explicit GitHub/GitLab repo bindings route directly, never colliding with org alias `sizesstudio`.
        assert_eq!(
            idx.resolve_parts(
                Some("SizeSStudio/UnTread"),
                "fix: clippy",
                "PR SizeSStudio/UnTread#520"
            )
            .unwrap()
            .id,
            "proj_untread"
        );
        assert_eq!(
            idx.resolve_parts(Some("reewell/reewell-share"), "MR !12", "")
                .unwrap()
                .id,
            "proj_reewell-v2"
        );
        // Even without explicit sources: entry, `owner/repo` matches repo segment `SStudioTV` without org collision.
        assert_eq!(
            idx.resolve_parts(
                Some("SizeSStudio/SStudioTV"),
                "feat: player",
                "PR SizeSStudio/SStudioTV#14"
            )
            .unwrap()
            .id,
            "proj_sstudiotv"
        );
        // Group/repo where repo segment has no match falls back to unique org alias (`hymala` -> reewell-v2).
        assert_eq!(
            idx.resolve_parts(Some("hymala/scheduler"), "fix: dispatch", "")
                .unwrap()
                .id,
            "proj_reewell-v2"
        );

        // 2. 2-3 letter ASCII acronyms match at word boundaries case-insensitively without substring false positives.
        assert_eq!(
            idx.resolve_parts(None, "AT Cyber Security SOP 【pof】", "")
                .unwrap()
                .id,
            "proj_pof-uk"
        );
        assert_eq!(
            idx.resolve_parts(None, "Re: 釜山PNC 生产调度日报", "")
                .unwrap()
                .id,
            "proj_busan-pnc"
        );
        assert_eq!(
            idx.resolve_parts(None, "TLD 战略合作 MOU 修订", "")
                .unwrap()
                .id,
            "proj_tld-cooperation"
        );
        assert_eq!(
            idx.resolve_parts(None, "香港 AA 机场交付评审", "")
                .unwrap()
                .id,
            "proj_aa-aet-cargo"
        );
        assert!(
            idx.resolve_parts(None, "spoofed packet inspection", "")
                .is_none()
        );
        assert!(
            idx.resolve_parts(None, "SaaS platform rollout", "")
                .is_none()
        );
        assert!(idx.resolve_parts(None, "psaux diagnostics", "").is_none());
        // Pure numeric slug `"20"` must never match ordinary numbers in prose.
        assert!(
            idx.resolve_parts(None, "2026 年第 20 周进展汇报", "")
                .is_none()
        );

        // 3. Priority disambiguation:
        //    - Exact project slug (`psa`) beats shared alias (`PSA` on compliance-cra).
        assert_eq!(
            idx.resolve_parts(None, "PSA 新加坡招标答疑", "")
                .unwrap()
                .id,
            "proj_psa"
        );
        //    - Structured project code (`PRJ-03`) in title beats plain alias (`合规`) in title.
        assert_eq!(
            idx.resolve_parts(None, "PRJ-03 合规评审纪要", "")
                .unwrap()
                .id,
            "proj_reewell-v2"
        );
        //    - Title match beats body match (no cross-project drop when body mentions another project).
        assert_eq!(
            idx.resolve_parts(None, "PoF 现场运维周报", "参考 Compliance 模板更新")
                .unwrap()
                .id,
            "proj_pof-uk"
        );
        //    - Body match works when title has no project signal.
        assert_eq!(
            idx.resolve_parts(None, "本周交付同步", "已更新 TLD 合作备忘录")
                .unwrap()
                .id,
            "proj_tld-cooperation"
        );
        //    - Genuine same-tier tie falls back to None (`work:main`).
        assert!(idx.resolve_parts(None, "PoF 与 PNC 联合复盘", "").is_none());
    }

    #[tokio::test]
    async fn event_sink_emits_only_added_and_updated_never_unchanged_or_skipped() {
        let (dir, hub) = hub_with_projects().await;
        let kb_db = dir.path().join("ut-kb.sqlite");
        let sink_path = dir.path().join("sink").join("events.ndjson");
        let sink = EventSinkConfig {
            ndjson_path: Some(sink_path.clone()),
            ..Default::default()
        };

        let mut group_msg = SourceItem {
            id: "plugin:feishu-user-im:oc_grp_1:om_m1".into(),
            kind: "feishu_chat".into(),
            title: "[PRJ-9001 交付群] 张三".into(),
            summary: "码头联调窗口已确认".into(),
            body: "PRJ-9001 码头联调窗口已确认，周五上午开始。".into(),
            ts_ms: Some(1_797_800_000_000),
            domain: SourceDomain::Work,
            project_hint: Some("PRJ-9001".into()),
            chat_id: Some("oc_grp_1".into()),
            chat_type: Some("group".into()),
            sender_id: Some("ou_user_1".into()),
            sender_name: Some("张三".into()),
            message_id: Some("om_m1".into()),
            ..Default::default()
        };
        let skipped_empty = SourceItem {
            id: String::new(),
            title: "should be skipped".into(),
            ..Default::default()
        };

        // 1) Initial batch: 1 added + 1 skipped -> exactly 1 event emitted with op=added.
        let r1 = tokio::task::spawn_blocking({
            let kb = kb_db.clone();
            let h = hub.clone();
            let s = sink.clone();
            let batch = vec![group_msg.clone(), skipped_empty.clone()];
            move || upsert_source_records_with_sink(&kb, Some(&h), &batch, Some(&s))
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!((r1.added, r1.updated, r1.unchanged), (1, 0, 0));

        let read_events = || -> Vec<serde_json::Value> {
            std::fs::read_to_string(&sink_path)
                .unwrap()
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect()
        };
        let evs = read_events();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0]["op"], "added");
        assert_eq!(evs[0]["source_kind"], "feishu_chat");
        assert_eq!(evs[0]["chat_id"], "oc_grp_1");
        assert_eq!(evs[0]["chat_type"], "group");
        assert_eq!(evs[0]["sender_id"], "ou_user_1");
        assert_eq!(evs[0]["sender_name"], "张三");
        assert_eq!(evs[0]["message_id"], "om_m1");
        assert_eq!(evs[0]["sensitivity"], "standard");
        assert_eq!(evs[0]["domain"], "work:project:harbor-roster");
        assert_eq!(evs[0]["entity_id"], "ent:proj:harbor-roster");
        assert_eq!(
            evs[0]["artifact_id"],
            "plugin:feishu-user-im:oc_grp_1:om_m1"
        );
        assert!(evs[0]["text"].as_str().unwrap().contains("码头联调窗口"));
        assert!(!evs[0]["ts"].as_str().unwrap().is_empty());

        // 2) Re-ingesting the same content (even with newer ts_ms) -> unchanged -> ZERO new events.
        group_msg.ts_ms = Some(1_797_800_600_000);
        let r2 = tokio::task::spawn_blocking({
            let kb = kb_db.clone();
            let h = hub.clone();
            let s = sink.clone();
            let batch = vec![group_msg.clone(), skipped_empty];
            move || upsert_source_records_with_sink(&kb, Some(&h), &batch, Some(&s))
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!((r2.added, r2.updated, r2.unchanged), (0, 0, 1));
        assert_eq!(read_events().len(), 1);

        // 3) Substantive update -> 1 new event with op=updated (total 2 lines).
        group_msg.body = "PRJ-9001 码头联调窗口已改期至下周一。".into();
        let r3 = tokio::task::spawn_blocking({
            let kb = kb_db.clone();
            let h = hub.clone();
            let s = sink.clone();
            let item = group_msg.clone();
            move || upsert_source_record_with_sink(&kb, Some(&h), &item, Some(&s))
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!((r3.added, r3.updated, r3.unchanged), (0, 1, 0));
        let evs = read_events();
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[1]["op"], "updated");
        assert!(evs[1]["text"].as_str().unwrap().contains("下周一"));
    }

    #[tokio::test]
    async fn p2p_private_self_is_completely_invisible_under_work_only_scope() {
        let (dir, hub) = hub_with_projects().await;
        let kb_db = dir.path().join("ut-kb.sqlite");
        let p2p_item = SourceItem {
            id: "plugin:feishu-user-im:oc_p2p_1:om_dm_1".into(),
            kind: "feishu_dm".into(),
            title: "[私聊] 老板 · PRJ-9001 薪酬与谈判底线".into(),
            summary: "仅个人可见的私聊敏感记录".into(),
            body: "PRJ-9001 private-negotiation-secret-token 仅老板个人可见".into(),
            ts_ms: Some(1_797_800_000_000),
            domain: SourceDomain::Work,
            project_hint: Some("PRJ-9001".into()),
            emit_project_event: true,
            sensitivity: Some(Sensitivity::PrivateSelf),
            chat_id: Some("oc_p2p_1".into()),
            chat_type: Some("p2p".into()),
            sender_id: Some("ou_peer_1".into()),
            sender_name: Some("Peer".into()),
            message_id: Some("om_dm_1".into()),
            ..Default::default()
        };
        // Even if a buggy caller forgets sensitivity=private_self on a p2p chat, chat_type=p2p enforces it.
        let p2p_belt_and_suspenders = SourceItem {
            id: "plugin:feishu-user-im:oc_p2p_2:om_dm_2".into(),
            kind: "feishu_dm".into(),
            title: "[私聊] PRJ-9001 另一条私聊".into(),
            summary: "second-p2p-secret-token".into(),
            body: "PRJ-9001 second-p2p-secret-token".into(),
            ts_ms: Some(1_797_800_100_000),
            domain: SourceDomain::Work,
            project_hint: Some("PRJ-9001".into()),
            emit_project_event: true,
            sensitivity: Some(Sensitivity::Standard),
            chat_id: Some("oc_p2p_2".into()),
            chat_type: Some("p2p".into()),
            ..Default::default()
        };

        let r = tokio::task::spawn_blocking({
            let kb = kb_db.clone();
            let h = hub.clone();
            let batch = vec![p2p_item, p2p_belt_and_suspenders];
            move || upsert_source_records(&kb, Some(&h), &batch)
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!((r.added, r.project_events), (2, 0));

        let pool = ut_kb::store::ReadPool::open(&kb_db).unwrap();
        // WorkOnly: zero search hits, zero artifacts/events in overview.
        assert!(
            search::search(
                &pool,
                AccessScope::WorkOnly,
                "private-negotiation-secret-token",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .is_empty()
        );
        assert!(
            search::search(
                &pool,
                AccessScope::WorkOnly,
                "second-p2p-secret-token",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .is_empty()
        );
        let work_overview = search::overview(&pool, AccessScope::WorkOnly).unwrap();
        assert_eq!((work_overview.artifacts, work_overview.events), (0, 0));

        // Owner scope: both private_self records ARE visible.
        assert_eq!(
            search::search(
                &pool,
                AccessScope::Owner,
                "private-negotiation-secret-token",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .len(),
            1
        );
        assert_eq!(
            search::search(
                &pool,
                AccessScope::Owner,
                "second-p2p-secret-token",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .len(),
            1
        );
        // Never leaks to work-only project_events timeline.
        let pe_count: i64 = hub
            .read(|c| c.query_row("SELECT count(*) FROM project_events", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(pe_count, 0);
    }

    #[tokio::test]
    async fn event_sink_failure_never_breaks_main_kb_ingestion() {
        let (dir, hub) = hub_with_projects().await;
        let kb_db = dir.path().join("ut-kb.sqlite");
        // Both sink targets are broken: ndjson_path is an existing directory, hook_cmd does not exist.
        let broken_sink = EventSinkConfig {
            ndjson_path: Some(dir.path().to_path_buf()),
            hook_cmd: Some("/nonexistent/ut-broken-router-hook".into()),
            hook_args: vec!["--bad".into()],
            hook_timeout_secs: 2,
        };
        let item = work("plugin:resilient:1", "PRJ-9001 quay handover resilient");
        let r = tokio::task::spawn_blocking({
            let kb = kb_db.clone();
            let h = hub.clone();
            let s = broken_sink.clone();
            move || upsert_source_record_with_sink(&kb, Some(&h), &item, Some(&s))
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!((r.added, r.attributed, r.project_events), (1, 1, 1));
        assert_eq!(kb_count(&kb_db, "artifacts"), 1);
        assert_eq!(kb_count(&kb_db, "events"), 1);
        let pool = ut_kb::store::ReadPool::open(&kb_db).unwrap();
        assert_eq!(
            search::search(
                &pool,
                AccessScope::WorkOnly,
                "harbor roster details",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .len(),
            1
        );
    }

    #[test]
    fn project_aliases_yaml_overlay_and_bracket_channel_routing_without_ut_db() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("project-aliases.yaml"),
            r#"
version: 1
projects:
  - slug: port-pof
    name: Port POF Fleet
    aliases:
      - POF
      - FEL2WD
  - slug: harbor-ops
    name: Harbor Ops Channel
    channels:
      - Alpha, Beta, Gamma
"#,
        )
        .unwrap();

        let kb_db = dir.path().join("ut-kb.sqlite");
        let items = vec![
            SourceItem {
                kind: "feishu_mail".into(),
                ..work("feishu:mail:pof1", "Re: Analytics_POF daily digest")
            },
            SourceItem {
                kind: "feishu_chat".into(),
                ..work(
                    "feishu:chat:grp1",
                    "[Alpha, Beta, Gamma] Alice: meeting moved to Friday",
                )
            },
        ];
        // Note: hub is None (standalone KB without ut.db), yet project-aliases.yaml still routes!
        let r = upsert_source_records(&kb_db, None, &items).unwrap();
        assert_eq!((r.added, r.attributed), (2, 2));

        let conn = ut_kb::store::ReadPool::open(&kb_db)
            .unwrap()
            .connection()
            .unwrap();
        let ent = |id: &str| -> (String, String) {
            conn.query_row(
                "SELECT entity_id, domain FROM artifacts WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap()
        };
        assert_eq!(
            ent("feishu:mail:pof1"),
            ("ent:proj:port-pof".into(), "work:project:port-pof".into())
        );
        assert_eq!(
            ent("feishu:chat:grp1"),
            (
                "ent:proj:harbor-ops".into(),
                "work:project:harbor-ops".into()
            )
        );
    }

    #[tokio::test]
    async fn wechat_sources_fail_closed_privacy_and_entity_id_hint_routing() {
        let (dir, hub) = hub_with_projects().await;
        let kb_db = dir.path().join("ut-kb.sqlite");
        let items = vec![
            // Direct kb_writer call with a buggy `SourceDomain::Work` + `Sensitivity::Standard` on `wechat_dm`
            // MUST still be forced to `personal:wechat` + `private_self` + `entity_id = NULL`.
            SourceItem {
                id: "plugin:wechat-local:wechat_dm:abc123:2026-12-22".into(),
                kind: "wechat_dm".into(),
                title: "[私聊] PRJ-9001 个人对话".into(),
                summary: "wechat-kb-dm-secret".into(),
                body: "PRJ-9001 wechat-kb-dm-secret".into(),
                ts_ms: Some(1_797_900_000_000),
                domain: SourceDomain::Work,
                project_hint: Some("ent:proj:harbor-roster".into()),
                emit_project_event: true,
                sensitivity: Some(Sensitivity::Standard),
                chat_type: Some("private".into()),
                ..Default::default()
            },
            // Personal WeChat group flagged `private_self` under `SourceDomain::Work` MUST also land in `personal:wechat` with `entity_id = NULL`.
            SourceItem {
                id: "plugin:wechat-local:wechat_group:privgrp:2026-12-22".into(),
                kind: "wechat_group".into(),
                title: "[修学群] PRJ-9001 个人群".into(),
                summary: "wechat-kb-privgrp-secret".into(),
                body: "PRJ-9001 wechat-kb-privgrp-secret".into(),
                ts_ms: Some(1_797_900_060_000),
                domain: SourceDomain::Work,
                project_hint: Some("ent:proj:harbor-roster".into()),
                emit_project_event: true,
                sensitivity: Some(Sensitivity::PrivateSelf),
                chat_type: Some("group".into()),
                ..Default::default()
            },
            // Work WeChat group with `ent:proj:harbor-roster` hint routes to Harbor Roster.
            SourceItem {
                id: "plugin:wechat-local:wechat_group:workgrp:2026-12-22".into(),
                kind: "wechat_group".into(),
                title: "[客户群] 微信群实录".into(),
                summary: "wechat-kb-workgrp-visible".into(),
                body: "wechat-kb-workgrp-visible".into(),
                ts_ms: Some(1_797_900_120_000),
                domain: SourceDomain::Work,
                project_hint: Some("ent:proj:harbor-roster".into()),
                sensitivity: Some(Sensitivity::Standard),
                chat_type: Some("group".into()),
                ..Default::default()
            },
            // Work-mode `wechat_intel` without explicit `project_hint` stays in `work:intel:wechat` (does NOT pollute P0 projects).
            SourceItem {
                id: "plugin:wechat-local:wechat_intel:intelgrp:2026-12-22".into(),
                kind: "wechat_intel".into(),
                title: "[AI 群] PRJ-9001 行业讨论".into(),
                summary: "PRJ-9001 wechat-kb-work-intel".into(),
                body: "PRJ-9001 wechat-kb-work-intel".into(),
                ts_ms: Some(1_797_900_180_000),
                domain: SourceDomain::Work,
                project_hint: None,
                sensitivity: Some(Sensitivity::Standard),
                chat_type: Some("group".into()),
                ..Default::default()
            },
        ];

        let r = tokio::task::spawn_blocking({
            let kb = kb_db.clone();
            let h = hub.clone();
            move || upsert_source_records(&kb, Some(&h), &items)
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!((r.added, r.attributed, r.project_events), (4, 1, 0));

        let pool = ut_kb::store::ReadPool::open(&kb_db).unwrap();
        let conn = pool.connection().unwrap();
        let row = |id: &str| -> (String, String, Option<String>) {
            conn.query_row(
                "SELECT domain, sensitivity, entity_id FROM artifacts WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
        };
        assert_eq!(
            row("plugin:wechat-local:wechat_dm:abc123:2026-12-22"),
            ("personal:wechat".into(), "private_self".into(), None)
        );
        assert_eq!(
            row("plugin:wechat-local:wechat_group:privgrp:2026-12-22"),
            ("personal:wechat".into(), "private_self".into(), None)
        );
        assert_eq!(
            row("plugin:wechat-local:wechat_group:workgrp:2026-12-22"),
            (
                "work:project:harbor-roster".into(),
                "standard".into(),
                Some("ent:proj:harbor-roster".into())
            )
        );
        assert_eq!(
            row("plugin:wechat-local:wechat_intel:intelgrp:2026-12-22"),
            ("work:intel:wechat".into(), "standard".into(), None)
        );

        // WorkOnly sees ZERO DM / personal group records.
        for secret in ["wechat-kb-dm-secret", "wechat-kb-privgrp-secret"] {
            assert!(
                search::search(&pool, AccessScope::WorkOnly, secret, None, 10, 0)
                    .unwrap()
                    .hits
                    .is_empty(),
                "{secret} leaked to WorkOnly"
            );
            assert_eq!(
                search::search(&pool, AccessScope::Owner, secret, None, 10, 0)
                    .unwrap()
                    .hits
                    .len(),
                1
            );
        }
        assert_eq!(
            search::search(
                &pool,
                AccessScope::WorkOnly,
                "wechat-kb-workgrp-visible",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .len(),
            1
        );
    }

    #[test]
    fn personal_vault_mount_migration_and_wechat_article_archive_routing() {
        let dir = tempfile::TempDir::new().unwrap();
        let kb_db = dir.path().join("ut-kb.sqlite");
        let items = vec![
            SourceItem {
                id: "plugin:personal-vault:personal-context:infra/resource-inventory.md".into(),
                kind: "personal_context".into(),
                domain: SourceDomain::Personal,
                title: "个人资源总账".into(),
                summary: "[personal-context] infra/resource-inventory.md".into(),
                body: "personal-vault-ctx-secret inventory body".into(),
                url: Some("file:///tmp/personal/context/infra/resource-inventory.md".into()),
                ts_ms: Some(1_798_345_771_000),
                sensitivity: Some(Sensitivity::PrivateSelf),
                emit_sink_event: Some(false),
                ..Default::default()
            },
            SourceItem {
                id: "plugin:personal-vault:documents-personal:wiki/README.md".into(),
                kind: "personal_wiki".into(),
                domain: SourceDomain::Personal,
                title: "Wiki README".into(),
                summary: "[documents-personal] wiki/README.md".into(),
                body: "personal-vault-wiki-secret readme body".into(),
                url: Some("file:///tmp/Documents/Personal/wiki/README.md".into()),
                ts_ms: Some(1_798_132_828_000),
                sensitivity: Some(Sensitivity::PrivateSelf),
                emit_sink_event: Some(false),
                ..Default::default()
            },
            SourceItem {
                id: "plugin:wechat-local:wechat_article:biz_priv_1".into(),
                kind: "wechat_article".into(),
                domain: SourceDomain::Personal,
                title: "[公众号·示例] 推文标题".into(),
                summary: "推文摘要".into(),
                body: "wechat-article-archive-secret body".into(),
                ts_ms: Some(1_798_340_000_000),
                sensitivity: Some(Sensitivity::PrivateSelf),
                emit_sink_event: Some(false),
                ..Default::default()
            },
        ];

        let r1 = upsert_source_records(&kb_db, None, &items).unwrap();
        assert_eq!(r1.added, 3);

        // Simulate legacy mount_id (`source:personal_context`) with identical content_sha256;
        // re-upserting must migrate mount_id to `personal-context` rather than returning Unchanged.
        {
            let store = KbStore::open(&kb_db).unwrap();
            store
                .transaction(|tx| {
                    tx.execute(
                        "UPDATE artifacts SET mount_id='source:personal_context' WHERE id=?1",
                        ["plugin:personal-vault:personal-context:infra/resource-inventory.md"],
                    )?;
                    Ok(())
                })
                .unwrap();
        }
        let r2 = upsert_source_records(&kb_db, None, &items).unwrap();
        assert_eq!(r2.updated, 1);
        assert_eq!(r2.unchanged, 2);

        let pool = ut_kb::store::ReadPool::open(&kb_db).unwrap();
        let conn = pool.connection().unwrap();
        let row = |id: &str| -> (String, String, String) {
            conn.query_row(
                "SELECT mount_id, domain, sensitivity FROM artifacts WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap()
        };
        assert_eq!(
            row("plugin:personal-vault:personal-context:infra/resource-inventory.md"),
            (
                "personal-context".into(),
                "personal:context".into(),
                "private_self".into()
            )
        );
        assert_eq!(
            row("plugin:personal-vault:documents-personal:wiki/README.md"),
            (
                "personal-wiki".into(),
                "personal:wiki".into(),
                "private_self".into()
            )
        );
        assert_eq!(
            row("plugin:wechat-local:wechat_article:biz_priv_1"),
            (
                "source:wechat_article".into(),
                "archive:wechat_article".into(),
                "private_self".into()
            )
        );

        // None of the three personal/archive artifacts may leak into WorkOnly search.
        for secret in [
            "personal-vault-ctx-secret",
            "personal-vault-wiki-secret",
            "wechat-article-archive-secret",
        ] {
            assert!(
                search::search(&pool, AccessScope::WorkOnly, secret, None, 10, 0)
                    .unwrap()
                    .hits
                    .is_empty(),
                "{secret} leaked to WorkOnly"
            );
        }
    }
}
