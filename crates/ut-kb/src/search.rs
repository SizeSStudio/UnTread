//! Governed search and hierarchical reads over the native store.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use crate::curation::{lifecycle_sql, noise_sql};
use crate::model::{AccessScope, Lifecycle};
use crate::policy::{ScopeFilter, ScopePolicy, ScopeTable};
use crate::store::{ReadPool, StoreError, normalize_epoch_secs};
use rusqlite::types::Value as SqlValue;
use rusqlite::{OptionalExtension, params_from_iter};
use serde::{Deserialize, Serialize};

pub trait VectorReranker {
    fn rerank(&self, hits: &mut [SearchHit]) -> Result<(), SearchError>;
}

#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    #[error("store: {0}")]
    Store(#[from] StoreError),
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("invalid query")]
    InvalidQuery,
    #[error("KB source version changed, repeat search")]
    VersionChanged,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchHit {
    pub chunk_id: i64,
    pub artifact_id: String,
    pub title: String,
    pub kind: String,
    pub domain: String,
    pub heading: String,
    pub snippet: String,
    pub score: f64,
    pub est_tokens: i64,
    pub version: String,
    pub updated_at: String,
    pub lifecycle: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Completeness {
    pub status: String,
    pub returned: usize,
    pub token_budget: i64,
    pub used_tokens: i64,
    pub reasons: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchResult {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub completeness: Completeness,
}

pub fn cjk_tokens(input: &str) -> Vec<String> {
    let lower = input.to_lowercase();
    let mut out = Vec::new();
    let mut ascii = String::new();
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            ascii.push(ch);
        } else if !ascii.is_empty() {
            if ascii.len() >= 2 {
                out.push(std::mem::take(&mut ascii));
            } else {
                ascii.clear();
            }
        }
    }
    if !ascii.is_empty() && ascii.len() >= 2 {
        out.push(ascii);
    }
    let chars: Vec<char> = lower.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if (0x4e00..=0x9fff).contains(&(chars[i] as u32)) {
            let start = i;
            while i < chars.len() && (0x4e00..=0x9fff).contains(&(chars[i] as u32)) {
                i += 1;
            }
            if i - start == 1 {
                out.push(chars[start].to_string());
            } else {
                for j in start..i - 1 {
                    out.push(chars[j..j + 2].iter().collect());
                }
            }
        } else {
            i += 1;
        }
    }
    out.sort();
    out.dedup();

    out
}
pub fn estimate_tokens(text: &str) -> i64 {
    let cjk = text
        .chars()
        .filter(|c| (0x4e00..=0x9fff).contains(&(*c as u32)))
        .count();
    let ascii = text.chars().count().saturating_sub(cjk);
    (cjk * 72 + ascii * 28).div_ceil(100) as i64
}
fn match_expr(query: &str) -> String {
    cjk_tokens(query)
        .into_iter()
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

pub fn search(
    pool: &ReadPool,
    scope: AccessScope,
    query: &str,
    domain: Option<&str>,
    limit: u32,
    token_budget: i64,
) -> Result<SearchResult, SearchError> {
    search_with_policy(
        pool,
        scope,
        &ScopePolicy::default(),
        query,
        domain,
        limit,
        token_budget,
    )
}

pub fn search_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    query: &str,
    domain: Option<&str>,
    limit: u32,
    token_budget: i64,
) -> Result<SearchResult, SearchError> {
    search_with_policy_and_decay(
        pool,
        scope,
        policy,
        query,
        domain,
        None,
        limit,
        token_budget,
        None,
    )
}

/// Configurable two-stage search options for `ut_context_pack`:
/// Stage 1 filters out low-signal chat pleasantries/media placeholders and cuts candidates
/// below `min_raw_relevance` purely on raw lexical relevance; Stage 2 ranks survivors by
/// time-decay (`exp(-ln2 * age_days / half_life_days)`) and packs within `token_budget`.
#[derive(Debug, Clone)]
pub struct ContextSearchOptions<'a> {
    pub half_life_days: f64,
    pub min_raw_relevance: f64,
    pub noise_filter_enabled: bool,
    pub min_fact_body_chars: usize,
    pub extra_noise_patterns: &'a [String],
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextSearchStats {
    pub filtered_low_signal: usize,
    pub filtered_below_raw_threshold: usize,
    pub media_or_unparsed_omitted: usize,
    pub budget_truncated: bool,
}

const MEDIA_PLACEHOLDERS: &[&str] = &[
    "[video call]",
    "[image]",
    "[sticker]",
    "[file]",
    "[audio]",
    "[voice]",
    "[attachment]",
    "[media]",
    "[location]",
    "[red packet]",
    "[card]",
    "[图片]",
    "[视频]",
    "[文件]",
    "[语音]",
    "[表情]",
    "[动画表情]",
    "[视频通话]",
    "[语音通话]",
    "[附件]",
];

const CHAT_GENERIC_NOISE_PHRASES: &[&str] = &[
    "哈哈",
    "嘿嘿",
    "笑死了",
    "随便聊聊",
    "checking in",
    "just checking in",
    "nice one",
    "what a day",
    "haha",
    "lol",
    "😂",
    "😄",
    "😊",
];

/// Short coordination chatter; only noise when nothing else in the message carries a fact.
const CHAT_COORDINATION_PHRASES: &[&str] = &[
    "晚点", "稍等", "马上", "开会", "一个会", "进会", "通话", "拉个会", "拉会", "打个电话", "later",
    "busy", "in a meeting", "call you",
];

const CHAT_FACT_SIGNAL_PHRASES: &[&str] = &[
    "今天",
    "明天",
    "昨天",
    "下月",
    "下周",
    "本周",
    "月底",
    "上午",
    "下午",
    "晚上",
    "现场",
    "预算",
    "汇报",
    "交付",
    "决定",
    "确认",
    "截止",
    "上线",
    "发布",
    "完成",
    "验收",
    "提交",
    "评审",
    "合同",
    "方案",
    "进度",
    "延期",
    "阻塞",
    "风险",
    "问题",
    "需要",
    "安排",
    "approved",
    "budget",
    "deadline",
    "deliver",
    "decide",
    "status",
];

const CHAT_QUESTION_PHRASES: &[&str] = &[
    "什么",
    "怎么",
    "如何",
    "是否",
    "能否",
    "请问",
    "几点",
    "多久",
    "多少",
    "可否",
    "哪个",
    "哪里",
    "哪天",
    "吗",
];

const CHAT_REQUEST_PHRASES: &[&str] = &[
    "请查看",
    "请看",
    "请确认",
    "请回复",
    "看一下",
    "看下",
    "帮我",
    "麻烦",
    "需要你",
    "等你反馈",
    "反馈一下",
];

const CHAT_REACTION_TOKENS: &[&str] = &[
    "[致敬]",
    "[抱拳]",
    "[强]",
    "[玫瑰]",
    "[微笑]",
    "[偷笑]",
    "[愉快]",
    "[捂脸]",
    "[加油]",
    "[合十]",
    "[呲牙]",
    "[ok]",
    "[good]",
    "👍",
    "👌",
    "🙏",
    "🤝",
    "❤️",
    "😂",
    "😄",
    "😊",
];

const CHAT_ACK_TOKENS: &[&str] = &[
    "ok", "okay", "okk", "okkk", "okkkk", "got", "gotit", "thanks", "thx", "ty", "roger",
    "copy", "noted", "cool", "nice", "great", "good", "yes", "yep", "yeah", "nope", "no",
    "好的", "好滴", "好哒", "好的呢", "好嘞", "好", "哦", "哦哦", "哦哦哦", "嗯", "嗯嗯",
    "嗯嗯嗯", "行", "行的", "可以", "没问题", "完美", "收到", "收到啦", "收到了", "明白",
    "明白了", "了解", "知道了", "谢谢", "谢谢你", "谢谢你了", "谢谢啦", "感谢", "感谢你", "多谢",
    "多谢你", "辛苦了", "没", "没有", "对", "对的", "是的", "是", "早", "早安", "晚安", "拜拜",
    "不客气", "客气了",
];

fn is_chat_kind(kind: &str) -> bool {
    matches!(
        kind,
        "feishu_chat" | "feishu_dm" | "wechat_dm" | "wechat_group"
    )
}

fn is_chat_header_line(line: &str) -> bool {
    let l = line.trim_start();
    [
        "Chat:",
        "Type:",
        "Sender:",
        "Message-ID:",
        "Time:",
        "Thread:",
        "Reply-To:",
    ]
    .iter()
    .any(|p| l.starts_with(p))
}

/// Strips `Chat:/Type:/Sender:/Message-ID:/Time:` metadata headers from chat records to expose
/// the actual message body.
pub fn strip_chat_metadata_header(raw: &str) -> &str {
    let trimmed = raw.trim_start_matches('\u{feff}');
    chat_header_parts(trimmed)
        .map(|(_, body)| body)
        .unwrap_or_else(|| trimmed.trim())
}

fn format_context_snippet(kind: &str, raw: &str, query: &str, max_chars: usize) -> String {
    if is_chat_kind(kind) {
        let trimmed = raw.trim_start_matches('\u{feff}');
        if let Some(((sender, time), body)) = chat_header_parts_with_labels(trimmed) {
            if body.is_empty() {
                return String::new();
            }
            let prefix = match (time.as_deref(), sender.as_deref()) {
                (Some(time), Some(sender)) => format!("[{time}] {sender}: "),
                (None, Some(sender)) => format!("{sender}: "),
                _ => String::new(),
            };
            return extract_query_snippet(&format!("{prefix}{body}"), query, max_chars);
        }
    }
    extract_query_snippet(raw, query, max_chars)
}

fn chat_header_parts(raw: &str) -> Option<((), &str)> {
    chat_header_parts_with_labels(raw).map(|(_, body)| ((), body))
}

type ChatHeaderLabels = (Option<String>, Option<String>);

fn chat_header_parts_with_labels(raw: &str) -> Option<(ChatHeaderLabels, &str)> {
    let mut consumed = 0usize;
    let mut header_count = 0usize;
    let mut sender = None;
    let mut time = None;
    let mut body_start = None;

    for segment in raw.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        if line.trim().is_empty() {
            if header_count >= 2 {
                body_start = Some(consumed + segment.len());
                break;
            }
            consumed += segment.len();
            continue;
        }
        if is_chat_header_line(line) {
            let trimmed_line = line.trim_start();
            if let Some(rest) = trimmed_line.strip_prefix("Sender:") {
                let clean = rest.trim();
                sender = Some(
                    clean
                        .split_once(" (")
                        .map(|(name, _)| name.trim().to_owned())
                        .unwrap_or_else(|| clean.to_owned()),
                );
            } else if let Some(rest) = trimmed_line.strip_prefix("Time:") {
                let clean = rest.trim();
                if !clean.is_empty() {
                    time = Some(clean.to_owned());
                }
            }
            header_count += 1;
            consumed += segment.len();
        } else {
            if header_count < 2 {
                return None;
            }
            body_start = Some(consumed);
            break;
        }
    }

    let body_start = body_start.unwrap_or({
        if header_count >= 2 {
            consumed
        } else {
            raw.len()
        }
    });
    if header_count < 2 {
        return None;
    }
    Some(((sender, time), raw[body_start..].trim()))
}

fn is_cjk_or_ascii_punct(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c,
            '，' | '。'
                | '！'
                | '？'
                | '、'
                | '；'
                | '：'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '…'
                | '—'
                | '～'
                | '·'
                | '　'
        )
}

fn effective_body_chars(body: &str) -> usize {
    body.chars()
        .filter(|c| !c.is_whitespace() && !is_cjk_or_ascii_punct(*c))
        .count()
}

pub fn contains_media_placeholder(text: &str) -> bool {
    let low = text.to_lowercase();
    MEDIA_PLACEHOLDERS.iter().any(|p| low.contains(p))
}

fn is_pure_media_placeholder(body: &str) -> bool {
    let mut low = body.trim().to_lowercase();
    if low.is_empty() {
        return false;
    }
    let mut matched_any = false;
    for p in MEDIA_PLACEHOLDERS {
        if low.contains(p) {
            matched_any = true;
            low = low.replace(p, " ");
        }
    }
    if !matched_any {
        return false;
    }
    let compact_local_media = [
        "[图片] local_id=",
        "[语音] local_id=",
        "[视频] local_id=",
        "[表情] local_id=",
    ]
    .iter()
    .any(|prefix| body.trim().to_lowercase().starts_with(prefix))
        && body.split_whitespace().count() <= 2;
    if compact_local_media {
        return true;
    }
    // Strip leading @mentions (e.g., "@alice [Image]") before checking leftover text.
    let leftover: String = low
        .split_whitespace()
        .filter(|tok| !tok.starts_with('@'))
        .collect();
    effective_body_chars(&leftover) == 0
}

fn matches_extra_noise(lower_body: &str, extra_patterns: &[String]) -> bool {
    extra_patterns.iter().any(|p| {
        let pat = p.trim().to_lowercase();
        !pat.is_empty() && lower_body.contains(&pat)
    })
}

fn query_token_coverage(tokens: &[String], text: &str) -> f64 {
    if tokens.is_empty() {
        return 1.0;
    }
    let low = text.to_lowercase();
    let matched = tokens.iter().filter(|t| low.contains(t.as_str())).count();
    matched as f64 / tokens.len() as f64
}

fn contains_phrase_outside_negation(text: &str, phrase: &str) -> bool {
    let mut offset = 0usize;
    while let Some(relative) = text[offset..].find(phrase) {
        let start = offset + relative;
        let before = &text[..start];
        if !before.ends_with('没') && !before.ends_with("没有") {
            return true;
        }
        offset = start + phrase.len();
    }
    false
}

