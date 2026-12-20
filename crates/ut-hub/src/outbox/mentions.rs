//! Feishu outbound `@mention` resolution & safe text rendering (hub-only).
//!
//! Security boundary:
//! - `send` arguments, `outbox.body`, and approval cards never contain internal `ou_...` ids or raw
//!   `<at>` tags; people are always written as human-readable `@DisplayName` (or `@all` in group chats).
//! - Only at outbound send time does this module resolve `@DisplayName` / `@all` to Feishu wire tags:
//!   - `msg_type: "text"` / `post` `md`: `<at user_id="ou_xxx">Name</at>` and `<at user_id="all"></at>`
//!   - Card 2.0 `markdown`: `<at id="ou_xxx"></at>` and `<at id="all"></at>`
//!   - `post` rich-text elements: `{"tag":"at","user_id":"ou_xxx","user_name":"Name"}` / `{"tag":"at","user_id":"all"}`
//!
//! Matching rules:
//! - Scope priority: explicit `OutboxMeta.mentions` → current target chat members (live + stored
//!   chat history) → other known contacts in `ut.db` (`names` + `project_bindings`).
//! - Longest-match-first across primary display names, group nicknames, and i18n/bilingual aliases
//!   (including spaced English names like `@Elena Vance` and CJK names).
//! - Skips email addresses (`local@domain`), URL userinfo, inline code spans (`` `@Name` ``), fenced
//!   code blocks (` ``` ` / `~~~`), and pre-existing `<at ...>...</at>` tags.
//! - Unknown or same-scope ambiguous names are left verbatim as plain text (never error, never guess).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use rusqlite::params;
use serde_json::{Value, json};
use ut_protocol::api::views::ChannelKind;

use crate::feishu::internal_id::contains_internal_id;
use crate::outbox::transport::ResolvedMention;

/// One resolvable Feishu person candidate (internal `open_id` never leaves `ut-hub`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MentionCandidate {
    pub open_id: String,
    /// Primary display name rendered inside `<at user_id="ou_xxx">Display</at>`.
    pub display: String,
    /// Additional matchable names: group nickname, `en_name`, `i18n_name` values, project-binding
    /// aliases, and bilingual parenthetical splits (e.g. `Alice Chen (陈爱丽)`).
    pub aliases: Vec<String>,
}

impl MentionCandidate {
    pub fn new(open_id: impl Into<String>, display: impl Into<String>) -> Self {
        let open_id = open_id.into().trim().to_owned();
        let display = display.into().trim().to_owned();
        let aliases = extract_bilingual_aliases(&display);
        Self {
            open_id,
            display,
            aliases,
        }
    }

    pub fn with_aliases(
        open_id: impl Into<String>,
        display: impl Into<String>,
        extra: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut c = Self::new(open_id, display);
        for alias in extra {
            c.push_alias(&alias);
        }
        c
    }

    pub fn push_alias(&mut self, raw: &str) {
        let cleaned = raw.trim();
        if cleaned.is_empty() || contains_internal_id(cleaned) {
            return;
        }
        if !self.display.eq_ignore_ascii_case(cleaned)
            && !self.aliases.iter().any(|a| a.eq_ignore_ascii_case(cleaned))
        {
            self.aliases.push(cleaned.to_owned());
        }
        for derived in extract_bilingual_aliases(cleaned) {
            if !self.display.eq_ignore_ascii_case(&derived)
                && !self
                    .aliases
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(&derived))
            {
                self.aliases.push(derived);
            }
        }
    }

    /// All distinct non-empty names (primary display + aliases) for this candidate.
    pub fn all_names(&self) -> Vec<&str> {
        let mut out = Vec::with_capacity(1 + self.aliases.len());
        let d = self.display.trim();
        if !d.is_empty() && !contains_internal_id(d) {
            out.push(d);
        }
        for a in &self.aliases {
            let a = a.trim();
            if !a.is_empty()
                && !contains_internal_id(a)
                && !out.iter().any(|x| x.eq_ignore_ascii_case(a))
            {
                out.push(a);
            }
        }
        out
    }
}

/// Two-tier candidate catalog for outbound Feishu `@mention` resolution.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MentionCatalog {
    /// Scope 1: members of the current target chat (highest priority; prevents cross-chat mis-@).
    pub chat_members: Vec<MentionCandidate>,
    /// Scope 2: other known contacts stored in `ut.db` (`names` + `project_bindings`).
    pub known_contacts: Vec<MentionCandidate>,
}

impl MentionCatalog {
    pub fn is_empty(&self) -> bool {
        self.chat_members.is_empty() && self.known_contacts.is_empty()
    }

    /// Merges freshly fetched live chat members into Scope 1, promoting any matching `open_id`
    /// from Scope 2 while keeping every known alias/nickname.
    pub fn merge_chat_members(&mut self, live: Vec<MentionCandidate>) {
        if live.is_empty() {
            return;
        }
        let mut known_by_id: HashMap<String, MentionCandidate> = self
            .known_contacts
            .drain(..)
            .filter(|c| is_valid_user_open_id(&c.open_id))
            .map(|c| (c.open_id.clone(), c))
            .collect();
        let mut chat_by_id: BTreeMap<String, MentionCandidate> = self
            .chat_members
            .drain(..)
            .filter(|c| is_valid_user_open_id(&c.open_id))
            .map(|c| (c.open_id.clone(), c))
            .collect();

        for incoming in live {
            if !is_valid_user_open_id(&incoming.open_id) {
                continue;
            }
            if let Some(existing) = chat_by_id.get_mut(&incoming.open_id) {
                merge_candidate(existing, &incoming);
            } else if let Some(mut promoted) = known_by_id.remove(&incoming.open_id) {
                merge_candidate(&mut promoted, &incoming);
                chat_by_id.insert(promoted.open_id.clone(), promoted);
            } else {
                chat_by_id.insert(incoming.open_id.clone(), incoming);
            }
        }

        self.chat_members = chat_by_id.into_values().collect();
        self.known_contacts = known_by_id.into_values().collect();
    }
}

