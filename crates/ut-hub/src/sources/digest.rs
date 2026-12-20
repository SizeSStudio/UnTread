//! Content digesting and lossless source archiving for external sources.
//!
//! External feeds (mail, git, plugins) often carry greetings, mail headers, quoted reply chains and
//! boilerplate disclaimers before the actual update. This module:
//! - filters boilerplate to produce concise, content-bearing summaries and readable excerpts;
//! - writes lossless Markdown copies of collected items under `<kb_dir>/sources-archive/` so the
//!   owner can always open the full source file from the project timeline inspector.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const ARCHIVE_ROOT_DIR: &str = "sources-archive";

/// Strips redundant headings, mail headers, greetings, quoted reply chains and sign-offs, returning
/// substantive content lines in original order.
pub fn filter_content_lines(body: &str, title: &str) -> Vec<String> {
    let norm_title = normalize_cmp(title);
    let mut out = Vec::new();
    let mut in_header_block = true;

    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !out.is_empty() {
                in_header_block = false;
            }
            continue;
        }
        if is_reply_boundary(trimmed) || is_disclaimer_or_signoff(trimmed) {
            break;
        }
        if trimmed.starts_with('>') {
            continue;
        }
        if is_divider_line(trimmed) || is_markdown_table_sep(trimmed) {
            continue;
        }
        if in_header_block
            && (is_metadata_header(trimmed) || is_email_address_continuation(trimmed))
        {
            continue;
        }
        let cleaned = clean_line_markup(trimmed);
        if cleaned.is_empty() {
            continue;
        }
        if !norm_title.is_empty() && normalize_cmp(&cleaned) == norm_title {
            continue;
        }
        let stripped = strip_leading_greeting(&cleaned);
        if stripped.is_empty()
            || is_filler_line(&stripped)
            || is_email_address_continuation(&stripped)
        {
            continue;
        }
        in_header_block = false;
        if out.last().is_some_and(|prev: &String| prev == &stripped) {
            continue;
        }
        out.push(stripped);
    }
    out
}

/// Returns true when a raw summary is empty, duplicates the title, or begins with boilerplate
/// headers/greetings and should be re-distilled from the body.
pub fn needs_distillation(summary: &str, title: &str) -> bool {
    let s = summary.trim();
    if s.is_empty() {
        return true;
    }
    if !title.trim().is_empty() && normalize_cmp(s) == normalize_cmp(title) {
        return true;
    }
    let first_line = s.lines().next().unwrap_or(s).trim();
    if is_metadata_header(first_line) {
        return true;
    }
    let stripped = strip_leading_greeting(&clean_line_markup(first_line));
    stripped.is_empty() || stripped != clean_line_markup(first_line) || is_filler_line(&stripped)
}

/// Builds a dense, readable summary (up to `max_chars`) by filtering boilerplate from `body` first
/// and falling back to `fallback` or `title`.
pub fn distill_summary(title: &str, body: &str, fallback: &str, max_chars: usize) -> String {
    let lines = filter_content_lines(body, title);
    let picked = if !lines.is_empty() {
        join_key_lines(&lines, max_chars)
    } else {
        let fb_lines = filter_content_lines(fallback, title);
        if !fb_lines.is_empty() {
            join_key_lines(&fb_lines, max_chars)
        } else {
            let clean_fb = fallback.split_whitespace().collect::<Vec<_>>().join(" ");
            if !clean_fb.is_empty() {
                clip_chars(&clean_fb, max_chars)
            } else {
                clip_chars(title, max_chars)
            }
        }
    };
    if picked.trim().is_empty() {
        clip_chars(title, max_chars)
    } else {
        picked
    }
}

