//! Composer assists, pure and UI-free: the `/` popover (session controls, the agent's own slash
//! commands, local skills) and the `@` popover (workspace files, knowledge-base hits), plus the
//! bounded workspace file scan and the context-window meter.
//!
//! Detection only looks at the draft's text (start for `/`, end for `@`): the field has no caret
//! API, and typing happens at the end in practice.

use std::collections::HashSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use ut_protocol::api::views::{KbHitView, SkillEntry};

/// Popover section of a `/` candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SlashSection {
    Session,
    Agent,
    Skill,
}

impl SlashSection {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Session => "会话控制",
            Self::Agent => "Agent 命令",
            Self::Skill => "我的技能",
        }
    }
}

/// What confirming a `/` candidate does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashAction {
    Compact,
    Handoff,
    New,
    Stop,
    /// Puts `/<name> ` into the draft so the owner can add instructions or send it as is.
    Insert(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashCandidate {
    /// Without the leading `/`.
    pub name: String,
    pub description: String,
    pub section: SlashSection,
    /// `项目` / `Claude` / `Agents` / `Codex` / `Antigravity` for skills.
    pub badge: Option<String>,
    pub action: SlashAction,
}

/// The four session controls UT handles itself.
pub fn builtin_slash_commands() -> Vec<SlashCandidate> {
    [
        ("compact", "压缩当前上下文窗口", SlashAction::Compact),
        (
            "handoff",
            "结构化交接到干净新线程（S21）",
            SlashAction::Handoff,
        ),
        ("new", "在当前项目开启新线程", SlashAction::New),
        ("stop", "中止当前正在生成的回复", SlashAction::Stop),
    ]
    .into_iter()
    .map(|(name, description, action)| SlashCandidate {
        name: name.to_owned(),
        description: description.to_owned(),
        section: SlashSection::Session,
        badge: None,
        action,
    })
    .collect()
}

/// `Some(query)` while the draft is a bare `/word` being typed (no whitespace yet).
pub fn slash_query(draft: &str) -> Option<&str> {
    let rest = draft.strip_prefix('/')?;
    // A slash command token is a single bare word. Paths and URLs stay ordinary draft text.
    (!rest.contains(['/', '\\', ':']) && !rest.chars().any(char::is_whitespace)).then_some(rest)
}

/// Short badge for a skill row.
pub fn skill_badge(skill: &SkillEntry) -> &'static str {
    if skill.scope == "project" {
        return "项目";
    }
    match skill.source.as_deref() {
        Some("claude") => "Claude",
        Some("agents") => "Agents",
        Some("codex") => "Codex",
        Some("antigravity") => "Antigravity",
        Some("project") => "项目",
        _ => "全局",
    }
}

/// Lower is better; `None` = no match. Empty queries match everything equally.
fn match_score(query: &str, name: &str, others: &[&str]) -> Option<u8> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let name = name.to_lowercase();
    if name.starts_with(&q) {
        return Some(0);
    }
    if name.contains(&q) {
        return Some(1);
    }
    if others.iter().any(|o| o.to_lowercase().contains(&q)) {
        return Some(2);
    }
    is_subsequence(&q, &name).then_some(3)
}

fn is_subsequence(needle: &str, hay: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().all(|c| it.any(|h| h == c))
}