fn merge_candidate(dst: &mut MentionCandidate, src: &MentionCandidate) {
    let src_disp = src.display.trim();
    if dst.display.trim().is_empty() && !src_disp.is_empty() && !contains_internal_id(src_disp) {
        dst.display = src_disp.to_owned();
    } else if !src_disp.is_empty() {
        dst.push_alias(src_disp);
    }
    for alias in &src.aliases {
        dst.push_alias(alias);
    }
}

/// Wire syntax flavor for rendered Feishu `<at>` tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionRenderMode {
    /// Feishu `msg_type: "text"` and `post` markdown (`tag: "md"`):
    /// `<at user_id="ou_xxx">Name</at>` / `<at user_id="all"></at>`.
    Text,
    /// Feishu Card JSON 2.0 `markdown`:
    /// `<at id="ou_xxx"></at>` / `<at id="all"></at>`.
    CardMarkdown,
}

/// One token produced by scanning text for mentions (used by both string renderers and `post` JSON).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MentionSegment {
    Text(String),
    User { open_id: String, display: String },
    All,
}

/// Whether `open_id` is a valid Feishu user `ou_...` identifier (never `all`).
pub fn is_valid_user_open_id(open_id: &str) -> bool {
    let id = open_id.trim();
    !id.is_empty()
        && !id.eq_ignore_ascii_case("all")
        && id.starts_with("ou_")
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Whether `open_id` is a valid Feishu `<at>` target (`ou_...`, or `"all"` when `allow_all`).
pub fn is_valid_mention_target(open_id: &str, allow_all: bool) -> bool {
    is_valid_user_open_id(open_id) || (allow_all && open_id.trim().eq_ignore_ascii_case("all"))
}

/// Whether a single mention name refers to broadcast `@all` / `@所有人`.
pub fn is_at_all_name(raw: &str) -> bool {
    let norm = raw
        .trim()
        .trim_start_matches('@')
        .trim()
        .to_ascii_lowercase();
    matches!(norm.as_str(), "all" | "所有人" | "全体成员")
}

/// Returns `true` if `text` contains a standalone `@all` / `@所有人` / `@全体成员` outside emails,
/// inline code spans, and fenced code blocks. Used to force human approval (`confirm_required = true`).
pub fn contains_at_all_mention(text: &str) -> bool {
    if !text.contains('@') {
        return false;
    }
    let segments = scan_segments(text, &[], &mut [], &MentionCatalog::default(), true);
    segments.iter().any(|s| matches!(s, MentionSegment::All))
}

/// Quick check before making any network lookup for live chat members: does the outbound message
/// contain at least one `@` outside emails/code blocks?
pub fn text_has_candidate_mention(text: &str) -> bool {
    if !text.contains('@') {
        return false;
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut at_line_start = true;
    let mut fence: Option<(u8, usize)> = None;

    while i < bytes.len() {
        if let Some((fc, flen)) = fence {
            let line_end = find_line_end(text, i);
            if is_closing_fence(&text[i..line_end], fc, flen) {
                fence = None;
            }
            i = line_end;
            at_line_start = true;
            continue;
        }
        if at_line_start {
            let line_end = find_line_end(text, i);
            if let Some(opened) = parse_opening_fence(&text[i..line_end]) {
                fence = Some(opened);
                i = line_end;
                at_line_start = true;
                continue;
            }
        }
        if bytes[i] == b'`' {
            let (end, _) = consume_inline_code(text, i);
            at_line_start = text[i..end].ends_with('\n');
            i = end;
            continue;
        }
        if bytes[i] == b'@' && !prev_is_email_local(text, i) {
            let rest = &text[i + 1..];
            if rest.chars().next().is_some_and(|c| !c.is_whitespace()) {
                return true;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        at_line_start = ch == '\n';
        i += ch.len_utf8();
    }
    false
}

/// Extracts bilingual/parenthetical sub-names such as:
/// - `Alice Chen(陈爱丽)` / `Alice Chen (陈爱丽)` / `Alice Chen（陈爱丽）` → `["Alice Chen", "陈爱丽"]`
/// - `陈爱丽 (Alice Chen)` → `["陈爱丽", "Alice Chen"]`
pub fn extract_bilingual_aliases(display: &str) -> Vec<String> {
    let trimmed = display.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let (open, close) = if trimmed.ends_with(')') {
        ('(', ')')
    } else if trimmed.ends_with('）') {
        ('（', '）')
    } else {
        return Vec::new();
    };
    let without_close = &trimmed[..trimmed.len() - close.len_utf8()];
    let Some(open_idx) = without_close.rfind(open) else {
        return Vec::new();
    };
    let outer = without_close[..open_idx].trim();
    let inner = without_close[open_idx + open.len_utf8()..].trim();
    let mut out = Vec::new();
    for part in [outer, inner] {
        if part.chars().count() >= 2
            && !part.eq_ignore_ascii_case(trimmed)
            && !contains_internal_id(part)
            && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(part))
        {
            out.push(part.to_owned());
        }
    }
    out
}

/// Collects the two-tier [`MentionCatalog`] from `ut.db` inside the caller's transaction (no I/O).
///
/// - Scope 1 (`chat_members`):
///   - `FeishuChat`: every `ou_...` that has ever sent or been mentioned in `target_ref` (`messages`).
///   - `FeishuDm`: `target_ref` (if `ou_...`) plus any `ou_...` observed in messages with `target_ref`.
/// - Scope 2 (`known_contacts`): every other `ou_...` in `names(kind = 'person')` or
///   `project_bindings(kind = 'person')`.
pub fn collect_mention_catalog_in_tx(
    conn: &rusqlite::Connection,
    channel: ChannelKind,
    target_ref: &str,
) -> rusqlite::Result<MentionCatalog> {
    if !matches!(channel, ChannelKind::FeishuChat | ChannelKind::FeishuDm) {
        return Ok(MentionCatalog::default());
    }

    let mut by_id: BTreeMap<String, MentionCandidate> = BTreeMap::new();

    // 1. Primary display names from `names`.
    {
        let mut stmt = conn.prepare_cached(
            "SELECT ref, display FROM names WHERE kind = 'person' AND ref LIKE 'ou_%'",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let display: String = row.get(1)?;
            let display = display.trim();
            if !is_valid_user_open_id(&id) || display.is_empty() || contains_internal_id(display) {
                continue;
            }
            by_id
                .entry(id.clone())
                .and_modify(|c| {
                    if c.display.is_empty() {
                        c.display = display.to_owned();
                    }
                    c.push_alias(display);
                })
                .or_insert_with(|| MentionCandidate::new(id, display));
        }
    }

    // 2. Additional display names / aliases from `project_bindings`.
    {
        let mut stmt = conn.prepare_cached(
            "SELECT ref, display FROM project_bindings WHERE kind = 'person' AND ref LIKE 'ou_%'",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let display: String = row.get(1)?;
            let display = display.trim();
            if !is_valid_user_open_id(&id) || display.is_empty() || contains_internal_id(display) {
                continue;
            }
            by_id
                .entry(id.clone())
                .and_modify(|c| c.push_alias(display))
                .or_insert_with(|| MentionCandidate::new(id, display));
        }
    }

    if by_id.is_empty() {
        return Ok(MentionCatalog::default());
    }

    // 3. Identify target chat members (Scope 1).
    let mut scope1_ids: BTreeSet<String> = BTreeSet::new();
    match channel {
        ChannelKind::FeishuChat => {
            let mut stmt = conn.prepare_cached(
                "SELECT sender_ref, mention_refs FROM messages
                 WHERE surface = 'feishu' AND chat_ref = ?1",
            )?;
            let mut rows = stmt.query(params![target_ref])?;
            while let Some(row) = rows.next()? {
                let sender: String = row.get(0)?;
                if is_valid_user_open_id(&sender) {
                    scope1_ids.insert(sender);
                }
                let mrefs: Option<String> = row.get(1)?;
                if let Some(raw) = mrefs
                    && let Ok(list) = serde_json::from_str::<Vec<String>>(&raw)
                {
                    for id in list {
                        if is_valid_user_open_id(&id) {
                            scope1_ids.insert(id);
                        }
                    }
                }
            }
        }
        ChannelKind::FeishuDm if is_valid_user_open_id(target_ref) => {
            scope1_ids.insert(target_ref.to_owned());
        }
        _ => {}
    }

    let mut chat_members = Vec::new();
    let mut known_contacts = Vec::new();
    for (id, cand) in by_id {
        if scope1_ids.contains(&id) {
            chat_members.push(cand);
        } else {
            known_contacts.push(cand);
        }
    }
    Ok(MentionCatalog {
        chat_members,
        known_contacts,
    })
}

/// Outcome of looking up an explicit display name from `OutboxMeta.mentions` in [`MentionCatalog`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExplicitMentionLookup {
    Found(ResolvedMention),
    NotFound,
    Ambiguous,
}

/// Resolves a single explicit mention name (from `OutboxMeta.mentions`) against `catalog`,
/// prioritizing `chat_members` before `known_contacts`.
pub fn resolve_explicit_mention_in_catalog(
    name: &str,
    catalog: &MentionCatalog,
) -> ExplicitMentionLookup {
    let target = normalize_spaces(name.trim());
    if target.is_empty() {
        return ExplicitMentionLookup::NotFound;
    }
    for scope in [&catalog.chat_members, &catalog.known_contacts] {
        let mut matched: BTreeMap<&str, &str> = BTreeMap::new();
        for cand in scope {
            if !is_valid_user_open_id(&cand.open_id) {
                continue;
            }
            if cand
                .all_names()
                .into_iter()
                .any(|n| normalize_spaces(n).eq_ignore_ascii_case(&target))
            {
                matched.insert(cand.open_id.as_str(), cand.display.as_str());
            }
        }
        match matched.len() {
            0 => continue,
            1 => {
                let (&open_id, &display) = matched.iter().next().unwrap();
                return ExplicitMentionLookup::Found(ResolvedMention {
                    display: if display.is_empty() {
                        name.trim().to_owned()
                    } else {
                        display.to_owned()
                    },
                    open_id: open_id.to_owned(),
                });
            }
            _ => return ExplicitMentionLookup::Ambiguous,
        }
    }
    ExplicitMentionLookup::NotFound
}

/// Parses `lark-cli im +chat-members-list --json` or OpenAPI `/im/v1/chats/:id/members` JSON
/// payloads into [`MentionCandidate`] entries, capturing primary name plus any `en_name` /
/// `nickname` / `i18n_name` / `alias` fields returned by Feishu.
pub fn parse_feishu_chat_members_json(v: &Value) -> Vec<MentionCandidate> {
    let arrays: Vec<&Vec<Value>> = [
        v.pointer("/data/users"),
        v.pointer("/data/items"),
        v.get("users"),
        v.get("items"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_array)
    .collect();

    let mut by_id: BTreeMap<String, MentionCandidate> = BTreeMap::new();
    for arr in arrays {
        for item in arr {
            let Some(open_id) = item
                .get("member_id")
                .or_else(|| item.get("open_id"))
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| is_valid_user_open_id(id))
            else {
                continue;
            };
            let primary = item
                .get("name")
                .or_else(|| item.get("display_name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && !contains_internal_id(s))
                .unwrap_or_default();

            let mut extras: Vec<String> = Vec::new();
            for key in ["en_name", "nickname", "alias", "chat_nickname"] {
                if let Some(s) = item
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !contains_internal_id(s))
                {
                    extras.push(s.to_owned());
                }
            }
            if let Some(i18n) = item.get("i18n_name").and_then(Value::as_object) {
                for val in i18n.values().filter_map(Value::as_str) {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() && !contains_internal_id(trimmed) {
                        extras.push(trimmed.to_owned());
                    }
                }
            }

            let display = if !primary.is_empty() {
                primary.to_owned()
            } else if let Some(first) = extras.first() {
                first.clone()
            } else {
                continue;
            };

            let cand = MentionCandidate::with_aliases(open_id, display, extras);
            by_id
                .entry(open_id.to_owned())
                .and_modify(|existing| merge_candidate(existing, &cand))
                .or_insert(cand);
        }
    }
    by_id.into_values().collect()
}

/// Replaces inline `@DisplayName` and `@all` in `text`, updating `placed` for any explicit
/// `resolved_mentions` that were matched inline.
pub fn replace_mentions_inline(
    text: &str,
    explicit: &[ResolvedMention],
    placed: &mut [bool],
    catalog: &MentionCatalog,
    mode: MentionRenderMode,
    allow_at_all: bool,
) -> String {
    if text.is_empty() || !text.contains('@') {
        return text.to_owned();
    }
    let segments = scan_segments(text, explicit, placed, catalog, allow_at_all);
    let mut out = String::with_capacity(text.len() + 32);
    for seg in segments {
        match seg {
            MentionSegment::Text(t) => out.push_str(&t),
            MentionSegment::User { open_id, display } => match mode {
                MentionRenderMode::Text => {
                    out.push_str(&format!(r#"<at user_id="{open_id}">{display}</at>"#));
                }
                MentionRenderMode::CardMarkdown => {
                    out.push_str(&format!(r#"<at id="{open_id}"></at>"#));
                }
            },
            MentionSegment::All => match mode {
                MentionRenderMode::Text => out.push_str(r#"<at user_id="all"></at>"#),
                MentionRenderMode::CardMarkdown => out.push_str(r#"<at id="all"></at>"#),
            },
        }
    }
    out
}

/// Renders a Feishu `msg_type: "text"` (or `post` `md`) body with inline `@DisplayName` / `@all`
/// resolution plus leading tags for any explicit `meta.mentions` not placed inline.
pub fn render_feishu_text(
    body: &str,
    explicit: &[ResolvedMention],
    catalog: &MentionCatalog,
    allow_at_all: bool,
) -> String {
    let mut placed = vec![false; explicit.len()];
    let rendered = replace_mentions_inline(
        body,
        explicit,
        &mut placed,
        catalog,
        MentionRenderMode::Text,
        allow_at_all,
    );
    let unplaced: Vec<String> = explicit
        .iter()
        .enumerate()
        .filter(|(i, m)| !placed[*i] && is_valid_mention_target(&m.open_id, allow_at_all))
        .map(|(_, m)| {
            if m.open_id.eq_ignore_ascii_case("all") {
                r#"<at user_id="all"></at>"#.to_owned()
            } else {
                format!(r#"<at user_id="{}">{}</at>"#, m.open_id, m.display.trim())
            }
        })
        .collect();
    if unplaced.is_empty() {
        rendered
    } else {
        format!("{} {rendered}", unplaced.join(" "))
    }
}

/// Renders a Feishu `msg_type: "post"` rich-text JSON payload (`zh_cn.content`), converting inline
/// `@DisplayName` and `@all` into native `{"tag": "at", ...}` elements while preserving emails,
/// inline code spans, and fenced code blocks.
pub fn render_feishu_post_rich_text(
    title: Option<&str>,
    body: &str,
    explicit: &[ResolvedMention],
    catalog: &MentionCatalog,
    allow_at_all: bool,
) -> Value {
    let mut placed = vec![false; explicit.len()];
    let segments = scan_segments(body, explicit, &mut placed, catalog, allow_at_all);

    let mut lines: Vec<Vec<Value>> = vec![Vec::new()];
    // Any explicit mentions not matched inline go at the front of the first paragraph.
    let unplaced: Vec<Value> = explicit
        .iter()
        .enumerate()
        .filter(|(i, m)| !placed[*i] && is_valid_mention_target(&m.open_id, allow_at_all))
        .map(|(_, m)| {
            if m.open_id.eq_ignore_ascii_case("all") {
                json!({ "tag": "at", "user_id": "all" })
            } else {
                json!({ "tag": "at", "user_id": m.open_id, "user_name": m.display.trim() })
            }
        })
        .collect();
    if !unplaced.is_empty() {
        for (idx, el) in unplaced.into_iter().enumerate() {
            if idx > 0 {
                lines[0].push(json!({ "tag": "text", "text": " " }));
            }
            lines[0].push(el);
        }
        if !body.is_empty() {
            lines[0].push(json!({ "tag": "text", "text": " " }));
        }
    }

    for seg in segments {
        match seg {
            MentionSegment::Text(t) => {
                let mut parts = t.split('\n');
                if let Some(first) = parts.next()
                    && !first.is_empty()
                {
                    lines
                        .last_mut()
                        .unwrap()
                        .push(json!({ "tag": "text", "text": first }));
                }
                for next in parts {
                    let mut line = Vec::new();
                    if !next.is_empty() {
                        line.push(json!({ "tag": "text", "text": next }));
                    }
                    lines.push(line);
                }
            }
            MentionSegment::User { open_id, display } => {
                lines
                    .last_mut()
                    .unwrap()
                    .push(json!({ "tag": "at", "user_id": open_id, "user_name": display }));
            }
            MentionSegment::All => {
                lines
                    .last_mut()
                    .unwrap()
                    .push(json!({ "tag": "at", "user_id": "all" }));
            }
        }
    }

    let mut locale = json!({ "content": lines });
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        locale["title"] = json!(t);
    }
    json!({ "zh_cn": locale })
}

/// Renders a Feishu `msg_type: "post"` Markdown payload (`{"zh_cn":{"content":[[{"tag":"md","text":...}]]}}`).
pub fn render_feishu_post_markdown(
    title: Option<&str>,
    markdown: &str,
    explicit: &[ResolvedMention],
    catalog: &MentionCatalog,
    allow_at_all: bool,
) -> Value {
    let text = render_feishu_text(markdown, explicit, catalog, allow_at_all);
    let mut locale = json!({
        "content": [[{
            "tag": "md",
            "text": text,
        }]]
    });
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        locale["title"] = json!(t);
    }
    json!({ "zh_cn": locale })
}

// ---------------------------------------------------------------------------
// Core scanner & scope matcher
// ---------------------------------------------------------------------------

struct ScopeEntry<'a> {
    alias: &'a str,
    open_id: &'a str,
    display: &'a str,
    explicit_idx: Option<usize>,
}

enum ScopeMatch<'a> {
    None,
    Unique {
        open_id: &'a str,
        display: &'a str,
        matched_bytes: usize,
        explicit_idx: Option<usize>,
    },
    Ambiguous {
        matched_bytes: usize,
    },
}

fn build_explicit_entries<'a>(
    explicit: &'a [ResolvedMention],
    catalog: &'a MentionCatalog,
    allow_at_all: bool,
) -> Vec<ScopeEntry<'a>> {
    let mut entries = Vec::new();
    for (idx, m) in explicit.iter().enumerate() {
        if !is_valid_mention_target(&m.open_id, allow_at_all) {
            continue;
        }
        if m.open_id.eq_ignore_ascii_case("all") {
            continue;
        }
        let disp = m.display.trim();
        if !disp.is_empty() {
            entries.push(ScopeEntry {
                alias: disp,
                open_id: m.open_id.as_str(),
                display: disp,
                explicit_idx: Some(idx),
            });
        }
        // Also let explicit mentions match any known alias of that exact `open_id`.
        for cand in catalog
            .chat_members
            .iter()
            .chain(catalog.known_contacts.iter())
            .filter(|c| c.open_id == m.open_id)
        {
            for alias in cand.all_names() {
                entries.push(ScopeEntry {
                    alias,
                    open_id: m.open_id.as_str(),
                    display: if disp.is_empty() {
                        cand.display.as_str()
                    } else {
                        disp
                    },
                    explicit_idx: Some(idx),
                });
            }
        }
    }
    entries
}

fn build_scope_entries<'a>(
    candidates: &'a [MentionCandidate],
    explicit: &'a [ResolvedMention],
) -> Vec<ScopeEntry<'a>> {
    let mut entries = Vec::new();
    for cand in candidates {
        if !is_valid_user_open_id(&cand.open_id) {
            continue;
        }
        let explicit_idx = explicit.iter().position(|m| m.open_id == cand.open_id);
        for alias in cand.all_names() {
            entries.push(ScopeEntry {
                alias,
                open_id: cand.open_id.as_str(),
                display: cand.display.as_str(),
                explicit_idx,
            });
        }
    }
    entries
}

fn match_in_scope<'a>(rest: &str, entries: &[ScopeEntry<'a>]) -> ScopeMatch<'a> {
    let mut best_len: usize = 0;
    let mut winners: Vec<(&ScopeEntry<'a>, usize)> = Vec::new();

    for entry in entries {
        if let Some(matched) = prefix_match_bytes(rest, entry.alias) {
            if matched > best_len {
                best_len = matched;
                winners.clear();
                winners.push((entry, matched));
            } else if matched == best_len {
                winners.push((entry, matched));
            }
        }
    }

    if winners.is_empty() {
        return ScopeMatch::None;
    }

    let first = winners[0].0;
    let same_person = winners.iter().all(|(e, _)| e.open_id == first.open_id);
    if !same_person {
        return ScopeMatch::Ambiguous {
            matched_bytes: best_len,
        };
    }

    let explicit_idx = winners.iter().find_map(|(e, _)| e.explicit_idx);
    ScopeMatch::Unique {
        open_id: first.open_id,
        display: first.display,
        matched_bytes: best_len,
        explicit_idx,
    }
}

