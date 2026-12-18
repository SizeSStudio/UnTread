//! `ut-project.yaml`: parse + the cross-field rules the schema cannot express.
//!
//! The node reads the raw file and ships it (`ProjectWatch` / `ProjectFile`); the hub parses it here and
//! stores the result or the error list in `projects` (the hub on a VPS cannot read the Mac's file).

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::roles::hub_only;
use super::{ConfigError, looks_like_internal_id, sha256_hex};
use ut_protocol::api::project::{
    ActionRun, BotChannelSpec, ChannelSpec, OutboundSpec, ProjectFile, ProjectViewSpec, SourceSpec,
};

/// A parsed, validated project file plus what the hub stores alongside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProject {
    pub file: ProjectFile,
    pub slug: String,
    /// `projects.config_hash`.
    pub hash: String,
    /// Patrol cadence, if any (`every` resolved; `cron` kept as text for the timer module).
    pub patrol: Option<PatrolCadence>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatrolCadence {
    Every(Duration),
    Cron(String),
}

pub fn parse_project(yaml: &str) -> Result<ParsedProject, ConfigError> {
    let file: ProjectFile =
        serde_yaml_ng::from_str(yaml).map_err(|e| ConfigError::Parse(e.to_string()))?;
    let patrol = validate_project(&file)?;
    Ok(ParsedProject {
        slug: project_slug(&file),
        hash: sha256_hex(yaml.as_bytes()),
        file,
        patrol,
    })
}