pub(crate) fn contains_fact_signal(body: &str) -> bool {
    let signal_body = strip_xml_tags(body);
    signal_body.chars().any(|c| c.is_ascii_digit() || c.is_numeric())
        || CHAT_FACT_SIGNAL_PHRASES.iter().any(|phrase| {
            if phrase.is_ascii() {
                contains_ascii_token(&signal_body.to_lowercase(), phrase)
            } else {
                contains_phrase_outside_negation(&signal_body, phrase)
            }
        })
}

pub(crate) fn has_direct_question_signal(body: &str) -> bool {
    let signal_body = strip_xml_tags(body);
    signal_body.contains('?')
        || signal_body.contains('？')
        || CHAT_QUESTION_PHRASES
            .iter()
            .any(|phrase| contains_phrase_outside_negation(&signal_body, phrase))
}

pub(crate) fn has_reply_request_signal(body: &str) -> bool {
    let signal_body = strip_xml_tags(body);
    has_direct_question_signal(&signal_body)
        || CHAT_REQUEST_PHRASES
            .iter()
            .any(|phrase| contains_phrase_outside_negation(&signal_body, phrase))
}

fn strip_xml_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        // A bare "<" is a comparison ("<5 天"), not a tag; dropping what follows would lose facts.
        let is_tag = tail.starts_with(|c: char| c.is_ascii_alphabetic() || c == '/');
        match tail.find('>').filter(|_| is_tag) {
            Some(end) => rest = &tail[end + 1..],
            None => {
                out.push('<');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

fn strip_chat_mentions(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut idx = 0usize;
    while idx < chars.len() {
        if matches!(chars[idx], '@' | '＠')
            && !is_ascii_email_at(&chars, idx)
            && idx + 1 < chars.len()
        {
            out.push(' ');
            idx += 1;
            if chars[idx].is_ascii_alphanumeric() {
                while idx < chars.len()
                    && (chars[idx].is_ascii_alphanumeric() || matches!(chars[idx], '_' | '-' | '.'))
                {
                    idx += 1;
                }
            } else if is_cjk_char(chars[idx]) {
                let mut consumed = 0usize;
                while idx < chars.len() && is_cjk_char(chars[idx]) && consumed < 2 {
                    idx += 1;
                    consumed += 1;
                }
            } else {
                while idx < chars.len()
                    && !chars[idx].is_whitespace()
                    && !chars[idx].is_ascii_punctuation()
                    && !matches!(chars[idx], '，' | '。' | '！' | '？' | '：' | '；' | '、')
                {
                    idx += 1;
                }
            }
            continue;
        }
        out.push(chars[idx]);
        idx += 1;
    }
    out
}

fn is_cjk_char(ch: char) -> bool {
    (0x4e00..=0x9fff).contains(&(ch as u32))
}

fn is_ascii_email_at(chars: &[char], at: usize) -> bool {
    if at == 0 || at + 1 >= chars.len() || !chars[at - 1].is_ascii_alphanumeric() {
        return false;
    }
    let mut right = at + 1;
    while right < chars.len() {
        let ch = chars[right];
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | '+' | '%')) {
            break;
        }
        right += 1;
    }
    right > at + 1
}

pub(crate) fn has_explicit_non_broadcast_mention(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    chars.iter().enumerate().any(|(idx, ch)| {
        if !matches!(ch, '@' | '＠') || is_ascii_email_at(&chars, idx) || idx + 1 >= chars.len() {
            return false;
        }
        let mut end = idx + 1;
        while end < chars.len()
            && !chars[end].is_whitespace()
            && !chars[end].is_ascii_punctuation()
            && !matches!(chars[end], '，' | '。' | '！' | '？' | '：' | '；' | '、')
        {
            end += 1;
        }
        let name: String = chars[idx + 1..end].iter().collect();
        // Chinese text often follows the broadcast handle without a space.
        let low = name.to_lowercase();
        let broadcast = ["所有人", "全体成员"].iter().any(|h| low.starts_with(h))
            || ["all", "everyone"].iter().any(|h| {
                low.strip_prefix(h)
                    .is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphanumeric()))
            });
        !broadcast
    })
}

fn strip_reaction_tokens(text: &str) -> String {
    CHAT_REACTION_TOKENS
        .iter()
        .fold(text.to_owned(), |body, token| body.replace(token, " "))
}

fn normalized_chat_signal_body(body: &str) -> String {
    let without_xml = strip_xml_tags(body);
    let without_mentions = strip_chat_mentions(&without_xml);
    let without_reactions = strip_reaction_tokens(&without_mentions);
    without_reactions
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_generic_chat_noise(body: &str, max_residual_chars: usize) -> bool {
    let low = body.to_lowercase();
    let tokens: Vec<&str> = low
        .split(|c: char| {
            c.is_whitespace()
                || c.is_ascii_punctuation()
                || matches!(c, '，' | '。' | '！' | '？' | '～' | '、' | '；' | '：' | '…')
        })
        .filter(|token| !token.is_empty())
        .collect();
    if !tokens.is_empty()
        && tokens
            .iter()
            .all(|token| CHAT_GENERIC_NOISE_PHRASES.contains(token) || CHAT_ACK_TOKENS.contains(token))
    {
        return true;
    }
    let residual = CHAT_GENERIC_NOISE_PHRASES
        .iter()
        // Single characters and ASCII acks also occur inside ordinary words ("对接", "node").
        .chain(
            CHAT_ACK_TOKENS
                .iter()
                .filter(|t| !t.is_ascii() && t.chars().count() >= 2),
        )
        .fold(low, |body, phrase| body.replace(phrase, " "));
    effective_body_chars(&residual) <= max_residual_chars
        && effective_body_chars(body) > effective_body_chars(&residual)
}

pub(crate) fn is_xml_share_without_request(body: &str) -> bool {
    let mut saw_share_tag = false;
    let mut residual = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find('<') {
        residual.push_str(&rest[..start]);
        let Some(end_relative) = rest[start..].find('>') else {
            return false;
        };
        let end = start + end_relative;
        let tag = rest[start + 1..end].trim_start_matches('/').trim();
        let name = tag
            .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .next()
            .unwrap_or_default();
        if !matches!(name, "calendar_share" | "file" | "image" | "sticker" | "media") {
            return false;
        }
        saw_share_tag = true;
        rest = &rest[end + 1..];
    }
    residual.push_str(rest);
    saw_share_tag && !has_reply_request_signal(&residual)
}

pub(crate) fn is_xml_calendar_share_without_request(body: &str) -> bool {
    is_xml_share_without_request(body) && body.contains("<calendar_share")
}

pub(crate) fn is_low_signal_chat_body(
    body: &str,
    query_tokens: &[String],
    min_fact_body_chars: usize,
) -> bool {
    if body.trim().is_empty() || is_xml_share_without_request(body) || is_pure_media_placeholder(body) {
        return true;
    }
    let signal_body = normalized_chat_signal_body(body);
    // Only mentions, reactions or tags were left.
    if signal_body.is_empty() {
        return true;
    }
    if contains_fact_signal(&signal_body)
        || has_reply_request_signal(&signal_body)
        || (!query_tokens.is_empty() && query_token_coverage(query_tokens, &signal_body) > 0.0)
    {
        return false;
    }
    let low = signal_body.to_lowercase();
    let coordination = CHAT_COORDINATION_PHRASES.iter().any(|phrase| {
        if phrase.is_ascii() {
            contains_ascii_token(&low, phrase)
        } else {
            low.contains(phrase)
        }
    });
    is_generic_chat_noise(&signal_body, min_fact_body_chars)
        || (coordination && effective_body_chars(&signal_body) <= min_fact_body_chars)
        // Length alone only rules out fragments: "对接人换成李工" is short and still a fact. Longer
        // off-topic chatter is demoted by body relevance instead of dropped.
        || effective_body_chars(&signal_body) <= min_fact_body_chars.min(4)
}

fn contains_ascii_token(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let nlen = needle.len();
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(needle) {
        let idx = start + rel;
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let end = idx + nlen;
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Two-stage context-pack search:
/// 1) Stage 1: Hard low-signal noise/placeholder filter + raw lexical relevance gate
///    (`min_raw_relevance`, strictly independent of age).
/// 2) Stage 2: Exponential time-decay ranking (`half_life_days`) + token budget packing.
#[allow(clippy::too_many_arguments)]
pub fn search_for_context_pack(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    query: &str,
    domain: Option<&str>,
    entity_id: Option<&str>,
    limit: u32,
    token_budget: i64,
    opts: &ContextSearchOptions<'_>,
) -> Result<(SearchResult, ContextSearchStats), SearchError> {
    let expr = match_expr(query);
    if expr.is_empty() {
        return Ok((
            SearchResult {
                query: query.into(),
                hits: vec![],
                completeness: Completeness {
                    status: "empty query".into(),
                    returned: 0,
                    token_budget,
                    used_tokens: 0,
                    reasons: vec!["empty_query".into()],
                },
            },
            ContextSearchStats::default(),
        ));
    }
    let conn = pool.connection()?;
    let art_f = artifact_filter_with_policy(policy, scope, "a");
    let cap = i64::from(limit.clamp(1, 50));
    let fetch_cap = (cap * 10).min(240);

    struct RawHit {
        chunk_id: i64,
        artifact_id: String,
        title: String,
        kind: String,
        domain: String,
        heading: String,
        text: String,
        est: i64,
        bm25_abs: f64,
        version: String,
        mtime_raw: i64,
    }

    let run_query = |fts_prelimit: Option<i64>| -> Result<Vec<RawHit>, SearchError> {
        let mut sql = if fts_prelimit.is_some() {
            format!(
                "WITH fts_top AS MATERIALIZED (
                    SELECT rowid, bm25(chunks_fts) AS rank
                    FROM chunks_fts
                    WHERE chunks_fts MATCH ?
                    ORDER BY rank
                    LIMIT ?
                 )
                 SELECT c.id,c.artifact_id,a.title,a.kind,a.domain,c.heading,c.raw_text,c.est_tokens,fts_top.rank,{},a.mtime
                 FROM fts_top
                 JOIN chunks c ON c.id=fts_top.rowid
                 JOIN artifacts a ON a.id=c.artifact_id
                 WHERE {}",
                version_sql("a"),
                art_f.sql
            )
        } else {
            format!(
                "SELECT c.id,c.artifact_id,a.title,a.kind,a.domain,c.heading,c.raw_text,c.est_tokens,bm25(chunks_fts),{},a.mtime
                 FROM chunks_fts JOIN chunks c ON c.id=chunks_fts.rowid JOIN artifacts a ON a.id=c.artifact_id
                 WHERE chunks_fts MATCH ? AND {}",
                version_sql("a"),
                art_f.sql
            )
        };
        let mut sql_params: Vec<SqlValue> = Vec::with_capacity(art_f.params.len() + 5);
        sql_params.push(SqlValue::Text(expr.clone()));
        if let Some(pre) = fts_prelimit {
            sql_params.push(SqlValue::Integer(pre));
        }
        sql_params.extend(art_f.params.clone());
        if let Some(d) = domain {
            sql.push_str(" AND a.domain=?");
            sql_params.push(SqlValue::Text(d.to_owned()));
        }
        if let Some(eid) = entity_id {
            sql.push_str(" AND a.entity_id=?");
            sql_params.push(SqlValue::Text(eid.to_owned()));
        }
        if fts_prelimit.is_some() {
            sql.push_str(" ORDER BY fts_top.rank,c.id LIMIT ?");
        } else {
            sql.push_str(" ORDER BY bm25(chunks_fts),c.id LIMIT ?");
        }
        sql_params.push(SqlValue::Integer(fetch_cap));

        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(sql_params))?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let text: String = r.get(6)?;
            let est = r.get::<_, i64>(7)?;
            let est = if est > 0 {
                est
            } else {
                estimate_tokens(&text).max(1)
            };
            out.push(RawHit {
                chunk_id: r.get(0)?,
                artifact_id: r.get(1)?,
                title: r.get(2)?,
                kind: r.get(3)?,
                domain: r.get(4)?,
                heading: r.get(5)?,
                text,
                est,
                bm25_abs: r.get::<_, f64>(8)?.abs(),
                version: r.get(9)?,
                mtime_raw: r.get::<_, i64>(10)?,
            });
        }
        Ok(out)
    };

    let fast = run_query(Some(320))?;
    let candidates = if fast.len() < cap as usize {
        run_query(None)?
    } else {
        fast
    };

    let mut stats = ContextSearchStats::default();
    let max_bm25 = candidates
        .iter()
        .map(|c| c.bm25_abs)
        .fold(0.0_f64, f64::max)
        .max(1e-6);
    let q_tokens = cjk_tokens(query);
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // Stage 1: Raw lexical relevance cutoff + low-signal noise/placeholder gate (NO time boost).
    let mut survivors: Vec<(RawHit, f64)> = Vec::with_capacity(candidates.len());
    for c in candidates {
        let chat_like = is_chat_kind(&c.kind)
            || (c.text.trim_start().starts_with("Chat:") && c.text.contains("\n\n"));
        let body = if chat_like {
            strip_chat_metadata_header(&c.text)
        } else {
            c.text.trim()
        };
        let has_media = contains_media_placeholder(body);

        if opts.noise_filter_enabled {
            if is_pure_media_placeholder(body) {
                stats.filtered_low_signal += 1;
                stats.media_or_unparsed_omitted += 1;
                continue;
            }
            let low_signal_chat = chat_like
                && opts.min_fact_body_chars > 0
                && is_low_signal_chat_body(body, &q_tokens, opts.min_fact_body_chars);
            let low_signal_pattern = opts.min_fact_body_chars > 0
                && effective_body_chars(body) <= opts.min_fact_body_chars
                && matches_extra_noise(&body.to_lowercase(), opts.extra_noise_patterns);
            if low_signal_chat || low_signal_pattern {
                stats.filtered_low_signal += 1;
                if has_media {
                    stats.media_or_unparsed_omitted += 1;
                }
                continue;
            }
        }

        let bm25_norm = (c.bm25_abs / max_bm25).clamp(0.0, 1.0);
        let token_cov = if chat_like {
            query_token_coverage(&q_tokens, body)
        } else {
            query_token_coverage(&q_tokens, &format!("{} {}", c.title, body))
        };
        let raw_relevance = bm25_norm * (0.4 + 0.6 * token_cov);
        if opts.min_raw_relevance > 0.0 && raw_relevance < opts.min_raw_relevance {
            stats.filtered_below_raw_threshold += 1;
            continue;
        }

        if has_media {
            stats.media_or_unparsed_omitted += 1;
        }

        // Stage 2: Time-decay ranking strictly on Stage-1 survivors.
        let mtime_secs = normalize_epoch_secs(c.mtime_raw);
        let age_days = if mtime_secs > 0 && now_secs > mtime_secs {
            (now_secs - mtime_secs) as f64 / 86_400.0
        } else {
            0.0
        };
        let decay = 0.5_f64.powf(age_days / opts.half_life_days.max(1.0));
        survivors.push((c, raw_relevance * decay));
    }

    survivors.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.chunk_id.cmp(&b.0.chunk_id))
    });

    let mut reasons = Vec::new();
    let mut hits = Vec::new();
    let mut used_tokens = 0i64;
    for (c, score) in survivors {
        if hits.len() as i64 >= cap {
            reasons.push("limit".to_owned());
            break;
        }
        let snippet = format_context_snippet(&c.kind, &c.text, query, 240);
        let snippet_est = estimate_tokens(&snippet).max(1).min(c.est);
        if token_budget > 0 && snippet_est > token_budget - used_tokens {
            stats.budget_truncated = true;
            if !reasons.iter().any(|r| r == "token_budget") {
                reasons.push("token_budget".into());
            }
            continue;
        }
        used_tokens = used_tokens.saturating_add(snippet_est);
        hits.push(SearchHit {
            chunk_id: c.chunk_id,
            artifact_id: c.artifact_id,
            title: c.title,
            kind: c.kind,
            domain: c.domain,
            heading: c.heading,
            snippet,
            score,
            est_tokens: snippet_est,
            version: c.version,
            updated_at: c.mtime_raw.to_string(),
            lifecycle: "canonical".into(),
        });
    }
    if hits.is_empty() && reasons.is_empty() {
        reasons.push("no_match".into());
    }
    let partial = reasons.iter().any(|r| r != "no_match");
    let n = hits.len();
    Ok((
        SearchResult {
            query: query.into(),
            hits,
            completeness: Completeness {
                status: if partial { "partial" } else { "complete" }.into(),
                returned: n,
                token_budget,
                used_tokens,
                reasons,
            },
        },
        stats,
    ))
}