fn scan_segments(
    text: &str,
    explicit: &[ResolvedMention],
    placed: &mut [bool],
    catalog: &MentionCatalog,
    allow_at_all: bool,
) -> Vec<MentionSegment> {
    let explicit_entries = build_explicit_entries(explicit, catalog, allow_at_all);
    let scope1_entries = build_scope_entries(&catalog.chat_members, explicit);
    let scope2_entries = build_scope_entries(&catalog.known_contacts, explicit);
    let explicit_all_idx = explicit
        .iter()
        .position(|m| m.open_id.eq_ignore_ascii_case("all"));

    let mut segments: Vec<MentionSegment> = Vec::new();
    let mut plain = String::new();
    let flush_plain = |buf: &mut String, segs: &mut Vec<MentionSegment>| {
        if !buf.is_empty() {
            segs.push(MentionSegment::Text(std::mem::take(buf)));
        }
    };

    let bytes = text.as_bytes();
    let mut i = 0;
    let mut at_line_start = true;
    let mut fence: Option<(u8, usize)> = None;

    while i < bytes.len() {
        // 1. Inside a fenced code block (``` or ~~~): copy verbatim until matching close fence.
        if let Some((fc, flen)) = fence {
            let line_end = find_line_end(text, i);
            let line = &text[i..line_end];
            plain.push_str(line);
            if is_closing_fence(line, fc, flen) {
                fence = None;
            }
            i = line_end;
            at_line_start = true;
            continue;
        }

        // 2. Check opening fenced code block at line start.
        if at_line_start {
            let line_end = find_line_end(text, i);
            let line = &text[i..line_end];
            if let Some(opened) = parse_opening_fence(line) {
                fence = Some(opened);
                plain.push_str(line);
                i = line_end;
                at_line_start = true;
                continue;
            }
        }

        // 3. Inline code span (`...` / ``...``).
        if bytes[i] == b'`' {
            let (end, _) = consume_inline_code(text, i);
            let span = &text[i..end];
            plain.push_str(span);
            at_line_start = span.ends_with('\n');
            i = end;
            continue;
        }

        // 4. Pre-existing `<at ...>...</at>` tag: copy verbatim (idempotent safety).
        if bytes[i] == b'<'
            && let Some(tag_end) = match_existing_at_tag(&text[i..])
        {
            let slice = &text[i..i + tag_end];
            plain.push_str(slice);
            at_line_start = slice.ends_with('\n');
            i += tag_end;
            continue;
        }

        // 5. Candidate `@mention` start.
        if bytes[i] == b'@' && !prev_is_email_local(text, i) {
            let rest = &text[i + 1..];

            // 5a. Explicit mentions first (highest specificity if unambiguously matched).
            if let ScopeMatch::Unique {
                open_id,
                display,
                matched_bytes,
                explicit_idx,
            } = match_in_scope(rest, &explicit_entries)
            {
                // Still check if a longer name in Scope 1 exists (e.g. explicit `Alex` vs chat member `Alex Chen`).
                let longer_in_chat = matches!(
                    match_in_scope(rest, &scope1_entries),
                    ScopeMatch::Unique {
                        matched_bytes: m,
                        ..
                    }
                    | ScopeMatch::Ambiguous { matched_bytes: m }
                        if m > matched_bytes
                );
                if !longer_in_chat {
                    flush_plain(&mut plain, &mut segments);
                    if let Some(idx) = explicit_idx
                        && idx < placed.len()
                    {
                        placed[idx] = true;
                    }
                    segments.push(MentionSegment::User {
                        open_id: open_id.to_owned(),
                        display: display.to_owned(),
                    });
                    i += 1 + matched_bytes;
                    at_line_start = false;
                    continue;
                }
            }

            // 5b. `@all` / `@所有人` / `@全体成员` (group chats only).
            if allow_at_all && let Some(matched_bytes) = match_at_all_prefix(rest) {
                // Only emit `@all` if no real chat member has a strictly longer name starting here.
                let longer_in_chat = matches!(
                    match_in_scope(rest, &scope1_entries),
                    ScopeMatch::Unique {
                        matched_bytes: m,
                        ..
                    }
                    | ScopeMatch::Ambiguous { matched_bytes: m }
                        if m > matched_bytes
                );
                if !longer_in_chat {
                    flush_plain(&mut plain, &mut segments);
                    if let Some(idx) = explicit_all_idx
                        && idx < placed.len()
                    {
                        placed[idx] = true;
                    }
                    segments.push(MentionSegment::All);
                    i += 1 + matched_bytes;
                    at_line_start = false;
                    continue;
                }
            }

            // 5c. Scope 1 (current target chat members).
            match match_in_scope(rest, &scope1_entries) {
                ScopeMatch::Unique {
                    open_id,
                    display,
                    matched_bytes,
                    explicit_idx,
                } => {
                    flush_plain(&mut plain, &mut segments);
                    if let Some(idx) = explicit_idx
                        && idx < placed.len()
                    {
                        placed[idx] = true;
                    }
                    segments.push(MentionSegment::User {
                        open_id: open_id.to_owned(),
                        display: display.to_owned(),
                    });
                    i += 1 + matched_bytes;
                    at_line_start = false;
                    continue;
                }
                ScopeMatch::Ambiguous { matched_bytes } => {
                    // Ambiguous inside target chat: leave verbatim and do NOT fall back to Scope 2.
                    plain.push_str(&text[i..i + 1 + matched_bytes]);
                    i += 1 + matched_bytes;
                    at_line_start = false;
                    continue;
                }
                ScopeMatch::None => {}
            }

            // 5d. Scope 2 (other known contacts in `ut.db`).
            match match_in_scope(rest, &scope2_entries) {
                ScopeMatch::Unique {
                    open_id,
                    display,
                    matched_bytes,
                    explicit_idx,
                } => {
                    flush_plain(&mut plain, &mut segments);
                    if let Some(idx) = explicit_idx
                        && idx < placed.len()
                    {
                        placed[idx] = true;
                    }
                    segments.push(MentionSegment::User {
                        open_id: open_id.to_owned(),
                        display: display.to_owned(),
                    });
                    i += 1 + matched_bytes;
                    at_line_start = false;
                    continue;
                }
                ScopeMatch::Ambiguous { matched_bytes } => {
                    plain.push_str(&text[i..i + 1 + matched_bytes]);
                    i += 1 + matched_bytes;
                    at_line_start = false;
                    continue;
                }
                ScopeMatch::None => {}
            }
        }

        let ch = text[i..].chars().next().unwrap();
        plain.push(ch);
        at_line_start = ch == '\n';
        i += ch.len_utf8();
    }

    flush_plain(&mut plain, &mut segments);
    segments
}

