//! 12 §5.3: streaming Markdown healing (unclosed code fences, inline code, math `$`,
//! incomplete table rows, dangling links, and CJK punctuation adjacent to `**`)
//! plus tail-only active-block splitting verified with `pulldown-cmark`.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

/// Summary of `pulldown-cmark` events parsed from a healed streaming tail.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TailParseStats {
    pub code_blocks: usize,
    pub inline_codes: usize,
    pub strong_spans: usize,
    pub links: usize,
    pub tables: usize,
}

/// Closes an unclosed fenced code block at the tail of an in-flight streaming Markdown buffer
/// so NSH `<TextView>` does not flicker between raw backticks and code blocks mid-token.
pub fn heal_streaming_fences(chunked_md: &str) -> String {
    let Some((marker_char, marker_len)) = open_fence_state(chunked_md) else {
        return chunked_md.to_owned();
    };
    let mut out = String::with_capacity(chunked_md.len() + marker_len + 2);
    out.push_str(chunked_md);
    if !out.ends_with('\n') {
        out.push('\n');
    }
    for _ in 0..marker_len {
        out.push(marker_char);
    }
    out
}

/// Splits a streaming Markdown buffer into `(stable_prefix, active_tail)` so callers
/// only heal and re-parse the trailing active block while completed blocks remain untouched.
///
/// Blank lines inside an unclosed fenced code block are never treated as block boundaries.
pub fn split_stable_and_tail(md: &str) -> (&str, &str) {
    let mut fence: Option<(char, usize)> = None;
    let mut last_boundary = 0usize;
    let mut offset = 0usize;

    for segment in md.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim_start();
        if let Some((fc, flen)) = fence {
            if is_closing_fence(trimmed, fc, flen) {
                fence = None;
            }
        } else if let Some(opened) = parse_opening_fence(trimmed) {
            fence = Some(opened);
        } else if trimmed.is_empty() {
            last_boundary = offset + segment.len();
        }
        offset += segment.len();
    }

    if fence.is_some() {
        // Inside an open fence: keep everything from the last stable boundary before it
        // in the active tail so the fence is healed as one unit.
        (&md[..last_boundary], &md[last_boundary..])
    } else {
        (&md[..last_boundary], &md[last_boundary..])
    }
}

/// Applies the full 12 §5.3 streaming Markdown healing pipeline before rendering or parsing:
/// 1. Normalizes CJK punctuation adjacent to `**` bold delimiters (outside code);
/// 2. Closes unclosed fenced code blocks (`` ``` `` / `~~~`);
/// 3. Closes dangling inline code backticks, math `$` / `$$`, incomplete links, and table headers.
pub fn heal_streaming_markdown(md: &str) -> String {
    if md.is_empty() {
        return String::new();
    }

    let mut out = normalize_cjk_bold_boundaries(md);

    // If we are inside an unclosed fenced code block, only close the fence —
    // never touch inline tokens (`$`, `` ` ``, `[...](`) inside code.
    if let Some((fc, flen)) = open_fence_state(&out) {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        for _ in 0..flen {
            out.push(fc);
        }
        return out;
    }

    heal_dangling_table_row(&mut out);
    heal_dangling_link(&mut out);
    heal_unclosed_inline_code(&mut out);
    heal_unclosed_math(&mut out);
    heal_unclosed_bold(&mut out);
    out
}

/// Parses a streaming Markdown tail through `pulldown-cmark` after healing to verify
/// block and inline structure without flicker or broken constructs.
pub fn parse_streaming_tail_stats(raw_tail: &str) -> TailParseStats {
    let healed = heal_streaming_markdown(raw_tail);
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    let mut stats = TailParseStats::default();
    for event in Parser::new_ext(&healed, opts) {
        match event {
            Event::Start(Tag::CodeBlock(_)) => stats.code_blocks += 1,
            Event::Code(_) => stats.inline_codes += 1,
            Event::End(TagEnd::Strong) => stats.strong_spans += 1,
            Event::End(TagEnd::Link) => stats.links += 1,
            Event::Start(Tag::Table(_)) => stats.tables += 1,
            _ => {}
        }
    }
    stats
}