#[allow(clippy::too_many_arguments)]
pub fn search_with_policy_and_decay(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    query: &str,
    domain: Option<&str>,
    entity_id: Option<&str>,
    limit: u32,
    token_budget: i64,
    half_life_days: Option<f64>,
) -> Result<SearchResult, SearchError> {
    let expr = match_expr(query);
    if expr.is_empty() {
        return Ok(SearchResult {
            query: query.into(),
            hits: vec![],
            completeness: Completeness {
                status: "empty query".into(),
                returned: 0,
                token_budget,
                used_tokens: 0,
                reasons: vec!["empty_query".into()],
            },
        });
    }
    let conn = pool.connection()?;
    let art_f = artifact_filter_with_policy(policy, scope, "a");
    let cap = i64::from(limit.clamp(1, 50));
    let fetch_cap = if half_life_days.is_some() {
        (cap * 4).min(120)
    } else {
        cap + 1
    };

    struct RawHit {
        chunk_id: i64,
        artifact_id: String,
        title: String,
        kind: String,
        domain: String,
        heading: String,
        text: String,
        est: i64,
        bm25_abs: f64,
        version: String,
        mtime_raw: i64,
    }

    let run_query = |fts_prelimit: Option<i64>| -> Result<Vec<RawHit>, SearchError> {
        let mut sql = if fts_prelimit.is_some() {
            format!(
                "WITH fts_top AS MATERIALIZED (
                    SELECT rowid, bm25(chunks_fts) AS rank
                    FROM chunks_fts
                    WHERE chunks_fts MATCH ?
                    ORDER BY rank
                    LIMIT ?
                 )
                 SELECT c.id,c.artifact_id,a.title,a.kind,a.domain,c.heading,c.raw_text,c.est_tokens,fts_top.rank,{},a.mtime
                 FROM fts_top
                 JOIN chunks c ON c.id=fts_top.rowid
                 JOIN artifacts a ON a.id=c.artifact_id
                 WHERE {}",
                version_sql("a"),
                art_f.sql
            )
        } else {
            format!(
                "SELECT c.id,c.artifact_id,a.title,a.kind,a.domain,c.heading,c.raw_text,c.est_tokens,bm25(chunks_fts),{},a.mtime
                 FROM chunks_fts JOIN chunks c ON c.id=chunks_fts.rowid JOIN artifacts a ON a.id=c.artifact_id
                 WHERE chunks_fts MATCH ? AND {}",
                version_sql("a"),
                art_f.sql
            )
        };
        let mut sql_params: Vec<SqlValue> = Vec::with_capacity(art_f.params.len() + 5);
        sql_params.push(SqlValue::Text(expr.clone()));
        if let Some(pre) = fts_prelimit {
            sql_params.push(SqlValue::Integer(pre));
        }
        sql_params.extend(art_f.params.clone());
        if let Some(d) = domain {
            sql.push_str(" AND a.domain=?");
            sql_params.push(SqlValue::Text(d.to_owned()));
        }
        if let Some(eid) = entity_id {
            sql.push_str(" AND a.entity_id=?");
            sql_params.push(SqlValue::Text(eid.to_owned()));
        }
        if fts_prelimit.is_some() {
            sql.push_str(" ORDER BY fts_top.rank,c.id LIMIT ?");
        } else {
            sql.push_str(" ORDER BY bm25(chunks_fts),c.id LIMIT ?");
        }
        sql_params.push(SqlValue::Integer(fetch_cap));

        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(sql_params))?;
        let mut out = Vec::new();
        while let Some(r) = rows.next()? {
            let text: String = r.get(6)?;
            let est = r.get::<_, i64>(7)?;
            let est = if est > 0 {
                est
            } else {
                estimate_tokens(&text).max(1)
            };
            out.push(RawHit {
                chunk_id: r.get(0)?,
                artifact_id: r.get(1)?,
                title: r.get(2)?,
                kind: r.get(3)?,
                domain: r.get(4)?,
                heading: r.get(5)?,
                text,
                est,
                bm25_abs: r.get::<_, f64>(8)?.abs(),
                version: r.get(9)?,
                mtime_raw: r.get::<_, i64>(10)?,
            });
        }
        Ok(out)
    };

    // Fast two-stage FTS5 pre-limit for decay/context-pack queries; lossless fallback if sparse.
    let candidates = if half_life_days.is_some() {
        let fast = run_query(Some(240))?;
        if fast.len() < cap as usize {
            run_query(None)?
        } else {
            fast
        }
    } else {
        run_query(None)?
    };

    let mut reasons = Vec::new();
    let ordered: Vec<(RawHit, f64)> = if let Some(hl) = half_life_days {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let max_bm25 = candidates
            .iter()
            .map(|c| c.bm25_abs)
            .fold(0.0_f64, f64::max)
            .max(1e-6);
        let mut scored: Vec<(RawHit, f64)> = candidates
            .into_iter()
            .map(|c| {
                let norm = c.bm25_abs / max_bm25;
                let mtime_secs = normalize_epoch_secs(c.mtime_raw);
                let age_days = if mtime_secs > 0 && now_secs > mtime_secs {
                    (now_secs - mtime_secs) as f64 / 86_400.0
                } else {
                    0.0
                };
                let decay = 0.5_f64.powf(age_days / hl.max(1.0));
                (c, norm * decay)
            })
            .collect();
        scored.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.chunk_id.cmp(&b.0.chunk_id))
        });
        scored
    } else {
        candidates
            .into_iter()
            .map(|c| {
                let s = c.bm25_abs;
                (c, s)
            })
            .collect()
    };

    let mut hits = Vec::new();
    let mut used_tokens = 0i64;
    for (examined, (c, score)) in ordered.into_iter().enumerate() {
        if examined as i64 == cap {
            reasons.push("limit".to_owned());
            break;
        }
        if token_budget > 0 && c.est > token_budget - used_tokens {
            if !reasons.iter().any(|r| r == "token_budget") {
                reasons.push("token_budget".into());
            }
            continue;
        }
        used_tokens = used_tokens.saturating_add(c.est);
        let snippet = format_context_snippet(&c.kind, &c.text, query, 280);
        hits.push(SearchHit {
            chunk_id: c.chunk_id,
            artifact_id: c.artifact_id,
            title: c.title,
            kind: c.kind,
            domain: c.domain,
            heading: c.heading,
            snippet,
            score,
            est_tokens: c.est,
            version: c.version,
            updated_at: c.mtime_raw.to_string(),
            lifecycle: "canonical".into(),
        });
    }
    if hits.is_empty() && reasons.is_empty() {
        reasons.push("no_match".into());
    }
    let partial = reasons.iter().any(|r| r != "no_match");
    let n = hits.len();
    Ok(SearchResult {
        query: query.into(),
        hits,
        completeness: Completeness {
            status: if partial { "partial" } else { "complete" }.into(),
            returned: n,
            token_budget,
            used_tokens,
            reasons,
        },
    })
}

/// Extracts a query-centered snippet of at most `max_chars` characters.
/// When the best matching tokens appear beyond the leading `max_chars` window (for example in the
/// second half of a 500-char chunk), the snippet centers around the highest-coverage match window
/// with a small leading context so downstream callers (including 240-char context-pack truncation)
/// retain the matched terms. Falls back to the leading `max_chars` characters when matches already
/// sit in the head or when no query tokens match.
fn extract_query_snippet(text: &str, query: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_owned();
    }

    let tokens = extract_snippet_tokens(query);
    if tokens.is_empty() {
        return chars.into_iter().take(max_chars).collect();
    }

    let lowered_chars: Vec<char> = text.to_lowercase().chars().collect();
    // Map each token to all matching char offsets in `lowered_chars`.
    // Keep only tokens whose char lengths match cleanly with `chars` (same length in almost all
    // cases; guard against exotic Unicode case-expansion).
    if lowered_chars.len() != chars.len() {
        return chars.into_iter().take(max_chars).collect();
    }

    let mut hits: Vec<(usize, usize)> = Vec::new(); // (char_pos, token_idx)
    for (tidx, tok) in tokens.iter().enumerate() {
        let tchars: Vec<char> = tok.chars().collect();
        if tchars.is_empty() || tchars.len() > lowered_chars.len() {
            continue;
        }
        let mut i = 0usize;
        while i + tchars.len() <= lowered_chars.len() {
            if lowered_chars[i..i + tchars.len()] == tchars[..] {
                hits.push((i, tidx));
                i += tchars.len();
            } else {
                i += 1;
            }
        }
    }

    if hits.is_empty() {
        return chars.into_iter().take(max_chars).collect();
    }
    hits.sort_unstable();

    // Target effective span <= 200 chars so downstream 240-char truncation keeps all matched terms.
    let eff_span = max_chars.min(200);
    let mut best_start_pos = 0usize;
    let mut seen_tok = vec![false; tokens.len()];

    // Evaluate leading window first so we never needlessly shift when the head already covers best.
    let mut head_distinct = 0usize;
    for &(pos, tidx) in &hits {
        if pos < eff_span && !seen_tok[tidx] {
            seen_tok[tidx] = true;
            head_distinct += 1;
        }
    }
    let mut best_distinct = head_distinct;

    // Sliding window over hit positions to find maximum distinct-token coverage.
    for left in 0..hits.len() {
        let start_pos = hits[left].0;
        let end_limit = start_pos.saturating_add(eff_span);
        seen_tok.fill(false);
        let mut distinct = 0usize;
        for &(pos, tidx) in &hits[left..] {
            if pos >= end_limit {
                break;
            }
            if !seen_tok[tidx] {
                seen_tok[tidx] = true;
                distinct += 1;
            }
        }
        if distinct > best_distinct {
            best_distinct = distinct;
            best_start_pos = start_pos;
        }
    }

    if best_start_pos == 0 {
        return chars.into_iter().take(max_chars).collect();
    }

    // Back up slightly to a nearby newline or whitespace boundary (up to 36 chars) for readability.
    let desired_start = best_start_pos.saturating_sub(32);
    let mut win_start = desired_start;
    if desired_start > 0 {
        let search_lo = desired_start.saturating_sub(24);
        if let Some(nl_offset) = (search_lo..best_start_pos)
            .rev()
            .find(|&idx| chars[idx] == '\n')
        {
            win_start = nl_offset + 1;
        }
    }
    let max_start = chars.len().saturating_sub(max_chars);
    if win_start > max_start {
        win_start = max_start;
    }

    let has_prefix = win_start > 0;
    let body_cap = if has_prefix {
        max_chars.saturating_sub(1)
    } else {
        max_chars
    };
    let win_end = (win_start + body_cap).min(chars.len());
    let mut out = String::with_capacity(max_chars);
    if has_prefix {
        out.push('…');
    }
    for &ch in &chars[win_start..win_end] {
        out.push(ch);
    }
    out
}

