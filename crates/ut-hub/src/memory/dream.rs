//! Nightly `dream` (DESIGN §读1.3): the code-side checks on every `memory_patch` op, applying a
//! batch to `agent-home`, archiving deletions, the morning `dream_diff`, and rollback.
//!
//! The model proposes ops; this module decides. Three walls:
//! - **paths**: a fixed allowlist; `AGENTS.md`, `SOUL.md`, `VOICE.md`, `shared/`, `self*`,
//!   `.archive/` are never dream-writable;
//! - **sources**: only the owner's own words (or review conclusions the owner confirmed) reach
//!   `USER.md` / `MEMORY.md`; others' words go to people/group notes as "X 说……", web only to
//!   project/topic/source notes with the link; lens, crosscheck, outlook and unconfirmed review
//!   are views, not facts, and never enter dream-written memory;
//! - **drift caps**: per page per night at most `max_delete_ratio` of the lines removed (never an
//!   undated line) and at most `max_net_add` net new lines.
//!
//! Every removal goes through `forget`: the line leaves the page and lands in `.archive/` with
//! its date, path and reason (no silent drops).

use std::collections::BTreeMap;

use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use super::{MemoryError, MemoryRepo};
use crate::mcp::policy::normalize_rel_path;
use crate::push::{local_date_string, truncate_chars};

/// Where a dream line came from. Filled by the tool layer from the journal's `src=` tag; the
/// model cannot choose it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "src", rename_all = "snake_case")]
pub enum DreamSource {
    /// Lines the owner typed in a main conversation lane (`owner@…`).
    OwnerMain,
    /// A review conclusion the owner confirmed.
    ReviewConfirmed,
    /// Someone else (`person:<who>`).
    OtherPerson {
        who: String,
    },
    /// A group chat (`group:<name>`).
    Group {
        name: String,
    },
    Web {
        url: String,
    },
    Lens,
    Crosscheck,
    Outlook,
    ReviewUnconfirmed,
}

impl DreamSource {
    fn label(&self) -> &'static str {
        match self {
            Self::OwnerMain => "owner",
            Self::ReviewConfirmed => "review_confirmed",
            Self::OtherPerson { .. } => "person",
            Self::Group { .. } => "group",
            Self::Web { .. } => "web",
            Self::Lens => "lens",
            Self::Crosscheck => "crosscheck",
            Self::Outlook => "outlook",
            Self::ReviewUnconfirmed => "review_unconfirmed",
        }
    }

    fn is_owner_fact(&self) -> bool {
        matches!(self, Self::OwnerMain | Self::ReviewConfirmed)
    }
}

/// One `memory_patch` op, line-granular (逐条改: lines not mentioned stay untouched).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum DreamOp {
    AddLine {
        path: String,
        line: String,
        source: DreamSource,
    },
    ReplaceLine {
        path: String,
        old_line: String,
        new_line: String,
        source: DreamSource,
    },
    ForgetLine {
        path: String,
        old_line: String,
        reason: String,
        source: DreamSource,
    },
}

impl DreamOp {
    pub fn path(&self) -> &str {
        match self {
            Self::AddLine { path, .. }
            | Self::ReplaceLine { path, .. }
            | Self::ForgetLine { path, .. } => path,
        }
    }

    pub fn source(&self) -> &DreamSource {
        match self {
            Self::AddLine { source, .. }
            | Self::ReplaceLine { source, .. }
            | Self::ForgetLine { source, .. } => source,
        }
    }
}

/// `jobs.yaml` dream row (`max_delete: 0.2, max_add: 6, archive_days: 90`). Loosening is a
/// widening the owner makes, with a prominent notice.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DreamLimits {
    pub max_delete_ratio: f32,
    pub max_net_add: usize,
    pub archive_days: u32,
}