/// Fixes CommonMark flanking rules when CJK punctuation borders `**` next to a CJK ideograph
/// (for example `**注意：**后面` or `前缀**「重点」**后缀`).
///
/// CommonMark treats a `**` preceded by punctuation and followed by a non-whitespace non-punctuation
/// character as non-right-flanking, leaving literal `**` visible in Chinese prose. Inserting a
/// Unicode `Zs` hair space (U+200A) outside code spans lets `pulldown-cmark` and NSH `TextView`
/// recognize left/right-flanking `**` delimiters cleanly.
pub fn normalize_cjk_bold_boundaries(md: &str) -> String {
    let mut out = String::with_capacity(md.len() + 16);
    let mut fence: Option<(char, usize)> = None;

    for segment in md.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim_start();
        let line_ending = &segment[line.len()..];

        if let Some((fc, flen)) = fence {
            out.push_str(segment);
            if is_closing_fence(trimmed, fc, flen) {
                fence = None;
            }
            continue;
        }
        if let Some(opened) = parse_opening_fence(trimmed) {
            fence = Some(opened);
            out.push_str(segment);
            continue;
        }

        normalize_cjk_bold_line(line, &mut out);
        out.push_str(line_ending);
    }

    out
}

fn normalize_cjk_bold_line(line: &str, out: &mut String) {
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    let mut in_code_ticks: usize = 0;
    let mut bold_open = false;

    while i < chars.len() {
        if chars[i] == '`' {
            let start = i;
            while i < chars.len() && chars[i] == '`' {
                out.push('`');
                i += 1;
            }
            let run = i - start;
            if in_code_ticks == 0 {
                in_code_ticks = run;
            } else if in_code_ticks == run {
                in_code_ticks = 0;
            }
            continue;
        }

        if in_code_ticks == 0 && i + 1 < chars.len() && chars[i] == '*' && chars[i + 1] == '*' {
            let prev = if i > 0 { Some(chars[i - 1]) } else { None };
            let next = chars.get(i + 2).copied();

            if !bold_open {
                // Opening `**` preceded by CJK text and followed by CJK punctuation: insert U+200A (Zs) before `**`.
                if prev.is_some_and(is_cjk_char) && next.is_some_and(is_cjk_punctuation) {
                    out.push('\u{200A}');
                }
                out.push_str("**");
                bold_open = true;
            } else {
                // Closing `**` preceded by CJK punctuation and followed by CJK/alphanumeric text: insert U+200A (Zs) after `**`.
                out.push_str("**");
                if prev.is_some_and(is_cjk_punctuation)
                    && next.is_some_and(|c| !c.is_whitespace() && !is_cjk_punctuation(c))
                {
                    out.push('\u{200A}');
                }
                bold_open = false;
            }
            i += 2;
            continue;
        }

        out.push(chars[i]);
        i += 1;
    }
}

fn is_cjk_char(c: char) -> bool {
    matches!(
        c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
    )
}

fn is_cjk_punctuation(c: char) -> bool {
    matches!(
        c,
        '。' | '，'
            | '、'
            | '；'
            | '：'
            | '！'
            | '？'
            | '（'
            | '）'
            | '《'
            | '》'
            | '【'
            | '】'
            | '「'
            | '」'
            | '『'
            | '』'
            | '“'
            | '”'
            | '‘'
            | '’'
            | '—'
            | '…'
    )
}

/// A run of a Markdown message: prose, or one fenced code block (for the copy header strip).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MdSegment {
    Prose(String),
    Code {
        /// Info string's first word (`rust`, `bash`), empty when none.
        lang: String,
        /// The block's body, without the fences.
        code: String,
        /// The whole fenced block as written (rendered as is, so highlighting stays).
        block: String,
    },
}

/// Splits `md` into prose and fenced code blocks, in order. An unclosed fence (still streaming)
/// runs to the end and counts as code.
pub fn split_fenced_code(md: &str) -> Vec<MdSegment> {
    let mut out = Vec::new();
    let mut prose = String::new();
    let mut block = String::new();
    let mut code = String::new();
    let mut lang = String::new();
    let mut fence: Option<(char, usize)> = None;
    for segment in md.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim_start();
        match fence {
            Some((fc, flen)) => {
                block.push_str(segment);
                if is_closing_fence(trimmed, fc, flen) {
                    fence = None;
                    out.push(MdSegment::Code {
                        lang: std::mem::take(&mut lang),
                        code: std::mem::take(&mut code).trim_end_matches('\n').to_owned(),
                        block: std::mem::take(&mut block),
                    });
                } else {
                    code.push_str(segment);
                }
            }
            None => {
                if let Some(opened) = parse_opening_fence(trimmed) {
                    if !prose.trim().is_empty() {
                        out.push(MdSegment::Prose(std::mem::take(&mut prose)));
                    }
                    prose.clear();
                    fence = Some(opened);
                    lang = trimmed[opened.1..]
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_owned();
                    block.push_str(segment);
                } else {
                    prose.push_str(segment);
                }
            }
        }
    }
    if fence.is_some() {
        out.push(MdSegment::Code {
            lang,
            code: code.trim_end_matches('\n').to_owned(),
            block,
        });
    } else if !prose.trim().is_empty() {
        out.push(MdSegment::Prose(prose));
    }
    out
}