fn extract_snippet_tokens(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut ascii_buf = String::new();
    let mut cjk_buf: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>| {
        if buf.len() >= 2 {
            let low = buf.to_lowercase();
            if !out.contains(&low) {
                out.push(low);
            }
        }
        buf.clear();
    };
    let flush_cjk = |buf: &mut Vec<char>, out: &mut Vec<String>| {
        if buf.len() >= 2 {
            let full: String = buf.iter().collect();
            if !out.contains(&full) {
                out.push(full);
            }
            // Also include 2-char CJK chunks for partial phrase matching (e.g. long CJK runs).
            if buf.len() >= 4 {
                for pair in buf.windows(2).take(6) {
                    let s: String = pair.iter().collect();
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
        }
        buf.clear();
    };

    for ch in query.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            flush_cjk(&mut cjk_buf, &mut out);
            ascii_buf.push(ch);
        } else if ('\u{4E00}'..='\u{9FFF}').contains(&ch) {
            flush_ascii(&mut ascii_buf, &mut out);
            cjk_buf.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut out);
            flush_cjk(&mut cjk_buf, &mut out);
        }
    }
    flush_ascii(&mut ascii_buf, &mut out);
    flush_cjk(&mut cjk_buf, &mut out);
    out.truncate(16);
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BrowseItem {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub lifecycle: String,
    pub mtime: i64,
    pub superseded_by: Option<String>,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Overview {
    pub entities: u64,
    pub artifacts: u64,
    pub chunks: u64,
    pub events: u64,
    pub claims: u64,
}

pub fn overview(pool: &ReadPool, scope: AccessScope) -> Result<Overview, SearchError> {
    overview_with_policy(pool, scope, &ScopePolicy::default())
}

#[derive(Debug, Clone)]
struct OverrideDecision {
    lifecycle: String,
    pin_canonical: i64,
    updated_at: String,
    target_key: String,
}

impl OverrideDecision {
    fn ranks_above(&self, other: &Self) -> bool {
        (
            self.updated_at.as_str(),
            self.pin_canonical,
            Reverse(self.target_key.as_str()),
        ) > (
            other.updated_at.as_str(),
            other.pin_canonical,
            Reverse(other.target_key.as_str()),
        )
    }
}

struct OverrideSnapshot {
    noise_keys: HashSet<String>,
    lifecycle_by_key: HashMap<String, OverrideDecision>,
    family_winner: HashMap<String, String>,
}

impl OverrideSnapshot {
    fn load(conn: &rusqlite::Connection) -> Result<Self, SearchError> {
        let mut noise_keys = HashSet::new();
        let mut lifecycle_by_key = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT target_key, verdict, override_lifecycle, pin_canonical, updated_at
                 FROM human_overrides",
            )?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let target_key: String = r.get(0)?;
                let verdict: String = r.get(1)?;
                let override_lifecycle: Option<String> = r.get(2)?;
                let pin_canonical: i64 = r.get(3)?;
                let updated_at: String = r.get(4)?;
                if verdict == "noise" {
                    noise_keys.insert(target_key.clone());
                }
                let effective = if pin_canonical == 1 {
                    Some("canonical".to_owned())
                } else {
                    match override_lifecycle.as_deref() {
                        Some("canonical" | "draft" | "legacy" | "superseded") => override_lifecycle,
                        _ => None,
                    }
                };
                if let Some(lifecycle) = effective {
                    lifecycle_by_key.insert(
                        target_key.clone(),
                        OverrideDecision {
                            lifecycle,
                            pin_canonical,
                            updated_at,
                            target_key,
                        },
                    );
                }
            }
        }

        let mut snap = Self {
            noise_keys,
            lifecycle_by_key,
            family_winner: HashMap::new(),
        };

        // Only families with a non-noise, non-ingest_missing sibling whose effective override is
        // 'canonical' can have a pinned sibling election in `lifecycle_sql`.
        let mut candidate_ids: Vec<String> = snap
            .lifecycle_by_key
            .iter()
            .filter(|(_, d)| d.lifecycle == "canonical")
            .map(|(tk, _)| {
                tk.strip_prefix("doc:")
                    .or_else(|| tk.strip_prefix("artifact:"))
                    .unwrap_or(tk)
                    .to_owned()
            })
            .collect();
        candidate_ids.sort();
        candidate_ids.dedup();

        let mut best_by_family: HashMap<String, (i64, String, String)> = HashMap::new();
        for chunk in candidate_ids.chunks(500) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT id, doc_family_id FROM artifacts
                 WHERE id IN ({placeholders})
                   AND doc_family_id <> ''
                   AND lifecycle_source != 'ingest_missing'"
            );
            let params: Vec<SqlValue> = chunk.iter().cloned().map(SqlValue::Text).collect();
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(params))?;
            while let Some(r) = rows.next()? {
                let sid: String = r.get(0)?;
                let fam: String = r.get(1)?;
                if snap.is_artifact_noise(&sid) {
                    continue;
                }
                let Some(dec) = snap.artifact_decision(&sid) else {
                    continue;
                };
                if dec.lifecycle != "canonical" {
                    continue;
                }
                let cand = (dec.pin_canonical, dec.updated_at.clone(), sid);
                let replace = match best_by_family.get(&fam) {
                    None => true,
                    Some(prev) => cand > *prev,
                };
                if replace {
                    best_by_family.insert(fam, cand);
                }
            }
        }
        snap.family_winner = best_by_family
            .into_iter()
            .map(|(fam, (_, _, sid))| (fam, sid))
            .collect();
        Ok(snap)
    }

    fn is_artifact_noise(&self, aid: &str) -> bool {
        if self.noise_keys.is_empty() {
            return false;
        }
        self.noise_keys.contains(aid)
            || self.noise_keys.contains(&format!("doc:{aid}"))
            || self.noise_keys.contains(&format!("artifact:{aid}"))
    }

    fn is_evidence_noise(&self, kind_prefix: &str, id: i64, key: Option<&str>) -> bool {
        if self.noise_keys.is_empty() {
            return false;
        }
        if self.noise_keys.contains(&format!("{kind_prefix}:{id}")) {
            return true;
        }
        key.is_some_and(|k| self.noise_keys.contains(&format!("{kind_prefix}:{k}")))
    }

    fn artifact_decision(&self, aid: &str) -> Option<&OverrideDecision> {
        if self.lifecycle_by_key.is_empty() {
            return None;
        }
        let doc_k = format!("doc:{aid}");
        let art_k = format!("artifact:{aid}");
        let mut best: Option<&OverrideDecision> = None;
        for candidate in [
            self.lifecycle_by_key.get(doc_k.as_str()),
            self.lifecycle_by_key.get(art_k.as_str()),
            self.lifecycle_by_key.get(aid),
        ]
        .into_iter()
        .flatten()
        {
            if best.is_none_or(|cur| candidate.ranks_above(cur)) {
                best = Some(candidate);
            }
        }
        best
    }

    /// Exact mirror of `curation::lifecycle_sql(alias, false) == 'canonical'`.
    fn is_artifact_canonical(
        &self,
        aid: &str,
        lifecycle: &str,
        lifecycle_source: &str,
        doc_family_id: &str,
    ) -> bool {
        if self.is_artifact_noise(aid) || lifecycle_source == "ingest_missing" {
            return false;
        }
        let dec_lc = self.artifact_decision(aid).map(|d| d.lifecycle.as_str());
        if matches!(dec_lc, Some("draft" | "legacy" | "superseded")) {
            return false;
        }
        let eff = if !doc_family_id.is_empty()
            && let Some(winner) = self.family_winner.get(doc_family_id)
        {
            if winner == aid {
                "canonical"
            } else if matches!(lifecycle, "draft" | "legacy") {
                lifecycle
            } else {
                "superseded"
            }
        } else {
            dec_lc.unwrap_or(lifecycle)
        };
        eff == "canonical"
    }
}

pub fn overview_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
) -> Result<Overview, SearchError> {
    let conn = pool.connection()?;
    // Single read snapshot avoids per-row correlated `lifecycle_sql` subqueries across chunks/events/claims
    // while preserving 100% exact override, pin-election, and source_version semantics.
    let tx = conn.unchecked_transaction()?;

    let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
    let entities = tx.query_row(
        &format!("SELECT count(*) FROM entities e WHERE {}", ent_f.sql),
        params_from_iter(ent_f.params),
        |r| r.get::<_, i64>(0),
    )?;

    let overrides = OverrideSnapshot::load(&tx)?;

    let art_scope = policy.sql_filter(scope, ScopeTable::Artifacts, "a");
    let mut canonical_versions: HashMap<String, String> = HashMap::new();
    {
        let sql = format!(
            "SELECT a.id, a.lifecycle, a.lifecycle_source, a.doc_family_id, {}
             FROM artifacts a
             WHERE {}",
            version_sql("a"),
            art_scope.sql
        );
        let mut stmt = tx.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(art_scope.params))?;
        while let Some(r) = rows.next()? {
            let aid: String = r.get(0)?;
            let lifecycle: String = r.get(1)?;
            let lifecycle_source: String = r.get(2)?;
            let doc_family_id: String = r.get(3)?;
            if overrides.is_artifact_canonical(&aid, &lifecycle, &lifecycle_source, &doc_family_id) {
                let version: String = r.get(4)?;
                canonical_versions.insert(aid, version);
            }
        }
    }
    let artifacts = canonical_versions.len() as u64;

    // Covering index scan on `idx_chunks_artifact` avoids joining 80k+ chunk rows against `lifecycle_sql`.
    let mut chunks = 0u64;
    if !canonical_versions.is_empty() {
        let mut stmt = tx.prepare("SELECT artifact_id, COUNT(*) FROM chunks GROUP BY artifact_id")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let aid: String = r.get(0)?;
            if canonical_versions.contains_key(&aid) {
                chunks += r.get::<_, i64>(1)? as u64;
            }
        }
    }

    let ev_scope = policy.sql_filter(scope, ScopeTable::Events, "ev");
    let mut events = 0u64;
    {
        let sql = format!(
            "SELECT ev.id, ev.event_key, ev.artifact_id, ev.source_version
             FROM events ev
             WHERE {}",
            ev_scope.sql
        );
        let mut stmt = tx.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(ev_scope.params))?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let key: Option<String> = r.get(1)?;
            if overrides.is_evidence_noise("event", id, key.as_deref()) {
                continue;
            }
            let aid: Option<String> = r.get(2)?;
            let visible = match aid {
                None => true,
                Some(ref a) => {
                    let sver: Option<String> = r.get(3)?;
                    sver.as_deref().is_some_and(|v| {
                        canonical_versions.get(a).map(String::as_str) == Some(v)
                    })
                }
            };
            if visible {
                events += 1;
            }
        }
    }

    let cl_scope = policy.sql_filter(scope, ScopeTable::Claims, "c");
    let mut claims = 0u64;
    {
        let sql = format!(
            "SELECT c.id, c.claim_key, c.source_artifact, c.source_version
             FROM claims c
             WHERE c.status IN ('active','disputed')
               AND COALESCE(c.superseded_by,'')=''
               AND ({})",
            cl_scope.sql
        );
        let mut stmt = tx.prepare(&sql)?;
        let mut rows = stmt.query(params_from_iter(cl_scope.params))?;
        while let Some(r) = rows.next()? {
            let id: i64 = r.get(0)?;
            let key: Option<String> = r.get(1)?;
            if overrides.is_evidence_noise("claim", id, key.as_deref()) {
                continue;
            }
            let sa: Option<String> = r.get(2)?;
            let visible = match sa {
                None => true,
                Some(ref a) => {
                    let sver: Option<String> = r.get(3)?;
                    sver.as_deref().is_some_and(|v| {
                        canonical_versions.get(a).map(String::as_str) == Some(v)
                    })
                }
            };
            if visible {
                claims += 1;
            }
        }
    }

    Ok(Overview {
        entities: entities as u64,
        artifacts,
        chunks,
        events,
        claims,
    })
}

pub fn version_sql(alias: &str) -> String {
    format!(
        "COALESCE(NULLIF({alias}.content_sha256,''),NULLIF({alias}.blob_sha256,''),'mtime:'||{alias}.mtime||':'||{alias}.version_label)"
    )
}

pub fn visible_filter_with_policy(
    policy: &ScopePolicy,
    scope: AccessScope,
    alias: &str,
) -> ScopeFilter {
    let mut f = policy.sql_filter(scope, ScopeTable::Artifacts, alias);
    f.push_and(format!("NOT {}", noise_sql(alias)));
    f
}

/// Parameterized canonical artifact filter honoring `ScopePolicy`.
pub fn artifact_filter_with_policy(
    policy: &ScopePolicy,
    scope: AccessScope,
    alias: &str,
) -> ScopeFilter {
    let mut f = visible_filter_with_policy(policy, scope, alias);
    f.push_and(format!("({})='canonical'", lifecycle_sql(alias, false)));
    f
}

fn static_builtin_scope_sql(scope: AccessScope, table: ScopeTable, alias: &str) -> String {
    match scope {
        AccessScope::Owner => "1=1".into(),
        AccessScope::NonSensitive => {
            let sens = match table {
                ScopeTable::Entities => String::new(),
                ScopeTable::Decisions => format!("{alias}.visibility != 'private' AND "),
                _ => format!("{alias}.sensitivity != 'private_self' AND "),
            };
            format!(
                "{sens}{alias}.domain NOT IN ('study:personal','self') AND {alias}.domain NOT LIKE 'personal:%' AND {alias}.domain NOT LIKE 'study:%'"
            )
        }
        AccessScope::WorkOnly => {
            let mut parts = vec![
                format!("({alias}.domain = 'work' OR {alias}.domain LIKE 'work:%')"),
                format!("{alias}.domain NOT IN ('study:personal','self') AND {alias}.domain NOT LIKE 'personal:%' AND {alias}.domain NOT LIKE 'study:%'"),
            ];
            match table {
                ScopeTable::Artifacts => {
                    parts.push(format!("{alias}.sensitivity IN ('standard','public_work','internal')"));
                    let kinds = crate::policy::BUILTIN_WORK_ONLY_BANNED_KINDS
                        .iter()
                        .map(|k| format!("'{k}'"))
                        .collect::<Vec<_>>()
                        .join(",");
                    parts.push(format!("{alias}.kind NOT IN ({kinds})"));
                    for p in crate::policy::BUILTIN_WORK_ONLY_BANNED_MOUNT_PREFIXES {
                        parts.push(format!("{alias}.mount_id NOT LIKE '{p}%'"));
                    }
                }
                ScopeTable::Events => {
                    parts.push(format!("{alias}.sensitivity IN ('standard','public_work','internal')"));
                    let kinds = crate::policy::BUILTIN_WORK_ONLY_BANNED_KINDS
                        .iter()
                        .map(|k| format!("'{k}'"))
                        .collect::<Vec<_>>()
                        .join(",");
                    parts.push(format!("{alias}.kind NOT IN ({kinds})"));
                }
                ScopeTable::Claims | ScopeTable::Views => {
                    parts.push(format!("{alias}.sensitivity IN ('standard','public_work','internal')"));
                }
                ScopeTable::Entities => {}
                ScopeTable::Decisions => {
                    parts.push(format!("{alias}.visibility = 'work'"));
                    parts.push(format!("{alias}.trust = 'owner_confirmed'"));
                }
            }
            parts.join(" AND ")
        }
    }
}