/// Every `/` candidate matching `query`, grouped `会话控制 → Agent 命令 → 我的技能`, best match first
/// inside a group. The agent's commands skip names a built-in or a skill already owns (Claude Code
/// lists skills as commands too); skills keep project ones ahead of global ones.
pub fn slash_candidates(
    query: &str,
    agent_commands: &[String],
    skills: &[SkillEntry],
    include_session: bool,
) -> Vec<SlashCandidate> {
    let builtins = builtin_slash_commands();
    let mut taken: HashSet<String> = builtins.iter().map(|c| c.name.to_lowercase()).collect();
    let mut skill_rows: Vec<&SkillEntry> = skills.iter().collect();
    skill_rows.sort_by_key(|s| s.scope != "project");
    let mut skill_names: HashSet<String> = HashSet::new();
    let mut skill_cands = Vec::new();
    for s in skill_rows {
        let key = s.name.to_lowercase();
        if s.name.trim().is_empty() || taken.contains(&key) || !skill_names.insert(key) {
            continue;
        }
        skill_cands.push(SlashCandidate {
            name: s.name.clone(),
            description: s.description.clone(),
            section: SlashSection::Skill,
            badge: Some(skill_badge(s).to_owned()),
            action: SlashAction::Insert(s.name.clone()),
        });
    }
    let mut agent_cands = Vec::new();
    for raw in agent_commands {
        let name = raw.trim().trim_start_matches('/').trim().to_owned();
        let key = name.to_lowercase();
        if name.is_empty() || skill_names.contains(&key) || !taken.insert(key) {
            continue;
        }
        agent_cands.push(SlashCandidate {
            description: "agent 公布的斜杠命令".to_owned(),
            section: SlashSection::Agent,
            badge: None,
            action: SlashAction::Insert(name.clone()),
            name,
        });
    }
    let mut out: Vec<(SlashSection, u8, usize, SlashCandidate)> = Vec::new();
    let session = if include_session {
        builtins
    } else {
        Vec::new()
    };
    for (i, c) in session
        .into_iter()
        .chain(agent_cands)
        .chain(skill_cands)
        .enumerate()
    {
        let badge = c.badge.clone().unwrap_or_default();
        let source = skills
            .iter()
            .find(|s| s.name == c.name)
            .map(|s| (s.scope.clone(), s.source.clone().unwrap_or_default()))
            .unwrap_or_default();
        if let Some(score) = match_score(
            query,
            &c.name,
            &[&c.description, &badge, &source.0, &source.1],
        ) {
            out.push((c.section, score, i, c));
        }
    }
    out.sort_by_key(|(section, score, i, _)| (*section, *score, *i));
    out.into_iter().map(|(_, _, _, c)| c).collect()
}

// ---------------------------------------------------------------- `@` mentions

/// `Some((byte offset of '@', query))` when the draft ends with an `@word` that starts the draft
/// or follows whitespace (never inside an address like `ut@localhost`).
pub fn mention_query(draft: &str) -> Option<(usize, &str)> {
    let at = draft.rfind('@')?;
    let after = &draft[at + 1..];
    if after.chars().any(char::is_whitespace) {
        return None;
    }
    let before = &draft[..at];
    if !before.is_empty() && !before.ends_with(char::is_whitespace) {
        return None;
    }
    Some((at, after))
}

/// A removable `@` chip above the composer, sent as a reference line ahead of the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposerMention {
    /// `path` absolute; `shown` relative to the thread's directory when it sits under it.
    File {
        path: String,
        shown: String,
    },
    Kb {
        artifact_id: String,
        title: String,
    },
}

impl ComposerMention {
    /// Dedupe key.
    pub fn key(&self) -> String {
        match self {
            Self::File { path, .. } => format!("file:{path}"),
            Self::Kb { artifact_id, .. } => format!("kb:{artifact_id}"),
        }
    }

    pub fn chip_label(&self) -> String {
        match self {
            Self::File { shown, .. } => format!("@{shown}"),
            Self::Kb { title, .. } => format!("KB · {title}"),
        }
    }

    /// The line prepended to the outgoing message.
    pub fn reference_line(&self) -> String {
        match self {
            Self::File { shown, .. } => format!("@{shown}"),
            Self::Kb { artifact_id, title } => format!("[参考 KB: {title} ({artifact_id})]"),
        }
    }
}

/// `text` with the chips' reference lines ahead of it (unchanged when there are none).
pub fn compose_with_mentions(text: &str, mentions: &[ComposerMention]) -> String {
    if mentions.is_empty() {
        return text.to_owned();
    }
    let refs = mentions
        .iter()
        .map(ComposerMention::reference_line)
        .collect::<Vec<_>>()
        .join("\n");
    let body = text.trim();
    if body.is_empty() {
        refs
    } else {
        format!("{refs}\n\n{body}")
    }
}

