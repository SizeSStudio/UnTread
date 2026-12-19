//! Owner-managed "Bot auto-send" outbound target allowlist (`bot_outbound_allow:*` in `ut.db` `kv`).
//!
//! Security & design boundaries (user-approved Bot relaxation; `DESIGN §底3.1` / `§底3.2` / `§底3.5`):
//! - Stored solely in `kv` under `bot_outbound_allow:<rule_id>`. No agent MCP tool can write `kv`.
//! - Written only by owner-authenticated paths:
//!   1. `Decision::ApproveAndAllowBot` on an `Identity::Bot` send approval card (Desktop / Android / Feishu owner click).
//!   2. Owner Settings commands (`Command::BotOutboundRuleAdd` / `Toggle` / `Delete`).
//! - Never applies to `Identity::Owner` (Baseline 1 stays untouched across every layer).
//! - Hard safety locks remain unconditional even when a target is allowlisted:
//!   - Feishu `@all` / `@所有人` / `@全体成员` group broadcasts still require approval.
//!   - GitHub / GitLab comments without dedicated bot credentials (`UT_BOT_GH_*` / `UT_BOT_GITLAB_*`) still require approval.
//!   - Runs originated by an untrusted third party (`OriginKind::Other`) never auto-send via this allowlist.
//!   - Agent-supplied `confirm_required: true` still tightens (asks anyway).
//! - D11-safe: wire views carry an opaque deterministic `bot_<16 hex>` rule id and sanitized human display
//!   name, never raw Feishu internal ids (`oc_…` / `ou_…`).

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use ut_protocol::api::views::{BotOutboundRuleView, ChannelKind};

use super::port::resolve_target_ref_in_tx;
use super::{OutboxError, OutboxTarget, git_comment, names_kind, resolve_target_display, tag};
use crate::feishu::internal_id::{contains_internal_id, replace_internal_ids};
use crate::store::{StoreError, WriteTx};

const KV_PREFIX: &str = "bot_outbound_allow:";
/// `:` (0x3A) + 1 = `;` (0x3B): exact range scan without SQL LIKE wildcard pitfalls.
const KV_UPPER: &str = "bot_outbound_allow;";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredBotAllow {
    id: String,
    channel: ChannelKind,
    target_ref: String,
    normalized_key: String,
    target_display: String,
    enabled: bool,
    granted_via: String,
    granted_at: i64,
    updated_at: i64,
}

fn channel_tag(channel: ChannelKind) -> String {
    tag(&channel)
}

/// Canonicalizes a resolved target reference for rule matching:
/// - Feishu chat / DM: exact internal ref (`oc_…` / `ou_…`), so renaming a group does not break the rule.
/// - GitHub / GitLab comments: normalized repository path (`owner/repo` or `host/group/repo`, stripping `#N` / `!N`).
/// - Email (disallowed for Bot, kept deterministic): trimmed lowercase recipients.
pub fn normalize_target_key(channel: ChannelKind, target_ref: &str) -> String {
    let trimmed = target_ref.trim();
    match channel {
        ChannelKind::FeishuChat | ChannelKind::FeishuDm => trimmed.to_owned(),
        ChannelKind::GithubComment | ChannelKind::GitlabComment => {
            let without_hash = trimmed.split_once('#').map_or(trimmed, |(l, _)| l);
            let repo = without_hash
                .split_once('!')
                .map_or(without_hash, |(l, _)| l)
                .trim()
                .trim_end_matches('/');
            repo.to_ascii_lowercase()
        }
        ChannelKind::Email => {
            let mut parts: Vec<String> = trimmed
                .split(',')
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            parts.sort();
            parts.dedup();
            parts.join(", ")
        }
    }
}

/// Deterministic opaque rule identifier (`bot_<16 hex>`), never embedding raw internal ids.
pub fn rule_id_for(channel: ChannelKind, target_ref: &str) -> String {
    let key = normalize_target_key(channel, target_ref);
    let mut hasher = Sha256::new();
    hasher.update(channel_tag(channel).as_bytes());
    hasher.update(b"\n");
    hasher.update(key.as_bytes());
    let hex = hex::encode(hasher.finalize());
    format!("bot_{}", &hex[..16])
}

