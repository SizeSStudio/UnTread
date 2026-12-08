//! `ut-kb`: pure-Rust federated 5-primitive knowledge base (`docs/tech/12-rust-migration.md` G2, G3, G4).
//!
//! Feature boundary:
//! - `readonly`: query, tokenization, config types, and Vault read helpers (the ONLY surface `ut-hub` links).
//! - `full`: 3-phase parallel ingest, native HTML/Office/PDF extraction, 4 built-in online sources, sync, and CLI.

/// Vault envelope streaming chunk size inherited from `ut-protocol` (`G4`).
pub const VAULT_STREAM_CHUNK_BYTES: usize = ut_protocol::STREAM_CHUNK_BYTES;

pub mod tokenize {
    //! Byte-for-byte port of `kb/src/tokenize.ts` (`cjkTokenize` & `estimateTokens`) required by Guardrail `G3`
    //! so existing `kb.db` `chunks_fts` rows remain searchable in-place without reindexing.

    #[inline]
    fn is_ascii_word_start(b: u8) -> bool {
        b.is_ascii_lowercase() || b.is_ascii_digit()
    }

    #[inline]
    fn is_ascii_word_cont(b: u8) -> bool {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
    }

    #[inline]
    fn is_bmp_cjk(c: char) -> bool {
        ('\u{4e00}'..='\u{9fff}').contains(&c)
    }

    /// Matches `kb/src/tokenize.ts` `cjkTokenize(input)` byte-for-byte:
    /// 1. Lowercases ASCII/Unicode and extracts `/[a-z0-9][a-z0-9_\-.]{1,}/g` runs first;
    /// 2. Appends `/[\u4e00-\u9fff]+/g` runs as single chars (length 1) or overlapping CJK bigrams.
    pub fn cjk_tokenize(input: &str) -> String {
        let lower = input.to_lowercase();
        let bytes = lower.as_bytes();
        let mut toks: Vec<String> = Vec::new();

        let mut i = 0;
        while i < bytes.len() {
            if is_ascii_word_start(bytes[i]) {
                let start = i;
                i += 1;
                while i < bytes.len() && is_ascii_word_cont(bytes[i]) {
                    i += 1;
                }
                if i - start >= 2 {
                    toks.push(lower[start..i].to_owned());
                }
            } else {
                i += 1;
            }
        }

        let mut cjk_run: Vec<char> = Vec::new();
        let flush_run = |run: &mut Vec<char>, out: &mut Vec<String>| {
            if run.is_empty() {
                return;
            }
            if run.len() == 1 {
                out.push(run[0].to_string());
            } else {
                for pair in run.windows(2) {
                    let mut s = String::with_capacity(6);
                    s.push(pair[0]);
                    s.push(pair[1]);
                    out.push(s);
                }
            }
            run.clear();
        };

        for ch in lower.chars() {
            if is_bmp_cjk(ch) {
                cjk_run.push(ch);
            } else {
                flush_run(&mut cjk_run, &mut toks);
            }
        }
        flush_run(&mut cjk_run, &mut toks);

        toks.join(" ")
    }

    /// Rough bilingual token estimator matching `kb/src/tokenize.ts` `estimateTokens`.
    pub fn estimate_tokens(text: &str) -> usize {
        if text.is_empty() {
            return 0;
        }
        let mut total_utf16 = 0usize;
        let mut cjk = 0usize;
        for ch in text.chars() {
            let len16 = ch.len_utf16();
            total_utf16 += len16;
            if is_bmp_cjk(ch) {
                cjk += 1;
            }
        }
        let ascii = total_utf16.saturating_sub(cjk);
        ((cjk as f64) * 0.72 + (ascii as f64) * 0.28).ceil() as usize
    }
}

/// Write/ingest surface compiled ONLY when `feature = "full"` is active (`ut-hub` cannot call this).
#[cfg(feature = "full")]
pub mod ingest {
    /// Built-in native online source identifiers replacing `kb/plugins/*.mjs` (`G2`).
    pub const BUILTIN_ONLINE_SOURCES: [&str; 4] = ["feishu", "git-remote", "jira", "sdlc"];
}

#[cfg(test)]
mod tests {
    use super::tokenize::{cjk_tokenize, estimate_tokens};

    #[test]
    fn cjk_tokenize_matches_ts_reference_behavior() {
        assert_eq!(
            cjk_tokenize("UnTread v0.30 联邦知识库 a b-1"),
            "untread v0.30 b-1 联邦 邦知 知识 识库"
        );
        assert_eq!(cjk_tokenize("悟"), "悟");
        assert_eq!(estimate_tokens(""), 0);
        assert!(estimate_tokens("联邦知识库 Rust rewrite") > 0);
    }
}