fn parse_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count >= 3 {
        // CommonMark: backtick info strings cannot contain backticks.
        if first == '`' && trimmed[count..].contains('`') {
            return None;
        }
        Some((first, count))
    } else {
        None
    }
}

fn is_closing_fence(trimmed: &str, marker: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == marker).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn open_fence_state(md: &str) -> Option<(char, usize)> {
    let mut fence: Option<(char, usize)> = None;
    for line in md.lines() {
        let trimmed = line.trim_start();
        if let Some((fc, flen)) = fence {
            if is_closing_fence(trimmed, fc, flen) {
                fence = None;
            }
        } else if let Some(opened) = parse_opening_fence(trimmed) {
            fence = Some(opened);
        }
    }
    fence
}

fn heal_unclosed_inline_code(out: &mut String) {
    let mut fence: Option<(char, usize)> = None;
    let mut open_ticks: usize = 0;

    for line in out.lines() {
        let trimmed = line.trim_start();
        if let Some((fc, flen)) = fence {
            if is_closing_fence(trimmed, fc, flen) {
                fence = None;
            }
            continue;
        }
        if let Some(opened) = parse_opening_fence(trimmed) {
            fence = Some(opened);
            continue;
        }

        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                let start = i;
                while i < bytes.len() && bytes[i] == b'`' {
                    i += 1;
                }
                let run = i - start;
                if open_ticks == 0 {
                    open_ticks = run;
                } else if open_ticks == run {
                    open_ticks = 0;
                }
            } else {
                i += 1;
            }
        }
    }

    for _ in 0..open_ticks {
        out.push('`');
    }
}

fn heal_unclosed_math(out: &mut String) {
    let mut fence: Option<(char, usize)> = None;
    let mut in_code_ticks: usize = 0;
    let mut block_math = false;
    let mut inline_math = false;

    for line in out.lines() {
        let trimmed = line.trim_start();
        if let Some((fc, flen)) = fence {
            if is_closing_fence(trimmed, fc, flen) {
                fence = None;
            }
            continue;
        }
        if let Some(opened) = parse_opening_fence(trimmed) {
            fence = Some(opened);
            continue;
        }

        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == b'`' {
                let start = i;
                while i < bytes.len() && bytes[i] == b'`' {
                    i += 1;
                }
                let run = i - start;
                if in_code_ticks == 0 {
                    in_code_ticks = run;
                } else if in_code_ticks == run {
                    in_code_ticks = 0;
                }
                continue;
            }
            if in_code_ticks == 0 && bytes[i] == b'$' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'$' {
                    block_math = !block_math;
                    i += 2;
                    continue;
                }
                if !block_math {
                    // Ignore currency like `$30` when opening inline math.
                    let followed_by_digit = i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit();
                    if inline_math || !followed_by_digit {
                        inline_math = !inline_math;
                    }
                }
            }
            i += 1;
        }
    }

    if block_math {
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("$$");
    } else if inline_math {
        out.push('$');
    }
}

fn heal_dangling_link(out: &mut String) {
    let last_line_start = out.rfind('\n').map_or(0, |idx| idx + 1);
    let tail = &out[last_line_start..];

    // Check for an unclosed `[label](partial-url` on the active line (outside inline code).
    if let Some(rel) = tail.rfind("](") {
        let after = &tail[rel + 2..];
        if !after.contains(')') && !after.contains('\n') && tail[..rel].contains('[') {
            out.push(')');
        }
    }
}