/// Builds a clean multi-line excerpt for `project_events.quote` (stripping duplicate headings,
/// headers, quoted reply chains and disclaimers, while preserving readable Markdown structure).
pub fn distill_excerpt(title: &str, body: &str, max_chars: usize) -> Option<String> {
    let norm_title = normalize_cmp(title);
    let mut kept = Vec::new();
    let mut in_header_block = true;
    let mut prev_blank = true;

    for raw_line in body.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !kept.is_empty() && !prev_blank {
                kept.push(String::new());
                prev_blank = true;
            }
            if !kept.is_empty() {
                in_header_block = false;
            }
            continue;
        }
        if is_reply_boundary(trimmed) || is_disclaimer_or_signoff(trimmed) {
            break;
        }
        if trimmed.starts_with('>') || is_divider_line(trimmed) {
            continue;
        }
        if in_header_block
            && (is_metadata_header(trimmed) || is_email_address_continuation(trimmed))
        {
            continue;
        }
        let plain = clean_line_markup(trimmed);
        if !norm_title.is_empty() && normalize_cmp(&plain) == norm_title {
            continue;
        }
        if in_header_block {
            let stripped = strip_leading_greeting(&plain);
            if stripped.is_empty() || is_filler_line(&stripped) {
                continue;
            }
            if stripped != plain {
                kept.push(stripped);
                in_header_block = false;
                prev_blank = false;
                continue;
            }
        }
        in_header_block = false;
        prev_blank = false;
        kept.push(trimmed.to_owned());
    }

    while kept.last().is_some_and(|l| l.is_empty()) {
        kept.pop();
    }
    if kept.is_empty() {
        return None;
    }
    let joined = kept.join("\n");
    let clipped = clip_chars(joined.trim(), max_chars);
    if clipped.is_empty() {
        None
    } else {
        Some(clipped)
    }
}

/// Deterministic archive file path for a source item under `<kb_dir>/sources-archive/`.
///
/// Uses `mtime_secs` (same precision as `artifacts.mtime`) so both the writer and read-only KB
/// timeline queries resolve the exact same path without extra schema columns.
pub fn archive_file_path(
    kb_db: &Path,
    domain: &str,
    kind: &str,
    mtime_secs: i64,
    item_id: &str,
    title: &str,
) -> PathBuf {
    let base = kb_db.parent().unwrap_or_else(|| Path::new("."));
    let scope = archive_scope(domain);
    let kind_dir = sanitize_segment(kind, 32, "source");
    let ym = year_month_utc(mtime_secs);
    let slug = sanitize_segment(title, 36, "item");
    let hash = short_hash(item_id);
    base.join(ARCHIVE_ROOT_DIR)
        .join(scope)
        .join(kind_dir)
        .join(ym)
        .join(format!("{slug}-{hash}.md"))
}

/// Writes the lossless Markdown source file atomically (idempotent: skips rewriting when unchanged).
pub struct ArchiveDocument<'a> {
    pub kb_db: &'a Path,
    pub domain: &'a str,
    pub kind: &'a str,
    pub mtime_secs: i64,
    pub item_id: &'a str,
    pub title: &'a str,
    pub url: Option<&'a str>,
    pub raw_body: &'a str,
}

