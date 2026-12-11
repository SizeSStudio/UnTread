//! Unified diff parser and HTML artifact path extractor for desktop thread views (12 §5.1).

use ut_protocol::api::views::DiffPayload;

/// Parsed single-file before/after text suitable for `nsh_base::diff_view`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFileDiff {
    pub path: String,
    pub language: String,
    pub old_text: String,
    pub new_text: String,
    pub added: u32,
    pub removed: u32,
}

/// Converts a `/api/v1` [`DiffPayload`] into per-file old/new pairs for `DiffView`.
pub fn parse_diff_payload(payload: &DiffPayload) -> Vec<ParsedFileDiff> {
    let Some(unified) = payload.unified.as_deref() else {
        return payload
            .files
            .iter()
            .map(|f| ParsedFileDiff {
                path: f.path.clone(),
                language: guess_language(&f.path).to_owned(),
                old_text: String::new(),
                new_text: "（Diff 体积较大，已存为 blob，按需加载）".to_owned(),
                added: f.added,
                removed: f.removed,
            })
            .collect();
    };

    let mut parsed: Vec<ParsedFileDiff> = Vec::new();
    let mut cur_path: Option<String> = None;
    let mut old_lines: Vec<String> = Vec::new();
    let mut new_lines: Vec<String> = Vec::new();
    let mut added: u32 = 0;
    let mut removed: u32 = 0;

    let flush = |out: &mut Vec<ParsedFileDiff>,
                 path: &mut Option<String>,
                 old_l: &mut Vec<String>,
                 new_l: &mut Vec<String>,
                 add: &mut u32,
                 rem: &mut u32| {
        if let Some(p) = path.take() {
            let language = guess_language(&p).to_owned();
            out.push(ParsedFileDiff {
                path: p,
                language,
                old_text: old_l.join("\n"),
                new_text: new_l.join("\n"),
                added: *add,
                removed: *rem,
            });
            old_l.clear();
            new_l.clear();
            *add = 0;
            *rem = 0;
        }
    };

    for line in unified.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            let cleaned = rest.trim().trim_start_matches("b/").to_owned();
            if cur_path.as_deref() != Some(cleaned.as_str()) {
                flush(
                    &mut parsed,
                    &mut cur_path,
                    &mut old_lines,
                    &mut new_lines,
                    &mut added,
                    &mut removed,
                );
                cur_path = Some(cleaned);
            }
            continue;
        }
        if line.starts_with("--- ") || line.starts_with("diff --git") || line.starts_with("@@ ") {
            continue;
        }
        if cur_path.is_none() {
            cur_path = payload.files.first().map(|f| f.path.clone());
        }
        if let Some(rest) = line.strip_prefix('+') {
            new_lines.push(rest.to_owned());
            added += 1;
        } else if let Some(rest) = line.strip_prefix('-') {
            old_lines.push(rest.to_owned());
            removed += 1;
        } else if let Some(rest) = line.strip_prefix(' ') {
            old_lines.push(rest.to_owned());
            new_lines.push(rest.to_owned());
        }
    }
    flush(
        &mut parsed,
        &mut cur_path,
        &mut old_lines,
        &mut new_lines,
        &mut added,
        &mut removed,
    );

    // Ensure stat-only files in `payload.files` still appear in the file picker.
    for stat in &payload.files {
        if !parsed.iter().any(|p| p.path == stat.path) {
            parsed.push(ParsedFileDiff {
                path: stat.path.clone(),
                language: guess_language(&stat.path).to_owned(),
                old_text: String::new(),
                new_text: format!("（+{} / -{} 行变更）", stat.added, stat.removed),
                added: stat.added,
                removed: stat.removed,
            });
        }
    }
    parsed
}

/// Extracts local `.html` / `.htm` paths enclosed in backticks from Markdown text so the desktop UI
/// offers a one-click "open in OS browser" action instead of rendering HTML inline (12 §5.1).
pub fn extract_html_paths(markdown: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = markdown;
    while let Some(start) = rest.find('`') {
        rest = &rest[start + 1..];
        let Some(end) = rest.find('`') else {
            break;
        };
        let candidate = rest[..end].trim();
        rest = &rest[end + 1..];
        if !candidate.contains('\n')
            && !candidate.contains(' ')
            && (candidate.ends_with(".html") || candidate.ends_with(".htm"))
            && !found.iter().any(|x| x == candidate)
        {
            found.push(candidate.to_owned());
        }
    }
    found
}

fn guess_language(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("");
    match ext {
        "rs" => "rust",
        "ts" | "tsx" => "typescript",
        "js" | "jsx" => "javascript",
        "py" => "python",
        "json" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "md" => "markdown",
        "sh" | "bash" | "zsh" => "bash",
        "sql" => "sql",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_protocol::api::views::DiffFileStat;

    #[test]
    fn parses_unified_diff_into_old_and_new_buffers() {
        let payload = DiffPayload {
            files: vec![DiffFileStat {
                path: "src/a.rs".to_owned(),
                added: 1,
                removed: 1,
            }],
            unified: Some(
                "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,3 +1,3 @@\n fn x() {\n-    1\n+    2\n }\n"
                    .to_owned(),
            ),
            blob: None,
        };
        let files = parse_diff_payload(&payload);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "src/a.rs");
        assert_eq!(files[0].language, "rust");
        assert_eq!(files[0].old_text, "fn x() {\n    1\n}");
        assert_eq!(files[0].new_text, "fn x() {\n    2\n}");
    }

    #[test]
    fn extracts_backticked_html_paths_without_duplicates() {
        let text = "报告位于 `/workspace/reports/audit.html`，备份 `/workspace/reports/audit.html` 和 `summary.htm`。";
        assert_eq!(
            extract_html_paths(text),
            vec!["/workspace/reports/audit.html", "summary.htm"]
        );
    }
}