/// Legacy SQL-string canonical artifact filter (built-in rules only; prefer [`artifact_filter_with_policy`]).
pub fn artifact_filter(scope: AccessScope, alias: &str) -> String {
    format!(
        "{} AND NOT {} AND ({})='canonical'",
        static_builtin_scope_sql(scope, ScopeTable::Artifacts, alias),
        noise_sql(alias),
        lifecycle_sql(alias, false)
    )
}

fn evidence_filter_with_policy(
    policy: &ScopePolicy,
    scope: AccessScope,
    table: ScopeTable,
    alias: &str,
    source: &str,
    kind: &str,
    bundle: bool,
) -> ScopeFilter {
    let mut filter = policy.sql_filter(scope, table, alias);
    let mut art_f = artifact_filter_with_policy(policy, scope, "a");
    if bundle {
        filter.push_and(format!("{alias}.sensitivity!='private_self'"));
        art_f.push_and(
            "a.sensitivity!='private_self' AND a.kind NOT IN ('feishu_mail','feishu_chat','feishu_dm','wechat_dm')",
        );
    }
    filter.push_and(format!(
        "NOT EXISTS(SELECT 1 FROM human_overrides h WHERE h.verdict='noise' AND h.target_key IN ('{kind}:'||{alias}.id,'{kind}:'||{alias}.{kind}_key))"
    ));
    filter.push_and(format!(
        "({alias}.{source} IS NULL OR EXISTS(SELECT 1 FROM artifacts a WHERE a.id={alias}.{source} AND {} AND {alias}.source_version={}))",
        art_f.sql,
        version_sql("a")
    ));
    filter.params.extend(art_f.params);
    filter
}

pub fn event_filter_with_policy(
    policy: &ScopePolicy,
    scope: AccessScope,
    alias: &str,
    bundle: bool,
) -> ScopeFilter {
    evidence_filter_with_policy(
        policy,
        scope,
        ScopeTable::Events,
        alias,
        "artifact_id",
        "event",
        bundle,
    )
}

pub fn event_filter(scope: AccessScope, alias: &str, bundle: bool) -> String {
    let mut filter = static_builtin_scope_sql(scope, ScopeTable::Events, alias);
    let mut artifact = artifact_filter(scope, "a");
    if bundle {
        filter.push_str(&format!(" AND {alias}.sensitivity!='private_self'"));
        artifact.push_str(
            " AND a.sensitivity!='private_self' AND a.kind NOT IN ('feishu_mail','feishu_chat','feishu_dm','wechat_dm')",
        );
    }
    format!(
        "{filter} AND NOT EXISTS(SELECT 1 FROM human_overrides h WHERE h.verdict='noise' AND h.target_key IN ('event:'||{alias}.id,'event:'||{alias}.event_key))
      AND ({alias}.artifact_id IS NULL OR EXISTS(SELECT 1 FROM artifacts a WHERE a.id={alias}.artifact_id AND {artifact} AND {alias}.source_version={}))",
        version_sql("a")
    )
}

fn claim_filter_with_policy(
    policy: &ScopePolicy,
    scope: AccessScope,
    bundle: bool,
) -> ScopeFilter {
    let mut ev = evidence_filter_with_policy(
        policy,
        scope,
        ScopeTable::Claims,
        "c",
        "source_artifact",
        "claim",
        bundle,
    );
    ev.sql = format!(
        "c.status IN ('active','disputed') AND COALESCE(c.superseded_by,'')='' AND ({})",
        ev.sql
    );
    ev
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Revision {
    pub lifecycle: String,
    pub superseded_by: Option<String>,
    pub version: String,
    pub historical: bool,
    pub version_label: String,
}

// A pin can change the winner before the next scan. Never expose an inaccessible successor ID.
fn successor_filter_with_policy(policy: &ScopePolicy, scope: AccessScope) -> ScopeFilter {
    let art_f = artifact_filter_with_policy(policy, scope, "replacement");
    ScopeFilter {
        sql: format!(
            "(SELECT replacement.id FROM artifacts replacement
              WHERE replacement.id<>a.id AND {} AND
                ((a.doc_family_id<>'' AND replacement.doc_family_id=a.doc_family_id)
                 OR (a.doc_family_id='' AND replacement.id=a.superseded_by))
              ORDER BY replacement.mtime DESC,replacement.id DESC LIMIT 1)",
            art_f.sql
        ),
        params: art_f.params,
    }
}