/// Returns the patrol cadence when valid; otherwise every problem found.
pub fn validate_project(f: &ProjectFile) -> Result<Option<PatrolCadence>, ConfigError> {
    let mut issues = Vec::new();
    if f.version != 1 {
        issues.push(format!(
            "version {} is not supported (expected 1)",
            f.version
        ));
    }
    if f.name.trim().is_empty() {
        issues.push("name is empty".into());
    }
    if let Some(slug) = &f.slug
        && !valid_slug(slug)
    {
        issues.push(format!("slug `{slug}`: use 1–64 of a-z, 0-9, `-`"));
    }
    for d in &f.dirs {
        if d.path.trim().is_empty() {
            issues.push("dirs: empty path".into());
        }
        if let Some(b) = &d.branch
            && b.trim().is_empty()
        {
            issues.push(format!("dirs `{}`: branch is empty", d.path));
        }
    }
    // Aliases feed triage prompts and KB lookups; the file may be public, so display text only.
    let mut seen_aliases = BTreeSet::new();
    for a in &f.aliases {
        check_display(&mut issues, "aliases", a);
        if !a.trim().is_empty() && !seen_aliases.insert(a.trim().to_lowercase()) {
            issues.push(format!("alias `{}` is listed twice", a.trim()));
        }
    }

    // Sources: unique ids, remember kinds for cross-references.
    let mut source_kinds: BTreeMap<&str, &'static str> = BTreeMap::new();
    for s in &f.sources {
        let (id, kind) = match s {
            SourceSpec::Github { id, repo, .. } => {
                if let Err(e) = crate::mcp::validate_github_repo(repo) {
                    issues.push(format!("source `{id}`: {e}"));
                }
                (id, "github")
            }
            SourceSpec::Gitlab {
                id, host, project, ..
            } => {
                if let Err(e) = crate::mcp::normalize_gitlab_project(project) {
                    issues.push(format!("source `{id}`: {e}"));
                }
                if let Some(h) = host
                    && let Err(e) = crate::mcp::normalize_gitlab_host(Some(h))
                {
                    issues.push(format!("source `{id}`: {e}"));
                }
                (id, "gitlab")
            }
            SourceSpec::FeishuChat { id, chat } => {
                check_display(&mut issues, &format!("source `{id}`"), chat);
                (id, "feishu_chat")
            }
            SourceSpec::EmailLabel { id, label, .. } => {
                if label.trim().is_empty() {
                    issues.push(format!("source `{id}`: label is empty"));
                }
                (id, "email_label")
            }
        };
        if let Err(e) = crate::mcp::validate_safe_config_id("source id", &id.0) {
            issues.push(e);
        }
        if source_kinds.insert(id.0.as_str(), kind).is_some() {
            issues.push(format!("source id `{id}` is used twice"));
        }
    }

    let patrol = f.patrol.as_ref().and_then(|p| {
        for s in &p.sources {
            if !source_kinds.contains_key(s.0.as_str()) {
                issues.push(format!("patrol: unknown source `{s}`"));
            }
        }
        match (&p.every, &p.cron) {
            (Some(e), None) => match parse_every(e) {
                Ok(d) => Some(PatrolCadence::Every(d)),
                Err(msg) => {
                    issues.push(format!("patrol.every: {msg}"));
                    None
                }
            },
            (None, Some(c)) => match check_cron(c) {
                Ok(()) => Some(PatrolCadence::Cron(c.trim().to_owned())),
                Err(msg) => {
                    issues.push(format!("patrol.cron: {msg}"));
                    None
                }
            },
            (Some(_), Some(_)) => {
                issues.push("patrol: set `every` or `cron`, not both".into());
                None
            }
            (None, None) => {
                issues.push("patrol: needs `every` or `cron`".into());
                None
            }
        }
    });

    let mut action_ids = BTreeSet::new();
    for a in &f.actions {
        if !action_ids.insert(a.id.0.as_str()) {
            issues.push(format!("action id `{}` is used twice", a.id));
        }
        match &a.run {
            ActionRun::Command(c) if c.command.trim().is_empty() => {
                issues.push(format!("action `{}`: command is empty", a.id));
            }
            ActionRun::Agent(r) => {
                if r.prompt.trim().is_empty() {
                    issues.push(format!("action `{}`: prompt is empty", a.id));
                }
                // Actions never run under the hub account, and these roles may run nowhere else.
                if r.role.is_some_and(hub_only) {
                    issues.push(format!(
                        "action `{}`: role reads self/ and only runs on the hub; actions cannot use it",
                        a.id
                    ));
                }
            }
            ActionRun::Command(_) => {}
        }
    }

    if let Some(r) = &f.roles
        && r.default.is_some_and(hub_only)
    {
        // Project threads run on nodes; self/ roles may only run under the hub account (12 §3.1).
        issues.push(
            "roles.default: this role only runs on the hub; project threads cannot use it".into(),
        );
    }

    let mut outbound_ids = BTreeSet::new();
    // Remember bot FeishuChat outbound destinations for cross-checking `group_agents[].outbound`.
    let mut bot_feishu_chats: BTreeMap<&str, &str> = BTreeMap::new();
    for o in &f.outbound {
        let (id, refs) = match o {
            OutboundSpec::Owner { id, channel } => (id, channel_refs(channel)),
            OutboundSpec::Bot { id, channel, .. } => {
                if let BotChannelSpec::FeishuChat { chat } = channel {
                    bot_feishu_chats.insert(id.0.as_str(), chat.trim());
                }
                (id, bot_channel_refs(channel))
            }
        };
        if let Err(e) = crate::mcp::validate_safe_config_id("outbound id", &id.0) {
            issues.push(e);
        }
        if !outbound_ids.insert(id.0.as_str()) {
            issues.push(format!("outbound id `{id}` is used twice"));
        }
        let what = format!("outbound `{id}`");
        match refs {
            ChannelRefs::Display(names) => {
                if names.is_empty() {
                    issues.push(format!("{what}: no recipients"));
                }
                for n in names {
                    check_display(&mut issues, &what, n);
                }
            }
            ChannelRefs::Source(src, want) => match source_kinds.get(src) {
                Some(k) if *k == want => {}
                Some(k) => issues.push(format!("{what}: source `{src}` is {k}, expected {want}")),
                None => issues.push(format!("{what}: unknown source `{src}`")),
            },
        }
    }

    let mut automation_ids = BTreeSet::new();
    for auto in &f.automations {
        if !auto.id.trim().is_empty() {
            automation_ids.insert(auto.id.as_str());
        }
    }

    let mut view_ids = BTreeSet::new();
    for v in &f.views {
        match v {
            ProjectViewSpec::HtmlFile {
                id,
                title,
                path,
                refresh_action,
            } => {
                if let Err(e) = crate::mcp::validate_safe_config_id("view id", id) {
                    issues.push(e);
                }
                if !view_ids.insert(id.as_str()) {
                    issues.push(format!("view id `{id}` is used twice"));
                }
                check_display(&mut issues, &format!("view `{id}`"), title);
                if let Err(e) = validate_html_view_path(path) {
                    issues.push(format!("view `{id}`: {e}"));
                }
                if let Some(act) = refresh_action.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && !action_ids.contains(act)
                    && !automation_ids.contains(act)
                {
                    issues.push(format!(
                        "view `{id}`: refresh_action `{act}` matches no action or automation"
                    ));
                }
            }
            ProjectViewSpec::LoopbackApp {
                id,
                title,
                url,
                health_path,
                start_action,
            } => {
                if let Err(e) = crate::mcp::validate_safe_config_id("view id", id) {
                    issues.push(e);
                }
                if !view_ids.insert(id.as_str()) {
                    issues.push(format!("view id `{id}` is used twice"));
                }
                check_display(&mut issues, &format!("view `{id}`"), title);
                if let Err(e) = validate_loopback_view_url(url) {
                    issues.push(format!("view `{id}`: {e}"));
                }
                if let Some(hp) = health_path.as_deref()
                    && let Err(e) = validate_loopback_health_path(hp)
                {
                    issues.push(format!("view `{id}`: {e}"));
                }
                if let Some(act) = start_action.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && !action_ids.contains(act)
                    && !automation_ids.contains(act)
                {
                    issues.push(format!(
                        "view `{id}`: start_action `{act}` matches no action or automation"
                    ));
                }
            }
        }
    }

    let mut group_agent_ids = BTreeSet::new();
    let mut group_agent_chats = BTreeSet::new();
    for ga in &f.group_agents {
        if let Err(e) = crate::mcp::validate_safe_config_id("group_agent id", &ga.id) {
            issues.push(e);
        }
        if !group_agent_ids.insert(ga.id.as_str()) {
            issues.push(format!("group_agent id `{}` is used twice", ga.id));
        }
        let what = format!("group_agent `{}`", ga.id);
        check_display(&mut issues, &what, &ga.chat);
        let chat_key = ga.chat.trim().to_lowercase();
        if !chat_key.is_empty() && !group_agent_chats.insert(chat_key) {
            issues.push(format!(
                "{what}: chat `{}` is already claimed by another group_agent",
                ga.chat.trim()
            ));
        }
        if ga.allowed_senders.is_empty() {
            issues.push(format!(
                "{what}: allowed_senders must list at least one sender display name"
            ));
        } else {
            let mut seen_senders = BTreeSet::new();
            for sender in &ga.allowed_senders {
                check_display(&mut issues, &format!("{what}.allowed_senders"), sender);
                let norm = sender.trim().to_lowercase();
                if !norm.is_empty() && !seen_senders.insert(norm) {
                    issues.push(format!(
                        "{what}: sender `{}` is listed twice in allowed_senders",
                        sender.trim()
                    ));
                }
            }
        }
        match bot_feishu_chats.get(ga.outbound.0.as_str()) {
            Some(outbound_chat) => {
                if !ga.chat.trim().is_empty() && *outbound_chat != ga.chat.trim() {
                    issues.push(format!(
                        "{what}: outbound `{}` targets chat `{outbound_chat}`, expected `{}`",
                        ga.outbound,
                        ga.chat.trim()
                    ));
                }
            }
            None => {
                issues.push(format!(
                    "{what}: outbound `{}` must reference an `as: bot` feishu_chat outbound entry",
                    ga.outbound
                ));
            }
        }
        if let Some(cwd) = ga.cwd.as_deref()
            && let Err(e) = validate_group_agent_cwd(cwd)
        {
            issues.push(format!("{what}: {e}"));
        }
        if let Some(secs) = ga.debounce_secs
            && secs > 60
        {
            issues.push(format!("{what}: debounce_secs must be <= 60 (got {secs})"));
        }
        if let Some(limit) = ga.max_runs_per_hour
            && !(1..=60).contains(&limit)
        {
            issues.push(format!(
                "{what}: max_runs_per_hour must be within 1..=60 (got {limit})"
            ));
        }
    }

    if issues.is_empty() {
        Ok(patrol)
    } else {
        Err(ConfigError::Invalid(issues))
    }
}