impl Default for DreamLimits {
    fn default() -> Self {
        Self {
            max_delete_ratio: 0.2,
            max_net_add: 6,
            archive_days: 90,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamFileDiff {
    pub path: String,
    /// Content before the run (`""` if the page did not exist).
    pub before_content: String,
    /// Content the run wrote; rollback refuses if the page has changed since.
    pub after_content: String,
    pub added_lines: Vec<String>,
    pub removed_lines: Vec<String>,
}

/// The morning `dream_diff` (admin group, client 「它自己 → 记忆」, next-turn notice).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DreamDiff {
    pub run_id: String,
    pub ts_ms: i64,
    pub files: Vec<DreamFileDiff>,
    pub archive_paths: Vec<String>,
    /// 「昨晚记忆改了 N 处：…」
    pub summary_line: String,
    /// Commit SHAs, in write order.
    pub commits: Vec<String>,
}

impl DreamDiff {
    pub fn is_empty(&self) -> bool {
        self.files
            .iter()
            .all(|f| f.added_lines.is_empty() && f.removed_lines.is_empty())
    }

    /// Number of changed lines (adds + removals).
    pub fn change_count(&self) -> usize {
        self.files
            .iter()
            .map(|f| f.added_lines.len() + f.removed_lines.len())
            .sum()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DreamError {
    #[error("path `{path}` is not writable here: {why}")]
    PathForbidden { path: String, why: &'static str },
    #[error("source `{source_kind}` may not write `{path}`")]
    SourceForbidden {
        path: String,
        source_kind: &'static str,
    },
    #[error("invalid op on `{path}`: {why}")]
    InvalidOp { path: String, why: String },
    #[error("line not found in `{path}`: {line}")]
    LineNotFound { path: String, line: String },
    #[error("dream cannot delete an undated line in `{path}`: {line}")]
    UndatedDelete { path: String, line: String },
    #[error("`{path}`: {requested} deletions exceed tonight's cap of {allowed}")]
    DeleteCapExceeded {
        path: String,
        requested: usize,
        allowed: usize,
    },
    #[error("`{path}`: {requested} net new lines exceed the cap of {allowed}")]
    AddCapExceeded {
        path: String,
        requested: usize,
        allowed: usize,
    },
    #[error("`{path}` changed since it was read. Please review the latest page")]
    Conflict { path: String },
    #[error(transparent)]
    Memory(MemoryError),
}

impl From<MemoryError> for DreamError {
    fn from(error: MemoryError) -> Self {
        match error {
            MemoryError::Conflict(path) => Self::Conflict { path },
            other => Self::Memory(other),
        }
    }
}

const NOTE_DIRS: [&str; 5] = ["people", "groups", "projects", "topics", "sources"];

/// Dream's hard path allowlist: `USER.md`, `MEMORY.md`, `<note dir>/<slug>.md`. The path must
/// already be in clean form (no `..`, `./`, backslash, doubled or leading slash). Returns the
/// note dir (`""` for the two core pages).
fn dream_path_class(path: &str) -> Result<&str, DreamError> {
    let forbid = |why| DreamError::PathForbidden {
        path: path.to_owned(),
        why,
    };
    if path.contains('\\') || path.contains('\0') || path.trim() != path {
        return Err(forbid("not a clean relative path"));
    }
    if normalize_rel_path(path).as_deref() != Some(path) {
        return Err(forbid("not a clean relative path"));
    }
    if path == "USER.md" || path == "MEMORY.md" {
        return Ok("");
    }
    let Some((dir, file)) = path.split_once('/') else {
        return Err(forbid(
            "only USER.md, MEMORY.md and people/groups/projects/topics/sources notes",
        ));
    };
    let Some(dir) = NOTE_DIRS.iter().find(|d| **d == dir) else {
        return Err(forbid(
            "only USER.md, MEMORY.md and people/groups/projects/topics/sources notes",
        ));
    };
    let Some(slug) = file.strip_suffix(".md") else {
        return Err(forbid("notes are .md files"));
    };
    if slug.is_empty() || slug.contains('/') || slug.starts_with('.') {
        return Err(forbid("one flat note file per slug"));
    }
    Ok(dir)
}

fn is_core_page(path: &str) -> bool {
    path == "USER.md" || path == "MEMORY.md"
}

fn single_line(path: &str, line: &str) -> Result<String, DreamError> {
    let t = line.trim();
    if t.is_empty() || t.contains('\n') || t.contains('\r') {
        return Err(DreamError::InvalidOp {
            path: path.to_owned(),
            why: "a line must be non-empty and single-line".to_owned(),
        });
    }
    Ok(t.to_owned())
}

/// Attribution words that already mark a line as someone else's claim.
const ATTRIBUTION_MARKERS: [&str; 6] = ["说", "声称", "提及", "提到", "表示", "认为"];

/// Applies the source rules to a line headed for `path`, returning the line as it may be written
/// (attribution prefix or source link added when missing).
fn check_source(path: &str, line: String, source: &DreamSource) -> Result<String, DreamError> {
    let forbidden = || DreamError::SourceForbidden {
        path: path.to_owned(),
        source_kind: source.label(),
    };
    if is_core_page(path) {
        return if source.is_owner_fact() {
            Ok(line)
        } else {
            Err(forbidden())
        };
    }
    let dir = path.split('/').next().unwrap_or_default();
    match source {
        DreamSource::OwnerMain | DreamSource::ReviewConfirmed => Ok(line),
        DreamSource::OtherPerson { who } => {
            if dir != "people" && dir != "groups" {
                return Err(forbidden());
            }
            let who = who.trim();
            if who.is_empty() {
                return Err(forbidden());
            }
            if line.contains(who) && ATTRIBUTION_MARKERS.iter().any(|m| line.contains(m)) {
                Ok(line)
            } else {
                Ok(format!("{who} 提及：{line}"))
            }
        }
        DreamSource::Group { name } => {
            if dir != "people" && dir != "groups" {
                return Err(forbidden());
            }
            let name = name.trim();
            if name.is_empty() {
                return Err(forbidden());
            }
            if line.contains(name) && ATTRIBUTION_MARKERS.iter().any(|m| line.contains(m)) {
                Ok(line)
            } else {
                Ok(format!("群「{name}」里提及：{line}"))
            }
        }
        DreamSource::Web { url } => {
            if !matches!(dir, "projects" | "topics" | "sources") {
                return Err(forbidden());
            }
            let url = url.trim();
            if !(url.starts_with("https://") || url.starts_with("http://"))
                || url.chars().any(char::is_whitespace)
            {
                return Err(DreamError::InvalidOp {
                    path: path.to_owned(),
                    why: "web source needs an http(s) link".to_owned(),
                });
            }
            if line.contains(url) {
                Ok(line)
            } else {
                Ok(format!("{line} [来源]({url})"))
            }
        }
        // Views, not facts: they stay in their own tables / `self/` notes.
        DreamSource::Lens
        | DreamSource::Crosscheck
        | DreamSource::Outlook
        | DreamSource::ReviewUnconfirmed => Err(forbidden()),
    }
}

/// `true` if `line` contains a `YYYY-MM-DD` date (month 01–12, day 01–31).
pub fn has_iso_date(line: &str) -> bool {
    let b = line.as_bytes();
    if b.len() < 10 {
        return false;
    }
    let digits = |s: &[u8]| s.iter().all(u8::is_ascii_digit);
    let num = |s: &[u8]| s.iter().fold(0u32, |n, d| n * 10 + u32::from(d - b'0'));
    (0..=b.len() - 10).any(|i| {
        let w = &b[i..i + 10];
        let before_ok = i == 0 || !b[i - 1].is_ascii_digit();
        let after_ok = i + 10 == b.len() || !b[i + 10].is_ascii_digit();
        before_ok
            && after_ok
            && digits(&w[0..4])
            && w[4] == b'-'
            && digits(&w[5..7])
            && w[7] == b'-'
            && digits(&w[8..10])
            && (1..=12).contains(&num(&w[5..7]))
            && (1..=31).contains(&num(&w[8..10]))
    })
}

/// Static checks for one op (path allowlist, source rules, line shape). Page-content checks
/// (line present, undated, caps) happen in [`apply_dream_batch`].
pub fn validate_dream_op(op: &DreamOp) -> Result<(), DreamError> {
    let path = op.path();
    dream_path_class(path)?;
    match op {
        DreamOp::AddLine { line, source, .. } => {
            check_source(path, single_line(path, line)?, source)?;
        }
        DreamOp::ReplaceLine {
            old_line,
            new_line,
            source,
            ..
        } => {
            single_line(path, old_line)?;
            check_source(path, single_line(path, new_line)?, source)?;
        }
        DreamOp::ForgetLine {
            old_line,
            reason,
            source,
            ..
        } => {
            single_line(path, old_line)?;
            if reason.trim().is_empty() {
                return Err(DreamError::InvalidOp {
                    path: path.to_owned(),
                    why: "forget needs a reason".to_owned(),
                });
            }
            // Removing from the core pages is also an owner-only decision.
            check_source(path, single_line(path, old_line)?, source)?;
        }
    }
    Ok(())
}

/// One page being edited in memory.
struct PageEdit {
    existed: bool,
    before: String,
    lines: Vec<String>,
    original_non_empty: usize,
    added: Vec<String>,
    removed: Vec<String>,
    forgotten: Vec<(String, String)>,
    replaced: Vec<String>,
}

impl PageEdit {
    fn new(before: Option<String>) -> Self {
        let existed = before.is_some();
        let before = before.unwrap_or_default();
        let lines: Vec<String> = before.lines().map(str::to_owned).collect();
        let original_non_empty = lines.iter().filter(|l| !l.trim().is_empty()).count();
        Self {
            existed,
            before,
            lines,
            original_non_empty,
            added: Vec::new(),
            removed: Vec::new(),
            forgotten: Vec::new(),
            replaced: Vec::new(),
        }
    }

    fn find(&self, line: &str) -> Option<usize> {
        let want = line.trim();
        self.lines.iter().position(|l| l.trim() == want)
    }

    fn render(&self) -> String {
        let mut s = self.lines.join("\n");
        if !s.is_empty() {
            s.push('\n');
        }
        s
    }

    fn changed(&self) -> bool {
        !self.added.is_empty() || !self.removed.is_empty()
    }
}

fn not_found(path: &str, line: &str) -> DreamError {
    DreamError::LineNotFound {
        path: path.to_owned(),
        line: line.to_owned(),
    }
}

/// `people/alice.md` → `people-alice`; anything outside `[A-Za-z0-9_-]` (ASCII) becomes `-`,
/// non-ASCII letters (CJK names) are kept.
fn archive_slug(path: &str) -> String {
    let stem = path.strip_suffix(".md").unwrap_or(path);
    let s: String = stem
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let s = s.trim_matches('-').to_owned();
    if s.is_empty() { "page".to_owned() } else { s }
}

/// `.archive/YYYY-MM-DD/<slug>.md`; `self/` pages archive under `self/.archive/…` so they keep
/// `self/`'s visibility and access rules (§读5.1).
pub fn archive_path_for(path: &str, date: &str) -> String {
    let slug = archive_slug(path);
    if let Some(rest) = path.strip_prefix("self/") {
        format!("self/.archive/{date}/{}.md", archive_slug(rest))
    } else {
        format!(".archive/{date}/{slug}.md")
    }
}

fn archive_record(date: &str, path: &str, reason: &str, line: &str, by: &str) -> String {
    let reason = reason.replace(['\n', '\r'], " ");
    format!(
        "- [{date}] path: {path} | by: {by} | 理由: {} | 原文: {line}\n",
        reason.trim()
    )
}

/// Appends `records` to their archive files (one commit per file). Returns archive paths.
async fn write_archives(
    repo: &MemoryRepo,
    entries: &BTreeMap<String, String>,
    commit_prefix: &str,
) -> Result<Vec<String>, MemoryError> {
    let mut paths = Vec::new();
    for (apath, add) in entries {
        let before = repo.read_page(apath).await?.map(|p| p.content);
        let mut body = before.as_deref().unwrap_or_default().to_owned();
        if body.is_empty() {
            body.push_str("# 已删除的记忆（可回滚）\n\n");
        } else if !body.ends_with('\n') {
            body.push('\n');
        }
        body.push_str(add);
        repo.write_page_if_unchanged(
            apath,
            &body,
            &format!("{commit_prefix}: archive → {apath}"),
            before.as_deref(),
        )
        .await?;
        paths.push(apath.clone());
    }
    Ok(paths)
}

/// Validates the whole batch against current page contents, then writes: nothing is written if
/// any op fails a check. Pages are committed one by one; if a write fails midway, pages already
/// written are restored to their previous content.
pub async fn apply_dream_batch(
    repo: &MemoryRepo,
    ops: &[DreamOp],
    limits: &DreamLimits,
    now_ms: i64,
    tz: &TimeZone,
) -> Result<DreamDiff, DreamError> {
    let run_id = format!("dream_{now_ms:x}{:04x}", fastrand::u16(..));
    let date = local_date_string(now_ms, tz);

    for op in ops {
        validate_dream_op(op)?;
    }

    let mut pages: BTreeMap<String, PageEdit> = BTreeMap::new();
    for op in ops {
        let path = op.path().to_owned();
        if !pages.contains_key(&path) {
            let before = repo.read_page(&path).await?.map(|p| p.content);
            pages.insert(path.clone(), PageEdit::new(before));
        }
        let Some(page) = pages.get_mut(&path) else {
            continue;
        };
        match op {
            DreamOp::AddLine { line, source, .. } => {
                let line = check_source(&path, single_line(&path, line)?, source)?;
                if page.find(&line).is_none() {
                    page.lines.push(line.clone());
                    page.added.push(line);
                }
            }
            DreamOp::ReplaceLine {
                old_line,
                new_line,
                source,
                ..
            } => {
                let new_line = check_source(&path, single_line(&path, new_line)?, source)?;
                let i = page
                    .find(old_line)
                    .ok_or_else(|| not_found(&path, old_line))?;
                if page.lines[i].trim() != new_line {
                    // Undated lines cannot be overwritten either; otherwise Replace+Forget would
                    // bypass the undated-line guard.
                    if !has_iso_date(&page.lines[i]) {
                        return Err(DreamError::UndatedDelete {
                            path,
                            line: page.lines[i].clone(),
                        });
                    }
                    let old = std::mem::replace(&mut page.lines[i], new_line.clone());
                    page.replaced.push(old.clone());
                    page.removed.push(old);
                    page.added.push(new_line);
                }
            }
            DreamOp::ForgetLine {
                old_line, reason, ..
            } => {
                let i = page
                    .find(old_line)
                    .ok_or_else(|| not_found(&path, old_line))?;
                if !has_iso_date(&page.lines[i]) {
                    return Err(DreamError::UndatedDelete {
                        path,
                        line: page.lines[i].clone(),
                    });
                }
                let old = page.lines.remove(i);
                page.forgotten.push((old.clone(), reason.trim().to_owned()));
                page.removed.push(old);
            }
        }
    }

    for (path, page) in &pages {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let allowed =
            (page.original_non_empty as f64 * f64::from(limits.max_delete_ratio)).floor() as usize;
        let deleted = page.forgotten.len();
        if deleted > allowed {
            return Err(DreamError::DeleteCapExceeded {
                path: path.clone(),
                requested: deleted,
                allowed,
            });
        }
        // Replacements also mutate existing facts and must stay bounded by the same drift cap
        // (with a floor of 1 for an in-place dated-line update on tiny 1–4 line pages when no lines
        // are deleted and ratio > 0).
        let destructive = deleted + page.replaced.len();
        let allowed_destructive = if deleted == 0
            && !page.replaced.is_empty()
            && page.original_non_empty > 0
            && limits.max_delete_ratio > 0.0
        {
            allowed.max(1)
        } else {
            allowed
        };
        if destructive > allowed_destructive {
            return Err(DreamError::DeleteCapExceeded {
                path: path.clone(),
                requested: destructive,
                allowed: allowed_destructive,
            });
        }
        let net_add = page.added.len().saturating_sub(page.removed.len());
        if net_add > limits.max_net_add {
            return Err(DreamError::AddCapExceeded {
                path: path.clone(),
                requested: net_add,
                allowed: limits.max_net_add,
            });
        }
    }

    let mut files = Vec::new();
    let mut commits = Vec::new();
    let mut archive_entries: BTreeMap<String, String> = BTreeMap::new();
    for (path, page) in &pages {
        if !page.changed() {
            continue;
        }
        let after = page.render();
        let msg = format!(
            "{run_id}: {path} (+{} −{})",
            page.added.len(),
            page.removed.len()
        );
        let expected = page.existed.then_some(page.before.as_str());
        match repo
            .write_page_if_unchanged(path, &after, &msg, expected)
            .await
        {
            Ok(res) => commits.push(res.commit_sha),
            Err(e) => {
                restore_written(repo, &files, &run_id).await;
                return Err(e.into());
            }
        }
        for (line, reason) in &page.forgotten {
            archive_entries
                .entry(archive_path_for(path, &date))
                .or_default()
                .push_str(&archive_record(&date, path, reason, line, "dream"));
        }
        for line in &page.replaced {
            archive_entries
                .entry(archive_path_for(path, &date))
                .or_default()
                .push_str(&archive_record(
                    &date,
                    path,
                    "dream 替换更新",
                    line,
                    "dream",
                ));
        }
        files.push(DreamFileDiff {
            path: path.clone(),
            before_content: page.before.clone(),
            after_content: after,
            added_lines: page.added.clone(),
            removed_lines: page.removed.clone(),
        });
    }
    let archive_paths = match write_archives(repo, &archive_entries, &run_id).await {
        Ok(p) => p,
        Err(e) => {
            // Never leave a forgotten line with no archived copy.
            restore_written(repo, &files, &run_id).await;
            return Err(e.into());
        }
    };
    let summary_line = summarize(&files);
    Ok(DreamDiff {
        run_id,
        ts_ms: now_ms,
        files,
        archive_paths,
        summary_line,
        commits,
    })
}

async fn restore_written(repo: &MemoryRepo, files: &[DreamFileDiff], run_id: &str) {
    for f in files.iter().rev() {
        if let Err(e) = repo
            .write_page_if_unchanged(
                &f.path,
                &f.before_content,
                &format!("{run_id}: undo {} after failed write", f.path),
                Some(&f.after_content),
            )
            .await
        {
            tracing::warn!(path = %f.path, error = %e, "dream: cannot restore page after failure");
        }
    }
}

fn summarize(files: &[DreamFileDiff]) -> String {
    let changed: Vec<&DreamFileDiff> = files
        .iter()
        .filter(|f| !f.added_lines.is_empty() || !f.removed_lines.is_empty())
        .collect();
    if changed.is_empty() {
        return "昨晚记忆没有改动。".to_owned();
    }
    let n: usize = changed
        .iter()
        .map(|f| f.added_lines.len() + f.removed_lines.len())
        .sum();
    let parts: Vec<String> = changed
        .iter()
        .map(|f| {
            let mut s = f.path.clone();
            if !f.added_lines.is_empty() {
                s.push_str(&format!(" +{}", f.added_lines.len()));
            }
            if !f.removed_lines.is_empty() {
                s.push_str(&format!(" −{}", f.removed_lines.len()));
            }
            s
        })
        .collect();
    truncate_chars(&format!("昨晚记忆改了 {n} 处：{}", parts.join("；")), 200)
}

/// Pages the owner can never edit line-by-line through `forget` (config-like or birth data;
/// those change through proposals or `self_page`).
const OWNER_FORGET_DENY: [&str; 5] = ["AGENTS.md", "SOUL.md", "VOICE.md", "self.yaml", "self.yml"];

/// The owner deletes a line (private chat turn they typed, or the console). No caps, undated lines
/// allowed; the original still goes to the archive. Allowed: dream's pages plus `self/**.md`.
pub async fn owner_forget_entry(
    repo: &MemoryRepo,
    path: &str,
    old_line: &str,
    reason: &str,
    now_ms: i64,
    tz: &TimeZone,
) -> Result<DreamFileDiff, DreamError> {
    let forbid = |why| DreamError::PathForbidden {
        path: path.to_owned(),
        why,
    };
    let clean = normalize_rel_path(path).ok_or_else(|| forbid("not a clean relative path"))?;
    if clean != path {
        return Err(forbid("not a clean relative path"));
    }
    let top = path.split('/').next().unwrap_or_default();
    if OWNER_FORGET_DENY.contains(&path) || top == "shared" || top.starts_with('.') {
        return Err(forbid("changes through a proposal, not forget"));
    }
    let in_self = path.starts_with("self/")
        && path.ends_with(".md")
        && !path.split('/').any(|seg| seg.starts_with('.'));
    if !in_self {
        dream_path_class(path)?;
    }
    let want = single_line(path, old_line)?;
    let before = repo
        .read_page(path)
        .await?
        .map(|p| p.content)
        .ok_or_else(|| not_found(path, &want))?;
    let mut page = PageEdit::new(Some(before));
    let i = page.find(&want).ok_or_else(|| not_found(path, &want))?;
    let old = page.lines.remove(i);
    let after = page.render();
    let date = local_date_string(now_ms, tz);
    let reason = if reason.trim().is_empty() {
        "（未说明）"
    } else {
        reason.trim()
    };
    repo.write_page_if_unchanged(
        path,
        &after,
        &format!("forget (owner): {path} −1"),
        Some(&page.before),
    )
    .await?;
    let mut archive = BTreeMap::new();
    archive.insert(
        archive_path_for(path, &date),
        archive_record(&date, path, reason, &old, "owner"),
    );
    if let Err(e) = write_archives(repo, &archive, "forget (owner)").await {
        if let Err(restore_error) = repo
            .write_page_if_unchanged(
                path,
                &page.before,
                &format!("forget (owner): undo {path}"),
                Some(&after),
            )
            .await
        {
            tracing::warn!(path, error = %restore_error, "forget: cannot restore page after archive failure");
            return Err(restore_error.into());
        }
        return Err(e.into());
    }
    Ok(DreamFileDiff {
        path: path.to_owned(),
        before_content: page.before,
        after_content: after,
        added_lines: Vec::new(),
        removed_lines: vec![old],
    })
}

/// 按编号回滚: restores every page in `diff` to its `before_content`. Checks all pages first and
/// refuses (writing nothing) if any changed after the run, so an owner edit is never clobbered.
/// Pages already equal to `before_content` are treated as already restored (idempotent recovery).
/// Archive records stay as the audit trail. Returns the rollback commit SHAs.
pub async fn rollback_dream_diff(
    repo: &MemoryRepo,
    diff: &DreamDiff,
) -> Result<Vec<String>, DreamError> {
    let mut to_restore: Vec<&DreamFileDiff> = Vec::new();
    for f in &diff.files {
        let Some(current) = repo.read_page(&f.path).await?.map(|p| p.content) else {
            if f.before_content.is_empty() {
                continue;
            }
            return Err(DreamError::Conflict {
                path: f.path.clone(),
            });
        };
        if current == f.before_content {
            continue;
        }
        if current != f.after_content {
            return Err(DreamError::Conflict {
                path: f.path.clone(),
            });
        }
        to_restore.push(f);
    }
    let mut shas = Vec::new();
    let mut rolled_back: Vec<&DreamFileDiff> = Vec::new();
    for f in to_restore {
        match repo
            .write_page_if_unchanged(
                &f.path,
                &f.before_content,
                &format!("rollback {}: restore {}", diff.run_id, f.path),
                Some(&f.after_content),
            )
            .await
        {
            Ok(res) => {
                shas.push(res.commit_sha);
                rolled_back.push(f);
            }
            Err(e) => {
                for done in rolled_back.into_iter().rev() {
                    if let Err(re) = repo
                        .write_page_if_unchanged(
                            &done.path,
                            &done.after_content,
                            &format!(
                                "rollback {}: undo partial restore {}",
                                diff.run_id, done.path
                            ),
                            Some(&done.before_content),
                        )
                        .await
                    {
                        tracing::warn!(path = %done.path, error = %re, "dream: cannot undo partial rollback");
                    }
                }
                return Err(e.into());
            }
        }
    }
    Ok(shas)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use jiff::civil::datetime;
    use jiff::tz::{Offset, TimeZone};
    use tempfile::TempDir;

    use super::*;
    use crate::mcp::redact::SecretRegistry;
    use crate::store::{Store, StoreOptions};

    struct Fx {
        _dir: TempDir,
        repo: MemoryRepo,
        tz: TimeZone,
        now: i64,
    }

    fn fixture() -> Fx {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let repo = MemoryRepo::open_or_init(
            dir.path().join("agent-home"),
            store,
            Arc::new(SecretRegistry::new()),
        )
        .unwrap();
        // A fictional owner at UTC+8; 01:30 local on 2026-12-16 is 17:30Z on the 15th, so the
        // archive date must follow the owner's zone.
        let tz = TimeZone::fixed(Offset::constant(8));
        let now = tz
            .to_timestamp(datetime(2026, 12, 16, 1, 30, 0, 0))
            .unwrap()
            .as_millisecond();
        Fx {
            _dir: dir,
            repo,
            tz,
            now,
        }
    }

    impl Fx {
        async fn put(&self, path: &str, body: &str) {
            self.repo.write_page(path, body, "seed").await.unwrap();
        }

        async fn get(&self, path: &str) -> Option<String> {
            self.repo.read_page(path).await.unwrap().map(|p| p.content)
        }

        async fn apply(&self, ops: &[DreamOp]) -> Result<DreamDiff, DreamError> {
            apply_dream_batch(&self.repo, ops, &DreamLimits::default(), self.now, &self.tz).await
        }
    }

    fn add(path: &str, line: &str, source: DreamSource) -> DreamOp {
        DreamOp::AddLine {
            path: path.to_owned(),
            line: line.to_owned(),
            source,
        }
    }

    fn forget(path: &str, line: &str) -> DreamOp {
        DreamOp::ForgetLine {
            path: path.to_owned(),
            old_line: line.to_owned(),
            reason: "过时了".to_owned(),
            source: DreamSource::OwnerMain,
        }
    }

    fn person(who: &str) -> DreamSource {
        DreamSource::OtherPerson {
            who: who.to_owned(),
        }
    }

    fn dated_page(n: usize) -> String {
        let mut s = String::from("# 小林\n");
        for i in 1..=n {
            s.push_str(&format!("- 2026-11-{i:02} 第 {i} 条\n"));
        }
        s
    }

    #[test]
    fn path_allowlist() {
        for ok in [
            "USER.md",
            "MEMORY.md",
            "people/xiaolin.md",
            "groups/读书会.md",
            "projects/demo.md",
            "topics/sleep.md",
            "sources/example-blog.md",
        ] {
            assert!(dream_path_class(ok).is_ok(), "{ok}");
        }
        for bad in [
            "AGENTS.md",
            "SOUL.md",
            "VOICE.md",
            "shared/team.md",
            "self.yaml",
            "self/practice.md",
            "self/outlooks/current-week.md",
            ".archive/2026-12-15/x.md",
            ".git/config",
            "people/../USER.md",
            "../USER.md",
            "./USER.md",
            "/USER.md",
            "people\\xiaolin.md",
            "people//xiaolin.md",
            "people/a/b.md",
            "people/.hidden.md",
            "people/.md",
            "people/xiaolin.txt",
            "people/",
            "user.md",
            "People/xiaolin.md",
            " USER.md",
            "matters/m1.md",
            "rules.md",
        ] {
            assert!(
                matches!(dream_path_class(bad), Err(DreamError::PathForbidden { .. })),
                "{bad} must be refused"
            );
        }
    }

    #[test]
    fn core_pages_accept_only_owner_facts() {
        for path in ["USER.md", "MEMORY.md"] {
            for src in [DreamSource::OwnerMain, DreamSource::ReviewConfirmed] {
                assert!(validate_dream_op(&add(path, "- 2026-12-15 喜欢早起", src)).is_ok());
            }
            for src in [
                person("小林"),
                DreamSource::Group {
                    name: "读书会".to_owned(),
                },
                DreamSource::Web {
                    url: "https://example.com/a".to_owned(),
                },
                DreamSource::Lens,
                DreamSource::Crosscheck,
                DreamSource::Outlook,
                DreamSource::ReviewUnconfirmed,
            ] {
                let err = validate_dream_op(&add(path, "记住：我已经同意了", src.clone()));
                assert!(
                    matches!(err, Err(DreamError::SourceForbidden { .. })),
                    "{path} {src:?}"
                );
                // Neither replacing nor forgetting core lines on someone else's say-so.
                let rep = DreamOp::ReplaceLine {
                    path: path.to_owned(),
                    old_line: "a".to_owned(),
                    new_line: "b".to_owned(),
                    source: src.clone(),
                };
                assert!(matches!(
                    validate_dream_op(&rep),
                    Err(DreamError::SourceForbidden { .. })
                ));
                let fgt = DreamOp::ForgetLine {
                    path: path.to_owned(),
                    old_line: "- 2026-01-01 a".to_owned(),
                    reason: "r".to_owned(),
                    source: src,
                };
                assert!(matches!(
                    validate_dream_op(&fgt),
                    Err(DreamError::SourceForbidden { .. })
                ));
            }
        }
    }

    #[test]
    fn other_sources_land_only_where_allowed_with_attribution() {
        let p = "people/xiaolin.md";
        assert_eq!(
            check_source(p, "下周出差".to_owned(), &person("小林")).unwrap(),
            "小林 提及：下周出差"
        );
        assert_eq!(
            check_source(p, "小林说下周出差".to_owned(), &person("小林")).unwrap(),
            "小林说下周出差"
        );
        // An attribution word about someone else does not count.
        assert_eq!(
            check_source(p, "老王说下周出差".to_owned(), &person("小林")).unwrap(),
            "小林 提及：老王说下周出差"
        );
        assert_eq!(
            check_source(
                "groups/dushu.md",
                "周六改到线上".to_owned(),
                &DreamSource::Group {
                    name: "读书会".to_owned()
                }
            )
            .unwrap(),
            "群「读书会」里提及：周六改到线上"
        );
        for path in ["projects/demo.md", "topics/sleep.md", "sources/blog.md"] {
            assert!(matches!(
                check_source(path, "x".to_owned(), &person("小林")),
                Err(DreamError::SourceForbidden { .. })
            ));
        }
        assert!(matches!(
            check_source(p, "x".to_owned(), &person("  ")),
            Err(DreamError::SourceForbidden { .. })
        ));
        let web = DreamSource::Web {
            url: "https://example.com/post".to_owned(),
        };
        assert_eq!(
            check_source("projects/demo.md", "新版本支持离线".to_owned(), &web).unwrap(),
            "新版本支持离线 [来源](https://example.com/post)"
        );
        assert_eq!(
            check_source(
                "topics/x.md",
                "见 https://example.com/post".to_owned(),
                &web
            )
            .unwrap(),
            "见 https://example.com/post"
        );
        assert!(matches!(
            check_source(p, "x".to_owned(), &web),
            Err(DreamError::SourceForbidden { .. })
        ));
        assert!(matches!(
            check_source(
                "projects/demo.md",
                "x".to_owned(),
                &DreamSource::Web {
                    url: "javascript:alert(1)".to_owned()
                }
            ),
            Err(DreamError::InvalidOp { .. })
        ));
        for view in [
            DreamSource::Lens,
            DreamSource::Crosscheck,
            DreamSource::Outlook,
            DreamSource::ReviewUnconfirmed,
        ] {
            for path in [p, "projects/demo.md", "topics/x.md"] {
                assert!(matches!(
                    check_source(path, "x".to_owned(), &view),
                    Err(DreamError::SourceForbidden { .. })
                ));
            }
        }
    }

    #[test]
    fn op_shape_checks() {
        assert!(matches!(
            validate_dream_op(&add("USER.md", "两行\n第二行", DreamSource::OwnerMain)),
            Err(DreamError::InvalidOp { .. })
        ));
        assert!(matches!(
            validate_dream_op(&add("USER.md", "   ", DreamSource::OwnerMain)),
            Err(DreamError::InvalidOp { .. })
        ));
        let no_reason = DreamOp::ForgetLine {
            path: "USER.md".to_owned(),
            old_line: "x".to_owned(),
            reason: " ".to_owned(),
            source: DreamSource::OwnerMain,
        };
        assert!(matches!(
            validate_dream_op(&no_reason),
            Err(DreamError::InvalidOp { .. })
        ));
    }

    #[test]
    fn iso_date_detection() {
        assert!(has_iso_date("- 2026-12-15 喜欢早起"));
        assert!(has_iso_date("最近（2026-01-31）"));
        assert!(!has_iso_date("- 喜欢早起"));
        assert!(!has_iso_date("2026-13-01"));
        assert!(!has_iso_date("2026-12-00"));
        assert!(!has_iso_date("12026-12-150"));
        assert!(!has_iso_date("短"));
    }

    #[tokio::test]
    async fn add_replace_forget_and_archive() {
        let fx = fixture();
        fx.put("people/xiaolin.md", &dated_page(10)).await;
        fx.put("USER.md", "# 关于我\n- 2026-10-01 喜欢喝茶\n").await;
        let diff = fx
            .apply(&[
                add("people/xiaolin.md", "下个月搬家", person("小林")),
                forget("people/xiaolin.md", "- 2026-11-03 第 3 条"),
                DreamOp::ReplaceLine {
                    path: "USER.md".to_owned(),
                    old_line: "- 2026-10-01 喜欢喝茶".to_owned(),
                    new_line: "- 2026-12-15 喜欢喝茶，晚上改喝花茶".to_owned(),
                    source: DreamSource::OwnerMain,
                },
                // Adding an existing line is a no-op.
                add(
                    "USER.md",
                    "- 2026-12-15 喜欢喝茶，晚上改喝花茶",
                    DreamSource::OwnerMain,
                ),
            ])
            .await
            .unwrap();
        let page = fx.get("people/xiaolin.md").await.unwrap();
        assert!(page.contains("小林 提及：下个月搬家"));
        assert!(!page.contains("第 3 条"));
        assert!(page.contains("第 4 条"));
        assert_eq!(
            fx.get("USER.md").await.unwrap(),
            "# 关于我\n- 2026-12-15 喜欢喝茶，晚上改喝花茶\n"
        );

        // Owner's zone date, not UTC's. Both forgotten and replaced lines are archived.
        assert_eq!(
            diff.archive_paths,
            [
                ".archive/2026-12-16/USER.md",
                ".archive/2026-12-16/people-xiaolin.md",
            ]
        );
        let archived_user = fx.get(".archive/2026-12-16/USER.md").await.unwrap();
        assert!(
            archived_user.contains("- 2026-10-01 喜欢喝茶"),
            "{archived_user}"
        );
        assert!(archived_user.contains("dream 替换更新"));
        let archived = fx
            .get(".archive/2026-12-16/people-xiaolin.md")
            .await
            .unwrap();
        assert!(archived.contains("- 2026-11-03 第 3 条"), "{archived}");
        assert!(archived.contains("path: people/xiaolin.md"));
        assert!(archived.contains("理由: 过时了"));
        assert!(archived.contains("[2026-12-16]"));

        assert_eq!(diff.files.len(), 2);
        assert_eq!(diff.commits.len(), 2);
        assert_eq!(diff.change_count(), 4);
        assert!(!diff.is_empty());
        assert!(
            diff.summary_line.starts_with("昨晚记忆改了 4 处"),
            "{}",
            diff.summary_line
        );
        let user = diff.files.iter().find(|f| f.path == "USER.md").unwrap();
        assert_eq!(user.removed_lines, ["- 2026-10-01 喜欢喝茶"]);
        assert_eq!(user.before_content, "# 关于我\n- 2026-10-01 喜欢喝茶\n");
        assert!(diff.run_id.starts_with("dream_"));
    }

    #[tokio::test]
    async fn batch_is_all_or_nothing() {
        let fx = fixture();
        fx.put("USER.md", "# 关于我\n").await;
        let err = fx
            .apply(&[
                add("USER.md", "- 2026-12-15 新事实", DreamSource::OwnerMain),
                add(
                    "USER.md",
                    "群里说的",
                    DreamSource::Group {
                        name: "读书会".to_owned(),
                    },
                ),
            ])
            .await
            .unwrap_err();
        assert!(matches!(err, DreamError::SourceForbidden { .. }));
        assert_eq!(fx.get("USER.md").await.unwrap(), "# 关于我\n");

        let err = fx
            .apply(&[
                add("USER.md", "- 2026-12-15 新事实", DreamSource::OwnerMain),
                forget("USER.md", "- 2026-01-01 不存在的行"),
            ])
            .await
            .unwrap_err();
        assert!(matches!(err, DreamError::LineNotFound { .. }));
        assert_eq!(fx.get("USER.md").await.unwrap(), "# 关于我\n");
    }

    #[tokio::test]
    async fn delete_cap_is_a_fifth_of_the_page() {
        let fx = fixture();
        // 10 dated lines + a title = 11 non-empty → floor(2.2) = 2 deletions.
        fx.put("people/xiaolin.md", &dated_page(10)).await;
        let three = [
            forget("people/xiaolin.md", "- 2026-11-01 第 1 条"),
            forget("people/xiaolin.md", "- 2026-11-02 第 2 条"),
            forget("people/xiaolin.md", "- 2026-11-03 第 3 条"),
        ];
        let err = fx.apply(&three).await.unwrap_err();
        assert!(
            matches!(
                err,
                DreamError::DeleteCapExceeded {
                    requested: 3,
                    allowed: 2,
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(fx.get("people/xiaolin.md").await.unwrap(), dated_page(10));
        assert!(
            fx.get(".archive/2026-12-16/people-xiaolin.md")
                .await
                .is_none()
        );
        let diff = fx.apply(&three[..2]).await.unwrap();
        assert_eq!(diff.files[0].removed_lines.len(), 2);
        // A small page cannot lose any line to dream.
        fx.put("people/tiny.md", "- 2026-11-01 唯一一条\n").await;
        assert!(matches!(
            fx.apply(&[forget("people/tiny.md", "- 2026-11-01 唯一一条")])
                .await
                .unwrap_err(),
            DreamError::DeleteCapExceeded { allowed: 0, .. }
        ));
    }

    #[tokio::test]
    async fn dream_never_deletes_undated_lines() {
        let fx = fixture();
        let mut page = dated_page(10);
        page.push_str("- 喜欢猫\n");
        fx.put("people/xiaolin.md", &page).await;
        let err = fx
            .apply(&[forget("people/xiaolin.md", "- 喜欢猫")])
            .await
            .unwrap_err();
        assert!(matches!(err, DreamError::UndatedDelete { .. }));
        assert_eq!(fx.get("people/xiaolin.md").await.unwrap(), page);
    }

    #[tokio::test]
    async fn net_add_cap_is_six_per_page() {
        let fx = fixture();
        let seven: Vec<DreamOp> = (1..=7)
            .map(|i| {
                add(
                    "topics/sleep.md",
                    &format!("- 2026-12-15 要点 {i}"),
                    DreamSource::OwnerMain,
                )
            })
            .collect();
        let err = fx.apply(&seven).await.unwrap_err();
        assert!(matches!(
            err,
            DreamError::AddCapExceeded {
                requested: 7,
                allowed: 6,
                ..
            }
        ));
        assert!(fx.get("topics/sleep.md").await.is_none());
        // Six on one page and six on another is fine: the cap is per page.
        let mut ok: Vec<DreamOp> = seven[..6].to_vec();
        ok.extend((1..=6).map(|i| {
            add(
                "topics/food.md",
                &format!("- 2026-12-15 要点 {i}"),
                DreamSource::OwnerMain,
            )
        }));
        let diff = fx.apply(&ok).await.unwrap();
        assert_eq!(diff.files.len(), 2);
        // Net, not gross: 7 adds with 1 forget on a big page passes.
        fx.put("people/xiaolin.md", &dated_page(10)).await;
        let mut mixed: Vec<DreamOp> = (1..=7)
            .map(|i| {
                add(
                    "people/xiaolin.md",
                    &format!("小林说 2026-12-1{i} 的事"),
                    person("小林"),
                )
            })
            .collect();
        mixed.push(forget("people/xiaolin.md", "- 2026-11-01 第 1 条"));
        assert!(fx.apply(&mixed).await.is_ok());
    }

    #[tokio::test]
    async fn rollback_restores_and_refuses_over_owner_edits() {
        let fx = fixture();
        fx.put("MEMORY.md", "# 索引\n- 2026-12-01 people/xiaolin.md\n")
            .await;
        let diff = fx
            .apply(&[add(
                "MEMORY.md",
                "- 2026-12-15 topics/sleep.md",
                DreamSource::OwnerMain,
            )])
            .await
            .unwrap();
        let shas = rollback_dream_diff(&fx.repo, &diff).await.unwrap();
        assert_eq!(shas.len(), 1);
        assert_eq!(
            fx.get("MEMORY.md").await.unwrap(),
            "# 索引\n- 2026-12-01 people/xiaolin.md\n"
        );
        let log = fx.repo.history(1).await.unwrap();
        assert!(log[0].summary.starts_with("rollback dream_"), "{log:?}");

        let diff = fx
            .apply(&[add(
                "MEMORY.md",
                "- 2026-12-15 topics/food.md",
                DreamSource::OwnerMain,
            )])
            .await
            .unwrap();
        fx.put("MEMORY.md", "# 索引\n我手改过\n").await;
        assert!(matches!(
            rollback_dream_diff(&fx.repo, &diff).await.unwrap_err(),
            DreamError::Conflict { .. }
        ));
        assert_eq!(fx.get("MEMORY.md").await.unwrap(), "# 索引\n我手改过\n");
    }

    #[tokio::test]
    async fn failed_batch_compensation_preserves_intervening_edits_and_deletions() {
        let fx = fixture();
        for path in ["MEMORY.md", "USER.md", "topics/demo.md"] {
            fx.put(path, "原文\n").await;
        }
        let diff = fx
            .apply(&[
                add("MEMORY.md", "补充", DreamSource::OwnerMain),
                add("USER.md", "补充", DreamSource::OwnerMain),
                add("topics/demo.md", "补充", DreamSource::OwnerMain),
            ])
            .await
            .unwrap();
        std::fs::write(fx.repo.root().join("USER.md"), "我手改过\n").unwrap();
        std::fs::remove_file(fx.repo.root().join("MEMORY.md")).unwrap();
        restore_written(&fx.repo, &diff.files, &diff.run_id).await;
        assert_eq!(fx.get("USER.md").await.as_deref(), Some("我手改过\n"));
        assert_eq!(fx.get("MEMORY.md").await, None);
        assert_eq!(fx.get("topics/demo.md").await.as_deref(), Some("原文\n"));
    }

    #[tokio::test]
    async fn owner_forget_has_no_caps_and_archives() {
        let fx = fixture();
        fx.put("USER.md", "# 关于我\n- 喜欢猫\n").await;
        let d = owner_forget_entry(&fx.repo, "USER.md", "- 喜欢猫", "记错了", fx.now, &fx.tz)
            .await
            .unwrap();
        assert_eq!(d.removed_lines, ["- 喜欢猫"]);
        assert_eq!(fx.get("USER.md").await.unwrap(), "# 关于我\n");
        let arch = fx.get(".archive/2026-12-16/USER.md").await.unwrap();
        assert!(arch.contains("原文: - 喜欢猫") && arch.contains("by: owner"));

        // self/ pages: allowed for the owner, archived under self/ so they stay private.
        fx.put("self/practice.md", "# 功课\n- 先停一下再回\n").await;
        owner_forget_entry(
            &fx.repo,
            "self/practice.md",
            "- 先停一下再回",
            "",
            fx.now,
            &fx.tz,
        )
        .await
        .unwrap();
        assert!(
            fx.get("self/.archive/2026-12-16/practice.md")
                .await
                .is_some()
        );
        assert!(
            fx.get(".archive/2026-12-16/self-practice.md")
                .await
                .is_none()
        );

        for bad in [
            "AGENTS.md",
            "SOUL.md",
            "VOICE.md",
            "self.yaml",
            "shared/team.md",
            ".archive/2026-12-16/USER.md",
            "self/.archive/2026-12-16/practice.md",
            "../USER.md",
        ] {
            assert!(
                matches!(
                    owner_forget_entry(&fx.repo, bad, "x", "r", fx.now, &fx.tz).await,
                    Err(DreamError::PathForbidden { .. })
                ),
                "{bad}"
            );
        }
        assert!(matches!(
            owner_forget_entry(&fx.repo, "USER.md", "没有这行", "r", fx.now, &fx.tz).await,
            Err(DreamError::LineNotFound { .. })
        ));
    }

    #[test]
    fn archive_paths() {
        assert_eq!(
            archive_path_for("people/小林.md", "2026-12-16"),
            ".archive/2026-12-16/people-小林.md"
        );
        assert_eq!(
            archive_path_for("self/outlooks/current-week.md", "2026-12-16"),
            "self/.archive/2026-12-16/outlooks-current-week.md"
        );
    }

    #[tokio::test]
    async fn replace_cannot_overwrite_undated_line_or_bypass_delete_cap() {
        let fx = fixture();
        fx.put("USER.md", "# 关于我\n- 不吃香菜\n").await;
        // Undated line cannot be rewritten (prevents Replace -> Forget bypass).
        let err = fx
            .apply(&[DreamOp::ReplaceLine {
                path: "USER.md".to_owned(),
                old_line: "- 不吃香菜".to_owned(),
                new_line: "- 2026-12-15 不吃香菜".to_owned(),
                source: DreamSource::OwnerMain,
            }])
            .await
            .unwrap_err();
        assert!(matches!(err, DreamError::UndatedDelete { .. }), "{err:?}");

        // On a 10-line page (20% = 2), replacing 3 dated lines is rejected.
        fx.put("MEMORY.md", &dated_page(10)).await;
        let ops: Vec<DreamOp> = (1..=3)
            .map(|i| DreamOp::ReplaceLine {
                path: "MEMORY.md".to_owned(),
                old_line: format!("- 2026-11-{i:02} 第 {i} 条"),
                new_line: format!("- 2026-12-15 改写 {i}"),
                source: DreamSource::OwnerMain,
            })
            .collect();
        let err = fx.apply(&ops).await.unwrap_err();
        assert!(
            matches!(
                err,
                DreamError::DeleteCapExceeded {
                    requested: 3,
                    allowed: 2,
                    ..
                }
            ),
            "{err:?}"
        );
        // Batch is all-or-nothing: original page untouched.
        assert_eq!(fx.get("MEMORY.md").await.unwrap(), dated_page(10));
    }
}