fn kv_key(rule_id: &str) -> String {
    format!("{KV_PREFIX}{rule_id}")
}

fn valid_rule_id(rule_id: &str) -> bool {
    let Some(rest) = rule_id.strip_prefix("bot_") else {
        return false;
    };
    rest.len() == 16 && rest.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sanitize_display(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "未命名目标".to_owned();
    }
    let clean = replace_internal_ids(trimmed, |_| None, "[已隐藏]");
    if clean.trim().is_empty() || clean == "[已隐藏]" {
        "未命名目标".to_owned()
    } else {
        clean
    }
}

fn view_from_stored(conn: &Connection, stored: &StoredBotAllow) -> BotOutboundRuleView {
    let live_display = if names_kind(stored.channel).is_some() {
        resolve_target_display(conn, None, stored.channel, &stored.target_ref)
            .ok()
            .filter(|s| !s.trim().is_empty() && !contains_internal_id(s))
    } else {
        None
    };
    let target_display = sanitize_display(live_display.as_deref().unwrap_or(&stored.target_display));
    let blocked_missing_bot_creds = matches!(
        stored.channel,
        ChannelKind::GithubComment | ChannelKind::GitlabComment
    ) && !git_comment::has_bot_credentials(stored.channel);
    BotOutboundRuleView {
        id: stored.id.clone(),
        channel: stored.channel,
        target_display,
        enabled: stored.enabled,
        granted_via: stored.granted_via.clone(),
        updated_at: stored.updated_at,
        blocked_missing_bot_creds,
    }
}

/// Returns `true` when the owner has an active (`enabled = true`) Bot auto-send rule for `(channel, target_ref)`.
pub fn is_allowed(
    conn: &Connection,
    channel: ChannelKind,
    target_ref: &str,
) -> Result<bool, StoreError> {
    if channel == ChannelKind::Email {
        return Ok(false);
    }
    let normalized = normalize_target_key(channel, target_ref);
    if normalized.is_empty() {
        return Ok(false);
    }
    let id = rule_id_for(channel, target_ref);
    let raw: Option<String> = conn
        .query_row(
            "SELECT value_json FROM kv WHERE key = ?1",
            params![kv_key(&id)],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(false);
    };
    let Ok(stored) = serde_json::from_str::<StoredBotAllow>(&raw) else {
        return Ok(false);
    };
    Ok(stored.enabled
        && stored.channel == channel
        && stored.normalized_key == normalized)
}