/// Validates an optional relative `group_agents[].cwd` path (must stay strictly under project root).
pub fn validate_group_agent_cwd(raw: &str) -> Result<(), String> {
    let p = raw.trim();
    if p.is_empty() {
        return Err("cwd is empty".into());
    }
    if p.chars().any(char::is_control) || p.contains('\\') {
        return Err("cwd contains forbidden characters".into());
    }
    if crate::feishu::internal_id::contains_internal_id(p) {
        return Err("cwd looks like an internal id".into());
    }
    let path = std::path::Path::new(p);
    if path.is_absolute() || p.starts_with('/') {
        return Err("cwd must be relative to the project root".into());
    }
    for comp in path.components() {
        match comp {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            _ => return Err("cwd cannot climb out of the project root".into()),
        }
    }
    Ok(())
}

/// Allowed extensions for bot outbox file attachments (Issue #507).
pub const ALLOWED_ATTACHMENT_EXTS: &[&str] = &[
    "docx", "doc", "pdf", "xlsx", "xls", "pptx", "ppt", "md", "txt", "csv", "png", "jpg", "jpeg",
    "zip",
];

/// Validates a bot outbox attachment display filename (no path separators, control chars, or
/// disallowed extensions).
pub fn validate_attachment_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() || name.len() > 200 {
        return Err("attachment name must be 1..=200 bytes".into());
    }
    if name.chars().any(char::is_control)
        || name.contains('/')
        || name.contains('\\')
        || name == "."
        || name == ".."
    {
        return Err("attachment name contains forbidden path or control characters".into());
    }
    let ext = std::path::Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    if !ext
        .as_deref()
        .is_some_and(|e| ALLOWED_ATTACHMENT_EXTS.contains(&e))
    {
        return Err(format!(
            "attachment `{name}` extension is not in the allowed list ({})",
            ALLOWED_ATTACHMENT_EXTS.join(", ")
        ));
    }
    Ok(name.to_owned())
}