pub fn write_source_archive(doc: &ArchiveDocument<'_>) -> std::io::Result<PathBuf> {
    let path = archive_file_path(
        doc.kb_db,
        doc.domain,
        doc.kind,
        doc.mtime_secs,
        doc.item_id,
        doc.title,
    );
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let content = render_archive_markdown(doc);
    if let Ok(existing) = fs::read_to_string(&path)
        && existing == content
    {
        return Ok(path);
    }
    let tmp = path.with_extension("md.tmp");
    fs::write(&tmp, content.as_bytes())?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

fn render_archive_markdown(doc: &ArchiveDocument<'_>) -> String {
    let ts_iso = jiff::Timestamp::from_second(doc.mtime_secs)
        .map_or_else(|_| doc.mtime_secs.to_string(), |t| t.to_string());
    let mut out = String::new();
    let trimmed_body = doc.raw_body.trim();
    if !trimmed_body.starts_with("# ") {
        out.push_str("# ");
        out.push_str(doc.title.trim());
        out.push_str("\n\n");
    }
    out.push_str(&format!(
        "> 来源：`{}` · 域：`{}` · 时间：`{}` · ID：`{}`\n",
        doc.kind, doc.domain, ts_iso, doc.item_id
    ));
    if let Some(url) = doc.url.map(str::trim).filter(|u| !u.is_empty()) {
        out.push_str(&format!("> 链接：{url}\n"));
    }
    out.push('\n');
    out.push_str(trimmed_body);
    out.push('\n');
    out
}

fn archive_scope(domain: &str) -> String {
    let d = domain.trim();
    if let Some(rest) = d.strip_prefix("work:project:") {
        sanitize_segment(rest, 48, "project")
    } else if d.starts_with("personal:") {
        "personal".to_owned()
    } else if d == "work:main" {
        "work-main".to_owned()
    } else {
        sanitize_segment(d, 48, "work")
    }
}

fn year_month_utc(mtime_secs: i64) -> String {
    if mtime_secs <= 0 {
        return "unknown".to_owned();
    }
    match jiff::Timestamp::from_second(mtime_secs) {
        Ok(ts) => {
            let iso = ts.to_string();
            iso.get(..7).unwrap_or("unknown").to_owned()
        }
        Err(_) => "unknown".to_owned(),
    }
}

fn short_hash(id: &str) -> String {
    let mut h = Sha256::new();
    h.update(id.as_bytes());
    hex::encode(h.finalize())[..8].to_owned()
}

fn sanitize_segment(raw: &str, max_chars: usize, fallback: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in raw.trim().chars() {
        if out.chars().count() >= max_chars {
            break;
        }
        let ok = ch.is_ascii_alphanumeric() || is_cjk(ch);
        if ok {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn is_cjk(ch: char) -> bool {
    matches!(ch as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF)
}

fn join_key_lines(lines: &[String], max_chars: usize) -> String {
    let mut out = String::new();
    for line in lines.iter().take(4) {
        let piece = line.trim();
        if piece.is_empty() {
            continue;
        }
        let sep = if out.is_empty() { "" } else { "；" };
        let next_len = out.chars().count() + sep.chars().count() + piece.chars().count();
        if !out.is_empty() && next_len > max_chars {
            let rem = max_chars.saturating_sub(out.chars().count() + sep.chars().count());
            if rem >= 16 {
                out.push_str(sep);
                out.push_str(&clip_chars(piece, rem));
            }
            break;
        }
        out.push_str(sep);
        out.push_str(piece);
        if out.chars().count() >= max_chars {
            return clip_chars(&out, max_chars);
        }
    }
    clip_chars(&out, max_chars)
}

fn clip_chars(s: &str, max_chars: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn normalize_cmp(s: &str) -> String {
    clean_line_markup(s)
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, ':' | '：' | '-' | '—' | '·' | '|' | '/'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn clean_line_markup(line: &str) -> String {
    let mut s = line.trim();
    // Strip markdown heading / bullet prefixes.
    s = s.trim_start_matches('#').trim_start();
    for bullet in ["- ", "* ", "• ", "· "] {
        if let Some(rest) = s.strip_prefix(bullet) {
            s = rest.trim_start();
            break;
        }
    }
    let collapsed = s
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    collapsed.trim().to_owned()
}

fn is_divider_line(line: &str) -> bool {
    let s = line.trim();
    s.len() >= 3
        && s.chars()
            .all(|c| matches!(c, '-' | '=' | '_' | '*' | '—' | '─' | ' '))
}

fn is_markdown_table_sep(line: &str) -> bool {
    let s = line.trim();
    s.contains('|') && s.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ' | '\t'))
}

fn is_metadata_header(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    const ASCII_HEADERS: &[&str] = &[
        "from:",
        "to:",
        "cc:",
        "bcc:",
        "date:",
        "sent:",
        "subject:",
        "attachments:",
        "attachment:",
        "link:",
        "url:",
        "repo:",
        "author:",
        "state:",
        "branch:",
        "labels:",
    ];
    if ASCII_HEADERS.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    const ZH_HEADERS: &[&str] = &[
        "发件人:",
        "发件人：",
        "收件人:",
        "收件人：",
        "抄送:",
        "抄送：",
        "密送:",
        "密送：",
        "时间:",
        "时间：",
        "日期:",
        "日期：",
        "主题:",
        "主题：",
        "附件:",
        "附件：",
    ];
    ZH_HEADERS.iter().any(|p| line.starts_with(p))
}

/// Catches wrapped `To:` / `Cc:` lines or chunk-split address fragments (`Name <a@b>, Name2 <c@d>`).
fn is_email_address_continuation(line: &str) -> bool {
    let s = line.trim();
    if s.is_empty() {
        return false;
    }
    let at_count = s.matches('@').count();
    let angle_email = s.contains('<') && s.contains('>') && s.contains('@');
    if at_count >= 2 && (angle_email || s.contains(',')) {
        return true;
    }
    if angle_email
        && (s.contains(">,") || s.starts_with(|c: char| c.is_ascii_lowercase()))
        && s.contains(',')
    {
        return true;
    }
    false
}

fn is_reply_boundary(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.contains("original message")
        || line.contains("原始邮件")
        || line.contains("转发邮件")
        || lower.starts_with("-----forwarded")
        || lower.starts_with("---------- forwarded")
    {
        return true;
    }
    if (lower.starts_with("on ") && lower.ends_with("wrote:"))
        || (line.starts_with("在 ") && (line.ends_with("写道：") || line.ends_with("写道:")))
    {
        return true;
    }
    false
}

fn is_disclaimer_or_signoff(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if line == "--" || line.starts_with("-- ") {
        return true;
    }
    const EXACT_OR_PREFIX: &[&str] = &[
        "best regards",
        "kind regards",
        "regards,",
        "warm regards",
        "sincerely",
        "thanks & regards",
        "thanks and regards",
        "sent from my ",
        "this email and any attachments",
        "confidentiality notice",
    ];
    if EXACT_OR_PREFIX.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    const ZH_SIGNOFFS: &[&str] = &[
        "此致",
        "敬礼",
        "顺颂商祺",
        "祝好",
        "祝工作顺利",
        "本邮件及其附件",
        "免责声明",
        "发自我的",
    ];
    ZH_SIGNOFFS.iter().any(|p| line.starts_with(p))
}

fn strip_leading_greeting(line: &str) -> String {
    let mut cur = line.trim();
    // Iterate at most twice (e.g. "各位同事好：以下为本周进展：..." -> "本周进展：...").
    for _ in 0..3 {
        let next = strip_one_greeting_prefix(cur);
        if next.len() == cur.len() {
            break;
        }
        cur = next.trim_start_matches([':', '：', ',', '，', '!', '！', '。', ' ', '\t']);
    }
    cur.trim().to_owned()
}

fn strip_one_greeting_prefix(s: &str) -> &str {
    const ZH_GREETINGS: &[&str] = &[
        "各位领导好",
        "各位同事好",
        "各位同学好",
        "各位团队伙伴好",
        "各位伙伴好",
        "各位老师好",
        "各位项目组成员好",
        "各位成员好",
        "各位好",
        "大家好",
        "团队好",
        "你好",
        "您好",
        "hi all",
        "hi team",
        "hi everyone",
        "hello all",
        "hello team",
        "hello everyone",
        "dear all",
        "dear team",
        "dear colleagues",
        "dear everyone",
        "good morning",
        "good afternoon",
        "以下为",
        "以下是",
        "现将",
        "现同步",
        "同步一下",
        "汇报如下",
        "情况如下",
        "说明如下",
        "详情如下",
        "具体如下",
    ];
    let lower = s.to_ascii_lowercase();
    for g in ZH_GREETINGS {
        if g.is_ascii() {
            if lower.starts_with(g) {
                let rest = &s[g.len()..];
                if rest.is_empty()
                    || rest.starts_with(|c: char| {
                        c.is_whitespace() || matches!(c, ',' | '，' | ':' | '：' | '!' | '！')
                    })
                {
                    return rest;
                }
            }
        } else if let Some(rest) = s.strip_prefix(g) {
            return rest;
        }
    }
    // Generic "Hi <Name>," / "Dear <Name>,"
    for lead in ["hi ", "hello ", "dear "] {
        if lower.starts_with(lead)
            && let Some(idx) = s[lead.len()..].find([',', '，', ':', '：', '!', '！'])
            && idx <= 32
        {
            let tail = &s[lead.len() + idx..];
            let sep_len = tail.chars().next().map_or(0, char::len_utf8);
            return &tail[sep_len..];
        }
    }
    s
}

fn is_filler_line(line: &str) -> bool {
    let s = line
        .trim()
        .trim_end_matches([':', '：', '。', '.', '!', '！', '，', ',']);
    if s.is_empty() {
        return true;
    }
    const FILLERS: &[&str] = &[
        "如下",
        "详见附件",
        "详情见附件",
        "见附件",
        "请查收",
        "请知悉",
        "请审阅",
        "谢谢",
        "感谢",
        "thanks",
        "thank you",
        "fyi",
        "please find attached",
    ];
    let lower = s.to_ascii_lowercase();
    if FILLERS.iter().any(|f| lower == *f) {
        return true;
    }
    // Short transmittal cover lines ("本日xx进展，烦请各位查收，感谢~！").
    if s.chars().count() <= 48
        && [
            "请查收",
            "烦请各位查收",
            "请各位查收",
            "敬请查收",
            "请查收，感谢",
            "烦请查收",
        ]
        .iter()
        .any(|p| s.contains(p))
    {
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_headers_greetings_replies_and_signoffs_for_summary() {
        let body = "\
# PRJ-9001 周报

From: Alice <alice@localhost>
To: Team <team@localhost>
Date: 2026-12-01 09:00

各位同事好：以下为本周现场进展，详情如下：
- 3 号泊位联调已完成，峰值吞吐达到 42 TEU/h
- 剩余风险：闸口 OCR 夜间识别率偏低，预计周四前升级固件

此致
敬礼

-----Original Message-----
From: Bob <bob@localhost>
上周旧消息不应该进入摘要";

        let summary = distill_summary("PRJ-9001 周报", body, "", 240);
        assert!(!summary.contains("各位同事好"), "{summary}");
        assert!(!summary.contains("From:"), "{summary}");
        assert!(!summary.contains("上周旧消息"), "{summary}");
        assert!(!summary.contains("此致"), "{summary}");
        assert!(summary.contains("3 号泊位联调已完成"), "{summary}");
        assert!(summary.contains("闸口 OCR"), "{summary}");

        let excerpt = distill_excerpt("PRJ-9001 周报", body, 1200).unwrap();
        assert!(!excerpt.contains("From: Alice"), "{excerpt}");
        assert!(!excerpt.contains("上周旧消息"), "{excerpt}");
        assert!(excerpt.contains("3 号泊位联调已完成"), "{excerpt}");
    }

    #[test]
    fn strips_inline_greeting_while_keeping_substantive_tail() {
        let body = "各位团队伙伴好：下周一 10:00 开展 PRJ-9001 验收评审，请提前锁定交付清单。";
        let summary = distill_summary("验收评审通知", body, "", 200);
        assert_eq!(
            summary,
            "下周一 10:00 开展 PRJ-9001 验收评审，请提前锁定交付清单。"
        );
        assert!(needs_distillation(body, "验收评审通知"));
        assert!(!needs_distillation(&summary, "验收评审通知"));
    }

    #[test]
    fn skips_wrapped_cc_address_lists_and_transmittal_cover_lines() {
        let body = "\
# 泊位日报

From: Alice <alice@localhost>
Cc: Bob <bob@localhost>, Carol <carol@localhost>
example.test>, Dave <dave@localhost>, Eve <eve@localhost>

本日泊位项目进展，烦请各位查收，感谢！
1. 岸桥联调完成，平均节拍提升至 38 TEU/h
2. 遗留风险：网络切换演练顺延至周五";
        let summary = distill_summary("泊位日报", body, "", 240);
        assert!(!summary.contains("dave@localhost"), "{summary}");
        assert!(!summary.contains("请查收"), "{summary}");
        assert!(summary.contains("岸桥联调完成"), "{summary}");
        assert!(summary.contains("网络切换演练"), "{summary}");
    }

    #[test]
    fn archives_lossless_markdown_idempotently() {
        let dir = tempfile::TempDir::new().unwrap();
        let kb = dir.path().join("ut-kb.sqlite");
        let big = format!("# 完整原件\n\n{}\n尾段标记", "内容段落。".repeat(4000));
        assert!(big.len() > 32 * 1024);

        let doc = ArchiveDocument {
            kb_db: &kb,
            domain: "work:project:harbor-roster",
            kind: "feishu_mail",
            mtime_secs: 1_764_579_600,
            item_id: "feishu:mail:m-42",
            title: "PRJ-9001 验收报告",
            url: Some("https://example.test/mail/42"),
            raw_body: &big,
        };
        let p1 = write_source_archive(&doc).unwrap();
        assert!(p1.is_file());
        let saved = fs::read_to_string(&p1).unwrap();
        assert!(saved.contains("尾段标记"));
        assert!(saved.contains("https://example.test/mail/42"));

        let resolved = archive_file_path(
            &kb,
            "work:project:harbor-roster",
            "feishu_mail",
            1_764_579_600,
            "feishu:mail:m-42",
            "PRJ-9001 验收报告",
        );
        assert_eq!(p1, resolved);

        let p2 = write_source_archive(&doc).unwrap();
        assert_eq!(p1, p2);
    }

    #[test]
    fn greeting_strip_handles_multibyte_chinese_punctuation() {
        let out = distill_summary(
            "合同预评审",
            "Hi all，【星海机场项目】目前进入签约阶段，请于12月16日18点前回复。",
            "",
            120,
        );
        assert!(out.contains("星海机场项目"), "{out}");
    }
}
