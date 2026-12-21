//! Actionable mail lifecycle engine (contract pre-reviews, hard deadlines, silent-consent risks).
//!
//! Bridges work-domain mail from `sources/mail.rs` (which archives raw mail into `ut-kb.sqlite`)
//! into the `ut.db` `events` + `waiting` + `project_events` pipeline:
//! - Deterministic recognition of contract reviews and hard reply deadlines (never misses silent-consent
//!   clauses even when a mail is CC'd or buried in a table naming the owner).
//! - Two-tier project split: single-clause reviews stay as lightweight deadline items; multi-unit or
//!   full-contract delivery projects suggest one-click Project promotion when no project matches yet.
//! - Thread-level state machine: an owner reply in `SENT` transitions `reply -> watch` (keep watching
//!   convergence instead of dropping); colleague replies append thread updates; a revised contract
//!   attachment or new deadline re-opens `reply`.
//! - Strict domain isolation: `SourceDomain::Personal` mail never enters this module.

use std::collections::BTreeSet;
use std::path::Path;

use jiff::Timestamp;
use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use ut_protocol::api::views::EntityKind;

use super::SourceError;
use super::digest;
use super::hubdb::HubDb;
use super::kb_writer::{ProjectIndex, project_event_id};
use crate::store::{ChangeOp, entity_str, now_ms};

/// Surface name used in `messages` for work emails routed into unified semantic Triage.
pub const MAIL_SURFACE: &str = "feishu_mail";
/// Max age (3 days) for an incoming non-fast-path work email to be enqueued into semantic Triage
/// (prevents 14-day historical KB backfills from flooding triage with stale threads).
const TRIAGE_MAIL_MAX_AGE_MS: i64 = 3 * 86_400_000;
/// Owner `SENT` replies within 30 days are mirrored so open email events settle cleanly without
/// flooding `messages` with year-old archives.
const SENT_TRIAGE_MAX_AGE_MS: i64 = 30 * 86_400_000;
/// Max recipients in `To:` for a mail to still count as directly addressed to the owner.
const MAX_DIRECT_TO: usize = 15;
/// Max colleague reply summaries kept per mail thread.
const MAX_THREAD_UPDATES: usize = 8;
/// Lookback window (14 days) for one-time KB backfill when upgrading an existing hub.
const BACKFILL_LOOKBACK_MS: i64 = 14 * 86_400_000;

/// Normalized mail record consumed by the lifecycle state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailRecord {
    pub message_id: String,
    pub thread_id: String,
    pub folder: String,
    pub from_name: String,
    pub from_addr: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub ts_ms: i64,
    pub attachments: Vec<String>,
    pub unread: bool,
    pub source_path: Option<String>,
}

/// Owner identity hints used for relevance and `from_owner` detection (loaded at runtime, never hardcoded).
#[derive(Debug, Clone, Default)]
pub struct OwnerIdentity {
    pub emails: BTreeSet<String>,
    pub name_tokens: BTreeSet<String>,
}

impl OwnerIdentity {
    pub fn add_email(&mut self, addr: &str) {
        let lower = addr.trim().to_ascii_lowercase();
        if lower.is_empty() || !lower.contains('@') {
            return;
        }
        if let Some((local, _)) = lower.split_once('@') {
            if local.len() >= 3 {
                self.name_tokens.insert(local.to_owned());
            }
            if let Some(first) = local.split(['.', '_', '-']).next()
                && first.len() >= 3
            {
                self.name_tokens.insert(first.to_owned());
            }
        }
        self.emails.insert(lower);
    }

    pub fn add_name(&mut self, name: &str) {
        let trimmed = name.trim();
        if trimmed.chars().count() >= 2 {
            self.name_tokens.insert(trimmed.to_ascii_lowercase());
        }
    }

    pub fn is_owner_email(&self, addr: &str) -> bool {
        let lower = addr.trim().to_ascii_lowercase();
        !lower.is_empty() && self.emails.contains(&lower)
    }

    pub fn is_from_owner(&self, mail: &MailRecord) -> bool {
        mail.folder.eq_ignore_ascii_case("SENT") || self.is_owner_email(&mail.from_addr)
    }

    pub fn is_direct_to(&self, mail: &MailRecord) -> bool {
        if !self.emails.is_empty() {
            mail.to.len() <= MAX_DIRECT_TO
                && mail.to.iter().any(|addr| {
                    let lower = addr.to_ascii_lowercase();
                    self.emails.iter().any(|me| lower.contains(me))
                })
        } else {
            !mail.to.is_empty() && mail.to.len() <= MAX_DIRECT_TO
        }
    }

    pub fn is_relevant(&self, mail: &MailRecord) -> bool {
        if self.is_from_owner(mail) {
            return true;
        }
        if !self.emails.is_empty() && self.is_direct_to(mail) {
            return true;
        }
        if self.name_tokens.is_empty() {
            // When owner identity could not be resolved (e.g. offline test without profile),
            // allow direct small-group To lists to be evaluated rather than silently dropping.
            return !mail.to.is_empty() && mail.to.len() <= MAX_DIRECT_TO;
        }
        let body_lower = mail.body.to_ascii_lowercase();
        self.name_tokens
            .iter()
            .any(|tok| contains_token(&body_lower, tok))
    }
}