/// Validates a relative `html_file` view path (forbids absolute paths, traversal, backslashes,
/// control characters, internal IDs, and non-HTML extensions).
pub fn validate_html_view_path(raw: &str) -> Result<(), String> {
    let p = raw.trim();
    if p.is_empty() {
        return Err("html_file path is empty".into());
    }
    if p.chars().any(char::is_control) || p.contains('\\') {
        return Err("html_file path contains forbidden characters".into());
    }
    if crate::feishu::internal_id::contains_internal_id(p) {
        return Err("html_file path looks like an internal id".into());
    }
    let path = std::path::Path::new(p);
    if path.is_absolute() || p.starts_with('/') {
        return Err("html_file path must be relative to the project root".into());
    }
    for comp in path.components() {
        match comp {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            _ => return Err("html_file path cannot climb out of the project root".into()),
        }
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    if !matches!(ext.as_deref(), Some("html" | "htm")) {
        return Err("html_file path must end with .html or .htm".into());
    }
    Ok(())
}

/// Validates a `loopback_app` URL: strictly `http://` on `127.0.0.1`, `localhost`, or `[::1]`
/// with no credentials or control characters (SSRF & `file:` guard).
pub fn validate_loopback_view_url(raw: &str) -> Result<url::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("loopback_app url is empty or contains whitespace/control chars".into());
    }
    if crate::feishu::internal_id::contains_internal_id(trimmed) {
        return Err("loopback_app url looks like an internal id".into());
    }
    let parsed = url::Url::parse(trimmed).map_err(|e| format!("invalid url: {e}"))?;
    if parsed.scheme() != "http" {
        return Err("loopback_app url must use http://".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("loopback_app url must not contain credentials".into());
    }
    let allowed_host = match parsed.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip == std::net::Ipv4Addr::LOCALHOST,
        Some(url::Host::Ipv6(ip)) => ip == std::net::Ipv6Addr::LOCALHOST,
        None => false,
    };
    if !allowed_host {
        return Err("loopback_app url must target 127.0.0.1, localhost, or [::1]".into());
    }
    Ok(parsed)
}

/// Validates an optional `health_path` on a `loopback_app` view.
pub fn validate_loopback_health_path(raw: &str) -> Result<(), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if !trimmed.starts_with('/') || trimmed.starts_with("//") {
        return Err("health_path must start with a single `/`".into());
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '?' | '#'))
        || trimmed.contains("..")
    {
        return Err("health_path contains invalid characters (`\\`, `?`, `#`, `..`)".into());
    }
    Ok(())
}

enum ChannelRefs<'a> {
    Display(Vec<&'a str>),
    Source(&'a str, &'static str),
}