/// A file mention: relative to `base` when under it, else the absolute path.
pub fn file_mention(path: &Path, base: Option<&Path>) -> ComposerMention {
    let shown = base
        .and_then(|b| path.strip_prefix(b).ok())
        .filter(|r| !r.as_os_str().is_empty())
        .map_or_else(
            || path.to_string_lossy().into_owned(),
            |r| r.to_string_lossy().into_owned(),
        );
    ComposerMention::File {
        path: path.to_string_lossy().into_owned(),
        shown,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionSection {
    Files,
    Kb,
}

impl MentionSection {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Files => "工作区文件",
            Self::Kb => "知识库",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionCandidate {
    pub section: MentionSection,
    pub title: String,
    /// Dimmed second part (directory, or KB source).
    pub detail: String,
    pub badge: String,
    pub mention: ComposerMention,
}

/// File rows shown at most.
pub const MENTION_FILE_LIMIT: usize = 30;

/// Workspace files matching `query` (relative paths under `root`), best first.
pub fn file_mention_candidates(
    query: &str,
    root: &Path,
    files: &[String],
) -> Vec<MentionCandidate> {
    let q = query.trim().to_lowercase();
    let mut scored: Vec<(u8, usize, &String)> = files
        .iter()
        .enumerate()
        .filter_map(|(i, rel)| {
            let lower = rel.to_lowercase();
            let name = lower.rsplit('/').next().unwrap_or(&lower);
            let score = if q.is_empty() {
                // Shallow files first when nothing is typed yet.
                rel.matches('/').count().min(9) as u8
            } else if name.starts_with(&q) {
                0
            } else if name.contains(&q) {
                1
            } else if lower.contains(&q) {
                2
            } else if is_subsequence(&q, &lower) {
                3
            } else {
                return None;
            };
            Some((score, i, rel))
        })
        .collect();
    scored.sort_by_key(|(s, i, _)| (*s, *i));
    scored
        .into_iter()
        .take(MENTION_FILE_LIMIT)
        .map(|(_, _, rel)| {
            let (dir, name) = match rel.rsplit_once('/') {
                Some((d, n)) => (d.to_owned(), n.to_owned()),
                None => (String::new(), rel.clone()),
            };
            MentionCandidate {
                section: MentionSection::Files,
                title: name,
                detail: dir,
                badge: "文件".to_owned(),
                mention: file_mention(&root.join(rel), Some(root)),
            }
        })
        .collect()
}

/// Knowledge-base hits as `@` rows.
pub fn kb_mention_candidates(hits: &[KbHitView], source: &str) -> Vec<MentionCandidate> {
    hits.iter()
        .map(|h| MentionCandidate {
            section: MentionSection::Kb,
            title: h.title.clone(),
            detail: if h.heading.trim().is_empty() {
                h.kind.clone()
            } else {
                h.heading.clone()
            },
            badge: if source.trim().is_empty() {
                "KB".to_owned()
            } else {
                source.to_owned()
            },
            mention: ComposerMention::Kb {
                artifact_id: h.artifact_id.clone(),
                title: h.title.clone(),
            },
        })
        .collect()
}

// ---------------------------------------------------------------- Workspace scan

/// Files one workspace scan keeps at most.
pub const WORKSPACE_SCAN_LIMIT: usize = 2_000;
const WORKSPACE_SCAN_DEPTH: usize = 12;
/// Build output, caches and VCS internals: never what the owner means by `@`.
const SCAN_SKIP_DIRS: [&str; 7] = [
    ".git",
    "target",
    "node_modules",
    "dist",
    ".next",
    ".cache",
    "__pycache__",
];

/// Relative paths (`/`-separated) of files under `root`, breadth-first and name-sorted per
/// directory, skipping noisy directories and never following directory symlinks; at most `limit`.
pub fn scan_workspace_files(root: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut queue: std::collections::VecDeque<(PathBuf, usize)> =
        std::collections::VecDeque::from([(root.to_path_buf(), 0)]);
    while let Some((dir, depth)) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        for e in entries {
            let name = e.file_name();
            let name = name.to_string_lossy();
            if name == ".DS_Store" {
                continue;
            }
            let Ok(ft) = e.file_type() else {
                continue;
            };
            let path = e.path();
            if ft.is_dir() {
                if depth < WORKSPACE_SCAN_DEPTH && !SCAN_SKIP_DIRS.contains(&name.as_ref()) {
                    queue.push_back((path, depth + 1));
                }
                continue;
            }
            // A symlink counts only when it points at a file.
            if ft.is_symlink() && !path.is_file() {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(
                    rel.components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/"),
                );
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------- Local skills (offline fallback)

const SKILL_HEAD_BYTES: u64 = 16 * 1024;
const LOCAL_SKILLS_MAX: usize = 256;

/// `name` / `description` from a `SKILL.md` head: YAML frontmatter `key: value`, else the
/// directory name and the first non-heading line.
fn parse_skill_head(text: &str, fallback: &str) -> (String, String) {
    let mut name = String::new();
    let mut description = String::new();
    let mut body = text;
    if let Some(rest) = text.strip_prefix("---")
        && let Some(end) = rest.find("\n---")
    {
        for line in rest[..end].lines() {
            if let Some((k, v)) = line.split_once(':') {
                let v = v.trim().trim_matches(['"', '\'']).trim();
                match k.trim() {
                    "name" => name = v.to_owned(),
                    "description" if !v.starts_with(['>', '|']) => v.clone_into(&mut description),
                    _ => {}
                }
            }
        }
        body = &rest[end + 4..];
    }
    if name.is_empty() {
        fallback.clone_into(&mut name);
    }
    if description.is_empty() {
        description = body
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("---"))
            .unwrap_or_default()
            .to_owned();
    }
    let description: String = description.chars().take(300).collect();
    (name, description)
}

/// Skills on this machine, read the way the hub does (project `.agents` / `.claude`, then the
/// user's `.agents`, `.claude`, `.gemini/antigravity`, `.codex`): the fallback when the hub cannot
/// answer `Query::SkillsList`.
pub fn discover_local_skills(home: Option<&Path>, project_dirs: &[PathBuf]) -> Vec<SkillEntry> {
    let mut roots: Vec<(&str, &str, PathBuf)> = Vec::new();
    for p in project_dirs {
        roots.push(("project", "project", p.join(".agents/skills")));
        roots.push(("project", "project", p.join(".claude/skills")));
    }
    if let Some(h) = home {
        roots.push(("global", "agents", h.join(".agents/skills")));
        roots.push(("global", "claude", h.join(".claude/skills")));
        roots.push((
            "global",
            "antigravity",
            h.join(".gemini/antigravity/skills"),
        ));
        roots.push(("global", "codex", h.join(".codex/skills")));
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (scope, source, root) in roots {
        let Ok(rd) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut dirs: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        dirs.sort();
        for dir in dirs {
            if out.len() >= LOCAL_SKILLS_MAX {
                return out;
            }
            let Ok(f) = std::fs::File::open(dir.join("SKILL.md")) else {
                continue;
            };
            let mut buf = Vec::new();
            if f.take(SKILL_HEAD_BYTES).read_to_end(&mut buf).is_err() {
                continue;
            }
            let fallback = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (name, description) = parse_skill_head(&String::from_utf8_lossy(&buf), &fallback);
            if name.is_empty() || !seen.insert(name.to_lowercase()) {
                continue;
            }
            out.push(SkillEntry {
                name,
                description,
                scope: scope.to_owned(),
                path: dir.display().to_string(),
                source: Some(source.to_owned()),
            });
        }
    }
    out
}

// ---------------------------------------------------------------- Context window meter

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextTone {
    Normal,
    Warn,
    Danger,
}

/// What the `ctx` button and its popover show for the active thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextMeter {
    pub used: Option<u64>,
    pub size: Option<u64>,
    /// `0..=100`, when both numbers are known.
    pub percent: Option<u8>,
    pub tone: ContextTone,
}

impl ContextMeter {
    pub fn new(used: Option<u64>, size: Option<u64>) -> Self {
        let percent = match (used, size) {
            (Some(u), Some(s)) if s > 0 => Some(((u.min(s) * 100) / s) as u8),
            _ => None,
        };
        Self {
            used,
            size,
            percent,
            tone: context_tone(percent.unwrap_or(0)),
        }
    }

    /// `ctx 34%`, `ctx 42.5k`, or `上下文` before the agent has reported usage.
    pub fn button_label(&self) -> String {
        match (self.percent, self.used) {
            (Some(p), _) => format!("ctx {p}%"),
            (None, Some(u)) => format!("ctx {}", format_tokens(u)),
            (None, None) => "上下文".to_owned(),
        }
    }

    /// `42.5k / 200k`, or the wait line.
    pub fn detail(&self) -> String {
        match (self.used, self.size) {
            (Some(u), Some(s)) => format!("{} / {}", format_tokens(u), format_tokens(s)),
            (Some(u), None) => format!("已用 {}（窗口上限未知）", format_tokens(u)),
            _ => "等待本轮模型上报用量，可随时压缩或交接".to_owned(),
        }
    }
}

/// `Normal < 75% ≤ Warn < 90% ≤ Danger`.
pub const fn context_tone(percent: u8) -> ContextTone {
    if percent >= 90 {
        ContextTone::Danger
    } else if percent >= 75 {
        ContextTone::Warn
    } else {
        ContextTone::Normal
    }
}

/// `950`, `42.5k`, `200k`, `1.2M`.
pub fn format_tokens(n: u64) -> String {
    fn trim(v: f64, unit: &str) -> String {
        let s = format!("{v:.1}");
        let s = s.strip_suffix(".0").unwrap_or(&s);
        format!("{s}{unit}")
    }
    match n {
        n if n < 1_000 => n.to_string(),
        n if n < 1_000_000 => trim(n as f64 / 1_000.0, "k"),
        n => trim(n as f64 / 1_000_000.0, "M"),
    }
}

/// Moves a popover highlight by `delta`, wrapping within `len` rows.
pub fn wrap_selection(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let cur = current.min(len - 1) as isize;
    (cur + delta).rem_euclid(len as isize) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn skill(name: &str, scope: &str, source: &str, description: &str) -> SkillEntry {
        SkillEntry {
            name: name.to_owned(),
            description: description.to_owned(),
            scope: scope.to_owned(),
            path: format!("/demo/skills/{name}"),
            source: Some(source.to_owned()),
        }
    }

    #[test]
    fn slash_trigger_only_while_typing_a_bare_word() {
        assert_eq!(slash_query("/"), Some(""));
        assert_eq!(slash_query("/com"), Some("com"));
        assert_eq!(slash_query("/compact now"), None);
        assert_eq!(slash_query("/tmp/报告.txt"), None);
        assert_eq!(slash_query("//example.invalid"), None);
        assert_eq!(slash_query(r"/C:\demo"), None);
        assert_eq!(slash_query("hi /com"), None);
        assert_eq!(slash_query(""), None);
    }

    #[test]
    fn slash_candidates_group_dedupe_and_filter() {
        let skills = [
            skill("weekly-report", "global", "claude", "Weekly summary"),
            skill("roster-audit", "project", "project", "Check the roster"),
            skill(
                "compact",
                "global",
                "agents",
                "should not shadow the built-in",
            ),
        ];
        let agent = [
            "/review".to_owned(),
            "compact".to_owned(),
            "weekly-report".to_owned(),
        ];
        let all = slash_candidates("", &agent, &skills, true);
        let names: Vec<_> = all.iter().map(|c| (c.section, c.name.as_str())).collect();
        assert_eq!(
            names,
            [
                (SlashSection::Session, "compact"),
                (SlashSection::Session, "handoff"),
                (SlashSection::Session, "new"),
                (SlashSection::Session, "stop"),
                (SlashSection::Agent, "review"),
                (SlashSection::Skill, "roster-audit"),
                (SlashSection::Skill, "weekly-report"),
            ]
        );
        assert_eq!(all[5].badge.as_deref(), Some("项目"));
        assert_eq!(all[6].badge.as_deref(), Some("Claude"));

        let com = slash_candidates("com", &agent, &skills, true);
        assert_eq!(com[0].name, "compact");
        assert_eq!(com[0].action, SlashAction::Compact);
        // Description and badge match too; subsequence as a last resort.
        assert!(
            slash_candidates("summary", &agent, &skills, true)
                .iter()
                .any(|c| c.name == "weekly-report")
        );
        assert!(
            slash_candidates("claude", &agent, &skills, true)
                .iter()
                .any(|c| c.name == "weekly-report")
        );
        assert!(
            slash_candidates("wkrp", &agent, &skills, true)
                .iter()
                .any(|c| c.name == "weekly-report")
        );
        assert!(slash_candidates("zzz", &agent, &skills, true).is_empty());
        // Dossier: no session controls.
        assert!(
            slash_candidates("", &agent, &skills, false)
                .iter()
                .all(|c| c.section != SlashSection::Session)
        );
    }

    #[test]
    fn mention_trigger_skips_addresses() {
        assert_eq!(mention_query("@"), Some((0, "")));
        assert_eq!(mention_query("看看 @src/ma"), Some((7, "src/ma")));
        assert_eq!(mention_query("mail ut@localhost"), None);
        assert_eq!(mention_query("@main.rs done"), None);
        assert_eq!(mention_query("no mention"), None);
    }

    #[test]
    fn mentions_prefix_the_message() {
        let m = [
            ComposerMention::File {
                path: "/w/p/src/main.rs".into(),
                shown: "src/main.rs".into(),
            },
            ComposerMention::Kb {
                artifact_id: "kb_1".into(),
                title: "夜班口径".into(),
            },
        ];
        assert_eq!(
            compose_with_mentions("  看看这个 ", &m),
            "@src/main.rs\n[参考 KB: 夜班口径 (kb_1)]\n\n看看这个"
        );
        assert_eq!(compose_with_mentions("", &m[..1]), "@src/main.rs");
        assert_eq!(compose_with_mentions("x", &[]), "x");
        assert_eq!(
            file_mention(Path::new("/w/p/a.md"), Some(Path::new("/w/p"))),
            ComposerMention::File {
                path: "/w/p/a.md".into(),
                shown: "a.md".into()
            }
        );
        assert_eq!(
            file_mention(Path::new("/elsewhere/a.md"), Some(Path::new("/w/p"))).chip_label(),
            "@/elsewhere/a.md"
        );
    }

    #[test]
    fn workspace_scan_is_bounded_and_skips_noise() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        for d in [
            "src/sched",
            "target/debug",
            "node_modules/x",
            ".git",
            "docs",
        ] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        for f in [
            "README.md",
            "src/main.rs",
            "src/sched/overnight.rs",
            "target/debug/out.bin",
            "node_modules/x/index.js",
            ".git/HEAD",
            "docs/guide.md",
        ] {
            std::fs::write(root.join(f), "x").unwrap();
        }
        let files = scan_workspace_files(root, 100);
        assert_eq!(
            files,
            [
                "README.md",
                "docs/guide.md",
                "src/main.rs",
                "src/sched/overnight.rs"
            ]
        );
        assert_eq!(scan_workspace_files(root, 2).len(), 2);

        let cands = file_mention_candidates("over", root, &files);
        assert_eq!(cands[0].title, "overnight.rs");
        assert_eq!(cands[0].detail, "src/sched");
        assert_eq!(cands[0].mention.chip_label(), "@src/sched/overnight.rs");
        assert!(file_mention_candidates("zzz", root, &files).is_empty());
    }

    #[test]
    fn local_skills_read_frontmatter_project_first() {
        let home = TempDir::new().unwrap();
        let proj = TempDir::new().unwrap();
        let g = home.path().join(".claude/skills/weekly-report");
        std::fs::create_dir_all(&g).unwrap();
        std::fs::write(
            g.join("SKILL.md"),
            "---\nname: weekly-report\ndescription: \"Weekly summary\"\n---\n# x\n",
        )
        .unwrap();
        let p = proj.path().join(".agents/skills/roster-audit");
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("SKILL.md"), "# Roster\n\nChecks the roster.\n").unwrap();
        let found = discover_local_skills(Some(home.path()), &[proj.path().to_path_buf()]);
        let got: Vec<_> = found
            .iter()
            .map(|s| (s.name.as_str(), s.scope.as_str(), s.description.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("roster-audit", "project", "Checks the roster."),
                ("weekly-report", "global", "Weekly summary"),
            ]
        );
    }

    #[test]
    fn context_meter_formats_and_tones() {
        assert_eq!(format_tokens(950), "950");
        assert_eq!(format_tokens(42_500), "42.5k");
        assert_eq!(format_tokens(200_000), "200k");
        assert_eq!(format_tokens(1_200_000), "1.2M");
        let m = ContextMeter::new(Some(68_000), Some(200_000));
        assert_eq!((m.percent, m.tone), (Some(34), ContextTone::Normal));
        assert_eq!(m.button_label(), "ctx 34%");
        assert_eq!(m.detail(), "68k / 200k");
        assert_eq!(
            ContextMeter::new(Some(160_000), Some(200_000)).tone,
            ContextTone::Warn
        );
        assert_eq!(
            ContextMeter::new(Some(250_000), Some(200_000)).percent,
            Some(100)
        );
        assert_eq!(
            ContextMeter::new(Some(190_000), Some(200_000)).tone,
            ContextTone::Danger
        );
        let none = ContextMeter::new(None, None);
        assert_eq!(none.button_label(), "上下文");
        assert!(none.detail().contains("等待本轮模型上报用量"));
        assert_eq!(wrap_selection(0, -1, 3), 2);
        assert_eq!(wrap_selection(2, 1, 3), 0);
        assert_eq!(wrap_selection(5, 0, 0), 0);
    }
}