/// Upserts an enabled Bot auto-send rule for `(channel, target_ref)` inside an owner transaction.
pub fn grant_in_tx(
    tx: &WriteTx<'_>,
    channel: ChannelKind,
    target_ref: &str,
    target_display: &str,
    granted_via: &str,
) -> Result<BotOutboundRuleView, StoreError> {
    let normalized = normalize_target_key(channel, target_ref);
    let id = rule_id_for(channel, target_ref);
    let now = tx.now();
    let stored_ref = match channel {
        ChannelKind::GithubComment | ChannelKind::GitlabComment => normalized.clone(),
        _ => target_ref.trim().to_owned(),
    };
    let display = match channel {
        ChannelKind::GithubComment | ChannelKind::GitlabComment => sanitize_display(&normalized),
        _ => sanitize_display(target_display),
    };
    let existing: Option<StoredBotAllow> = tx
        .query_row(
            "SELECT value_json FROM kv WHERE key = ?1",
            params![kv_key(&id)],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .and_then(|s| serde_json::from_str(&s).ok());
    let record = StoredBotAllow {
        id: id.clone(),
        channel,
        target_ref: stored_ref,
        normalized_key: normalized,
        target_display: display,
        enabled: true,
        granted_via: granted_via.to_owned(),
        granted_at: existing.as_ref().map_or(now, |e| e.granted_at),
        updated_at: now,
    };
    tx.execute(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![kv_key(&id), serde_json::to_string(&record)?, now],
    )?;
    Ok(view_from_stored(tx, &record))
}

/// Adds or re-enables a Bot auto-send rule from Settings using a human-readable target name or repo path.
pub fn add_by_target_in_tx(
    tx: &WriteTx<'_>,
    channel: ChannelKind,
    target: &str,
    owner_ref: Option<&str>,
) -> Result<BotOutboundRuleView, OutboxError> {
    if channel == ChannelKind::Email {
        return Err(OutboxError::Invalid(
            "机器人名义不支持发送邮件，请改用飞书或 Git 评论渠道".into(),
        ));
    }
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(OutboxError::Invalid("目标名称不能为空".into()));
    }
    if trimmed.contains(['\r', '\n']) {
        return Err(OutboxError::Invalid("目标名称不能包含换行或控制字符".into()));
    }
    let (target_ref, target_display) = match channel {
        ChannelKind::FeishuChat | ChannelKind::FeishuDm => {
            let resolved = resolve_target_ref_in_tx(
                tx,
                channel,
                &OutboxTarget::Name(trimmed.to_owned()),
                owner_ref,
            )
            .map_err(|e| OutboxError::Invalid(e.to_string()))?;
            let display = resolve_target_display(tx, None, channel, &resolved)?;
            (resolved, display)
        }
        ChannelKind::GithubComment | ChannelKind::GitlabComment => {
            if contains_internal_id(trimmed) {
                return Err(OutboxError::Invalid("仓库路径不能包含内部 ID".into()));
            }
            let repo = normalize_target_key(channel, trimmed);
            let segs: Vec<&str> = repo.split('/').collect();
            let valid_repo = segs.len() >= 2
                && segs.len() <= 8
                && segs.iter().all(|s| {
                    !s.is_empty()
                        && !s.starts_with('-')
                        && *s != "."
                        && *s != ".."
                        && s.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')
                        })
                });
            if !valid_repo {
                return Err(OutboxError::Invalid(
                    "请输入有效的仓库路径，例如 owner/repo 或 host/group/repo".into(),
                ));
            }
            (repo.clone(), repo)
        }
        ChannelKind::Email => unreachable!(),
    };
    grant_in_tx(tx, channel, &target_ref, &target_display, "settings").map_err(OutboxError::Store)
}

/// Toggles `enabled` on an existing Bot auto-send rule. Returns `None` if no such rule exists.
pub fn set_enabled_in_tx(
    tx: &WriteTx<'_>,
    rule_id: &str,
    enabled: bool,
) -> Result<Option<BotOutboundRuleView>, OutboxError> {
    if !valid_rule_id(rule_id) {
        return Ok(None);
    }
    let key = kv_key(rule_id);
    let raw: Option<String> = tx
        .query_row("SELECT value_json FROM kv WHERE key = ?1", params![key], |r| {
            r.get(0)
        })
        .optional()
        .map_err(StoreError::from)?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let mut record: StoredBotAllow = serde_json::from_str(&raw).map_err(StoreError::from)?;
    record.enabled = enabled;
    record.updated_at = tx.now();
    tx.execute(
        "UPDATE kv SET value_json = ?2, updated_at = ?3 WHERE key = ?1",
        params![key, serde_json::to_string(&record).map_err(StoreError::from)?, record.updated_at],
    )
    .map_err(StoreError::from)?;
    Ok(Some(view_from_stored(tx, &record)))
}

/// Removes a Bot auto-send rule permanently. Returns `true` if a rule was deleted.
pub fn delete_in_tx(tx: &WriteTx<'_>, rule_id: &str) -> Result<bool, OutboxError> {
    if !valid_rule_id(rule_id) {
        return Ok(false);
    }
    let changed = tx
        .execute("DELETE FROM kv WHERE key = ?1", params![kv_key(rule_id)])
        .map_err(StoreError::from)?;
    Ok(changed > 0)
}