fn channel_refs(c: &ChannelSpec) -> ChannelRefs<'_> {
    match c {
        ChannelSpec::FeishuChat { chat } => ChannelRefs::Display(vec![chat]),
        ChannelSpec::FeishuDm { person } => ChannelRefs::Display(vec![person]),
        // An email with only `cc` has no primary recipient; report it as "no recipients".
        ChannelSpec::Email { to, .. } if to.is_empty() => ChannelRefs::Display(Vec::new()),
        ChannelSpec::Email { to, cc } => {
            ChannelRefs::Display(to.iter().chain(cc).map(String::as_str).collect())
        }
        ChannelSpec::GithubComment { source } => ChannelRefs::Source(&source.0, "github"),
        ChannelSpec::GitlabComment { source } => ChannelRefs::Source(&source.0, "gitlab"),
    }
}

fn bot_channel_refs(c: &BotChannelSpec) -> ChannelRefs<'_> {
    match c {
        BotChannelSpec::FeishuChat { chat } => ChannelRefs::Display(vec![chat]),
        BotChannelSpec::FeishuDm { person } => ChannelRefs::Display(vec![person]),
        BotChannelSpec::GithubComment { source } => ChannelRefs::Source(&source.0, "github"),
        BotChannelSpec::GitlabComment { source } => ChannelRefs::Source(&source.0, "gitlab"),
    }
}

fn check_display(issues: &mut Vec<String>, what: &str, name: &str) {
    if name.trim().is_empty() {
        issues.push(format!("{what}: empty name"));
    } else if looks_like_internal_id(name) {
        issues.push(format!(
            "{what}: write the display name, not an internal id (this file may be public)"
        ));
    }
}

/// `aliases` of a stored project file (`projects.config_json`), trimmed, internal-id-shaped ones dropped
/// (validation rejects them; rows written before that rule still must not leak one into a prompt).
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
/// does not hit `PRJ-90011`; CJK has no word gaps, so a CJK edge matches anywhere.
pub(crate) fn mentions_alias(text: &str, alias: &str) -> bool {
    let alias = alias.trim().to_lowercase();
    if alias.is_empty() {
        return false;
    }
    let text = text.to_lowercase();
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let head_word = alias.chars().next().is_some_and(word);
    let tail_word = alias.chars().next_back().is_some_and(word);
    text.match_indices(alias.as_str()).any(|(i, m)| {
        let before_ok = !head_word || !text[..i].chars().next_back().is_some_and(word);
        let after_ok = !tail_word || !text[i + m.len()..].chars().next().is_some_and(word);
        before_ok && after_ok
    })
}

fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// `slug`, or one derived from `name`: ASCII alphanumerics lowercased, runs of anything else → `-`.
/// Names with no ASCII at all (e.g. all Chinese) get `p-<hash8>` so the slug stays stable for that name.
pub fn project_slug(f: &ProjectFile) -> String {
    if let Some(s) = &f.slug {
        return s.clone();
    }
    slug_from_name(&f.name)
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

/// `30m`, `2h`, `1d`, `90s`: a positive integer and one unit.
pub fn parse_every(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let split = s
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| format!("`{s}` needs a unit (s, m, h, d)"))?;
    let (num, unit) = s.split_at(split);
    let n: u64 = num
        .parse()
        .map_err(|_| format!("`{s}` is not a number + unit"))?;
    if n == 0 {
        return Err("must be greater than zero".into());
    }
    let secs = match unit {
        "s" => n,
        "m" => n * 60,
        "h" => n * 3_600,
        "d" => n * 86_400,
        _ => return Err(format!("unknown unit `{unit}` (use s, m, h, d)")),
    };
    Ok(Duration::from_secs(secs))
}