/// Structured metadata persisted in `events.meta_json` for mail lifecycle events.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MailEventMeta {
    pub mail_id: String,
    pub subject: String,
    pub from: String,
    pub is_contract_review: bool,
    pub lifecycle_phase: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_project: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prep_lane: Option<String>,
    #[serde(default)]
    pub escalation_stage: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replied_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unassigned_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thread_updates: Vec<ThreadUpdate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadUpdate {
    pub mail_id: String,
    pub from: String,
    pub ts_ms: i64,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailAnalysis {
    pub actionable: bool,
    pub is_contract_review: bool,
    pub due_at: Option<i64>,
    pub silent_consent: bool,
    pub candidate_project: Option<String>,
    pub suggested_aliases: Vec<String>,
    pub suggest_project: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LifecycleReport {
    pub created: u64,
    pub updated: u64,
    pub transitioned_watch: u64,
    pub reopened: u64,
    pub queued_triage: u64,
}

/// Deterministic analysis of a single incoming work mail.
pub fn analyze_mail(mail: &MailRecord, owner: &OwnerIdentity, tz: &TimeZone) -> MailAnalysis {
    let relevant = owner.is_relevant(mail);
    let combined = format!("{}\n{}", mail.subject, mail.body);
    let is_contract_review = detect_contract_review(&mail.subject, &mail.body);
    let is_report_noise = !is_contract_review && is_report_or_minutes_subject(&mail.subject);
    let has_deadline_cue = detect_deadline_cue(&combined);
    let silent_consent = detect_silent_consent(&mail.body);
    let due_at = parse_deadline_ms(&mail.subject, mail.ts_ms, tz)
        .or_else(|| parse_deadline_ms(&mail.body, mail.ts_ms, tz));

    let actionable = relevant
        && !is_report_noise
        && (is_contract_review || (has_deadline_cue && due_at.is_some()));
    let candidate_project = extract_project_name(&mail.subject, &mail.body);
    let suggested_aliases = candidate_project
        .as_deref()
        .map(derive_project_aliases)
        .unwrap_or_default();
    let suggest_project = actionable
        && candidate_project.is_some()
        && should_suggest_project(&mail.subject, &mail.body, is_contract_review);

    MailAnalysis {
        actionable,
        is_contract_review,
        due_at,
        silent_consent,
        candidate_project,
        suggested_aliases,
        suggest_project,
    }
}

fn contains_token(haystack_lower: &str, token_lower: &str) -> bool {
    if token_lower.is_empty() {
        return false;
    }
    if !token_lower.is_ascii() {
        return haystack_lower.contains(token_lower);
    }
    let bytes = haystack_lower.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack_lower[start..].find(token_lower) {
        let abs = start + pos;
        let end = abs + token_lower.len();
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + token_lower.len();
    }
    false
}

fn detect_contract_review(subject: &str, body: &str) -> bool {
    const STRONG_SUBJECT: &[&str] = &[
        "合同预评审",
        "合同评审",
        "合同条款风险审核",
        "条款风险审核",
        "条款审核",
        "协议审核",
        "协议评审",
        "合同审核",
        "内部预评审",
    ];
    if STRONG_SUBJECT.iter().any(|k| subject.contains(k)) {
        return true;
    }
    let has_contract =
        subject.contains("合同") || subject.contains("协议") || body.contains("待评审合同");
    let has_review = body.contains("发起内部预评审")
        || body.contains("书面评审意见")
        || body.contains("合同审核意见")
        || body.contains("条款风险审核")
        || body.contains("修改意见或建议");
    has_contract && has_review
}

fn is_report_or_minutes_subject(subject: &str) -> bool {
    const REPORT_TAGS: &[&str] = &["日报", "周报", "月报", "会议纪要", "战报", "简报"];
    if REPORT_TAGS.iter().any(|k| subject.contains(k)) {
        return true;
    }
    let lower = subject.to_ascii_lowercase();
    lower.contains("daily report")
        || lower.contains("weekly report")
        || lower.contains("meeting notes")
        || lower.contains("meeting minutes")
}

fn detect_deadline_cue(text: &str) -> bool {
    const CUES: &[&str] = &[
        "前回复",
        "前反馈",
        "前确认",
        "前提交",
        "加急审批",
        "加急审核",
        "截止时间",
        "截止日期",
    ];
    if CUES.iter().any(|k| text.contains(k)) {
        return true;
    }
    let lower = text.to_ascii_lowercase();
    contains_token(&lower, "ddl") || contains_token(&lower, "deadline")
}

fn detect_silent_consent(body: &str) -> bool {
    const MARKERS: &[&str] = &[
        "超期未收到",
        "逾期未收到",
        "超期未回复",
        "逾期未回复",
        "视为无异议",
        "视为对该版合同无异议",
        "默认无异议",
        "默认同意",
        "视为同意",
    ];
    MARKERS.iter().any(|m| body.contains(m))
}

fn is_single_clause_review(subject: &str, body: &str) -> bool {
    const CLAUSE_ONLY: &[&str] = &[
        "网络安全条款",
        "数据安全条款",
        "信息安全条款",
        "合规条款审核",
        "保密条款审核",
        "隐私条款审核",
    ];
    let head: String = body.chars().take(400).collect();
    let mentions_clause = CLAUSE_ONLY
        .iter()
        .any(|k| subject.contains(k) || head.contains(k));
    let full_contract = subject.contains("合同预评审")
        || body.contains("正式发起内部预评审")
        || body.contains("合同索引表");
    mentions_clause && !full_contract
}

fn should_suggest_project(subject: &str, body: &str, is_contract_review: bool) -> bool {
    if !is_contract_review || is_single_clause_review(subject, body) {
        return false;
    }
    const DELIVERY_CUES: &[&str] = &[
        "合同预评审",
        "签约阶段",
        "采购项目",
        "代运营项目",
        "采购合同",
        "交付部",
        "无人驾驶",
        "项目",
    ];
    DELIVERY_CUES
        .iter()
        .any(|k| subject.contains(k) || body.contains(k))
}

/// Extracts a clean candidate project name from bracketed tags like `【星海机场20台无人驾驶牵引车项目】`.
pub fn extract_project_name(subject: &str, body: &str) -> Option<String> {
    let pick_from = |text: &str| -> Option<String> {
        let mut best: Option<String> = None;
        let mut rest = text;
        while let Some(open) = rest.find('【') {
            let after = &rest[open + '【'.len_utf8()..];
            let Some(close) = after.find('】') else {
                break;
            };
            let raw = after[..close].trim();
            rest = &after[close + '】'.len_utf8()..];
            if raw.is_empty() || is_meta_bracket(raw) {
                continue;
            }
            if raw.contains("项目")
                || raw.contains("协议")
                || raw.contains("工程")
                || raw.chars().count() >= 5
            {
                best = Some(clean_spaces(raw));
            }
        }
        best
    };

    pick_from(subject).or_else(|| {
        let head: String = body.chars().take(300).collect();
        pick_from(&head)
    })
}

fn is_meta_bracket(tag: &str) -> bool {
    const IGNORE: &[&str] = &[
        "合同预评审",
        "合同评审",
        "合同背景简述",
        "评审要求与分工",
        "重要提示",
        "预确认",
        "条款号",
        "您的具体修改意见",
        "请于",
        "前回复",
        "前反馈",
        "加急",
    ];
    IGNORE.iter().any(|k| tag.contains(k))
}

fn clean_spaces(s: &str) -> String {
    s.replace('\u{00a0}', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Derives concise distinctive aliases (e.g. site name before unit count) from a full project title.
pub fn derive_project_aliases(project_name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let cleaned = clean_spaces(project_name);
    if cleaned.is_empty() {
        return out;
    }
    // Trim common trailing suffixes and unit counts to get a clean site/customer short name.
    let mut cut = cleaned.len();
    for (idx, ch) in cleaned.char_indices() {
        if ch.is_ascii_digit() && idx > 0 {
            cut = cut.min(idx);
            break;
        }
    }
    for kw in [
        "无人驾驶",
        "无人集卡",
        "自动驾驶",
        "采购项目",
        "代运营",
        "项目",
        "合同",
        "协议",
    ] {
        if let Some(pos) = cleaned.find(kw)
            && pos > 0
        {
            cut = cut.min(pos);
        }
    }
    let short = cleaned[..cut]
        .trim()
        .trim_end_matches(['-', '_', '（', '(', '·']);
    if short.chars().count() >= 3 && short != cleaned {
        out.push(short.to_owned());
    }
    out
}

/// Parses Chinese and ISO-style deadline timestamps from a mail subject or body, anchored to `sent_ts_ms`.
pub fn parse_deadline_ms(text: &str, sent_ts_ms: i64, tz: &TimeZone) -> Option<i64> {
    let normalized = text.replace('\u{00a0}', " ");
    let anchor = Timestamp::from_millisecond(sent_ts_ms)
        .unwrap_or_else(|_| Timestamp::now())
        .to_zoned_datetime(tz.clone());
    let anchor_year = i32::from(anchor.year());
    let anchor_month = i32::from(anchor.month());

    // Priority 1: `YYYY年MM月DD日 HH:MM` or `YYYY-MM-DD HH:MM` or `YYYY/MM/DD HH:MM`.
    if let Some((y, m, d, h, min)) = find_ymd_hm(&normalized)
        && let Some(ms) = zoned_ms(y, m, d, h, min, tz)
    {
        return Some(ms);
    }

    // Priority 2: `MM月DD日 HH点[MM分]` / `MM月DD日 HH:MM` (with optional spaces/brackets).
    if let Some((m, d, h, min)) = find_cn_md_hm(&normalized) {
        let y = infer_year(anchor_year, anchor_month, m);
        if let Some(ms) = zoned_ms(y, m, d, h, min, tz) {
            return Some(ms);
        }
    }

    None
}

fn infer_year(anchor_year: i32, anchor_month: i32, target_month: i32) -> i32 {
    if anchor_month - target_month >= 6 {
        anchor_year + 1
    } else if target_month - anchor_month >= 6 {
        anchor_year - 1
    } else {
        anchor_year
    }
}

fn zoned_ms(y: i32, m: i32, d: i32, h: i32, min: i32, tz: &TimeZone) -> Option<i64> {
    let year = i16::try_from(y).ok()?;
    let month = i8::try_from(m).ok()?;
    let day = i8::try_from(d).ok()?;
    let hour = i8::try_from(h).ok()?;
    let minute = i8::try_from(min).ok()?;
    let dt = jiff::civil::date(year, month, day).at(hour, minute, 0, 0);
    let ts = tz.to_timestamp(dt).ok()?;
    Some(ts.as_millisecond())
}

fn read_uint(s: &str) -> Option<(i32, usize)> {
    let trimmed_ws = s.len() - s.trim_start().len();
    let rest = &s[trimmed_ws..];
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 4 {
        return None;
    }
    let val: i32 = rest[..digits].parse().ok()?;
    Some((val, trimmed_ws + digits))
}

fn find_ymd_hm(text: &str) -> Option<(i32, i32, i32, i32, i32)> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 8 < bytes.len() {
        if bytes[i].is_ascii_digit()
            && (i == 0 || !bytes[i - 1].is_ascii_digit())
            && bytes[i..].len() >= 4
            && bytes[i..i + 4].iter().all(u8::is_ascii_digit)
        {
            let y: i32 = text[i..i + 4].parse().ok()?;
            if (2020..=2099).contains(&y) {
                let mut rest = &text[i + 4..];
                let sep = if rest.starts_with('-') {
                    rest = &rest[1..];
                    '-'
                } else if rest.starts_with('/') {
                    rest = &rest[1..];
                    '/'
                } else if rest.starts_with('年') {
                    rest = &rest['年'.len_utf8()..];
                    '年'
                } else {
                    i += 1;
                    continue;
                };
                if let Some((m, m_used)) = read_uint(rest)
                    && (1..=12).contains(&m)
                {
                    rest = &rest[m_used..];
                    let day_sep_ok = match sep {
                        '-' => rest.strip_prefix('-'),
                        '/' => rest.strip_prefix('/'),
                        '年' => rest.trim_start().strip_prefix('月'),
                        _ => None,
                    };
                    if let Some(after_m) = day_sep_ok
                        && let Some((d, d_used)) = read_uint(after_m)
                        && (1..=31).contains(&d)
                    {
                        let mut tail = &after_m[d_used..];
                        if sep == '年' {
                            tail = tail
                                .trim_start()
                                .strip_prefix('日')
                                .or_else(|| tail.trim_start().strip_prefix('号'))
                                .unwrap_or(tail);
                        }
                        if let Some((h, min)) = parse_time_tail(tail) {
                            return Some((y, m, d, h, min));
                        }
                    }
                }
            }
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }
    None
}

fn find_cn_md_hm(text: &str) -> Option<(i32, i32, i32, i32)> {
    let mut search = text;
    while let Some(m_pos) = search.find('月') {
        let prefix = search[..m_pos].trim_end();
        let m_digits = prefix.bytes().rev().take_while(u8::is_ascii_digit).count();
        if (1..=2).contains(&m_digits) {
            let m: i32 = prefix[prefix.len() - m_digits..].parse().ok()?;
            let after_m = &search[m_pos + '月'.len_utf8()..];
            if (1..=12).contains(&m)
                && let Some((d, d_used)) = read_uint(after_m)
                && (1..=31).contains(&d)
            {
                let after_d = after_m[d_used..].trim_start();
                let after_day_unit = after_d
                    .strip_prefix('日')
                    .or_else(|| after_d.strip_prefix('号'));
                if let Some(tail) = after_day_unit {
                    if let Some((h, min)) = parse_time_tail(tail) {
                        return Some((m, d, h, min));
                    }
                    // Date-only deadline like `请于12月16日前回复` → default to 18:00 end-of-workday.
                    let near: String = tail.chars().take(12).collect();
                    if near.contains("前回复")
                        || near.contains("前反馈")
                        || near.contains("前确认")
                        || near.contains("前提交")
                    {
                        return Some((m, d, 18, 0));
                    }
                }
            }
        }
        search = &search[m_pos + '月'.len_utf8()..];
    }
    None
}

fn parse_time_tail(tail: &str) -> Option<(i32, i32)> {
    let t = tail
        .trim_start()
        .trim_start_matches(['T', 't', ' ', '(', '（', '[']);
    let (h, h_used) = read_uint(t)?;
    if !(0..=23).contains(&h) {
        return None;
    }
    let rest = &t[h_used..];
    if let Some(after_colon) = rest.strip_prefix(':').or_else(|| rest.strip_prefix('：')) {
        let (min, _) = read_uint(after_colon)?;
        if (0..=59).contains(&min) {
            return Some((h, min));
        }
    }
    if let Some(after_dian) = rest.strip_prefix('点').or_else(|| rest.strip_prefix('时')) {
        if after_dian.starts_with('半') {
            return Some((h, 30));
        }
        if let Some((min, _)) = read_uint(after_dian)
            && (0..=59).contains(&min)
        {
            return Some((h, min));
        }
        return Some((h, 0));
    }
    None
}

/// Processes a batch of fetched work-domain mail records into `ut.db` (`events` + `project_events`).
pub fn ingest_mail_records(
    hub: &HubDb,
    records: &[MailRecord],
    owner: &OwnerIdentity,
    tz: &TimeZone,
) -> Result<LifecycleReport, SourceError> {
    if records.is_empty() {
        return Ok(LifecycleReport::default());
    }
    // Sort chronologically so an owner reply in the same batch properly transitions an earlier ask.
    let mut ordered: Vec<MailRecord> = records.to_vec();
    ordered.sort_by_key(|r| r.ts_ms);
    let owner = owner.clone();
    let tz = tz.clone();

    hub.write(move |c, now| {
        let mut report = LifecycleReport::default();
        let projects = ProjectIndex::load(c)?;
        for mail in &ordered {
            if mail.message_id.trim().is_empty() || mail.thread_id.trim().is_empty() {
                continue;
            }
            if owner.is_from_owner(mail) {
                if transition_on_owner_reply(c, mail, now)? {
                    report.transitioned_watch += 1;
                }
                // Mirror recent owner SENT replies into `messages(surface='feishu_mail')` so
                // unified triage (`answered_by` / `load_reviews` / `close_answered`) settles open
                // email events without flooding `messages` with year-old archives.
                if now.saturating_sub(mail.ts_ms) <= SENT_TRIAGE_MAX_AGE_MS {
                    let _ = enqueue_mail_for_triage(c, mail, true, true, now)?;
                }
                continue;
            }
            let analysis = analyze_mail(mail, &owner, &tz);
            match upsert_incoming_mail(c, mail, &analysis, &projects, now)? {
                IncomingOutcome::Created => report.created += 1,
                IncomingOutcome::Updated => report.updated += 1,
                IncomingOutcome::Reopened => report.reopened += 1,
                IncomingOutcome::Ignored => {
                    // Deterministic fast-path did not claim this mail: route relevant, non-noise
                    // recent work mail into unified semantic Triage (`messages`), unless a
                    // deterministic fast-path lifecycle event already owns this thread.
                    let recent = now.saturating_sub(mail.ts_ms) <= TRIAGE_MAIL_MAX_AGE_MS;
                    if !analysis.actionable
                        && recent
                        && owner.is_relevant(mail)
                        && !is_report_or_minutes_subject(&mail.subject)
                        && find_existing_mail_event(c, mail)?.is_none()
                        && enqueue_mail_for_triage(c, mail, false, owner.is_direct_to(mail), now)?
                    {
                        report.queued_triage += 1;
                    }
                }
            }
        }
        let _ = heal_replied_mail_blockers(c, now)?;
        Ok(report)
    })
}

enum IncomingOutcome {
    Created,
    Updated,
    Reopened,
    Ignored,
}

fn emit_change(
    c: &Connection,
    now: i64,
    entity: EntityKind,
    id: &str,
    op: ChangeOp,
) -> rusqlite::Result<()> {
    let op_str = match op {
        ChangeOp::Upsert => "upsert",
        ChangeOp::Delete => "delete",
    };
    c.execute(
        "INSERT INTO change_log(ts, entity, ref, op) VALUES (?1, ?2, ?3, ?4)",
        params![now, entity_str(entity), id, op_str],
    )?;
    Ok(())
}

const SUBJECT_MATCH_WINDOW_MS: i64 = 30 * 86_400_000;

struct ExistingMailEvent {
    id: i64,
    state: String,
    level: String,
    project_id: Option<String>,
    created_at: i64,
    due_at: Option<i64>,
    silent_consent: bool,
    meta_raw: Option<String>,
}

fn find_existing_mail_event(
    c: &Connection,
    mail: &MailRecord,
) -> rusqlite::Result<Option<ExistingMailEvent>> {
    let by_thread: Option<ExistingMailEvent> = c
        .query_row(
            "SELECT id, state, level, project_id, created_at, due_at, silent_consent, meta_json FROM events
             WHERE source = 'email' AND meta_json IS NOT NULL AND thread_ref = ?1
             ORDER BY id DESC LIMIT 1",
            [&mail.thread_id],
            |r| {
                Ok(ExistingMailEvent {
                    id: r.get(0)?,
                    state: r.get(1)?,
                    level: r.get(2)?,
                    project_id: r.get(3)?,
                    created_at: r.get(4)?,
                    due_at: r.get(5)?,
                    silent_consent: r.get::<_, i64>(6)? != 0,
                    meta_raw: r.get(7)?,
                })
            },
        )
        .optional()?;
    if by_thread.is_some() {
        return Ok(by_thread);
    }

    // Feishu mail CLI replies frequently omit `thread_id` (falling back to `message_id`), or
    // arrive after a KB backfill row keyed by `subj:<hash>`. Merge replies sharing the same
    // prefix-stripped subject within a 30-day window into one thread event.
    let target_key = canonical_subject_thread_key(&mail.subject, "");
    if !target_key.starts_with("subj:") {
        return Ok(None);
    }
    let lo = mail.ts_ms.saturating_sub(SUBJECT_MATCH_WINDOW_MS);
    let hi = mail.ts_ms.saturating_add(SUBJECT_MATCH_WINDOW_MS);
    let mut stmt = c.prepare_cached(
        "SELECT id, state, level, project_id, created_at, due_at, silent_consent, meta_json FROM events
         WHERE source = 'email' AND meta_json IS NOT NULL AND created_at BETWEEN ?1 AND ?2
         ORDER BY id DESC LIMIT 200",
    )?;
    let rows = stmt.query_map(params![lo, hi], |r| {
        Ok(ExistingMailEvent {
            id: r.get(0)?,
            state: r.get(1)?,
            level: r.get(2)?,
            project_id: r.get(3)?,
            created_at: r.get(4)?,
            due_at: r.get(5)?,
            silent_consent: r.get::<_, i64>(6)? != 0,
            meta_raw: r.get(7)?,
        })
    })?;
    for row in rows {
        let ev = row?;
        let Some(raw) = ev.meta_raw.as_deref() else {
            continue;
        };
        let Ok(meta) = serde_json::from_str::<MailEventMeta>(raw) else {
            continue;
        };
        if canonical_subject_thread_key(&meta.subject, "") == target_key {
            return Ok(Some(ev));
        }
    }
    Ok(None)
}

fn dismiss_unassigned_mail_pe(c: &Connection, message_id: &str, now: i64) {
    let pe_id = project_event_id(&format!("feishu:mail:{message_id}"));
    let _ = c.execute(
        "UPDATE project_events SET dismissed_at = ?2
         WHERE id = ?1 AND project_id IS NULL AND dismissed_at IS NULL",
        params![pe_id, now],
    );
}

fn mail_project_event_ids(meta: &MailEventMeta) -> Vec<String> {
    let mut ids = Vec::with_capacity(2);
    if let Some(id) = meta
        .unassigned_event_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ids.push(id.to_owned());
    }
    if !meta.mail_id.trim().is_empty() {
        let derived = project_event_id(&format!("feishu:mail:{}", meta.mail_id));
        if !ids.contains(&derived) {
            ids.push(derived);
        }
    }
    ids
}

/// Synchronizes a mail thread's `project_events` row(s) between `blocker` and `external` so
/// project timelines and the Today board `卡点` column reflect owner replies and reopens.
/// Returns `(updated_rows, resolved_project_id)`.
fn sync_mail_project_event_blocker(
    c: &Connection,
    meta: &MailEventMeta,
    event_project_id: Option<&str>,
    is_blocker: bool,
    now: i64,
) -> rusqlite::Result<(u64, Option<String>)> {
    let target_cat = if is_blocker { "blocker" } else { "external" };
    let mut updated = 0u64;
    let mut resolved_project: Option<String> = event_project_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut touched_projects = std::collections::BTreeSet::new();

    for pe_id in mail_project_event_ids(meta) {
        let row: Option<(Option<String>, String)> = c
            .query_row(
                "SELECT project_id, category FROM project_events WHERE id = ?1",
                [&pe_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((row_pid, cur_cat)) = row else {
            continue;
        };
        if resolved_project.is_none()
            && let Some(pid) = row_pid.as_deref().filter(|s| !s.trim().is_empty())
        {
            resolved_project = Some(pid.to_owned());
        }
        let needs_flip = if is_blocker {
            cur_cat != "blocker"
        } else {
            cur_cat == "blocker"
        };
        if !needs_flip {
            continue;
        }
        let n = c.execute(
            "UPDATE project_events SET category = ?2 WHERE id = ?1",
            params![pe_id, target_cat],
        )?;
        if n > 0 {
            updated += n as u64;
            if let Some(pid) = row_pid
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or(event_project_id)
            {
                touched_projects.insert(pid.to_owned());
            }
        }
    }

    for pid in touched_projects {
        emit_change(c, now, EntityKind::Project, &pid, ChangeOp::Upsert)?;
    }
    Ok((updated, resolved_project))
}

/// Self-heals already-replied or settled email events whose `project_events` row is still stuck
/// at `category = 'blocker'` (e.g., rows transitioned before this fix shipped).
pub fn heal_replied_mail_blockers(c: &Connection, now: i64) -> rusqlite::Result<u64> {
    let mut stmt = c.prepare_cached(
        "SELECT project_id, meta_json FROM events
         WHERE source = 'email'
           AND (done_by = 'replied_watching' OR state IN ('done', 'dropped'))
           AND meta_json IS NOT NULL",
    )?;
    let rows: Vec<(Option<String>, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut healed = 0u64;
    for (project_id, meta_raw) in rows {
        let Ok(meta) = serde_json::from_str::<MailEventMeta>(&meta_raw) else {
            continue;
        };
        let (n, _) = sync_mail_project_event_blocker(c, &meta, project_id.as_deref(), false, now)?;
        healed += n;
    }
    Ok(healed)
}

/// Cheap read-side probe so periodic ticks avoid acquiring a write transaction when nothing is stuck.
pub fn has_stuck_replied_mail_blockers(c: &Connection) -> rusqlite::Result<bool> {
    let mut stmt = c.prepare_cached(
        "SELECT meta_json FROM events
         WHERE source = 'email'
           AND (done_by = 'replied_watching' OR state IN ('done', 'dropped'))
           AND meta_json IS NOT NULL",
    )?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    for row in rows {
        let meta_raw = row?;
        let Ok(meta) = serde_json::from_str::<MailEventMeta>(&meta_raw) else {
            continue;
        };
        for pe_id in mail_project_event_ids(&meta) {
            let stuck: bool = c
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM project_events WHERE id = ?1 AND category = 'blocker')",
                    [&pe_id],
                    |r| r.get(0),
                )
                .unwrap_or(false);
            if stuck {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn transition_on_owner_reply(
    c: &Connection,
    mail: &MailRecord,
    now: i64,
) -> rusqlite::Result<bool> {
    let Some(ExistingMailEvent {
        id,
        state,
        level,
        project_id,
        created_at,
        meta_raw,
        ..
    }) = find_existing_mail_event(c, mail)?
    else {
        return Ok(false);
    };
    if state != "open" || mail.ts_ms <= created_at || !matches!(level.as_str(), "reply" | "decide")
    {
        return Ok(false);
    }
    let mut meta: MailEventMeta = meta_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    meta.lifecycle_phase = "watching_convergence".into();
    meta.replied_at = Some(mail.ts_ms);
    let meta_json = serde_json::to_string(&meta).unwrap_or_else(|_| "{}".into());
    c.execute(
        "UPDATE events
         SET level = 'watch', done_by = 'replied_watching', meta_json = ?2
         WHERE id = ?1",
        params![id, meta_json],
    )?;
    dismiss_unassigned_mail_pe(c, &mail.message_id, now);
    let (_, resolved_pid) =
        sync_mail_project_event_blocker(c, &meta, project_id.as_deref(), false, now)?;
    if let Some(pid) = resolved_pid {
        let reply_pe_id = project_event_id(&format!("feishu:mail:reply:{}", mail.message_id));
        let title_subject = if meta.subject.trim().is_empty() {
            mail.subject.as_str()
        } else {
            meta.subject.as_str()
        };
        let inserted = c.execute(
            "INSERT OR IGNORE INTO project_events
               (id, project_id, category, title, summary, source, occurred_at, created_at)
             VALUES (?1, ?2, 'progress', ?3, ?4, 'feishu_mail', ?5, ?6)",
            params![
                reply_pe_id,
                pid,
                format!("已回复：{}", clip_chars(title_subject, 160)),
                "已回复邮件，转入跟踪收敛",
                mail.ts_ms,
                now,
            ],
        )?;
        if inserted > 0 {
            emit_change(c, now, EntityKind::Project, &pid, ChangeOp::Upsert)?;
        }
    }
    emit_change(
        c,
        now,
        EntityKind::Waiting,
        &format!("event:{id}"),
        ChangeOp::Delete,
    )?;
    Ok(true)
}

fn upsert_incoming_mail(
    c: &Connection,
    mail: &MailRecord,
    analysis: &MailAnalysis,
    projects: &ProjectIndex,
    now: i64,
) -> rusqlite::Result<IncomingOutcome> {
    let existing = find_existing_mail_event(c, mail)?;

    if let Some(ExistingMailEvent {
        id,
        state,
        level,
        project_id: existing_project_id,
        due_at: old_due,
        silent_consent: old_silent_consent,
        meta_raw,
        ..
    }) = existing
    {
        let mut meta: MailEventMeta = meta_raw
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();
        if meta.mail_id == mail.message_id
            || meta
                .thread_updates
                .iter()
                .any(|u| u.mail_id == mail.message_id)
        {
            return Ok(IncomingOutcome::Ignored);
        }

        // Check whether this follow-up brings a revised contract attachment or a newer deadline.
        let has_new_doc_attachment = mail.attachments.iter().any(|a| {
            let lower = a.to_ascii_lowercase();
            (lower.ends_with(".docx") || lower.ends_with(".doc") || lower.ends_with(".pdf"))
                && !meta.attachments.contains(a)
        });
        let has_newer_due = matches!((analysis.due_at, old_due), (Some(n), Some(o)) if n > o)
            || (analysis.due_at.is_some() && old_due.is_none());

        let summary = digest::distill_summary(&mail.subject, &mail.body, "", 140);
        meta.thread_updates.push(ThreadUpdate {
            mail_id: mail.message_id.clone(),
            from: display_sender(mail),
            ts_ms: mail.ts_ms,
            summary,
        });
        if meta.thread_updates.len() > MAX_THREAD_UPDATES {
            let drop_n = meta.thread_updates.len() - MAX_THREAD_UPDATES;
            meta.thread_updates.drain(0..drop_n);
        }
        for att in &mail.attachments {
            if !meta.attachments.contains(att) {
                meta.attachments.push(att.clone());
            }
        }
        // Avoid duplicating merged follow-up replies as separate unassigned cards.
        dismiss_unassigned_mail_pe(c, &mail.message_id, now);

        if has_new_doc_attachment || (has_newer_due && analysis.actionable) {
            meta.lifecycle_phase = "needs_reply_revision".into();
            meta.escalation_stage = 0;
            let new_due = analysis.due_at.or(old_due);
            let effective_silent = old_silent_consent || analysis.silent_consent;
            let meta_json = serde_json::to_string(&meta).unwrap_or_else(|_| "{}".into());
            c.execute(
                "UPDATE events
                 SET state = 'open', level = 'reply', done_by = NULL, due_at = ?2,
                     silent_consent = MAX(silent_consent, ?3), meta_json = ?4
                 WHERE id = ?1",
                params![id, new_due, i64::from(analysis.silent_consent), meta_json],
            )?;
            if effective_silent {
                let _ = sync_mail_project_event_blocker(
                    c,
                    &meta,
                    existing_project_id.as_deref(),
                    true,
                    now,
                )?;
            }
            emit_change(
                c,
                now,
                EntityKind::Waiting,
                &format!("event:{id}"),
                ChangeOp::Upsert,
            )?;
            return Ok(IncomingOutcome::Reopened);
        }

        let meta_json = serde_json::to_string(&meta).unwrap_or_else(|_| "{}".into());
        c.execute(
            "UPDATE events SET meta_json = ?2 WHERE id = ?1",
            params![id, meta_json],
        )?;
        if state == "open" && matches!(level.as_str(), "reply" | "decide") {
            emit_change(
                c,
                now,
                EntityKind::Waiting,
                &format!("event:{id}"),
                ChangeOp::Upsert,
            )?;
        }
        return Ok(IncomingOutcome::Updated);
    }

    if !analysis.actionable {
        return Ok(IncomingOutcome::Ignored);
    }

    let match_hay = format!("{}\n{}", mail.subject, mail.body);
    let project_id = projects
        .resolve(analysis.candidate_project.as_deref(), &match_hay)
        .map(|p| p.id.clone());

    let suggested_project = if project_id.is_none() && analysis.suggest_project {
        analysis.candidate_project.clone()
    } else {
        None
    };

    let item_id = format!("feishu:mail:{}", mail.message_id);
    let unassigned_event_id = if project_id.is_none() {
        let pe_id = project_event_id(&item_id);
        let category = if analysis.silent_consent {
            "blocker"
        } else {
            "external"
        };
        let pe_summary = build_event_summary(mail, analysis);
        let quote = Some(clip_chars(&mail.body, 1400)).filter(|q| !q.is_empty());
        c.execute(
            "INSERT OR IGNORE INTO project_events
               (id, project_id, category, title, summary, source, quote, source_path, occurred_at, created_at)
             VALUES (?1, NULL, ?2, ?3, ?4, 'feishu_mail', ?5, ?6, ?7, ?8)",
            params![
                pe_id,
                category,
                clip_chars(&mail.subject, 180),
                pe_summary,
                quote,
                mail.source_path,
                mail.ts_ms,
                now,
            ],
        )?;
        Some(pe_id)
    } else {
        None
    };

    let meta = MailEventMeta {
        mail_id: mail.message_id.clone(),
        subject: mail.subject.clone(),
        from: display_sender(mail),
        is_contract_review: analysis.is_contract_review,
        lifecycle_phase: "needs_reply".into(),
        attachments: mail.attachments.clone(),
        suggested_project,
        suggested_aliases: if project_id.is_none() {
            analysis.suggested_aliases.clone()
        } else {
            Vec::new()
        },
        source_path: mail.source_path.clone(),
        prep_lane: None,
        escalation_stage: 0,
        replied_at: None,
        unassigned_event_id,
        thread_updates: Vec::new(),
    };
    let meta_json = serde_json::to_string(&meta).unwrap_or_else(|_| "{}".into());
    let event_ref = format!("feishu:mail:thread:{}", mail.thread_id);
    let kind = if analysis.due_at.is_some() {
        "deadline"
    } else {
        "ask"
    };
    let summary = build_event_summary(mail, analysis);
    let inserted = c.execute(
        "INSERT OR IGNORE INTO events
           (source, ref, chat_ref, actor_ref, kind, level, summary, domain, project_id,
            state, msg_ids_json, created_at, due_at, silent_consent, thread_ref, meta_json)
         VALUES ('email', ?1, ?2, ?3, ?4, 'reply', ?5, 'work', ?6,
                 'open', ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            event_ref,
            format!("mail:{}", mail.thread_id),
            display_sender(mail),
            kind,
            summary,
            project_id,
            serde_json::json!([mail.message_id]).to_string(),
            mail.ts_ms,
            analysis.due_at,
            i64::from(analysis.silent_consent),
            mail.thread_id,
            meta_json,
        ],
    )?;
    if inserted > 0 {
        let id = c.last_insert_rowid();
        // If an earlier non-contract mail in this same thread already created a semantic-triage
        // email event (`meta_json IS NULL`), promote it cleanly so the user never sees two cards
        // for the same email thread.
        let norm_chat = normalized_mail_chat_ref(mail);
        let mut stale_ids: Vec<i64> = Vec::new();
        {
            let mut stmt = c.prepare_cached(
                "SELECT id FROM events
                 WHERE source = 'email' AND state = 'open' AND meta_json IS NULL
                   AND (chat_ref = ?1 OR thread_ref = ?2)",
            )?;
            for r in stmt.query_map(params![norm_chat, mail.thread_id], |row| {
                row.get::<_, i64>(0)
            })? {
                stale_ids.push(r?);
            }
        }
        for stale_id in stale_ids {
            c.execute(
                "UPDATE events SET state = 'done', done_at = ?2, done_by = 'promoted_to_lifecycle'
                 WHERE id = ?1",
                params![stale_id, now],
            )?;
            emit_change(
                c,
                now,
                EntityKind::Waiting,
                &format!("event:{stale_id}"),
                ChangeOp::Delete,
            )?;
        }
        emit_change(
            c,
            now,
            EntityKind::Waiting,
            &format!("event:{id}"),
            ChangeOp::Upsert,
        )?;
        Ok(IncomingOutcome::Created)
    } else {
        Ok(IncomingOutcome::Ignored)
    }
}

/// Normalized thread key for `messages(surface = 'feishu_mail')`, aligned with #446 subject
/// deduplication so incoming requests and owner `SENT` replies share one `chat_ref`.
/// For very short/generic subjects (< 8 chars), scopes by counterparty email to avoid unrelated
/// thread collisions.
pub fn normalized_mail_chat_ref(mail: &MailRecord) -> String {
    let clean = clean_mail_subject(&mail.subject);
    let base = canonical_subject_thread_key(&mail.subject, &mail.thread_id);
    if clean.chars().count() < 8 && base.starts_with("subj:") {
        let peer = if mail.folder.eq_ignore_ascii_case("SENT") {
            mail.to.first().map(|s| s.trim().to_ascii_lowercase())
        } else {
            Some(mail.from_addr.trim().to_ascii_lowercase())
        }
        .filter(|s| !s.is_empty());
        if let Some(peer) = peer {
            return format!("mail:{base}:{peer}");
        }
    }
    format!("mail:{base}")
}

/// Neutralizes angle brackets inside `<untrusted>` blocks so no closing-tag variant
/// (`</Untrusted>`, `</untrusted >`, `<system>`, etc.) can ever escape the fence.
fn escape_untrusted_text(s: &str) -> String {
    s.trim().replace('<', "‹").replace('>', "›")
}

/// Sanitizes external email subject / sender display labels rendered outside `<untrusted>` fences
/// so they cannot inject newlines, prompt markers (`[0]`, `[E0]`), or XML tags.
fn sanitize_mail_label(s: &str, max_chars: usize) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            '<' => '‹',
            '>' => '›',
            '[' => '(',
            ']' => ')',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    clip_chars(&clean_spaces(&cleaned), max_chars)
}

/// Strips quoted external reply blocks from an owner's `SENT` email so external untrusted text
/// quoted below the owner's reply cannot be injected unfenced into the Triage prompt.
fn strip_quoted_reply(body: &str) -> String {
    let mut kept = Vec::new();
    for line in body.lines() {
        let t = line.trim();
        let lower = t.to_ascii_lowercase();
        if t.starts_with('>')
            || t.starts_with("-----Original Message")
            || t.starts_with("------------------ 原始邮件")
            || t.starts_with("-------- 原始邮件")
            || t == "原始邮件"
            || (lower.starts_with("on ") && lower.ends_with("wrote:"))
            || (t.starts_with("在 ") && t.ends_with("写道："))
            || t.starts_with("发件人：")
            || lower.starts_with("from:")
        {
            break;
        }
        kept.push(line);
    }
    kept.join("\n").trim().to_owned()
}

fn clean_mail_subject(subject: &str) -> String {
    let mut s = subject.trim();
    loop {
        let next = [
            "Re:",
            "RE:",
            "re:",
            "Fw:",
            "FW:",
            "fw:",
            "Fwd:",
            "FWD:",
            "回复：",
            "回复:",
            "答复：",
            "答复:",
            "转发：",
            "转发:",
        ]
        .iter()
        .find_map(|p| s.strip_prefix(p).map(str::trim_start));
        match next {
            Some(n) if n.len() < s.len() => s = n,
            _ => break,
        }
    }
    clean_spaces(s)
}

fn upsert_mail_name(
    c: &Connection,
    kind: &str,
    ref_id: &str,
    display: &str,
    now: i64,
) -> rusqlite::Result<()> {
    let display = display.trim();
    if ref_id.trim().is_empty() || display.is_empty() {
        return Ok(());
    }
    c.prepare_cached(
        "INSERT INTO names(kind, ref, display, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(kind, ref) DO UPDATE SET display = excluded.display, updated_at = excluded.updated_at",
    )?
    .execute(params![kind, ref_id, display, now])?;
    Ok(())
}

/// Inserts a normalized work email (or owner `SENT` reply) into `messages(surface = 'feishu_mail')`
/// for unified semantic Triage and owner-replied closure.
fn enqueue_mail_for_triage(
    c: &Connection,
    mail: &MailRecord,
    from_owner: bool,
    direct_to_owner: bool,
    now: i64,
) -> rusqlite::Result<bool> {
    let chat_ref = normalized_mail_chat_ref(mail);
    let subj_clean = sanitize_mail_label(&clean_mail_subject(&mail.subject), 48);
    let chat_label = if subj_clean.is_empty() {
        "工作邮箱".to_owned()
    } else {
        format!("邮件 · {subj_clean}")
    };
    upsert_mail_name(c, "chat", &chat_ref, &chat_label, now)?;

    let sender_display = sanitize_mail_label(&display_sender(mail), 48);
    let sender_ref = if from_owner {
        let addr = mail.from_addr.trim().to_ascii_lowercase();
        if addr.is_empty() {
            "owner:mail".to_owned()
        } else {
            format!("mail:{addr}")
        }
    } else {
        let addr = mail.from_addr.trim().to_ascii_lowercase();
        let key = if !addr.is_empty() {
            format!("mail:{addr}")
        } else if !sender_display.is_empty() {
            format!("mail:{}", sender_display.to_ascii_lowercase())
        } else {
            "mail:unknown".to_owned()
        };
        if !sender_display.is_empty() {
            upsert_mail_name(c, "person", &key, &sender_display, now)?;
        }
        key
    };

    let text = if from_owner {
        let stripped = strip_quoted_reply(&mail.body);
        let body = escape_untrusted_text(&clip_chars(&stripped, 600));
        let subj = sanitize_mail_label(&mail.subject, 120);
        if body.is_empty() {
            // Keep >20 chars so short subjects containing postponement words ("明天"/"下周"/"看下")
            // never trip `triage::looks_deferral` when `mail +triage` SENT listings omit body.
            format!("本人已发信回复该邮件主题「{subj}」（邮件发送记录）")
        } else {
            format!("已回复邮件「{subj}」：{body}")
        }
    } else {
        let mut inner = String::new();
        if !mail.subject.trim().is_empty() {
            inner.push_str(&format!("主题：{}\n", clip_chars(&mail.subject, 180)));
        }
        if !sender_display.is_empty() {
            inner.push_str(&format!("发件人：{sender_display}\n"));
        }
        if !mail.attachments.is_empty() {
            inner.push_str(&format!("附件：{}\n", mail.attachments.join("、")));
        }
        let body = clip_chars(&mail.body, 1200);
        if !body.is_empty() {
            inner.push('\n');
            inner.push_str(&body);
        }
        // Keep `messages.text` free of raw XML tags so UI quotes (`views::message_quote`) stay
        // clean, while neutralizing angle brackets; `triage::build_prompt_full` unconditionally
        // wraps `feishu_mail` messages in `<untrusted source="feishu_mail">...</untrusted>`.
        escape_untrusted_text(&inner)
    };

    let sender_kind = if from_owner { "owner" } else { "other" };
    let triage_status = if from_owner { "skipped" } else { "pending" };
    let chat_type = if from_owner || direct_to_owner {
        "p2p"
    } else {
        "group"
    };
    let media = serde_json::json!({
        "chat_type": chat_type,
        "folder": mail.folder,
        "direct_to_owner": !from_owner && direct_to_owner,
    });
    let rows = c
        .prepare_cached(
            "INSERT OR IGNORE INTO messages(
                surface, chat_ref, thread_ref, msg_ref, sender_ref, sender_kind,
                ts, text, media_json, triage_status
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?
        .execute(params![
            MAIL_SURFACE,
            chat_ref,
            mail.thread_id,
            mail.message_id,
            sender_ref,
            sender_kind,
            mail.ts_ms,
            text,
            media.to_string(),
            triage_status,
        ])?;
    Ok(rows > 0)
}

fn display_sender(mail: &MailRecord) -> String {
    let n = mail.from_name.trim();
    if !n.is_empty() {
        n.to_owned()
    } else {
        mail.from_addr.trim().to_owned()
    }
}

fn build_event_summary(mail: &MailRecord, analysis: &MailAnalysis) -> String {
    let mut parts = Vec::new();
    let sender = display_sender(mail);
    if !sender.is_empty() {
        parts.push(format!("发件人：{sender}"));
    }
    if analysis.silent_consent {
        parts.push("超期未回视为无异议".into());
    }
    if !mail.attachments.is_empty() {
        parts.push(format!("附件：{}", mail.attachments.join("、")));
    }
    let body_line = digest::distill_summary(&mail.subject, &mail.body, "", 140);
    if !body_line.is_empty() {
        parts.push(body_line);
    }
    parts.join(" · ")
}

fn clip_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut out: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Parses a previously archived `ut-kb` `feishu_mail` artifact body back into a [`MailRecord`]
/// for one-time lifecycle backfill (so recent mail already ingested into KB is not missed on upgrade).
pub fn record_from_kb_artifact(
    kb_db: &Path,
    artifact_id: &str,
    domain: &str,
    title: &str,
    mtime_raw: i64,
    full_body: &str,
) -> Option<MailRecord> {
    let message_id = artifact_id
        .strip_prefix("feishu:mail:")
        .or_else(|| artifact_id.strip_prefix("art:online:feishu:mail:"))?
        .trim();
    if message_id.is_empty() {
        return None;
    }
    let clean_title = title
        .trim()
        .strip_prefix("[飞书邮件]")
        .map(str::trim)
        .unwrap_or(title.trim());
    let mut from_raw = String::new();
    let mut to_raw = String::new();
    let mut cc_raw = String::new();
    let mut attachments = Vec::new();
    let mut body_lines = Vec::new();
    let mut in_headers = true;

    for line in full_body.lines() {
        let trimmed = line.trim();
        if in_headers {
            if trimmed.is_empty() {
                if !from_raw.is_empty() || !to_raw.is_empty() {
                    in_headers = false;
                }
                continue;
            }
            if trimmed.starts_with("# ") {
                continue;
            }
            if let Some(v) = trimmed.strip_prefix("From:") {
                from_raw = v.trim().to_owned();
                continue;
            }
            if let Some(v) = trimmed.strip_prefix("To:") {
                to_raw = v.trim().to_owned();
                continue;
            }
            if let Some(v) = trimmed.strip_prefix("Cc:") {
                cc_raw = v.trim().to_owned();
                continue;
            }
            if trimmed.starts_with("Date:") {
                continue;
            }
            if let Some(v) = trimmed.strip_prefix("Attachments:") {
                attachments = v
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                continue;
            }
            in_headers = false;
        }
        body_lines.push(line);
    }

    let (from_name, from_addr) = split_name_addr(&from_raw);
    let to: Vec<String> = to_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let cc: Vec<String> = cc_raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    // Normalize both Unix-seconds (Wave 6 source writer) and Unix-ms (legacy online importer) timestamps.
    let (ts_ms, mtime_secs) = if mtime_raw > 100_000_000_000 {
        (mtime_raw, mtime_raw / 1000)
    } else {
        (mtime_raw.saturating_mul(1000), mtime_raw)
    };
    let archive = digest::archive_file_path(
        kb_db,
        domain,
        "feishu_mail",
        mtime_secs,
        artifact_id,
        clean_title,
    );
    let source_path = archive.is_file().then(|| archive.display().to_string());

    Some(MailRecord {
        message_id: message_id.to_owned(),
        // Legacy KB artifacts did not persist thread_id; group replies sharing the same
        // normalized subject under a deterministic thread key so colleague replies merge cleanly.
        thread_id: canonical_subject_thread_key(clean_title, message_id),
        folder: "INBOX".into(),
        from_name,
        from_addr,
        to,
        cc,
        subject: clean_title.to_owned(),
        body: body_lines.join("\n").trim().to_owned(),
        ts_ms,
        attachments,
        unread: false,
        source_path,
    })
}

pub(crate) fn canonical_subject_thread_key(subject: &str, fallback_id: &str) -> String {
    let mut s = subject.trim();
    loop {
        let next = [
            "Re:",
            "RE:",
            "re:",
            "Fw:",
            "FW:",
            "fw:",
            "Fwd:",
            "FWD:",
            "回复：",
            "回复:",
            "答复：",
            "答复:",
            "转发：",
            "转发:",
        ]
        .iter()
        .find_map(|p| s.strip_prefix(p).map(str::trim_start));
        match next {
            Some(n) if n.len() < s.len() => s = n,
            _ => break,
        }
    }
    let norm = clean_spaces(s);
    if norm.chars().count() < 4 || norm.eq_ignore_ascii_case("(no subject)") || norm == "无主题"
    {
        return fallback_id.to_owned();
    }
    use sha2::{Digest, Sha256};
    let hash = hex::encode(Sha256::digest(norm.as_bytes()));
    format!("subj:{}", &hash[..16])
}

fn split_name_addr(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if let (Some(lt), Some(gt)) = (trimmed.find('<'), trimmed.rfind('>'))
        && lt < gt
    {
        let name = trimmed[..lt].trim().trim_matches('"').to_owned();
        let addr = trimmed[lt + 1..gt].trim().to_ascii_lowercase();
        return (name, addr);
    }
    if trimmed.contains('@') {
        (String::new(), trimmed.to_ascii_lowercase())
    } else {
        (trimmed.to_owned(), String::new())
    }
}

/// Loads recent work-domain `feishu_mail` records from `ut-kb.sqlite` for one-time backfill.
pub fn load_recent_kb_work_mails(kb_db: &Path) -> Result<Vec<MailRecord>, rusqlite::Error> {
    if !kb_db.is_file() {
        return Ok(Vec::new());
    }
    let conn = Connection::open(kb_db)?;
    let cutoff_ms = now_ms() - BACKFILL_LOOKBACK_MS;
    let visible = ut_kb::search::artifact_filter(ut_kb::AccessScope::WorkOnly, "a");
    let mut stmt = conn.prepare(&format!(
        "SELECT a.id, a.domain, a.title, a.mtime FROM artifacts a
         WHERE a.kind = 'feishu_mail' AND {visible}
           AND (CASE WHEN a.mtime > 100000000000 THEN a.mtime ELSE a.mtime * 1000 END) >= ?1
         ORDER BY (CASE WHEN a.mtime > 100000000000 THEN a.mtime ELSE a.mtime * 1000 END) ASC"
    ))?;
    let artifacts: Vec<(String, String, String, i64)> = stmt
        .query_map([cutoff_ms], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut chunk_stmt =
        conn.prepare("SELECT raw_text FROM chunks WHERE artifact_id = ?1 ORDER BY ordinal ASC")?;
    let mut out = Vec::new();
    for (id, domain, title, mtime) in artifacts {
        let chunks: Vec<String> = chunk_stmt
            .query_map([&id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let body = chunks.join("\n");
        if let Some(rec) = record_from_kb_artifact(kb_db, &id, &domain, &title, mtime, &body) {
            out.push(rec);
        }
    }
    Ok(out)
}

/// Loads owner name hints stored in `ut.db` (`names` or `kv`) to supplement email profile identity.
pub fn load_owner_identity_from_hub(hub: &HubDb, owner_email: Option<&str>) -> OwnerIdentity {
    let mut id = OwnerIdentity::default();
    if let Some(e) = owner_email {
        id.add_email(e);
    }
    let _ = hub.read(|c| {
        if let Ok(Some(raw)) = c
            .query_row(
                "SELECT value_json FROM kv WHERE key = 'owner.display_name'",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            && let Ok(name) = serde_json::from_str::<String>(&raw)
        {
            id.add_name(&name);
        }
        Ok::<_, rusqlite::Error>(())
    });
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::testutil::hub_with_projects;

    fn shanghai() -> TimeZone {
        TimeZone::get("Asia/Shanghai").unwrap()
    }

    fn sample_owner() -> OwnerIdentity {
        let mut o = OwnerIdentity::default();
        o.add_email("alex.chen@localhost");
        o.add_name("陈星");
        o
    }

    #[test]
    fn parses_chinese_and_iso_deadlines_including_year_rollover() {
        let tz = shanghai();
        // Anchor: 2026-12-14 14:12 +08:00
        let anchor = zoned_ms(2026, 12, 14, 14, 12, &tz).unwrap();

        let ms = parse_deadline_ms(
            "【合同预评审】【请于 [12月16日18点] 前回复】【星海机场20台无人驾驶牵引车项目】",
            anchor,
            &tz,
        )
        .unwrap();
        assert_eq!(ms, zoned_ms(2026, 12, 16, 18, 0, &tz).unwrap());

        let ms2 = parse_deadline_ms("请于 11 月 4 日 16:00 前反馈", anchor, &tz).unwrap();
        assert_eq!(ms2, zoned_ms(2026, 11, 4, 16, 0, &tz).unwrap());

        let ms3 = parse_deadline_ms("请于 2026-12-20 12:30 前确认", anchor, &tz).unwrap();
        assert_eq!(ms3, zoned_ms(2026, 12, 20, 12, 30, &tz).unwrap());

        // Cross-year: sent in Dec 2026, due in Jan -> 2027
        let ms4 = parse_deadline_ms("请于 1月5日18点 前回复", anchor, &tz).unwrap();
        assert_eq!(ms4, zoned_ms(2027, 1, 5, 18, 0, &tz).unwrap());
    }

    #[test]
    fn separates_full_contract_project_from_single_clause_review() {
        let tz = shanghai();
        let owner = sample_owner();
        let ts = zoned_ms(2026, 12, 14, 14, 12, &tz).unwrap();

        let full = MailRecord {
            message_id: "m-full".into(),
            thread_id: "th-full".into(),
            folder: "INBOX".into(),
            from_name: "林商务".into(),
            from_addr: "lin@localhost".into(),
            to: vec!["alex.chen@localhost".into()],
            cc: vec![],
            subject:
                "【合同预评审】【请于 [12月16日18点] 前回复】【星海机场20台无人驾驶牵引车项目】"
                    .into(),
            body:
                "本项目进入签约阶段，若超期未收到贵部门的修改意见，商务部将视为对该版合同无异议。"
                    .into(),
            ts_ms: ts,
            attachments: vec!["星海机场采购合同.docx".into()],
            unread: true,
            source_path: None,
        };
        let a_full = analyze_mail(&full, &owner, &tz);
        assert!(a_full.actionable);
        assert!(a_full.is_contract_review);
        assert!(a_full.silent_consent);
        assert_eq!(
            a_full.candidate_project.as_deref(),
            Some("星海机场20台无人驾驶牵引车项目")
        );
        assert_eq!(a_full.suggested_aliases, vec!["星海机场".to_owned()]);
        assert!(a_full.suggest_project);

        // Single-clause security review: actionable deadline, but must NOT suggest creating a Project.
        let clause = MailRecord {
            message_id: "m-clause".into(),
            thread_id: "th-clause".into(),
            folder: "INBOX".into(),
            from_name: "周法务".into(),
            from_addr: "zhou@localhost".into(),
            to: vec!["alex.chen@localhost".into()],
            cc: vec![],
            subject: "新增网络安全条款 - 远洋铁路试点协议风险审核（12月18日16:00前反馈）".into(),
            body: "请重点审核网络安全条款风险，并于12月18日16:00前反馈。".into(),
            ts_ms: ts,
            attachments: vec![],
            unread: true,
            source_path: None,
        };
        let a_clause = analyze_mail(&clause, &owner, &tz);
        assert!(a_clause.actionable);
        assert!(!a_clause.suggest_project);
    }

    #[test]
    fn cc_mail_naming_owner_in_table_still_triggers() {
        let tz = shanghai();
        let owner = sample_owner();
        let ts = zoned_ms(2026, 12, 2, 17, 5, &tz).unwrap();

        let mail = MailRecord {
            message_id: "m-cc".into(),
            thread_id: "th-cc".into(),
            folder: "INBOX".into(),
            from_name: "林商务".into(),
            from_addr: "lin@localhost".into(),
            to: vec!["other@localhost".into()],
            cc: vec!["alex.chen@localhost".into()],
            subject: "【合同预评审】【请于 [12月4日18点] 前回复】【海湾码头16台车代运营项目】"
                .into(),
            body: "第四条 安全生产 交付部、ALEX；超期未收到修改意见视为无异议。".into(),
            ts_ms: ts,
            attachments: vec!["海湾码头合同模板.docx".into()],
            unread: true,
            source_path: None,
        };
        let a = analyze_mail(&mail, &owner, &tz);
        assert!(a.actionable);
        assert!(a.silent_consent);
        assert!(a.suggest_project);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn thread_state_machine_handles_create_colleague_reply_owner_watch_and_v2_reopen() {
        let (_dir, hub) = hub_with_projects().await;
        let tz = shanghai();
        let owner = sample_owner();
        let t0 = zoned_ms(2026, 12, 14, 14, 0, &tz).unwrap();

        // 1. Initial contract pre-review arrives -> open reply event + unassigned project_event + waiting change.
        let init = MailRecord {
            message_id: "m1".into(),
            thread_id: "th-100".into(),
            folder: "INBOX".into(),
            from_name: "林商务".into(),
            from_addr: "lin@localhost".into(),
            to: vec!["alex.chen@localhost".into()],
            cc: vec![],
            subject:
                "【合同预评审】【请于 [12月16日18点] 前回复】【星海机场20台无人驾驶牵引车项目】"
                    .into(),
            body: "正式发起内部预评审，超期未收到将视为无异议。".into(),
            ts_ms: t0,
            attachments: vec!["星海机场合同v1.docx".into()],
            unread: true,
            source_path: Some("/tmp/archive-m1.md".into()),
        };
        let h1 = hub.clone();
        let o1 = owner.clone();
        let tz1 = tz.clone();
        let r1 = tokio::task::spawn_blocking(move || ingest_mail_records(&h1, &[init], &o1, &tz1))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r1.created, 1);

        let (ev_id, level, silent, project_id, meta_str): (
            i64,
            String,
            i64,
            Option<String>,
            String,
        ) = {
            let h = hub.clone();
            tokio::task::spawn_blocking(move || {
                h.read(|c| {
                    c.query_row(
                        "SELECT id, level, silent_consent, project_id, meta_json FROM events WHERE thread_ref = 'th-100'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )
                })
            })
            .await
            .unwrap()
            .unwrap()
        };
        assert_eq!(level, "reply");
        assert_eq!(silent, 1);
        assert!(project_id.is_none());
        let meta: MailEventMeta = serde_json::from_str(&meta_str).unwrap();
        assert_eq!(
            meta.suggested_project.as_deref(),
            Some("星海机场20台无人驾驶牵引车项目")
        );

        // 2. Colleague replies on the same thread -> appended to thread_updates, stays reply.
        let colleague = MailRecord {
            message_id: "m2".into(),
            thread_id: "th-100".into(),
            folder: "INBOX".into(),
            from_name: "周法务".into(),
            from_addr: "zhou@localhost".into(),
            to: vec!["lin@localhost".into(), "alex.chen@localhost".into()],
            cc: vec![],
            subject:
                "Re: 【合同预评审】【请于 [12月16日18点] 前回复】【星海机场20台无人驾驶牵引车项目】"
                    .into(),
            body: "第九条违约金比例过高，建议降至合同总额5%封顶。".into(),
            ts_ms: t0 + 3_600_000,
            attachments: vec![],
            unread: true,
            source_path: None,
        };
        let h2 = hub.clone();
        let o2 = owner.clone();
        let tz2 = tz.clone();
        let r2 =
            tokio::task::spawn_blocking(move || ingest_mail_records(&h2, &[colleague], &o2, &tz2))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(r2.updated, 1);

        // 3. Owner replies in SENT -> transitions `reply -> watch`, stays open for convergence!
        let my_reply = MailRecord {
            message_id: "m3".into(),
            thread_id: "th-100".into(),
            folder: "SENT".into(),
            from_name: "陈星".into(),
            from_addr: "alex.chen@localhost".into(),
            to: vec!["lin@localhost".into()],
            cc: vec![],
            subject:
                "Re: 【合同预评审】【请于 [12月16日18点] 前回复】【星海机场20台无人驾驶牵引车项目】"
                    .into(),
            body: "附件1技术指标和第7.3条保修金需修改。".into(),
            ts_ms: t0 + 7_200_000,
            attachments: vec![],
            unread: false,
            source_path: None,
        };
        let h3 = hub.clone();
        let o3 = owner.clone();
        let tz3 = tz.clone();
        let r3 =
            tokio::task::spawn_blocking(move || ingest_mail_records(&h3, &[my_reply], &o3, &tz3))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(r3.transitioned_watch, 1);
        let (state, level): (String, String) = {
            let h = hub.clone();
            tokio::task::spawn_blocking(move || {
                h.read(move |c| {
                    c.query_row(
                        "SELECT state, level FROM events WHERE id = ?1",
                        [ev_id],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                })
            })
            .await
            .unwrap()
            .unwrap()
        };
        assert_eq!((state.as_str(), level.as_str()), ("open", "watch"));

        // 4. Revised contract v2 arrives -> re-opens as `reply` with reset escalation stage.
        let v2 = MailRecord {
            message_id: "m4".into(),
            thread_id: "th-100".into(),
            folder: "INBOX".into(),
            from_name: "林商务".into(),
            from_addr: "lin@localhost".into(),
            to: vec!["alex.chen@localhost".into()],
            cc: vec![],
            subject:
                "Re: 【合同预评审】【请于 [12月17日18点] 前回复】【星海机场20台无人驾驶牵引车项目】"
                    .into(),
            body: "已按各方意见修订 v2，请于12月17日18点前最终确认。".into(),
            ts_ms: t0 + 86_400_000,
            attachments: vec!["星海机场合同v2.docx".into()],
            unread: true,
            source_path: None,
        };
        let h4 = hub.clone();
        let o4 = owner.clone();
        let tz4 = tz.clone();
        let r4 = tokio::task::spawn_blocking(move || ingest_mail_records(&h4, &[v2], &o4, &tz4))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r4.reopened, 1);
        let level_after: String = {
            let h = hub.clone();
            tokio::task::spawn_blocking(move || {
                h.read(move |c| {
                    c.query_row("SELECT level FROM events WHERE id = ?1", [ev_id], |r| {
                        r.get(0)
                    })
                })
            })
            .await
            .unwrap()
            .unwrap()
        };
        assert_eq!(level_after, "reply");
    }

    #[test]
    fn loads_recent_work_mail_from_real_kb_schema() {
        let dir = tempfile::TempDir::new().unwrap();
        let kb_path = dir.path().join("ut-kb.sqlite");
        let item = crate::sources::kb_writer::SourceItem {
            id: "feishu:mail:kb-m1".into(),
            kind: "feishu_mail".into(),
            title: "【合同预评审】【请于 [12月16日18点] 前回复】【星海机场20台无人驾驶牵引车项目】".into(),
            summary: "正式发起内部预评审".into(),
            body: "# 合同\n\nFrom: 林商务 <lin@localhost>\nTo: 陈星 <alex.chen@localhost>\nAttachments: 合同.docx\n\n超期未收到视为无异议。".into(),
            url: None,
            ts_ms: Some(now_ms() - 3_600_000),
            domain: crate::sources::SourceDomain::Work,
            project_hint: None,
            category: None,
            emit_project_event: false,
            ..Default::default()
        };
        crate::sources::kb_writer::upsert_source_record(&kb_path, None, &item).unwrap();
        let loaded = load_recent_kb_work_mails(&kb_path).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].message_id, "kb-m1");
        assert_eq!(loaded[0].from_addr, "lin@localhost");
        assert_eq!(loaded[0].attachments, vec!["合同.docx".to_owned()]);
        assert!(loaded[0].body.contains("超期未收到视为无异议"));
        let conn = Connection::open(&kb_path).unwrap();
        conn.execute("UPDATE artifacts SET lifecycle='superseded'", [])
            .unwrap();
        assert!(load_recent_kb_work_mails(&kb_path).unwrap().is_empty());
        conn.execute("UPDATE artifacts SET lifecycle='canonical'", [])
            .unwrap();
        conn.execute("INSERT INTO human_overrides(target_key,target_kind,verdict,updated_at) SELECT 'doc:'||id,'doc','noise','2026-01-01' FROM artifacts", []).unwrap();
        assert!(load_recent_kb_work_mails(&kb_path).unwrap().is_empty());
    }

    #[test]
    fn ignores_daily_reports_and_groups_kb_replies_by_normalized_subject() {
        let tz = shanghai();
        let owner = sample_owner();
        let ts = zoned_ms(2026, 12, 11, 18, 0, &tz).unwrap();

        let report = MailRecord {
            message_id: "m-daily".into(),
            thread_id: "th-daily".into(),
            folder: "INBOX".into(),
            from_name: "张工程".into(),
            from_addr: "zhang@localhost".into(),
            to: vec!["alex.chen@localhost".into()],
            cc: vec![],
            subject: "星港项目日报-12月11日".into(),
            body: "计划于12月12日18:00前完成联调。".into(),
            ts_ms: ts,
            attachments: vec![],
            unread: false,
            source_path: None,
        };
        assert!(!analyze_mail(&report, &owner, &tz).actionable);

        let k1 = canonical_subject_thread_key(
            "Re: 【合同预评审】【请于 [12月4日18点] 前回复】【海湾码头项目】",
            "id-1",
        );
        let k2 = canonical_subject_thread_key(
            "回复：【合同预评审】【请于 [12月4日18点] 前回复】【海湾码头项目】",
            "id-2",
        );
        assert_eq!(k1, k2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn merges_replies_without_shared_thread_id_by_normalized_subject() {
        let (_dir, hub) = hub_with_projects().await;
        let tz = shanghai();
        let owner = sample_owner();
        let t0 = zoned_ms(2026, 12, 14, 10, 0, &tz).unwrap();

        let first = MailRecord {
            message_id: "m-orig".into(),
            thread_id: "m-orig".into(),
            folder: "INBOX".into(),
            from_name: "林商务".into(),
            from_addr: "lin@localhost".into(),
            to: vec!["alex.chen@localhost".into()],
            cc: vec![],
            subject:
                "回复：【合同预评审】【请于 [12月16日18点] 前回复】【海湾码头16台车代运营项目】"
                    .into(),
            body: "请于12月16日18点前回复，超期未回视为无异议。".into(),
            ts_ms: t0,
            attachments: vec!["海湾合同v1.docx".into()],
            unread: true,
            source_path: None,
        };
        let second = MailRecord {
            message_id: "m-re".into(),
            thread_id: "m-re".into(),
            folder: "INBOX".into(),
            from_name: "周法务".into(),
            from_addr: "zhou@localhost".into(),
            to: vec!["alex.chen@localhost".into()],
            cc: vec![],
            subject: "Re: 【合同预评审】【请于 [12月16日18点] 前回复】【海湾码头16台车代运营项目】"
                .into(),
            body: "已补充法务条款意见，请知悉。".into(),
            ts_ms: t0 + 1_800_000,
            attachments: vec![],
            unread: true,
            source_path: None,
        };
        let my_reply = MailRecord {
            message_id: "m-sent".into(),
            thread_id: "m-sent".into(),
            folder: "SENT".into(),
            from_name: "陈星".into(),
            from_addr: "alex.chen@localhost".into(),
            to: vec!["lin@localhost".into()],
            cc: vec![],
            subject: "Re: 【合同预评审】【请于 [12月16日18点] 前回复】【海湾码头16台车代运营项目】"
                .into(),
            body: "同意法务修订方案。".into(),
            ts_ms: t0 + 3_600_000,
            attachments: vec![],
            unread: false,
            source_path: None,
        };

        let h1 = hub.clone();
        let o1 = owner.clone();
        let tz1 = tz.clone();
        let r = tokio::task::spawn_blocking(move || {
            ingest_mail_records(&h1, &[first, second], &o1, &tz1)
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(r.created, 1);
        assert_eq!(r.updated, 1);

        let count: i64 = {
            let h = hub.clone();
            tokio::task::spawn_blocking(move || {
                h.read(|c| {
                    c.query_row(
                        "SELECT COUNT(*) FROM events WHERE source = 'email'",
                        [],
                        |r| r.get(0),
                    )
                })
            })
            .await
            .unwrap()
            .unwrap()
        };
        assert_eq!(
            count, 1,
            "replies with Re:/回复： prefixes must share one mail event"
        );

        // Owner reply without matching thread_id also transitions the single event to watch.
        let h2 = hub.clone();
        let o2 = owner.clone();
        let tz2 = tz.clone();
        let r2 =
            tokio::task::spawn_blocking(move || ingest_mail_records(&h2, &[my_reply], &o2, &tz2))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(r2.transitioned_watch, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn owner_reply_clears_project_timeline_blocker_and_reopen_restores_it() {
        let (_dir, hub) = hub_with_projects().await;
        let tz = shanghai();
        let owner = sample_owner();
        let t0 = zoned_ms(2026, 12, 14, 14, 12, &tz).unwrap();

        let incoming = MailRecord {
            message_id: "m-blk-1".into(),
            thread_id: "th-blk-1".into(),
            folder: "INBOX".into(),
            from_name: "林商务".into(),
            from_addr: "lin@localhost".into(),
            to: vec!["alex.chen@localhost".into()],
            cc: vec![],
            subject: "【合同预评审】【请于 [12月16日18点] 前回复】【云帆空港12台车项目】".into(),
            body: "请于12月16日18点前回复，若超期未收到将视为无异议。".into(),
            ts_ms: t0,
            attachments: vec!["云帆空港合同.docx".into()],
            unread: true,
            source_path: None,
        };
        let h1 = hub.clone();
        let o1 = owner.clone();
        let tz1 = tz.clone();
        let r1 =
            tokio::task::spawn_blocking(move || ingest_mail_records(&h1, &[incoming], &o1, &tz1))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(r1.created, 1);

        let pe_id = project_event_id("feishu:mail:m-blk-1");
        {
            let h = hub.clone();
            let pe_id_c = pe_id.clone();
            tokio::task::spawn_blocking(move || {
                h.write(move |c, _| {
                    c.execute(
                        "UPDATE project_events SET project_id = 'pj_alpha' WHERE id = ?1",
                        [&pe_id_c],
                    )?;
                    c.execute(
                        "UPDATE events SET project_id = 'pj_alpha' WHERE thread_ref = 'th-blk-1'",
                        [],
                    )?;
                    let cat: String = c.query_row(
                        "SELECT category FROM project_events WHERE id = ?1",
                        [&pe_id_c],
                        |r| r.get(0),
                    )?;
                    assert_eq!(cat, "blocker");
                    Ok(())
                })
            })
            .await
            .unwrap()
            .unwrap();
        }

        let reply = MailRecord {
            message_id: "m-blk-reply".into(),
            thread_id: "th-blk-1".into(),
            folder: "SENT".into(),
            from_name: "陈星".into(),
            from_addr: "alex.chen@localhost".into(),
            to: vec!["lin@localhost".into()],
            cc: vec![],
            subject: "Re: 【合同预评审】【请于 [12月16日18点] 前回复】【云帆空港12台车项目】"
                .into(),
            body: "已反馈软件与数据安全修改建议。".into(),
            ts_ms: t0 + 3_600_000,
            attachments: vec![],
            unread: false,
            source_path: None,
        };
        let h2 = hub.clone();
        let o2 = owner.clone();
        let tz2 = tz.clone();
        let r2 = tokio::task::spawn_blocking(move || ingest_mail_records(&h2, &[reply], &o2, &tz2))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r2.transitioned_watch, 1);

        {
            let h = hub.clone();
            let pe_id_c = pe_id.clone();
            tokio::task::spawn_blocking(move || {
                h.read(move |c| {
                    let cat: String = c.query_row(
                        "SELECT category FROM project_events WHERE id = ?1",
                        [&pe_id_c],
                        |r| r.get(0),
                    )?;
                    assert_eq!(cat, "external");

                    let reply_pe_id = project_event_id("feishu:mail:reply:m-blk-reply");
                    let reply_cat: String = c.query_row(
                        "SELECT category FROM project_events WHERE id = ?1",
                        [&reply_pe_id],
                        |r| r.get(0),
                    )?;
                    assert_eq!(reply_cat, "progress");

                    let proj_changes: i64 = c.query_row(
                        "SELECT COUNT(*) FROM change_log WHERE entity = 'project' AND ref = 'pj_alpha'",
                        [],
                        |r| r.get(0),
                    )?;
                    assert!(proj_changes >= 1);
                    Ok(())
                })
            })
            .await
            .unwrap()
            .unwrap();
        }

        let v2 = MailRecord {
            message_id: "m-blk-v2".into(),
            thread_id: "th-blk-1".into(),
            folder: "INBOX".into(),
            from_name: "林商务".into(),
            from_addr: "lin@localhost".into(),
            to: vec!["alex.chen@localhost".into()],
            cc: vec![],
            subject: "Re: 【合同预评审】【请于 [12月17日18点] 前回复】【云帆空港12台车项目】"
                .into(),
            body: "已更新第二版，请于12月17日18点前确认。".into(),
            ts_ms: t0 + 86_400_000,
            attachments: vec!["云帆空港合同v2.docx".into()],
            unread: true,
            source_path: None,
        };
        let h3 = hub.clone();
        let o3 = owner.clone();
        let tz3 = tz.clone();
        let r3 = tokio::task::spawn_blocking(move || ingest_mail_records(&h3, &[v2], &o3, &tz3))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r3.reopened, 1);

        {
            let h = hub.clone();
            let pe_id_c = pe_id.clone();
            tokio::task::spawn_blocking(move || {
                h.read(move |c| {
                    let cat: String = c.query_row(
                        "SELECT category FROM project_events WHERE id = ?1",
                        [&pe_id_c],
                        |r| r.get(0),
                    )?;
                    assert_eq!(cat, "blocker");
                    let done_by: Option<String> = c.query_row(
                        "SELECT done_by FROM events WHERE thread_ref = 'th-blk-1'",
                        [],
                        |r| r.get(0),
                    )?;
                    assert_eq!(done_by, None);
                    Ok(())
                })
            })
            .await
            .unwrap()
            .unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn heal_replied_mail_blockers_clears_legacy_stuck_rows() {
        let (_dir, hub) = hub_with_projects().await;
        let pe_id = project_event_id("feishu:mail:m-legacy-1");
        let meta = MailEventMeta {
            mail_id: "m-legacy-1".into(),
            subject: "【合同预评审】云帆项目".into(),
            from: "林商务".into(),
            is_contract_review: true,
            lifecycle_phase: "watching_convergence".into(),
            attachments: vec![],
            suggested_project: None,
            suggested_aliases: vec![],
            source_path: None,
            prep_lane: None,
            escalation_stage: 1,
            replied_at: Some(2_000),
            unassigned_event_id: Some(pe_id.clone()),
            thread_updates: vec![],
        };
        let meta_json = serde_json::to_string(&meta).unwrap();
        {
            let h = hub.clone();
            let pe_id_c = pe_id.clone();
            tokio::task::spawn_blocking(move || {
                h.write(move |c, now| {
                    c.execute(
                        "INSERT INTO project_events
                           (id, project_id, category, title, summary, source, occurred_at, created_at)
                         VALUES (?1, 'pj_alpha', 'blocker', '合同预评审', '超期未回视为无异议', 'feishu_mail', 1000, ?2)",
                        params![pe_id_c, now],
                    )?;
                    c.execute(
                        "INSERT INTO events
                           (source, ref, chat_ref, actor_ref, kind, level, summary, domain, project_id,
                            state, done_by, msg_ids_json, created_at, silent_consent, thread_ref, meta_json)
                         VALUES ('email', 'feishu:mail:thread:th-leg', 'mail:th-leg', '林商务', 'deadline', 'watch',
                                 'summary', 'work', 'pj_alpha', 'open', 'replied_watching', '[\"m-legacy-1\"]',
                                 1000, 1, 'th-leg', ?1)",
                        [meta_json],
                    )?;
                    assert!(has_stuck_replied_mail_blockers(c)?);
                    let healed = heal_replied_mail_blockers(c, now)?;
                    assert_eq!(healed, 1);
                    assert!(!has_stuck_replied_mail_blockers(c)?);
                    let cat: String = c.query_row(
                        "SELECT category FROM project_events WHERE id = ?1",
                        [&pe_id_c],
                        |r| r.get(0),
                    )?;
                    assert_eq!(cat, "external");
                    Ok(())
                })
            })
            .await
            .unwrap()
            .unwrap();
        }
    }
}
