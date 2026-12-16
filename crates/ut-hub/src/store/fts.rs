//! Full-text search over `messages_fts` and `memory_fts` (trigram tokenizer).
//!
//! Trigram can only match terms of 3+ characters; a 1–2 character term (common in Chinese: 「排班」「群」)
//! matches nothing. Such terms fall back to a parameterized `LIKE '%…%'` on the base text (G2). Mixed
//! queries use FTS for the long terms and `LIKE` for the short ones, ANDed together. Trigram and `LIKE`
//! are both case-insensitive for ASCII, so the two paths agree on what matches.

use rusqlite::types::Value;
use rusqlite::{Connection, params_from_iter};

/// Minimum term length (in characters) the trigram tokenizer can match.
pub const TRIGRAM_MIN_CHARS: usize = 3;

/// A user query split into FTS-able and `LIKE`-only terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextQuery {
    pub long: Vec<String>,
    pub short: Vec<String>,
}

impl TextQuery {
    /// `None` for a blank query.
    pub fn parse(q: &str) -> Option<Self> {
        let mut long = Vec::new();
        let mut short = Vec::new();
        for term in q.split_whitespace() {
            if term.chars().count() >= TRIGRAM_MIN_CHARS {
                long.push(term.to_owned());
            } else {
                short.push(term.to_owned());
            }
        }
        (!long.is_empty() || !short.is_empty()).then_some(Self { long, short })
    }

    /// FTS5 `MATCH` expression: every long term as a quoted phrase (substring for trigram), implicitly ANDed.
    /// Quoting means user input can never be read as FTS5 syntax (`OR`, `NEAR`, `*`, column filters).
    pub fn fts_match(&self) -> Option<String> {
        if self.long.is_empty() {
            return None;
        }
        Some(
            self.long
                .iter()
                .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    /// `LIKE` patterns for the short terms (escaped with `\`).
    pub fn like_patterns(&self) -> Vec<String> {
        self.short
            .iter()
            .map(|t| format!("%{}%", escape_like(t)))
            .collect()
    }
}

/// Escapes `%`, `_` and `\` for `LIKE … ESCAPE '\'`.
pub fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `messages.id` matching `q`, best FTS rank first, then newest. Optional `surface` filter.
pub fn search_messages(
    conn: &Connection,
    q: &str,
    surface: Option<&str>,
    limit: u32,
) -> rusqlite::Result<Vec<i64>> {
    let Some(query) = TextQuery::parse(q) else {
        return Ok(Vec::new());
    };
    let mut sql = String::from("SELECT m.id FROM messages m");
    let mut args: Vec<Value> = Vec::new();
    let fts = query.fts_match();
    if let Some(expr) = &fts {
        sql.push_str(" JOIN messages_fts ON messages_fts.rowid = m.id WHERE messages_fts MATCH ?");
        args.push(Value::Text(expr.clone()));
    } else {
        sql.push_str(" WHERE 1");
    }
    for pat in query.like_patterns() {
        sql.push_str(" AND m.text LIKE ? ESCAPE '\\'");
        args.push(Value::Text(pat));
    }
    if let Some(s) = surface {
        sql.push_str(" AND m.surface = ?");
        args.push(Value::Text(s.to_owned()));
    }
    sql.push_str(if fts.is_some() {
        " ORDER BY messages_fts.rank, m.ts DESC LIMIT ?"
    } else {
        " ORDER BY m.ts DESC LIMIT ?"
    });
    args.push(Value::Integer(i64::from(limit)));
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args.iter()), |r| r.get(0))?;
    rows.collect()
}

/// `memory_docs.path` matching `q` in title or body, restricted to `visibilities`
/// (caller decides from the bridge token's scope who may see `owner` docs).
pub fn search_memory(
    conn: &Connection,
    q: &str,
    visibilities: &[&str],
    limit: u32,
) -> rusqlite::Result<Vec<String>> {
    memory_matches(conn, q, visibilities, limit, |row| row.get(0))
}

/// Keep ranking, visibility, revision and snippet source in a single SQLite snapshot. Map each
/// match immediately so up to 51 full page bodies never have to be retained by the caller.
pub(crate) fn memory_matches<T>(
    conn: &Connection,
    q: &str,
    visibilities: &[&str],
    limit: u32,
    map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let Some(query) = TextQuery::parse(q) else {
        return Ok(Vec::new());
    };
    if visibilities.is_empty() {
        return Ok(Vec::new());
    }
    let mut sql = String::from(
        "SELECT d.path, COALESCE(d.title, ''), d.visibility, d.commit_sha, memory_fts.body
         FROM memory_fts JOIN memory_docs d ON d.path = memory_fts.path WHERE 1",
    );
    let mut args: Vec<Value> = Vec::new();
    let fts = query.fts_match();
    if let Some(expr) = &fts {
        sql.push_str(" AND memory_fts MATCH ?");
        args.push(Value::Text(expr.clone()));
    }
    for pat in query.like_patterns() {
        sql.push_str(
            " AND (memory_fts.title LIKE ? ESCAPE '\\' OR memory_fts.body LIKE ? ESCAPE '\\')",
        );
        args.push(Value::Text(pat.clone()));
        args.push(Value::Text(pat));
    }
    sql.push_str(" AND d.visibility IN (");
    sql.push_str(&vec!["?"; visibilities.len()].join(","));
    sql.push(')');
    args.extend(visibilities.iter().map(|v| Value::Text((*v).to_owned())));
    sql.push_str(if fts.is_some() {
        " ORDER BY memory_fts.rank, d.updated_at DESC, d.path LIMIT ?"
    } else {
        " ORDER BY d.updated_at DESC, d.path LIMIT ?"
    });
    args.push(Value::Integer(i64::from(limit)));
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt.query_map(params_from_iter(args.iter()), map)?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_by_trigram_length() {
        let q = TextQuery::parse("  排班 助手项目 a\"b\"c ").unwrap();
        assert_eq!(q.long, vec!["助手项目", "a\"b\"c"]);
        assert_eq!(q.short, vec!["排班"]);
        assert_eq!(q.fts_match().unwrap(), "\"助手项目\" \"a\"\"b\"\"c\"");
        assert!(TextQuery::parse("   ").is_none());
    }

    #[test]
    fn like_is_escaped() {
        assert_eq!(escape_like("5%_\\"), "5\\%\\_\\\\");
        let q = TextQuery::parse("%").unwrap();
        assert_eq!(q.like_patterns(), vec!["%\\%%"]);
    }
}