/// Five-field cron syntax check (minute hour day-of-month month day-of-week). Ranges, steps, lists and
/// `*` are accepted; names (`MON`, `JAN`) are not, to keep one spelling. Next-fire computation lives with
/// the timers.
pub fn check_cron(expr: &str) -> Result<(), String> {
    const BOUNDS: [(u32, u32, &str); 5] = [
        (0, 59, "minute"),
        (0, 23, "hour"),
        (1, 31, "day of month"),
        (1, 12, "month"),
        (0, 7, "day of week"),
    ];
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return Err(format!("expected 5 fields, got {}", fields.len()));
    }
    for (field, (lo, hi, name)) in fields.iter().zip(BOUNDS) {
        for part in field.split(',') {
            let (range, step) = match part.split_once('/') {
                Some((r, s)) => (r, Some(s)),
                None => (part, None),
            };
            if let Some(s) = step {
                match s.parse::<u32>() {
                    Ok(n) if n > 0 && n <= hi => {}
                    _ => return Err(format!("{name}: bad step `{s}`")),
                }
            }
            if range == "*" {
                continue;
            }
            let num = |t: &str| -> Result<u32, String> {
                match t.parse::<u32>() {
                    Ok(n) if (lo..=hi).contains(&n) => Ok(n),
                    _ => Err(format!("{name}: `{t}` is outside {lo}–{hi}")),
                }
            };
            match range.split_once('-') {
                Some((a, b)) => {
                    if num(a)? > num(b)? {
                        return Err(format!("{name}: range `{range}` is backwards"));
                    }
                }
                None => {
                    num(range)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../../docs/tech/v030/ut-project.example.yaml");

    #[test]
    fn example_parses_and_validates() {
        let p = parse_project(EXAMPLE).unwrap();
        assert_eq!(p.slug, "harbor-roster");
        assert_eq!(
            p.patrol,
            Some(PatrolCadence::Every(Duration::from_secs(7_200)))
        );
        assert_eq!(p.hash.len(), 64);
    }

    #[test]
    fn schema_level_rejections() {
        // Owner channels have no `confirm` (底线 1 cannot be switched off in the file).
        let y = "version: 1\nname: x\noutbound:\n  - as: owner\n    id: o\n    confirm: false\n    channel: { kind: feishu_chat, chat: 群 }\n";
        assert!(matches!(parse_project(y), Err(ConfigError::Parse(_))));
        // Bots cannot send email (Q13).
        let y = "version: 1\nname: x\noutbound:\n  - as: bot\n    id: b\n    channel: { kind: email, to: [a] }\n";
        assert!(matches!(parse_project(y), Err(ConfigError::Parse(_))));
        // Actions cannot run on the hub.
        let y = "version: 1\nname: x\nactions:\n  - id: a\n    title: t\n    run: { command: ls }\n    node: hub\n";
        assert!(matches!(parse_project(y), Err(ConfigError::Parse(_))));
        // Patrol role must be read-only.
        let y = "version: 1\nname: x\nroles: { patrol: main }\n";
        assert!(matches!(parse_project(y), Err(ConfigError::Parse(_))));
    }

    #[test]
    fn cross_field_rules_report_everything() {
        let y = r#"
version: 1
name: x
slug: Bad_Slug
sources:
  - { kind: github, id: gh, repo: example-org/r }
  - { kind: feishu_chat, id: gh, chat: oc_0123456789abcdef }
patrol: { every: 2h, cron: "0 9 * * *", sources: [gh, nope] }
actions:
  - { id: a, title: t, run: { command: "x" } }
  - { id: a, title: t, run: { prompt: "p", role: dream } }
outbound:
  - as: bot
    id: c
    channel: { kind: gitlab_comment, source: gh }
  - as: owner
    id: e
    channel: { kind: email, to: [], cc: [someone] }
"#;
        let issues = parse_project(y).unwrap_err().issues();
        let want = [
            "slug",
            "internal id",
            "used twice",
            "unknown source `nope`",
            "not both",
            "action id `a`",
            "only runs on the hub",
            "expected gitlab",
            "no recipients",
        ];
        for w in want {
            assert!(
                issues.iter().any(|i| i.contains(w)),
                "missing `{w}` in {issues:#?}"
            );
        }
    }

    #[test]
    fn aliases_and_dir_branch_rules() {
        let ok = "version: 1\nname: x\naliases: [PRJ-9001, 码头甲]\ndirs:\n  - { path: ., branch: develop }\n";
        let p = parse_project(ok).unwrap();
        assert_eq!(p.file.aliases, vec!["PRJ-9001", "码头甲"]);
        assert_eq!(p.file.dirs[0].branch.as_deref(), Some("develop"));

        let bad = "version: 1\nname: x\naliases: [oc_0123456789abcdef, \"  \", PRJ-9001, prj-9001]\ndirs:\n  - { path: ., branch: \" \" }\n";
        let issues = parse_project(bad).unwrap_err().issues();
        for w in [
            "aliases: write the display name",
            "aliases: empty name",
            "listed twice",
            "branch is empty",
        ] {
            assert!(
                issues.iter().any(|i| i.contains(w)),
                "missing `{w}` in {issues:#?}"
            );
        }
    }

    #[test]
    fn alias_mentions_respect_ascii_word_edges() {
        assert!(mentions_alias("Re: prj-9001 交付清单", "PRJ-9001"));
        assert!(mentions_alias("（PRJ-9001）", "PRJ-9001"));
        assert!(!mentions_alias("PRJ-90011 is another one", "PRJ-9001"));
        assert!(!mentions_alias("weekly report", "port"));
        assert!(mentions_alias("port 3 is closed", "port"));
        assert!(mentions_alias("关于码头甲二期的排班", "码头甲"));
        assert!(mentions_alias("Dock-Alpha码头", "dock-alpha"));
        assert!(!mentions_alias("anything", "  "));
        let cfg = serde_json::json!({
            "version": 1, "name": "x",
            "aliases": [" PRJ-9001 ", "prj-9001", "oc_0123456789abcdef", ""]
        })
        .to_string();
        assert_eq!(project_aliases(&cfg), vec!["PRJ-9001"]);
        assert!(project_aliases("not json").is_empty());
    }

    #[test]
    fn slug_derivation() {
        let mut f: ProjectFile =
            serde_yaml_ng::from_str("version: 1\nname: 'Harbor Roster v2!'").unwrap();
        assert_eq!(project_slug(&f), "harbor-roster-v2");
        f.name = "港口排班".into();
        let s = project_slug(&f);
        assert!(s.starts_with("p-") && s.len() == 10, "{s}");
        assert_eq!(project_slug(&f), s);
    }

    #[test]
    fn every_and_cron() {
        assert_eq!(parse_every("30m").unwrap(), Duration::from_secs(1_800));
        assert_eq!(parse_every("1d").unwrap(), Duration::from_secs(86_400));
        assert!(parse_every("0h").is_err());
        assert!(parse_every("2").is_err());
        assert!(parse_every("2w").is_err());
        assert!(check_cron("*/15 9-18 * * 1-5").is_ok());
        assert!(check_cron("0 9 1,15 * 0").is_ok());
        assert!(check_cron("0 24 * * *").is_err());
        assert!(check_cron("0 9 * *").is_err());
        assert!(check_cron("5-1 * * * *").is_err());
        assert!(check_cron("*/0 * * * *").is_err());
    }

    #[test]
    fn gitlab_host_validation_accepts_only_host_or_host_port() {
        for good in [
            "gitlab.com",
            "https://GitLab.COM/",
            "http://git.example.com:8443/",
            "127.0.0.1:8080",
            "[::1]:8443",
        ] {
            let y = format!(
                "version: 1\nname: x\nsources:\n  - {{ kind: gitlab, id: gl, host: \"{good}\", project: team/app }}\n"
            );
            assert!(parse_project(&y).is_ok(), "expected ok for `{good}`");
        }
        for bad in [
            "gitlab.com/team",
            "https://gitlab.com/team",
            "gitlab.com?x=1",
            "gitlab.com#frag",
            "user@localhost",
            "gitlab.com extra",
            "gitlab.com:0",
            "gitlab.com:99999",
            "gitlab.com:abc",
            "https://",
            "gitlab.com//",
        ] {
            let y = format!(
                "version: 1\nname: x\nsources:\n  - {{ kind: gitlab, id: gl, host: \"{bad}\", project: team/app }}\n"
            );
            assert!(
                parse_project(&y).is_err(),
                "expected invalid host error for `{bad}`"
            );
        }
        for good_proj in ["team/app", "team/sub/app", "/team/app/"] {
            let y = format!(
                "version: 1\nname: x\nsources:\n  - {{ kind: gitlab, id: gl, project: \"{good_proj}\" }}\n"
            );
            assert!(
                parse_project(&y).is_ok(),
                "expected ok for project `{good_proj}`"
            );
        }
        for bad_proj in [
            "app",
            "team/",
            "/team",
            "team//app",
            "team/app?x=1",
            "team/app#frag",
            "team/../app",
            "team/app extra",
            "team/oc_deadbeef01234567",
        ] {
            let y = format!(
                "version: 1\nname: x\nsources:\n  - {{ kind: gitlab, id: gl, project: \"{bad_proj}\" }}\n"
            );
            assert!(
                parse_project(&y).is_err(),
                "expected invalid project error for `{bad_proj}`"
            );
        }
    }

    #[test]
    fn r3_l3_rejects_control_chars_and_internal_ids_in_ids_and_github_repo() {
        // Control characters and internal-id shapes in `outbound[].id`.
        for bad_oid in [
            "bad\\nid",
            "bad\\rid",
            "oc_0123456789abcdef",
            "bot-ou_deadbeef01",
        ] {
            let y = format!(
                "version: 1\nname: x\noutbound:\n  - as: bot\n    id: \"{bad_oid}\"\n    channel: {{ kind: feishu_chat, chat: 项目群 }}\n"
            );
            assert!(
                parse_project(&y).is_err(),
                "expected outbound id `{bad_oid}` to be rejected"
            );
        }
        // Control characters and internal-id shapes in `sources[].id`.
        for bad_sid in ["src\\nid", "om_0123456789abcdef", "src-ou_deadbeef01"] {
            let y = format!(
                "version: 1\nname: x\nsources:\n  - {{ kind: github, id: \"{bad_sid}\", repo: org/app }}\n"
            );
            assert!(
                parse_project(&y).is_err(),
                "expected source id `{bad_sid}` to be rejected"
            );
        }
        // Control characters, internal-id shapes, and malformed paths in `github.repo`.
        for bad_repo in [
            "org/app\\nextra",
            "org/oc_0123456789abcdef",
            "ou_0123456789abcdef/app",
            "onlyrepo",
            "org/",
            "/app",
            "org/a/b",
            "org/app?x=1",
        ] {
            let y = format!(
                "version: 1\nname: x\nsources:\n  - {{ kind: github, id: gh, repo: \"{bad_repo}\" }}\n"
            );
            assert!(
                parse_project(&y).is_err(),
                "expected github repo `{bad_repo}` to be rejected"
            );
        }
    }

    #[test]
    fn group_agents_validation_enforces_allowlist_bot_outbound_and_sandbox() {
        let valid = r#"
version: 1
name: 港口排班助手
outbound:
  - as: bot
    id: team-bot
    channel: { kind: feishu_chat, chat: 排班助手项目群 }
    confirm: false
group_agents:
  - id: roster-helper
    chat: 排班助手项目群
    trigger: on_mention
    allowed_senders: [Alice, Bob]
    outbound: team-bot
    cwd: docs
    debounce_secs: 10
    max_runs_per_hour: 15
    notes: 仅在项目文档内协助审阅与改稿
"#;
        let parsed = parse_project(valid).expect("valid group_agents config should parse");
        assert_eq!(parsed.file.group_agents.len(), 1);

        // Empty allowed_senders rejected.
        assert!(parse_project(&valid.replace("[Alice, Bob]", "[]")).is_err());
        // Internal id in allowed_senders rejected.
        assert!(parse_project(&valid.replace("Alice", "ou_0123456789abcdef")).is_err());
        // Path traversal in cwd rejected.
        assert!(parse_project(&valid.replace("cwd: docs", "cwd: ../secrets")).is_err());
        // Debounce > 60s or max_runs_per_hour == 0 rejected.
        assert!(parse_project(&valid.replace("debounce_secs: 10", "debounce_secs: 90")).is_err());
        assert!(
            parse_project(&valid.replace("max_runs_per_hour: 15", "max_runs_per_hour: 0")).is_err()
        );
        // Binding to an owner outbound or mismatched chat rejected.
        let owner_outbound = valid.replace("as: bot", "as: owner").replace("confirm: false", "");
        assert!(parse_project(&owner_outbound).is_err());
        let wrong_chat = valid.replace("chat: 排班助手项目群\n    trigger:", "chat: 另一个群\n    trigger:");
        assert!(parse_project(&wrong_chat).is_err());

        // Attachment filename guard.
        assert!(validate_attachment_name("Proposal_v2.1.docx").is_ok());
        assert!(validate_attachment_name("report.pdf").is_ok());
        assert!(validate_attachment_name("../escape.docx").is_err());
        assert!(validate_attachment_name("payload.sh").is_err());
    }
}