fn revision(
    conn: &rusqlite::Connection,
    scope: AccessScope,
    policy: &ScopePolicy,
    id: &str,
    expected: Option<&str>,
) -> Result<Option<Revision>, SearchError> {
    let succ_f = successor_filter_with_policy(policy, scope);
    let vis_f = visible_filter_with_policy(policy, scope, "a");
    let mut sql_params: Vec<SqlValue> = Vec::with_capacity(succ_f.params.len() + vis_f.params.len() + 1);
    sql_params.extend(succ_f.params);
    sql_params.push(SqlValue::Text(id.to_owned()));
    sql_params.extend(vis_f.params);
    let row = conn
        .query_row(
            &format!(
                "SELECT {},{}, {},a.version_label FROM artifacts a WHERE a.id=? AND {}",
                lifecycle_sql("a", false),
                succ_f.sql,
                version_sql("a"),
                vis_f.sql
            ),
            params_from_iter(sql_params),
            |r| {
                let lifecycle: String = r.get(0)?;
                Ok(Revision {
                    historical: lifecycle != "canonical",
                    lifecycle,
                    superseded_by: r.get(1)?,
                    version: r.get(2)?,
                    version_label: r.get(3)?,
                })
            },
        )
        .optional()?;
    if let Some(expected) = expected
        && row.as_ref().is_none_or(|rev| rev.version != expected)
    {
        return Err(SearchError::VersionChanged);
    }
    Ok(row)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Outline {
    pub artifact_id: String,
    pub title: String,
    pub kind: String,
    pub domain: String,
    pub uri: String,
    pub lifecycle: String,
    pub chunks: Vec<(i64, i64, String, i64, String)>,
    pub version: String,
    pub superseded_by: Option<String>,
    pub historical: bool,
    pub version_label: String,
}

pub fn outline(
    pool: &ReadPool,
    scope: AccessScope,
    artifact_id: &str,
) -> Result<Option<Outline>, SearchError> {
    outline_version(pool, scope, artifact_id, None)
}

pub fn outline_version(
    pool: &ReadPool,
    scope: AccessScope,
    artifact_id: &str,
    expected: Option<&str>,
) -> Result<Option<Outline>, SearchError> {
    outline_version_with_policy(pool, scope, &ScopePolicy::default(), artifact_id, expected)
}

pub fn outline_version_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    artifact_id: &str,
    expected: Option<&str>,
) -> Result<Option<Outline>, SearchError> {
    let conn = pool.connection()?;
    let conn = conn.unchecked_transaction()?;
    let Some(rev) = revision(&conn, scope, policy, artifact_id, expected)? else {
        return Ok(None);
    };
    let vis_f = visible_filter_with_policy(policy, scope, "a");
    let mut sql_params = Vec::with_capacity(vis_f.params.len() + 1);
    sql_params.push(SqlValue::Text(artifact_id.to_owned()));
    sql_params.extend(vis_f.params);
    let artifact = conn
        .query_row(
            &format!(
                "SELECT a.id,a.title,a.kind,a.domain,a.uri,a.lifecycle FROM artifacts a WHERE a.id=? AND {}",
                vis_f.sql
            ),
            params_from_iter(sql_params),
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((id, title, kind, domain, uri, _)) = artifact else {
        return Ok(None);
    };
    let mut stmt = conn.prepare("SELECT id,ordinal,heading,est_tokens,substr(raw_text,1,120) FROM chunks WHERE artifact_id=? ORDER BY ordinal")?;
    let chunks = stmt
        .query_map([artifact_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(Outline {
        artifact_id: id,
        title,
        kind,
        domain,
        uri,
        lifecycle: rev.lifecycle,
        version: rev.version,
        superseded_by: rev.superseded_by,
        historical: rev.historical,
        version_label: rev.version_label,
        chunks,
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClaimRow {
    pub id: i64,
    pub domain: String,
    pub entity_id: Option<String>,
    pub topic: String,
    pub text: String,
    pub status: String,
    pub doc_date: String,
    pub superseded_by: Option<String>,
    pub source_artifact: Option<String>,
    pub source_version: Option<String>,
}

pub fn claims(
    pool: &ReadPool,
    scope: AccessScope,
    entity_id: Option<&str>,
    artifact_id: Option<&str>,
    limit: u32,
) -> Result<Vec<ClaimRow>, SearchError> {
    claims_with_policy(
        pool,
        scope,
        &ScopePolicy::default(),
        entity_id,
        artifact_id,
        limit,
    )
}

pub fn claims_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    entity_id: Option<&str>,
    artifact_id: Option<&str>,
    limit: u32,
) -> Result<Vec<ClaimRow>, SearchError> {
    let conn = pool.connection()?;
    let cl_f = claim_filter_with_policy(policy, scope, false);
    let mut sql = format!(
        "SELECT c.id,c.domain,c.entity_id,c.topic,c.text,c.status,c.doc_date,c.superseded_by,c.source_artifact,c.source_version FROM claims c WHERE {}",
        cl_f.sql
    );
    let mut sql_params = cl_f.params;
    if let Some(value) = entity_id {
        sql.push_str(" AND c.entity_id=?");
        sql_params.push(SqlValue::Text(value.to_owned()));
    }
    if let Some(value) = artifact_id {
        sql.push_str(" AND c.source_artifact=?");
        sql_params.push(SqlValue::Text(value.to_owned()));
    }
    sql.push_str(" ORDER BY CASE c.status WHEN 'active' THEN 0 WHEN 'disputed' THEN 1 ELSE 2 END,c.doc_date DESC LIMIT ?");
    let cap = limit.clamp(1, 200) as i64;
    sql_params.push(SqlValue::Integer(cap));
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(sql_params))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(ClaimRow {
            id: r.get(0)?,
            domain: r.get(1)?,
            entity_id: r.get(2)?,
            topic: r.get(3)?,
            text: r.get(4)?,
            status: r.get(5)?,
            doc_date: r.get(6)?,
            superseded_by: r.get(7)?,
            source_artifact: r.get(8)?,
            source_version: r.get(9)?,
        });
    }
    Ok(out)
}
pub fn browse(
    pool: &ReadPool,
    scope: AccessScope,
    entity: Option<&str>,
    domain: Option<&str>,
    kind: Option<&str>,
    lifecycle: Option<Lifecycle>,
    limit: u32,
) -> Result<Vec<BrowseItem>, SearchError> {
    browse_with_policy(
        pool,
        scope,
        &ScopePolicy::default(),
        entity,
        domain,
        kind,
        lifecycle,
        limit,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn browse_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    entity: Option<&str>,
    domain: Option<&str>,
    kind: Option<&str>,
    lifecycle: Option<Lifecycle>,
    limit: u32,
) -> Result<Vec<BrowseItem>, SearchError> {
    let conn = pool.connection()?;
    let succ_f = successor_filter_with_policy(policy, scope);
    let vis_f = visible_filter_with_policy(policy, scope, "a");
    let mut sql = format!(
        "SELECT a.id,a.title,a.kind,a.domain,a.entity_id,{} AS effective,a.mtime,{},{} FROM artifacts a WHERE {} AND effective=?",
        lifecycle_sql("a", false),
        succ_f.sql,
        version_sql("a"),
        vis_f.sql
    );
    let mut sql_params = Vec::with_capacity(succ_f.params.len() + vis_f.params.len() + 6);
    sql_params.extend(succ_f.params);
    sql_params.extend(vis_f.params);
    sql_params.push(SqlValue::Text(
        lifecycle
            .unwrap_or(Lifecycle::Canonical)
            .as_str()
            .to_owned(),
    ));
    if let Some(value) = entity {
        sql.push_str(" AND a.entity_id=?");
        sql_params.push(SqlValue::Text(value.to_owned()));
    }
    if let Some(value) = domain {
        sql.push_str(" AND a.domain=?");
        sql_params.push(SqlValue::Text(value.to_owned()));
    }
    if let Some(value) = kind {
        sql.push_str(" AND a.kind=?");
        sql_params.push(SqlValue::Text(value.to_owned()));
    }
    sql.push_str(" ORDER BY a.mtime DESC,a.id LIMIT ?");
    let cap = limit.clamp(1, 100) as i64;
    sql_params.push(SqlValue::Integer(cap));
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(sql_params))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(BrowseItem {
            id: r.get(0)?,
            title: r.get(1)?,
            kind: r.get(2)?,
            domain: r.get(3)?,
            entity_id: r.get(4)?,
            lifecycle: r.get(5)?,
            mtime: r.get(6)?,
            superseded_by: r.get(7)?,
            version: r.get(8)?,
        });
    }
    Ok(out)
}

pub fn read_chunk(
    pool: &ReadPool,
    scope: AccessScope,
    artifact_id: &str,
    chunk_id: Option<i64>,
) -> Result<Vec<(i64, String, String)>, SearchError> {
    let result = read_chunk_version(pool, scope, artifact_id, chunk_id, None)?;
    Ok(result
        .filter(|(rev, _)| !rev.historical)
        .map_or_else(Vec::new, |(_, chunks)| chunks))
}

pub type ChunkRead = (Revision, Vec<(i64, String, String)>);
pub fn read_chunk_version(
    pool: &ReadPool,
    scope: AccessScope,
    artifact_id: &str,
    chunk_id: Option<i64>,
    expected: Option<&str>,
) -> Result<Option<ChunkRead>, SearchError> {
    read_chunk_version_with_policy(
        pool,
        scope,
        &ScopePolicy::default(),
        artifact_id,
        chunk_id,
        expected,
    )
}

pub fn read_chunk_version_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    artifact_id: &str,
    chunk_id: Option<i64>,
    expected: Option<&str>,
) -> Result<Option<ChunkRead>, SearchError> {
    let c = pool.connection()?;
    let c = c.unchecked_transaction()?;
    let Some(rev) = revision(&c, scope, policy, artifact_id, expected)? else {
        return Ok(None);
    };
    let scope_f = policy.sql_filter(scope, ScopeTable::Artifacts, "a");
    let mut sql = format!(
        "SELECT c.id,c.heading,c.raw_text FROM chunks c JOIN artifacts a ON a.id=c.artifact_id WHERE c.artifact_id=? AND {}",
        scope_f.sql
    );
    let mut sql_params = Vec::with_capacity(scope_f.params.len() + 2);
    sql_params.push(SqlValue::Text(artifact_id.to_owned()));
    sql_params.extend(scope_f.params);
    if let Some(id) = chunk_id {
        sql.push_str(" AND c.id=?");
        sql_params.push(SqlValue::Integer(id));
    } else {
        sql.push_str(" ORDER BY c.ordinal LIMIT 2");
    }
    let mut s = c.prepare(&sql)?;
    let mut rows = s.query(params_from_iter(sql_params))?;
    let mut out = vec![];
    while let Some(r) = rows.next()? {
        out.push((r.get(0)?, r.get(1)?, r.get(2)?));
    }
    Ok(Some((rev, out)))
}

pub fn evidence_bundle(
    pool: &ReadPool,
    scope: AccessScope,
    entity_id: &str,
    max_docs: u32,
) -> Result<serde_json::Value, SearchError> {
    evidence_bundle_with_policy(pool, scope, &ScopePolicy::default(), entity_id, max_docs)
}

pub fn evidence_bundle_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    entity_id: &str,
    max_docs: u32,
) -> Result<serde_json::Value, SearchError> {
    let c = pool.connection()?;
    let c = c.unchecked_transaction()?;
    let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
    let mut ent_params = Vec::with_capacity(ent_f.params.len() + 1);
    ent_params.push(SqlValue::Text(entity_id.to_owned()));
    ent_params.extend(ent_f.params);
    let ent: Option<(String, String, String, String)> = c
        .query_row(
            &format!(
                "SELECT id,kind,domain,name FROM entities e WHERE id=? AND {}",
                ent_f.sql
            ),
            params_from_iter(ent_params),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((id, kind, domain, name)) = ent else {
        return Ok(serde_json::json!({"entity":null,"docs":[],"claims":[],"events":[]}));
    };
    if domain == "study:personal" || !policy.allows(scope, &domain, crate::model::Sensitivity::Standard) {
        return Ok(serde_json::json!({"entity":null,"docs":[],"claims":[],"events":[]}));
    }
    let doc_f = artifact_filter_with_policy(policy, scope, "a");
    let mut doc_params = Vec::with_capacity(doc_f.params.len() + 2);
    doc_params.push(SqlValue::Text(id.clone()));
    doc_params.extend(doc_f.params);
    doc_params.push(SqlValue::Integer(i64::from(max_docs.clamp(1, 50))));
    let mut s = c.prepare(&format!(
        "SELECT id,title,kind,domain,uri,{} FROM artifacts a WHERE entity_id=? AND sensitivity!='private_self' AND {} AND kind NOT IN ('feishu_mail','feishu_chat','feishu_dm') ORDER BY mtime DESC LIMIT ?",
        version_sql("a"),
        doc_f.sql
    ))?;
    let docs = s
        .query_map(params_from_iter(doc_params), |r| {
            Ok(serde_json::json!({
                "artifact_id": r.get::<_, String>(0)?,
                "title": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?,
                "domain": r.get::<_, String>(3)?,
                "uri": r.get::<_, String>(4)?,
                "version": r.get::<_, String>(5)?,
                "lifecycle": "canonical"
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let cl_f = claim_filter_with_policy(policy, scope, true);
    let mut cl_params = Vec::with_capacity(cl_f.params.len() + 1);
    cl_params.push(SqlValue::Text(entity_id.to_owned()));
    cl_params.extend(cl_f.params);
    let mut claim_stmt = c.prepare(&format!(
        "SELECT id,topic,text,status,doc_date,source_artifact,source_version FROM claims c WHERE entity_id=? AND {} ORDER BY doc_date DESC LIMIT 25",
        cl_f.sql
    ))?;
    let claims = claim_stmt
        .query_map(params_from_iter(cl_params), |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, i64>(0)?,
                "topic": r.get::<_, String>(1)?,
                "text": r.get::<_, String>(2)?,
                "status": r.get::<_, String>(3)?,
                "doc_date": r.get::<_, String>(4)?,
                "source_artifact": r.get::<_, Option<String>>(5)?,
                "source_version": r.get::<_, Option<String>>(6)?
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let ev_f = event_filter_with_policy(policy, scope, "ev", true);
    let mut ev_params = Vec::with_capacity(ev_f.params.len() + 1);
    ev_params.push(SqlValue::Text(entity_id.to_owned()));
    ev_params.extend(ev_f.params);
    let mut event_stmt = c.prepare(&format!(
        "SELECT id,kind,ts,summary,artifact_id,source_version FROM events ev WHERE entity_id=? AND {} ORDER BY ts DESC LIMIT 25",
        ev_f.sql
    ))?;
    let events = event_stmt
        .query_map(params_from_iter(ev_params), |r| {
            Ok(serde_json::json!({
                "id": r.get::<_, i64>(0)?,
                "kind": r.get::<_, String>(1)?,
                "ts": r.get::<_, String>(2)?,
                "summary": r.get::<_, String>(3)?,
                "artifact_id": r.get::<_, Option<String>>(4)?,
                "source_version": r.get::<_, Option<String>>(5)?
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(serde_json::json!({
        "entity": {"id": id, "kind": kind, "domain": domain, "name": name},
        "docs": docs,
        "claims": claims,
        "events": events
    }))
}

fn mtime_ms_sql(alias: &str) -> String {
    format!("CASE WHEN {alias}.mtime > 0 AND {alias}.mtime < 100000000000 THEN {alias}.mtime * 1000 ELSE {alias}.mtime END")
}

fn lifecycle_in_clause(
    include_legacy: bool,
    include_superseded: bool,
    include_drafts: bool,
) -> String {
    let mut allowed = vec!["'canonical'"];
    if include_legacy {
        allowed.push("'legacy'");
    }
    if include_superseded {
        allowed.push("'superseded'");
    }
    if include_drafts {
        allowed.push("'draft'");
    }
    format!("IN ({})", allowed.join(","))
}

#[derive(Debug, Clone, Default)]
pub struct RecentQuery<'a> {
    pub days: u64,
    pub category: Option<&'a str>,
    pub domain: Option<&'a str>,
    pub entity_id: Option<&'a str>,
    pub include_legacy: bool,
    pub include_superseded: bool,
    pub include_drafts: bool,
    pub limit: u32,
    pub now_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecentItem {
    pub id: String,
    pub kind: String,
    pub category: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub entity_name: Option<String>,
    pub title: String,
    pub summary: String,
    pub uri: String,
    pub mtime_ms: i64,
    pub lifecycle: String,
    pub superseded_by: Option<String>,
    pub version: String,
}

pub fn recent(
    pool: &ReadPool,
    scope: AccessScope,
    query: &RecentQuery<'_>,
) -> Result<Vec<RecentItem>, SearchError> {
    recent_with_policy(pool, scope, &ScopePolicy::default(), query)
}

pub fn recent_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    query: &RecentQuery<'_>,
) -> Result<Vec<RecentItem>, SearchError> {
    let conn = pool.connection()?;
    let days = if query.days == 0 {
        7
    } else {
        query.days.clamp(1, 365)
    };
    let limit = if query.limit == 0 {
        20
    } else {
        query.limit.clamp(1, 100)
    } as i64;
    let now_ms = query.now_ms.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    });
    let cutoff_ms = now_ms.saturating_sub((days as i64).saturating_mul(86_400_000));
    let mtime_expr = mtime_ms_sql("a");
    let life_expr = lifecycle_sql("a", false);
    let life_in = lifecycle_in_clause(
        query.include_legacy,
        query.include_superseded,
        query.include_drafts,
    );
    let succ_f = successor_filter_with_policy(policy, scope);
    let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
    let vis_f = visible_filter_with_policy(policy, scope, "a");
    let mut sql = format!(
        "SELECT a.id,a.kind,a.category,a.domain,a.entity_id,e.name,a.title,a.summary,a.uri,{mtime_expr} AS mtime_ms,{life_expr} AS effective,{},{}
         FROM artifacts a
         LEFT JOIN entities e ON e.id=a.entity_id AND {}
         WHERE {mtime_expr} >= ? AND {} AND effective {life_in}",
        succ_f.sql,
        version_sql("a"),
        ent_f.sql,
        vis_f.sql,
    );
    if !query.include_legacy {
        sql.push_str(" AND a.category != 'archive'");
    }
    let mut sql_params = Vec::with_capacity(
        succ_f.params.len() + ent_f.params.len() + vis_f.params.len() + 6,
    );
    sql_params.extend(succ_f.params);
    sql_params.extend(ent_f.params);
    sql_params.push(SqlValue::Integer(cutoff_ms));
    sql_params.extend(vis_f.params);
    if let Some(cat) = query.category.filter(|s| !s.trim().is_empty()) {
        sql.push_str(" AND a.category = ?");
        sql_params.push(SqlValue::Text(cat.trim().to_owned()));
    }
    if let Some(dom) = query.domain.filter(|s| !s.trim().is_empty()) {
        sql.push_str(" AND a.domain = ?");
        sql_params.push(SqlValue::Text(dom.trim().to_owned()));
    }
    if let Some(ent) = query.entity_id.filter(|s| !s.trim().is_empty()) {
        sql.push_str(" AND a.entity_id = ?");
        sql_params.push(SqlValue::Text(ent.trim().to_owned()));
    }
    sql.push_str(" ORDER BY mtime_ms DESC, a.id ASC LIMIT ?");
    sql_params.push(SqlValue::Integer(limit));
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(sql_params))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(RecentItem {
            id: r.get(0)?,
            kind: r.get(1)?,
            category: r.get(2)?,
            domain: r.get(3)?,
            entity_id: r.get(4)?,
            entity_name: r.get(5)?,
            title: r.get(6)?,
            summary: r.get(7)?,
            uri: r.get(8)?,
            mtime_ms: r.get(9)?,
            lifecycle: r.get(10)?,
            superseded_by: r.get(11)?,
            version: r.get(12)?,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Default)]
pub struct TimelineQuery<'a> {
    pub kind: Option<&'a str>,
    pub agent: Option<&'a str>,
    pub domain: Option<&'a str>,
    pub entity_id: Option<&'a str>,
    pub decisions_only: bool,
    pub query: Option<&'a str>,
    pub include_legacy: bool,
    pub include_superseded: bool,
    pub include_drafts: bool,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimelineItem {
    pub id: i64,
    pub event_key: Option<String>,
    pub kind: String,
    pub domain: String,
    pub entity_id: Option<String>,
    pub entity_name: Option<String>,
    pub ts: String,
    pub agent: String,
    pub summary: String,
    pub artifact_id: Option<String>,
    pub artifact_title: Option<String>,
    pub sensitivity: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimelineResult {
    pub total: u64,
    pub items: Vec<TimelineItem>,
}

pub fn timeline(
    pool: &ReadPool,
    scope: AccessScope,
    query: &TimelineQuery<'_>,
) -> Result<TimelineResult, SearchError> {
    timeline_with_policy(pool, scope, &ScopePolicy::default(), query)
}

pub fn timeline_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    query: &TimelineQuery<'_>,
) -> Result<TimelineResult, SearchError> {
    let conn = pool.connection()?;
    let conn = conn.unchecked_transaction()?;
    let limit = if query.limit == 0 {
        40
    } else {
        query.limit.clamp(1, 500)
    } as i64;
    let life_in = lifecycle_in_clause(
        query.include_legacy,
        query.include_superseded,
        query.include_drafts,
    );
    let art_life = format!("({} {life_in})", lifecycle_sql("a", false));
    let ev_f = policy.sql_filter(scope, ScopeTable::Events, "ev");
    let vis_a = visible_filter_with_policy(policy, scope, "a");
    let mut where_clauses = vec![
        ev_f.sql,
        "NOT EXISTS(SELECT 1 FROM human_overrides h WHERE h.verdict='noise' AND h.target_key IN ('event:'||ev.id,'event:'||ev.event_key))".to_owned(),
        format!(
            "(ev.artifact_id IS NULL OR EXISTS(SELECT 1 FROM artifacts a WHERE a.id=ev.artifact_id AND {} AND {art_life}))",
            vis_a.sql
        ),
    ];
    let mut where_params = Vec::with_capacity(ev_f.params.len() + vis_a.params.len() + 8);
    where_params.extend(ev_f.params);
    where_params.extend(vis_a.params);

    if let Some(kind) = query.kind.filter(|s| !s.trim().is_empty()) {
        where_clauses.push("ev.kind = ?".to_owned());
        where_params.push(SqlValue::Text(kind.trim().to_owned()));
    }
    if let Some(agent) = query.agent.filter(|s| !s.trim().is_empty()) {
        where_clauses.push("ev.agent = ?".to_owned());
        where_params.push(SqlValue::Text(agent.trim().to_owned()));
    }
    if let Some(domain) = query.domain.filter(|s| !s.trim().is_empty()) {
        where_clauses.push("ev.domain = ?".to_owned());
        where_params.push(SqlValue::Text(domain.trim().to_owned()));
    }
    if let Some(entity_id) = query.entity_id.filter(|s| !s.trim().is_empty()) {
        where_clauses.push("ev.entity_id = ?".to_owned());
        where_params.push(SqlValue::Text(entity_id.trim().to_owned()));
    }
    if query.decisions_only {
        where_clauses.push("ev.kind = 'decision'".to_owned());
    }
    if let Some(q) = query.query.map(str::trim).filter(|s| !s.is_empty()) {
        let like = format!("%{q}%");
        where_clauses.push(
            "(ev.summary LIKE ? OR ev.agent LIKE ? OR IFNULL(e.name,'') LIKE ?)".to_owned(),
        );
        where_params.push(SqlValue::Text(like.clone()));
        where_params.push(SqlValue::Text(like.clone()));
        where_params.push(SqlValue::Text(like));
    }
    let where_sql = where_clauses.join(" AND ");
    let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
    let art_f = policy.sql_filter(scope, ScopeTable::Artifacts, "a");

    let count_sql = format!(
        "SELECT count(*) FROM events ev
         LEFT JOIN entities e ON e.id=ev.entity_id AND {}
         WHERE {where_sql}",
        ent_f.sql
    );
    let mut count_params = Vec::with_capacity(ent_f.params.len() + where_params.len());
    count_params.extend(ent_f.params.clone());
    count_params.extend(where_params.clone());
    let total: i64 = conn.query_row(&count_sql, params_from_iter(count_params), |r| r.get(0))?;

    let list_sql = format!(
        "SELECT ev.id,ev.event_key,ev.kind,ev.domain,ev.entity_id,e.name,ev.ts,ev.agent,ev.summary,ev.artifact_id,a.title,ev.sensitivity
         FROM events ev
         LEFT JOIN entities e ON e.id=ev.entity_id AND {}
         LEFT JOIN artifacts a ON a.id=ev.artifact_id AND {}
         WHERE {where_sql}
         ORDER BY ev.ts DESC, ev.id DESC
         LIMIT ?",
        ent_f.sql, art_f.sql
    );
    let mut list_params =
        Vec::with_capacity(ent_f.params.len() + art_f.params.len() + where_params.len() + 1);
    list_params.extend(ent_f.params);
    list_params.extend(art_f.params);
    list_params.extend(where_params);
    list_params.push(SqlValue::Integer(limit));
    let mut stmt = conn.prepare(&list_sql)?;
    let mut rows = stmt.query(params_from_iter(list_params))?;
    let mut items = Vec::new();
    while let Some(r) = rows.next()? {
        items.push(TimelineItem {
            id: r.get(0)?,
            event_key: r.get(1)?,
            kind: r.get(2)?,
            domain: r.get(3)?,
            entity_id: r.get(4)?,
            entity_name: r.get(5)?,
            ts: r.get(6)?,
            agent: r.get(7)?,
            summary: r.get(8)?,
            artifact_id: r.get(9)?,
            artifact_title: r.get(10)?,
            sensitivity: r.get(11)?,
        });
    }
    Ok(TimelineResult {
        total: total as u64,
        items,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ViewRow {
    pub id: i64,
    pub view_key: Option<String>,
    pub domain: String,
    pub entity_id: Option<String>,
    pub entity_name: Option<String>,
    pub observer: String,
    pub topic: String,
    pub text: String,
    pub source_artifact: Option<String>,
    pub sensitivity: String,
}

pub fn views(
    pool: &ReadPool,
    scope: AccessScope,
    topic: Option<&str>,
    observer: Option<&str>,
    domain: Option<&str>,
    limit: u32,
) -> Result<Vec<ViewRow>, SearchError> {
    views_with_policy(
        pool,
        scope,
        &ScopePolicy::default(),
        topic,
        observer,
        domain,
        limit,
    )
}

pub fn views_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    topic: Option<&str>,
    observer: Option<&str>,
    domain: Option<&str>,
    limit: u32,
) -> Result<Vec<ViewRow>, SearchError> {
    let conn = pool.connection()?;
    let cap = if limit == 0 {
        120
    } else {
        limit.clamp(1, 300)
    } as i64;
    let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
    let view_f = policy.sql_filter(scope, ScopeTable::Views, "v");
    let mut where_clauses = vec![
        view_f.sql,
        "NOT EXISTS(SELECT 1 FROM human_overrides h WHERE h.verdict='noise' AND h.target_key IN ('view:'||v.id,'view:'||v.view_key))".to_owned(),
    ];
    let mut sql_params = Vec::with_capacity(ent_f.params.len() + view_f.params.len() + 6);
    sql_params.extend(ent_f.params);
    sql_params.extend(view_f.params);
    if let Some(t) = topic.map(str::trim).filter(|s| !s.is_empty()) {
        let like = format!("%{t}%");
        where_clauses.push("(v.topic LIKE ? OR v.text LIKE ? OR v.observer LIKE ?)".to_owned());
        sql_params.push(SqlValue::Text(like.clone()));
        sql_params.push(SqlValue::Text(like.clone()));
        sql_params.push(SqlValue::Text(like));
    }
    if let Some(obs) = observer.map(str::trim).filter(|s| !s.is_empty()) {
        where_clauses.push("v.observer = ?".to_owned());
        sql_params.push(SqlValue::Text(obs.to_owned()));
    }
    if let Some(dom) = domain.map(str::trim).filter(|s| !s.is_empty()) {
        where_clauses.push("v.domain = ?".to_owned());
        sql_params.push(SqlValue::Text(dom.to_owned()));
    }
    sql_params.push(SqlValue::Integer(cap));
    let sql = format!(
        "SELECT v.id,v.view_key,v.domain,v.entity_id,e.name,v.observer,v.topic,v.text,v.source_artifact,v.sensitivity
         FROM views v
         LEFT JOIN entities e ON e.id=v.entity_id AND {}
         WHERE {}
         ORDER BY v.id DESC LIMIT ?",
        ent_f.sql,
        where_clauses.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(sql_params))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(ViewRow {
            id: r.get(0)?,
            view_key: r.get(1)?,
            domain: r.get(2)?,
            entity_id: r.get(3)?,
            entity_name: r.get(4)?,
            observer: r.get(5)?,
            topic: r.get(6)?,
            text: r.get(7)?,
            source_artifact: r.get(8)?,
            sensitivity: r.get(9)?,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Default)]
pub struct ClaimsQuery<'a> {
    pub topic: Option<&'a str>,
    pub status: Option<&'a str>,
    pub include_rejected: bool,
    pub domain: Option<&'a str>,
    pub entity_id: Option<&'a str>,
    pub artifact_id: Option<&'a str>,
    pub include_legacy: bool,
    pub include_superseded: bool,
    pub include_drafts: bool,
    pub limit: u32,
}

pub fn claims_filtered(
    pool: &ReadPool,
    scope: AccessScope,
    query: &ClaimsQuery<'_>,
) -> Result<Vec<ClaimRow>, SearchError> {
    claims_filtered_with_policy(pool, scope, &ScopePolicy::default(), query)
}

pub fn claims_filtered_with_policy(
    pool: &ReadPool,
    scope: AccessScope,
    policy: &ScopePolicy,
    query: &ClaimsQuery<'_>,
) -> Result<Vec<ClaimRow>, SearchError> {
    let conn = pool.connection()?;
    let cap = if query.limit == 0 {
        120
    } else {
        query.limit.clamp(1, 200)
    } as i64;
    let life_in = lifecycle_in_clause(
        query.include_legacy,
        query.include_superseded,
        query.include_drafts,
    );
    let cl_f = policy.sql_filter(scope, ScopeTable::Claims, "c");
    let vis_a = visible_filter_with_policy(policy, scope, "a");
    let mut where_clauses = vec![
        cl_f.sql,
        "NOT EXISTS(SELECT 1 FROM human_overrides h WHERE h.verdict='noise' AND h.target_key IN ('claim:'||c.id,'claim:'||c.claim_key))".to_owned(),
        format!(
            "(c.source_artifact IS NULL OR EXISTS(SELECT 1 FROM artifacts a WHERE a.id=c.source_artifact AND {} AND ({}) {life_in}))",
            vis_a.sql,
            lifecycle_sql("a", false)
        ),
    ];
    let mut sql_params = Vec::with_capacity(cl_f.params.len() + vis_a.params.len() + 8);
    sql_params.extend(cl_f.params);
    sql_params.extend(vis_a.params);

    if let Some(status) = query.status.map(str::trim).filter(|s| !s.is_empty()) {
        where_clauses.push("c.status = ?".to_owned());
        sql_params.push(SqlValue::Text(status.to_owned()));
    } else if !query.include_rejected {
        where_clauses.push("c.status NOT IN ('rejected','superseded')".to_owned());
    }
    if let Some(topic) = query.topic.map(str::trim).filter(|s| !s.is_empty()) {
        let like = format!("%{topic}%");
        where_clauses.push("(c.topic LIKE ? OR c.text LIKE ?)".to_owned());
        sql_params.push(SqlValue::Text(like.clone()));
        sql_params.push(SqlValue::Text(like));
    }
    if let Some(domain) = query.domain.map(str::trim).filter(|s| !s.is_empty()) {
        where_clauses.push("c.domain = ?".to_owned());
        sql_params.push(SqlValue::Text(domain.to_owned()));
    }
    if let Some(entity_id) = query.entity_id.map(str::trim).filter(|s| !s.is_empty()) {
        where_clauses.push("c.entity_id = ?".to_owned());
        sql_params.push(SqlValue::Text(entity_id.to_owned()));
    }
    if let Some(artifact_id) = query.artifact_id.map(str::trim).filter(|s| !s.is_empty()) {
        where_clauses.push("c.source_artifact = ?".to_owned());
        sql_params.push(SqlValue::Text(artifact_id.to_owned()));
    }
    sql_params.push(SqlValue::Integer(cap));
    let sql = format!(
        "SELECT c.id,c.domain,c.entity_id,c.topic,c.text,c.status,c.doc_date,c.superseded_by,c.source_artifact,c.source_version
         FROM claims c
         WHERE {}
         ORDER BY CASE c.status WHEN 'active' THEN 0 WHEN 'disputed' THEN 1 ELSE 2 END, c.doc_date DESC
         LIMIT ?",
        where_clauses.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params_from_iter(sql_params))?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(ClaimRow {
            id: r.get(0)?,
            domain: r.get(1)?,
            entity_id: r.get(2)?,
            topic: r.get(3)?,
            text: r.get(4)?,
            status: r.get(5)?,
            doc_date: r.get(6)?,
            superseded_by: r.get(7)?,
            source_artifact: r.get(8)?,
            source_version: r.get(9)?,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod overview_tests {
    use super::*;
    use crate::policy::WorkOnlyRules;
    use crate::store::Store;

    fn legacy_sql_overview(
        pool: &ReadPool,
        scope: AccessScope,
        policy: &ScopePolicy,
    ) -> Overview {
        let conn = pool.connection().unwrap();
        let art_f = artifact_filter_with_policy(policy, scope, "a");
        let ent_f = policy.sql_filter(scope, ScopeTable::Entities, "e");
        let ev_f = event_filter_with_policy(policy, scope, "ev", false);
        let cl_f = claim_filter_with_policy(policy, scope, false);
        let entities = conn
            .query_row(
                &format!("SELECT count(*) FROM entities e WHERE {}", ent_f.sql),
                params_from_iter(ent_f.params),
                |r| r.get::<_, i64>(0),
            )
            .unwrap() as u64;
        let artifacts = conn
            .query_row(
                &format!("SELECT count(*) FROM artifacts a WHERE {}", art_f.sql),
                params_from_iter(art_f.params.clone()),
                |r| r.get::<_, i64>(0),
            )
            .unwrap() as u64;
        let chunks = conn
            .query_row(
                &format!(
                    "SELECT count(*) FROM chunks c JOIN artifacts a ON a.id=c.artifact_id WHERE {}",
                    art_f.sql
                ),
                params_from_iter(art_f.params),
                |r| r.get::<_, i64>(0),
            )
            .unwrap() as u64;
        let events = conn
            .query_row(
                &format!("SELECT count(*) FROM events ev WHERE {}", ev_f.sql),
                params_from_iter(ev_f.params),
                |r| r.get::<_, i64>(0),
            )
            .unwrap() as u64;
        let claims = conn
            .query_row(
                &format!("SELECT count(*) FROM claims c WHERE {}", cl_f.sql),
                params_from_iter(cl_f.params),
                |r| r.get::<_, i64>(0),
            )
            .unwrap() as u64;
        Overview {
            entities,
            artifacts,
            chunks,
            events,
            claims,
        }
    }

    #[test]
    fn overview_matches_legacy_sql_with_overrides_pins_noise_and_scopes() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&db).unwrap();
        store
            .transaction(|tx| {
                tx.execute_batch(
                    "INSERT INTO entities(id,kind,domain,name,summary,aliases_json,updated_at) VALUES
                       ('ent:proj:alpha','project','work:project:alpha','Alpha','Work proj','[]','2026-12-26'),
                       ('ent:proj:side','project','work:personal-dev','Side','Personal dev','[]','2026-12-26'),
                       ('ent:person:life:a','person','personal:life','Life','Private','[]','2026-12-26');
                     INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,doc_family_id,lifecycle,lifecycle_source,content_sha256) VALUES
                       ('a:canon','markdown','repo_doc','work:project:alpha','ent:proj:alpha','repo:alpha','file:///a1.md','A1','s',100,'public_work','spec','','canonical','source','sha1'),
                       ('a:noise','markdown','repo_doc','work:project:alpha','ent:proj:alpha','repo:alpha','file:///a2.md','A2','s',100,'public_work','spec','','canonical','source','sha2'),
                       ('a:missing','markdown','repo_doc','work:project:alpha','ent:proj:alpha','repo:alpha','file:///a3.md','A3','s',100,'public_work','spec','','canonical','ingest_missing','sha3'),
                       ('a:ov_sup','markdown','repo_doc','work:project:alpha','ent:proj:alpha','repo:alpha','file:///a4.md','A4','s',100,'public_work','spec','','canonical','source','sha4'),
                       ('a:fam_old','markdown','repo_doc','work:project:alpha','ent:proj:alpha','repo:alpha','file:///f1.md','F1','s',100,'public_work','spec','fam:1','superseded','source','shaf1'),
                       ('a:fam_new','markdown','repo_doc','work:project:alpha','ent:proj:alpha','repo:alpha','file:///f2.md','F2','s',200,'public_work','spec','fam:1','canonical','source','shaf2'),
                       ('a:side','markdown','repo_doc','work:personal-dev','ent:proj:side','repo:side','file:///side.md','Side','s',100,'public_work','spec','','canonical','source','shaside'),
                       ('a:priv','markdown','wiki_note','personal:notes',NULL,'personal-wiki','file:///priv.md','Priv','s',100,'private_self','note','','canonical','source','shapriv');
                     INSERT INTO chunks(id,artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens) VALUES
                       (1,'a:canon','work:project:alpha','ent:proj:alpha',0,'h','t1',5),
                       (2,'a:canon','work:project:alpha','ent:proj:alpha',1,'h','t2',5),
                       (3,'a:noise','work:project:alpha','ent:proj:alpha',0,'h','t3',5),
                       (4,'a:fam_old','work:project:alpha','ent:proj:alpha',0,'h','t4',5),
                       (5,'a:fam_new','work:project:alpha','ent:proj:alpha',0,'h','t5',5),
                       (6,'a:priv','personal:notes',NULL,0,'h','t6',5),
                       (7,'a:side','work:personal-dev','ent:proj:side',0,'h','t7',5);
                     INSERT INTO human_overrides(target_key,target_kind,verdict,override_lifecycle,pin_canonical,note,updated_at) VALUES
                       ('artifact:a:noise','artifact','noise',NULL,0,'n','2026-12-20T00:00:00Z'),
                       ('a:ov_sup','artifact','override','superseded',0,'s','2026-12-20T00:00:00Z'),
                       ('doc:a:fam_old','artifact','keep',NULL,1,'pin old','2026-12-21T00:00:00Z'),
                       ('event:ev:noise','event','noise',NULL,0,'ev noise','2026-12-20T00:00:00Z'),
                       ('claim:cl:noise','claim','noise',NULL,0,'cl noise','2026-12-20T00:00:00Z');
                     INSERT INTO events(id,event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity,source_version) VALUES
                       (1,'ev:ok','decision','work:project:alpha','ent:proj:alpha','2026-12-26','a','ok','a:canon','public_work','sha1'),
                       (2,'ev:stale','decision','work:project:alpha','ent:proj:alpha','2026-12-26','a','stale','a:canon','public_work','sha-old'),
                       (3,'ev:noart','decision','work:project:alpha',NULL,'2026-12-26','a','noart',NULL,'standard',NULL),
                       (4,'ev:noise','decision','work:project:alpha',NULL,'2026-12-26','a','noise',NULL,'standard',NULL),
                       (5,'ev:pinned','decision','work:project:alpha','ent:proj:alpha','2026-12-26','a','pinned','a:fam_old','public_work','shaf1'),
                       (6,'ev:unpinned','decision','work:project:alpha','ent:proj:alpha','2026-12-26','a','unpinned','a:fam_new','public_work','shaf2'),
                       (7,'ev:priv','decision','personal:notes',NULL,'2026-12-26','a','priv','a:priv','private_self','shapriv');
                     INSERT INTO claims(id,claim_key,domain,entity_id,topic,text,status,superseded_by,source_artifact,doc_date,sensitivity,source_version) VALUES
                       (1,'cl:ok','work:project:alpha','ent:proj:alpha','t','ok','active',NULL,'a:canon','2026-12-26','public_work','sha1'),
                       (2,'cl:stale','work:project:alpha','ent:proj:alpha','t','stale','active',NULL,'a:canon','2026-12-26','public_work','wrong'),
                       (3,'cl:noise','work:project:alpha',NULL,'t','noise','active',NULL,NULL,'2026-12-26','standard',NULL),
                       (4,'cl:rej','work:project:alpha',NULL,'t','rej','rejected',NULL,NULL,'2026-12-26','standard',NULL),
                       (5,'cl:priv','personal:notes',NULL,'t','priv','active',NULL,'a:priv','2026-12-26','private_self','shapriv');",
                )?;
                Ok(())
            })
            .unwrap();
        drop(store);

        let pool = ReadPool::open(&db).unwrap();
        let policy = ScopePolicy {
            version: 1,
            work_only: WorkOnlyRules {
                banned_domains: vec!["work:personal-dev".into()],
                banned_entity_ids: vec!["ent:proj:side".into()],
                banned_entity_prefixes: vec!["ent:person:life:".into()],
                ..Default::default()
            },
        };
        for scope in [
            AccessScope::Owner,
            AccessScope::NonSensitive,
            AccessScope::WorkOnly,
        ] {
            let fast = overview_with_policy(&pool, scope, &policy).unwrap();
            let legacy = legacy_sql_overview(&pool, scope, &policy);
            assert_eq!(fast, legacy, "mismatch under scope {scope:?}");
        }
    }

    #[test]
    fn overview_performance_regression_stays_well_under_200ms() {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("ut-kb.sqlite");
        let store = Store::create(&db).unwrap();
        store
            .transaction(|tx| {
                let mut art_stmt = tx.prepare(
                    "INSERT INTO artifacts(id,kind,category,domain,entity_id,mount_id,uri,title,summary,mtime,sensitivity,doc_class,doc_family_id,lifecycle,lifecycle_source,content_sha256)
                     VALUES(?,'markdown','repo_doc','work:project:perf',NULL,'repo:perf',?,'Title','Summary',1700000000,'public_work','note',?,'canonical','source',?)",
                )?;
                let mut chk_stmt = tx.prepare(
                    "INSERT INTO chunks(artifact_id,domain,entity_id,ordinal,heading,raw_text,est_tokens)
                     VALUES(?,'work:project:perf',NULL,?,'h','body text',10)",
                )?;
                let mut ev_stmt = tx.prepare(
                    "INSERT INTO events(event_key,kind,domain,entity_id,ts,agent,summary,artifact_id,sensitivity,source_version)
                     VALUES(?,'decision','work:project:perf',NULL,'2026-12-26','agent','summary',?,'public_work',?)",
                )?;
                for i in 0..1000u32 {
                    let aid = format!("a:{i}");
                    let uri = format!("file:///perf/{i}.md");
                    let fam = if i % 5 == 0 {
                        format!("fam:{}", i / 5)
                    } else {
                        String::new()
                    };
                    let sha = format!("sha:{i}");
                    art_stmt.execute(rusqlite::params![aid, uri, fam, sha])?;
                    for ord in 0..8i64 {
                        chk_stmt.execute(rusqlite::params![aid, ord])?;
                    }
                    if i % 2 == 0 {
                        ev_stmt.execute(rusqlite::params![format!("ev:{i}"), aid, sha])?;
                    }
                }
                for i in 0..50u32 {
                    tx.execute(
                        "INSERT INTO human_overrides(target_key,target_kind,verdict,override_lifecycle,pin_canonical,note,updated_at)
                         VALUES(?,'artifact','keep',NULL,0,'n','2026-12-26T00:00:00Z')",
                        [format!("a:{i}")],
                    )?;
                }
                Ok(())
            })
            .unwrap();
        drop(store);

        let pool = ReadPool::open(&db).unwrap();
        let policy = ScopePolicy::default();
        let t0 = std::time::Instant::now();
        let ov = overview_with_policy(&pool, AccessScope::Owner, &policy).unwrap();
        let elapsed = t0.elapsed();
        assert_eq!(ov.artifacts, 1000);
        assert_eq!(ov.chunks, 8000);
        assert_eq!(ov.events, 500);
        assert!(
            elapsed < std::time::Duration::from_millis(200),
            "overview_with_policy took {elapsed:?} on 1k artifacts / 8k chunks (budget < 200ms)"
        );
    }

    #[test]
    fn extract_query_snippet_centers_on_deep_matches_for_ascii_and_cjk() {
        let head = "## 头部模型配置说明\n".repeat(22);
        let tail = "- 通勤电摩 ModelX 200 MAX 不刷第三方固件\n- 实验室监控仅接受纯局域网断外网 RTSP/ONVIF 自有存储\n";
        let full = format!("{head}{tail}");
        assert!(full.chars().count() > 300);

        let s1 = extract_query_snippet(&full, "ModelX 200 通勤电摩 MAX", 280);
        assert!(s1.contains("ModelX") && s1.contains("通勤电摩") && s1.contains("MAX"), "got: {s1}");
        assert!(s1.chars().count() <= 280);

        let s2 = extract_query_snippet(&full, "RTSP ONVIF 实验室监控仅接 受纯局域网断", 280);
        assert!(s2.contains("RTSP") && s2.contains("实验室监控仅接") && s2.contains("受纯局域网断"), "got: {s2}");
        assert!(s2.chars().count() <= 280);

        // When match is already in head, preserve leading text without ellipsis shift.
        let s3 = extract_query_snippet(&full, "模型配置", 280);
        assert!(s3.starts_with("## 头部模型配置说明"));
    }

    #[test]
    fn chat_noise_filter_uses_body_signals_and_keeps_short_facts() {
        let query_tokens = cjk_tokens("北岸试点进度");
        assert!(is_low_signal_chat_body(
            "只是路过哈哈",
            &query_tokens,
            12
        ));
        assert!(is_low_signal_chat_body(
            "收到，笑死了",
            &query_tokens,
            12
        ));
        assert!(!is_low_signal_chat_body(
            "下周三上午十点在北门碰面？@李四",
            &query_tokens,
            12
        ));
        assert!(!is_low_signal_chat_body(
            "客户要求月底前演示",
            &query_tokens,
            12
        ));
        assert!(!is_low_signal_chat_body(
            "项目额度获批 420 万",
            &query_tokens,
            12
        ));
    }

    #[test]
    fn chat_noise_rules_do_not_hollow_out_ordinary_text() {
        assert_eq!(strip_xml_tags("时延 <5 天"), "时延 <5 天");
        assert_eq!(strip_xml_tags("a<b> 正文"), "a 正文");
        assert!(!is_generic_chat_noise("对接人换成李工", 4));
        assert!(!is_generic_chat_noise("node 起不来", 4));
        assert!(is_generic_chat_noise("好的，谢谢", 4));
        for fact in ["对接人换成李工", "node 起不来", "API ready"] {
            assert!(!is_low_signal_chat_body(fact, &cjk_tokens("港区调度"), 12), "{fact}");
        }
        assert!(!has_explicit_non_broadcast_mention("@所有人请查看公告"));
        assert!(!has_explicit_non_broadcast_mention("@all请大家确认发布窗口"));
        assert!(!has_explicit_non_broadcast_mention("@全体成员请确认版本"));
        assert!(has_explicit_non_broadcast_mention("@Allen请确认版本"));
        assert!(has_explicit_non_broadcast_mention("@Delta请查看公告"));
    }

    #[test]
    fn chat_snippet_contains_body_without_metadata_header() {
        let raw = "Chat: North Pier Pilot (chat_demo)\nType: group\nSender: Demo Teammate (usr_demo)\nMessage-ID: msg_demo\nTime: 2026-12-27T08:15:00Z\n\n项目额度获批 420 万";
        let snippet = format_context_snippet("feishu_chat", raw, "预算", 240);
        assert_eq!(snippet, "[2026-12-27T08:15:00Z] Demo Teammate: 项目额度获批 420 万");
        assert!(!snippet.contains("Chat:"));
        assert!(!snippet.contains("Message-ID:"));

        let metadata_only = "Chat: North Pier Pilot (chat_demo)\nType: group\nSender: Demo Teammate (usr_demo)\nMessage-ID: msg_demo\nTime: 2026-12-27T08:15:00Z";
        assert_eq!(format_context_snippet("feishu_chat", metadata_only, "项目", 240), "");
    }

    #[test]
    fn chat_noise_holdout_keeps_noise_out_and_short_facts_in() {
        let query_tokens = cjk_tokens("港区调度");
        let chatter = [
            "气氛不错哈哈",
            "嘿嘿，笑死了",
            "收到，笑死了",
            "好耶[微笑]",
            "nice one, mate",
            "哈哈哈，随便聊聊",
            "Just checking in",
            "what a day lol",
        ];
        let facts = [
            "发布窗口改到周三 14:00",
            "Budget cap is 750k",
            "Can we ship build v3 on Friday?",
            "Risk: gateway timeout at 08:20",
            "请在周五前提交",
            "ETA moved to 16:30",
            "客户要求下周演示",
            "Decision: use local cache",
        ];
        assert!(
            chatter
                .iter()
                .all(|body| is_low_signal_chat_body(body, &query_tokens, 12))
        );
        assert!(
            facts
                .iter()
                .all(|body| !is_low_signal_chat_body(body, &query_tokens, 12))
        );
    }
}