/// Checks if the character immediately before `@` looks like an email local-part or URL userinfo.
fn prev_is_email_local(text: &str, at_idx: usize) -> bool {
    text[..at_idx]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-' | '%'))
}

fn is_horizontal_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\u{00A0}' | '\u{3000}')
}

fn normalize_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if is_horizontal_space(ch) {
            if !in_ws && !out.is_empty() {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Matches `alias` as a prefix of `rest` (ASCII case-insensitive, horizontal-whitespace normalized),
/// enforcing safe right-hand word boundaries for ASCII-ending aliases.
fn prefix_match_bytes(rest: &str, alias: &str) -> Option<usize> {
    let alias = alias.trim();
    if alias.is_empty() || rest.is_empty() {
        return None;
    }

    let mut r_iter = rest.char_indices().peekable();
    let mut a_iter = alias.chars().peekable();
    let mut last_alias_char: Option<char> = None;
    let mut alias_has_space = false;

    while let Some(ac) = a_iter.next() {
        if is_horizontal_space(ac) {
            alias_has_space = true;
            while a_iter.peek().is_some_and(|&c| is_horizontal_space(c)) {
                a_iter.next();
            }
            // Must consume at least one horizontal space in `rest` (never cross newlines).
            let (_, rc) = r_iter.next()?;
            if !is_horizontal_space(rc) {
                return None;
            }
            while r_iter.peek().is_some_and(|&(_, c)| is_horizontal_space(c)) {
                r_iter.next();
            }
            last_alias_char = Some(' ');
        } else {
            let (_, rc) = r_iter.next()?;
            let eq = if ac.is_ascii() && rc.is_ascii() {
                ac.eq_ignore_ascii_case(&rc)
            } else {
                ac == rc
            };
            if !eq {
                return None;
            }
            last_alias_char = Some(ac);
        }
    }

    let matched_bytes = r_iter.peek().map_or(rest.len(), |&(idx, _)| idx);

    // Right-hand boundary check for ASCII-ending names (prevents `@Al` matching `@Alice`,
    // `@all` matching `@Allen`, or `@bar` matching `@bar.com`).
    if last_alias_char.is_some_and(|c| c.is_ascii_alphanumeric()) {
        let tail = &rest[matched_bytes..];
        let mut tchars = tail.chars();
        if let Some(next_ch) = tchars.next() {
            if next_ch.is_ascii_alphanumeric() || matches!(next_ch, '_' | '-') {
                return None;
            }
            if next_ch == '.'
                && !alias_has_space
                && tchars.next().is_some_and(|c| c.is_ascii_alphabetic())
            {
                return None;
            }
        }
    }

    Some(matched_bytes)
}

/// Matches `all` (case-insensitive with ASCII word boundary), `所有人`, or `全体成员` after `@`.
fn match_at_all_prefix(rest: &str) -> Option<usize> {
    if let Some(bytes) = prefix_match_bytes(rest, "all") {
        return Some(bytes);
    }
    for zh in ["所有人", "全体成员"] {
        if rest.starts_with(zh) {
            return Some(zh.len());
        }
    }
    None
}

fn find_line_end(text: &str, start: usize) -> usize {
    match text[start..].find('\n') {
        Some(rel) => start + rel + 1,
        None => text.len(),
    }
}

fn parse_opening_fence(line: &str) -> Option<(u8, usize)> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let spaces = trimmed.bytes().take_while(|&b| b == b' ').count();
    if spaces > 3 {
        return None;
    }
    let after = &trimmed[spaces..];
    let first = *after.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = after.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return None;
    }
    // CommonMark: backtick fence info strings cannot contain backticks (otherwise it's inline code).
    if first == b'`' && after[count..].contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(line: &str, fc: u8, min_len: usize) -> bool {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let spaces = trimmed.bytes().take_while(|&b| b == b' ').count();
    if spaces > 3 {
        return false;
    }
    let after = &trimmed[spaces..];
    let count = after.bytes().take_while(|&b| b == fc).count();
    count >= min_len && after[count..].bytes().all(|b| b == b' ' || b == b'\t')
}

/// Consumes an inline code span starting at `start` (where `bytes[start] == b'`'`).
/// Returns `(end_offset, closed)`. If no matching closing backtick run exists, consumes only the
/// opening run as literal text so later `@mentions` remain active.
fn consume_inline_code(text: &str, start: usize) -> (usize, bool) {
    let bytes = text.as_bytes();
    let open_len = bytes[start..].iter().take_while(|&&b| b == b'`').count();
    let mut j = start + open_len;
    while j < bytes.len() {
        if bytes[j] == b'`' {
            let run = bytes[j..].iter().take_while(|&&b| b == b'`').count();
            if run == open_len {
                return (j + run, true);
            }
            j += run;
        } else {
            j += 1;
        }
    }
    (start + open_len, false)
}

fn match_existing_at_tag(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    if bytes.len() < 4 || bytes[0] != b'<' {
        return None;
    }
    if !(bytes[1].eq_ignore_ascii_case(&b'a') && bytes[2].eq_ignore_ascii_case(&b't')) {
        return None;
    }
    if !(bytes[3].is_ascii_whitespace() || bytes[3] == b'>') {
        return None;
    }
    let open_end = slice.find('>')?;
    let lower_after = slice[open_end + 1..].to_ascii_lowercase();
    let close_rel = lower_after.find("</at>")?;
    Some(open_end + 1 + close_rel + "</at>".len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog_fixture() -> MentionCatalog {
        MentionCatalog {
            chat_members: vec![
                MentionCandidate::with_aliases(
                    "ou_fake_elena",
                    "Elena Vance",
                    vec!["凡伊琳".into()],
                ),
                MentionCandidate::new("ou_fake_marcus", "Marcus Thorne"),
                MentionCandidate::with_aliases(
                    "ou_fake_lin",
                    "林知远",
                    vec!["Zhiyuan Lin".into(), "知远".into()],
                ),
                MentionCandidate::new("ou_fake_kai", "Daniel Kai Lim(林凯文)"),
                MentionCandidate::new("ou_fake_alex_short", "Alex"),
                MentionCandidate::new("ou_fake_alex_long", "Alex Chen"),
                MentionCandidate::new("ou_fake_zhang_in_chat", "张伟"),
            ],
            known_contacts: vec![
                MentionCandidate::new("ou_fake_zhang_other", "张伟"),
                MentionCandidate::new("ou_fake_li_1", "李明"),
                MentionCandidate::new("ou_fake_li_2", "李明"),
                MentionCandidate::new("ou_fake_outside", "林小羽"),
            ],
        }
    }

    #[test]
    fn resolves_spaced_english_cjk_nicknames_bilingual_and_at_all() {
        let cat = catalog_fixture();
        let body = "@Elena Vance @Marcus Thorne 请和 @林知远 确认下，也抄送 @林凯文 和 @Zhiyuan Lin，以及 @all";
        let rendered = render_feishu_text(body, &[], &cat, true);
        assert_eq!(
            rendered,
            r#"<at user_id="ou_fake_elena">Elena Vance</at> <at user_id="ou_fake_marcus">Marcus Thorne</at> 请和 <at user_id="ou_fake_lin">林知远</at> 确认下，也抄送 <at user_id="ou_fake_kai">Daniel Kai Lim(林凯文)</at> 和 <at user_id="ou_fake_lin">林知远</at>，以及 <at user_id="all"></at>"#
        );
    }

    #[test]
    fn longest_match_wins_and_ascii_boundary_prevents_partial_cuts() {
        let cat = catalog_fixture();
        // `@Alex Chen` must resolve to `ou_fake_alex_long`, while `@Alex` resolves to `ou_fake_alex_short`.
        // `@Alexander` must NOT partially cut `@Alex` out of it.
        let body = "@Alex Chen 请联系 @Alex 和 @Alexander，另外 @Allen 不是全体";
        let rendered = render_feishu_text(body, &[], &cat, true);
        assert_eq!(
            rendered,
            r#"<at user_id="ou_fake_alex_long">Alex Chen</at> 请联系 <at user_id="ou_fake_alex_short">Alex</at> 和 @Alexander，另外 @Allen 不是全体"#
        );
    }

    #[test]
    fn scope_priority_disambiguates_in_chat_and_preserves_unknown_or_ambiguous_names() {
        let mut cat = catalog_fixture();
        // `张伟` is unique inside chat_members even though another `张伟` exists in known_contacts.
        // `李明` is ambiguous in known_contacts -> preserved verbatim.
        // `未知同事` does not exist -> preserved verbatim.
        // `林小羽` exists uniquely in known_contacts -> fallback resolves cleanly.
        let body = "请 @张伟 @李明 @未知同事 @林小羽 确认";
        let rendered = render_feishu_text(body, &[], &cat, true);
        assert_eq!(
            rendered,
            r#"请 <at user_id="ou_fake_zhang_in_chat">张伟</at> @李明 @未知同事 <at user_id="ou_fake_outside">林小羽</at> 确认"#
        );

        // Two `张伟` inside the SAME chat -> ambiguous inside Scope 1, must preserve verbatim
        // and NOT fall back to Scope 2.
        cat.chat_members
            .push(MentionCandidate::new("ou_fake_zhang_in_chat_2", "张伟"));
        let rendered2 = render_feishu_text("请 @张伟 确认", &[], &cat, true);
        assert_eq!(rendered2, "请 @张伟 确认");
    }

    #[test]
    fn skips_emails_inline_code_and_fenced_code_blocks() {
        let cat = MentionCatalog {
            chat_members: vec![
                MentionCandidate::new("ou_fake_bar", "bar"),
                MentionCandidate::new("ou_fake_alice", "Alice Chen"),
            ],
            known_contacts: vec![],
        };
        let email_sample = format!("foo{}bar.local", '@');
        let body = format!(
            "邮箱 {email_sample} 和 alice+1@Alice Chen 不应被改，\n\
             行内代码 `@Alice Chen` 和 ``@all`` 不应被改，\n\
             ```rust\n\
             // @Alice Chen @all @bar\n\
             ```\n\
             ~~~\n\
             @Alice Chen @all\n\
             ~~~\n\
             正文里的 @Alice Chen 和 @all 正常生效。"
        );
        let rendered = render_feishu_text(&body, &[], &cat, true);
        assert!(rendered.contains(&email_sample), "{rendered}");
        assert!(rendered.contains("alice+1@Alice Chen"), "{rendered}");
        assert!(rendered.contains("`@Alice Chen`"), "{rendered}");
        assert!(rendered.contains("``@all``"), "{rendered}");
        assert!(rendered.contains("// @Alice Chen @all @bar"), "{rendered}");
        assert!(
            rendered.contains("~~~\n@Alice Chen @all\n~~~"),
            "{rendered}"
        );
        assert!(
            rendered.ends_with(
                r#"正文里的 <at user_id="ou_fake_alice">Alice Chen</at> 和 <at user_id="all"></at> 正常生效。"#
            ),
            "{rendered}"
        );
    }

    #[test]
    fn card_markdown_and_post_formats_render_native_syntax() {
        let cat = catalog_fixture();
        let mut placed = vec![];
        let email_sample = format!("foo{}example.com", '@');
        let card_md = replace_mentions_inline(
            &format!("请 @Elena Vance 和 @all 查看 `{email_sample}`"),
            &[],
            &mut placed,
            &cat,
            MentionRenderMode::CardMarkdown,
            true,
        );
        assert_eq!(
            card_md,
            format!(
                r#"请 <at id="ou_fake_elena"></at> 和 <at id="all"></at> 查看 `{email_sample}`"#
            )
        );

        let post_rich = render_feishu_post_rich_text(
            Some("同步"),
            "请 @Elena Vance 看下\n也通知 @all",
            &[],
            &cat,
            true,
        );
        assert_eq!(post_rich["zh_cn"]["title"], "同步");
        assert_eq!(
            post_rich["zh_cn"]["content"],
            json!([
                [
                    { "tag": "text", "text": "请 " },
                    { "tag": "at", "user_id": "ou_fake_elena", "user_name": "Elena Vance" },
                    { "tag": "text", "text": " 看下" }
                ],
                [
                    { "tag": "text", "text": "也通知 " },
                    { "tag": "at", "user_id": "all" }
                ]
            ])
        );

        let post_md = render_feishu_post_markdown(
            None,
            "请 @Marcus Thorne 复核 `@all` 和 @all",
            &[],
            &cat,
            true,
        );
        assert_eq!(
            post_md["zh_cn"]["content"][0][0]["text"],
            r#"请 <at user_id="ou_fake_marcus">Marcus Thorne</at> 复核 `@all` 和 <at user_id="all"></at>"#
        );
    }

    #[test]
    fn dm_mode_disables_at_all_and_unclosed_backtick_does_not_swallow_mentions() {
        let cat = catalog_fixture();
        // `allow_at_all = false` (e.g. DM): `@all` stays literal text while user mentions still resolve.
        let dm = render_feishu_text("hi @all and @Marcus Thorne", &[], &cat, false);
        assert_eq!(
            dm,
            r#"hi @all and <at user_id="ou_fake_marcus">Marcus Thorne</at>"#
        );

        // Stray unclosed backtick should not swallow the rest of the message.
        let unclosed = render_feishu_text("note ` stray tick then @林知远", &[], &cat, true);
        assert_eq!(
            unclosed,
            r#"note ` stray tick then <at user_id="ou_fake_lin">林知远</at>"#
        );
    }

    #[test]
    fn parse_chat_members_json_extracts_i18n_and_nicknames_and_promotes_scope() {
        let payload = json!({
            "ok": true,
            "data": {
                "users": [
                    {
                        "member_id": "ou_fake_m1",
                        "name": "陈小北",
                        "en_name": "North Chen",
                        "nickname": "小北",
                        "i18n_name": { "en_us": "Xiaobei Chen", "zh_cn": "陈小北" }
                    }
                ]
            }
        });
        let members = parse_feishu_chat_members_json(&payload);
        assert_eq!(members.len(), 1);
        let mut cat = MentionCatalog {
            chat_members: vec![],
            known_contacts: vec![MentionCandidate::new("ou_fake_m1", "陈小北")],
        };
        cat.merge_chat_members(members);
        assert_eq!(cat.chat_members.len(), 1);
        assert!(cat.known_contacts.is_empty());
        let rendered = render_feishu_text("@North Chen @小北 @Xiaobei Chen", &[], &cat, true);
        assert_eq!(
            rendered,
            r#"<at user_id="ou_fake_m1">陈小北</at> <at user_id="ou_fake_m1">陈小北</at> <at user_id="ou_fake_m1">陈小北</at>"#
        );
    }
}
