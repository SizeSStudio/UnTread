//! Feishu internal ids (`oc_`, `ou_`, `om_`, `on_`) must never reach text a person reads (12 §6 acceptance 2).
//! One detector shared by the outbox (card text, target names) and triage (summaries).

const PREFIXES: [&str; 5] = ["oc_", "ou_", "om_", "on_", "omt_"];

fn is_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Byte ranges of every internal-id-looking token in `text`: a known prefix at a word start followed by at
/// least 4 id characters. Short fragments like `ou_` alone are left alone (they carry nothing).
pub fn find_internal_ids(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let at_word_start = i == 0 || !text[..i].chars().next_back().is_some_and(is_id_char);
        if at_word_start && let Some(p) = PREFIXES.iter().find(|p| text[i..].starts_with(**p)) {
            let rest = &text[i + p.len()..];
            let n: usize = rest
                .chars()
                .take_while(|c| is_id_char(*c))
                .map(char::len_utf8)
                .sum();
            if n >= 4 {
                out.push(i..i + p.len() + n);
                i += p.len() + n;
                continue;
            }
        }
        i += text[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

pub fn contains_internal_id(text: &str) -> bool {
    !find_internal_ids(text).is_empty()
}

/// Replaces each id with `resolve(id)` or, when that has no name, with `fallback`.
pub fn replace_internal_ids(
    text: &str,
    mut resolve: impl FnMut(&str) -> Option<String>,
    fallback: &str,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for r in find_internal_ids(text) {
        out.push_str(&text[last..r.start]);
        match resolve(&text[r.clone()]) {
            Some(name) => out.push_str(&name),
            None => out.push_str(fallback),
        }
        last = r.end;
    }
    out.push_str(&text[last..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_ids_at_word_starts_only() {
        let t = "群 oc_fake_group 里 ou_fake_alex 说了 om_fake_1，snake_ou_case 不算，ou_ 也不算";
        let ids: Vec<&str> = find_internal_ids(t).into_iter().map(|r| &t[r]).collect();
        assert_eq!(ids, ["oc_fake_group", "ou_fake_alex", "om_fake_1"]);
        assert!(!contains_internal_id("没有编码的一句话"));
    }

    #[test]
    fn replaces_with_names_or_fallback() {
        let out = replace_internal_ids(
            "ou_fake_alex 在 oc_fake_unknown 问",
            |id| (id == "ou_fake_alex").then(|| "Alex".to_owned()),
            "某群",
        );
        assert_eq!(out, "Alex 在 某群 问");
    }
}