/// Lists all Bot auto-send rules sorted by most recently updated first (never exposing internal ids).
pub fn list_rules(conn: &Connection) -> Result<Vec<BotOutboundRuleView>, StoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT value_json FROM kv WHERE key >= ?1 AND key < ?2",
    )?;
    let rows = stmt
        .query_map(params![KV_PREFIX, KV_UPPER], |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for raw in rows {
        let Ok(stored) = serde_json::from_str::<StoredBotAllow>(&raw) else {
            continue;
        };
        if stored.channel == ChannelKind::Email {
            continue;
        }
        out.push(view_from_stored(conn, &stored));
    }
    out.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.target_display.cmp(&b.target_display))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, StoreOptions};

    fn test_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        (dir, store)
    }

    #[test]
    fn normalize_target_key_handles_feishu_and_git_repos() {
        assert_eq!(
            normalize_target_key(ChannelKind::FeishuChat, " oc_chat_1 "),
            "oc_chat_1"
        );
        assert_eq!(
            normalize_target_key(ChannelKind::GithubComment, "Example-Org/Harbor-Roster#41"),
            "example-org/harbor-roster"
        );
        assert_eq!(
            normalize_target_key(ChannelKind::GitlabComment, "git.example/Team/App!12"),
            "git.example/team/app"
        );
    }

    #[tokio::test]
    async fn grant_toggle_delete_and_live_rename_stay_d11_safe() {
        let (_dir, store) = test_store();
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO names(kind, ref, display, updated_at) VALUES ('chat', 'oc_a1b2c3d4', '排班助手群', 100)",
                    [],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();

        let added = store
            .write(|tx| add_by_target_in_tx(tx, ChannelKind::FeishuChat, "排班助手群", None))
            .await
            .unwrap();
        assert!(added.id.starts_with("bot_"));
        assert!(!added.id.contains("oc_"));
        assert_eq!(added.target_display, "排班助手群");
        assert!(added.enabled);
        assert_eq!(added.granted_via, "settings");

        // Matches the resolved Feishu chat id.
        let allowed = store
            .read(|c| is_allowed(c, ChannelKind::FeishuChat, "oc_a1b2c3d4"))
            .await
            .unwrap();
        assert!(allowed);

        // Renaming the Feishu group preserves matching AND refreshes the display name on list.
        store
            .write(|tx| {
                tx.execute(
                    "UPDATE names SET display = '港口排班协作群', updated_at = 200 WHERE kind = 'chat' AND ref = 'oc_a1b2c3d4'",
                    [],
                )?;
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
        let listed = store.read(list_rules).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].target_display, "港口排班协作群");
        assert!(
            store
                .read(|c| is_allowed(c, ChannelKind::FeishuChat, "oc_a1b2c3d4"))
                .await
                .unwrap()
        );

        // Toggling off disables auto-send without deleting the entry.
        let toggled = store
            .write({
                let id = added.id.clone();
                move |tx| set_enabled_in_tx(tx, &id, false)
            })
            .await
            .unwrap()
            .expect("rule should exist");
        assert!(!toggled.enabled);
        assert!(
            !store
                .read(|c| is_allowed(c, ChannelKind::FeishuChat, "oc_a1b2c3d4"))
                .await
                .unwrap()
        );

        // Deleting removes it completely.
        let deleted = store
            .write({
                let id = added.id.clone();
                move |tx| delete_in_tx(tx, &id)
            })
            .await
            .unwrap();
        assert!(deleted);
        assert!(store.read(list_rules).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn email_is_refused_and_git_repo_matches_any_issue_number() {
        let (_dir, store) = test_store();
        let err = store
            .write(|tx| add_by_target_in_tx(tx, ChannelKind::Email, "a@example.com", None))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("邮件"), "{err}");

        let rule = store
            .write(|tx| {
                add_by_target_in_tx(
                    tx,
                    ChannelKind::GithubComment,
                    "example-org/harbor-roster#41",
                    None,
                )
            })
            .await
            .unwrap();
        assert_eq!(rule.target_display, "example-org/harbor-roster");
        assert!(
            store
                .read(|c| is_allowed(c, ChannelKind::GithubComment, "example-org/harbor-roster#99"))
                .await
                .unwrap()
        );
    }
}