fn heal_dangling_table_row(out: &mut String) {
    let (needs_trailing_pipe, missing_sep_cols) = {
        let lines: Vec<&str> = out.lines().collect();
        let Some(&last) = lines.last() else {
            return;
        };
        let trimmed = last.trim();
        if !trimmed.starts_with('|') {
            return;
        }

        let col_count = trimmed.matches('|').count();
        let needs_pipe = !trimmed.ends_with('|') && col_count >= 1;

        let mut missing_sep = 0usize;
        if lines.len() >= 2 {
            let prev = lines[lines.len() - 2].trim();
            let prev_cols = prev.trim_matches('|').split('|').count();
            let looks_like_sep = trimmed.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '));
            if prev.starts_with('|') && prev_cols >= 2 && looks_like_sep {
                let cur_cols = trimmed
                    .trim_matches('|')
                    .split('|')
                    .filter(|s| !s.trim().is_empty())
                    .count();
                missing_sep = prev_cols.saturating_sub(cur_cols);
            }
        }
        (needs_pipe, missing_sep)
    };

    if needs_trailing_pipe {
        out.push_str(" |");
    }
    for _ in 0..missing_sep_cols {
        out.push_str(" --- |");
    }
}

fn heal_unclosed_bold(out: &mut String) {
    let last_line_start = out.rfind('\n').map_or(0, |idx| idx + 1);
    let tail = &out[last_line_start..];
    if tail.contains('`') {
        return;
    }
    let marker_count = tail.matches("**").count();
    if marker_count % 2 == 1 && !tail.ends_with("**") {
        out.push_str("**");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn fenced_code_splits_from_prose_in_order() {
        let md = "先看这段：\n\n```rust title\nfn main() {}\n```\n\n然后运行\n\n~~~\nls\n";
        let segs = split_fenced_code(md);
        assert_eq!(segs.len(), 4);
        assert_eq!(segs[0], MdSegment::Prose("先看这段：\n\n".to_owned()));
        assert_eq!(
            segs[1],
            MdSegment::Code {
                lang: "rust".to_owned(),
                code: "fn main() {}".to_owned(),
                block: "```rust title\nfn main() {}\n```\n".to_owned(),
            }
        );
        assert_eq!(segs[2], MdSegment::Prose("\n然后运行\n\n".to_owned()));
        // Unclosed (still streaming): code to the end.
        assert!(
            matches!(&segs[3], MdSegment::Code { lang, code, .. } if lang.is_empty() && code == "ls")
        );
        assert_eq!(
            split_fenced_code("纯文字"),
            [MdSegment::Prose("纯文字".to_owned())]
        );
        assert!(split_fenced_code("").is_empty());
    }

    use super::*;

    #[test]
    fn splits_stable_prefix_from_active_tail_respecting_fences() {
        let md = "第一段已完成。\n\n```rust\nfn demo() {\n\n    let x = 1;";
        let (stable, tail) = split_stable_and_tail(md);
        assert_eq!(stable, "第一段已完成。\n\n");
        assert!(tail.starts_with("```rust"));
    }

    #[test]
    fn heals_unclosed_code_fence_and_parses_with_pulldown_cmark() {
        let raw = "正在写入修复代码：\n```rust\nfn heal() {\n    let ok = true;";
        let healed = heal_streaming_markdown(raw);
        assert!(healed.ends_with("\n```"));
        let stats = parse_streaming_tail_stats(raw);
        assert_eq!(stats.code_blocks, 1);
    }

    #[test]
    fn heals_inline_code_math_link_and_table() {
        let inline = heal_streaming_markdown("调用 `ut_client::workbench");
        assert!(inline.ends_with('`'));
        assert_eq!(parse_streaming_tail_stats(&inline).inline_codes, 1);

        let math = heal_streaming_markdown("复杂度为 $O(n");
        assert!(math.ends_with('$'));

        let link = heal_streaming_markdown("参考 [施工规约](https://example.invalid/spec");
        assert!(link.ends_with(')'));
        assert_eq!(parse_streaming_tail_stats(&link).links, 1);

        let table = heal_streaming_markdown("| 探针 | 门槛 |\n| ---");
        assert_eq!(parse_streaming_tail_stats(&table).tables, 1);
    }

    #[test]
    fn normalizes_cjk_punctuation_next_to_bold_for_pulldown_cmark() {
        let raw = "结果：**注意：**内存占用低于门槛。";
        let healed = heal_streaming_markdown(raw);
        let stats = parse_streaming_tail_stats(&healed);
        assert_eq!(
            stats.strong_spans, 1,
            "expected CJK bold to parse as Strong, got: {healed:?}"
        );
    }

    #[test]
    fn currency_dollar_is_not_treated_as_unclosed_math() {
        let raw = "单次预算上限 $30，超出时暂停询问。";
        assert_eq!(heal_streaming_markdown(raw), raw);
    }
}
