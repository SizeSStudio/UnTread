//! Mail accounts. `lark_cli`: the owner's Feishu mailbox through `lark-cli` (read-only commands only):
//!
//! 1. `mail +triage --as user --format json --mailbox <m> --max <n>` lists recent messages (stdout JSON;
//!    the CLI's `tip:` lines go to stderr and are ignored);
//! 2. senders in `exclude_senders` and messages already in the KB (`feishu:mail:<id>`) are dropped, so an
//!    old body is never fetched twice;
//! 3. `mail +messages --as user --format json --html=false --mailbox <m> --message-ids <ids>` fetches the
//!    rest, 20 at a time, as plain text.
//!
//! Work mail may be attributed to a project (subject/preview mentions it) and then shows on its timeline;
//! personal mail goes to `personal:mail` as `private_self`. `imap`/`gmail` accounts report "not
//! implemented" until a reader exists.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use super::config::MailAccountKind;
use super::digest;
use super::exec::{CmdError, CmdSpec, run as run_cmd};
use super::kb_writer::{SourceItem, existing_artifact_ids};
use super::mail_lifecycle::{
    MailRecord, OwnerIdentity, ingest_mail_records, load_owner_identity_from_hub,
    load_recent_kb_work_mails,
};
use super::{
    MailAccountConfig, SourceDomain, SourceStatus, SourcesContext, SyncLine, mail_status_key,
};
use crate::kb::timeline::parse_ts;

fn resolve_tz() -> jiff::tz::TimeZone {
    if let Ok(name) = std::env::var("UT_TZ") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            match jiff::tz::TimeZone::get(trimmed) {
                Ok(tz) => return tz,
                Err(e) => {
                    tracing::warn!(tz = trimmed, error = %e, "UT_TZ is not a usable time zone; falling back to system zone");
                }
            }
        }
    }
    jiff::tz::TimeZone::system()
}

const TIMEOUT: Duration = Duration::from_secs(30);
const FETCH_BATCH: usize = 20;
const PREVIEW_CHARS: usize = 280;

/// One row of `+triage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageEntry {
    pub message_id: String,
    pub from: String,
    pub subject: String,
}

pub fn artifact_id(message_id: &str) -> String {
    format!("feishu:mail:{message_id}")
}

/// A field that may be a string, `{name, email|address}`, or a list of those.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.trim().to_owned(),
        Value::Array(a) => a
            .iter()
            .map(text_of)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        Value::Object(o) => {
            let pick = |keys: &[&str]| {
                keys.iter()
                    .find_map(|k| o.get(*k).and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            };
            let name = pick(&["name", "display_name", "mail_name"]);
            let addr = pick(&["email", "address", "mail_address", "mail"]);
            match (name, addr) {
                (Some(n), Some(a)) if n != a => format!("{n} <{a}>"),
                (Some(n), _) => n.to_owned(),
                (None, Some(a)) => a.to_owned(),
                (None, None) => String::new(),
            }
        }
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key).map(text_of).unwrap_or_default()
}

/// `+triage` stdout → entries (rows without a message id are dropped).
pub fn parse_triage(stdout: &str) -> Result<Vec<TriageEntry>, String> {
    let v: Value =
        serde_json::from_str(stdout.trim()).map_err(|e| format!("+triage: not JSON ({e})"))?;
    let list = v
        .get("messages")
        .or_else(|| v.get("data").and_then(|d| d.get("messages")))
        .and_then(Value::as_array)
        .ok_or("+triage: no `messages` list")?;
    Ok(list
        .iter()
        .filter_map(|m| {
            let id = str_field(m, "message_id");
            (!id.is_empty()).then(|| TriageEntry {
                message_id: id,
                from: str_field(m, "from"),
                subject: str_field(m, "subject"),
            })
        })
        .collect())
}

/// `+messages` stdout → message objects (`data.messages`, or a top-level `messages`).
pub fn parse_messages(stdout: &str) -> Result<Vec<Value>, String> {
    let v: Value =
        serde_json::from_str(stdout.trim()).map_err(|e| format!("+messages: not JSON ({e})"))?;
    if v.get("ok").and_then(Value::as_bool) == Some(false) {
        return Err("+messages: ok=false".into());
    }
    let list = v
        .get("data")
        .and_then(|d| d.get("messages"))
        .or_else(|| v.get("messages"))
        .and_then(Value::as_array)
        .ok_or("+messages: no `messages` list")?;
    Ok(list.clone())
}

pub fn excluded(from: &str, exclude: &[String]) -> bool {
    let from = from.to_lowercase();
    exclude
        .iter()
        .map(|e| e.trim().to_lowercase())
        .any(|e| !e.is_empty() && from.contains(&e))
}

/// One fetched message → a KB item (markdown: header lines, then the plain text).
pub fn message_item(account: &MailAccountConfig, m: &Value) -> Option<SourceItem> {
    let id = str_field(m, "message_id");
    if id.is_empty() {
        return None;
    }
    let subject = str_field(m, "subject");
    let title = if subject.is_empty() {
        "(no subject)".to_owned()
    } else {
        subject.clone()
    };
    let from = str_field(m, "head_from");
    let from = if from.is_empty() {
        str_field(m, "from")
    } else {
        from
    };
    let to = str_field(m, "to");
    let cc = str_field(m, "cc");
    let date = str_field(m, "date_formatted");
    let ts_ms = m
        .get("internal_date")
        .map(text_of)
        .and_then(|s| parse_ts(&s))
        .or_else(|| parse_ts(&date));
    let plain = str_field(m, "body_plain_text");
    let preview = str_field(m, "body_preview");
    let attachments: Vec<String> = m
        .get("attachments")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|x| match x {
                    Value::Object(o) => ["filename", "file_name", "name"]
                        .iter()
                        .find_map(|k| o.get(*k).and_then(Value::as_str))
                        .unwrap_or("")
                        .trim()
                        .to_owned(),
                    other => text_of(other),
                })
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut body = format!("# {title}\n\n");
    for (k, v) in [("From", &from), ("To", &to), ("Cc", &cc), ("Date", &date)] {
        if !v.is_empty() {
            body.push_str(&format!("{k}: {v}\n"));
        }
    }
    if !attachments.is_empty() {
        body.push_str(&format!("Attachments: {}\n", attachments.join(", ")));
    }
    let text = if plain.trim().is_empty() {
        &preview
    } else {
        &plain
    };
    body.push('\n');
    body.push_str(text.trim());
    let summary = digest::distill_summary(&title, text, &preview, PREVIEW_CHARS);
    Some(SourceItem {
        id: artifact_id(&id),
        kind: "feishu_mail".into(),
        title,
        summary,
        body,
        url: None,
        ts_ms,
        domain: account.domain,
        project_hint: None,
        category: None,
        emit_project_event: true,
        sender_name: (!from.is_empty()).then_some(from),
        message_id: Some(id),
        ..Default::default()
    })
}

fn lark_spec(account: &MailAccountConfig, home: &Path, args: Vec<String>) -> CmdSpec {
    CmdSpec::new(account.bin(), args, TIMEOUT).env("HOME", home.display().to_string())
}

fn cmd_error(what: &str, e: CmdError) -> String {
    match e {
        CmdError::Failed { code, stderr } => {
            // The CLI's advisory `tip:` lines are noise in an error.
            let tail: Vec<&str> = stderr
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.to_ascii_lowercase().starts_with("tip:"))
                .collect();
            format!("{what}: exited with {code:?}: {}", tail.join(" "))
        }
        other => format!("{what}: {other}"),
    }
}

fn field_addrs(v: &Value, key: &str) -> Vec<String> {
    match v.get(key) {
        Some(Value::Array(arr)) => arr.iter().map(text_of).filter(|s| !s.is_empty()).collect(),
        Some(other) => {
            let s = text_of(other);
            if s.is_empty() {
                Vec::new()
            } else {
                s.split(',')
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(str::to_owned)
                    .collect()
            }
        }
        None => Vec::new(),
    }
}

fn sender_parts(m: &Value) -> (String, String) {
    let raw = m.get("head_from").or_else(|| m.get("from"));
    if let Some(Value::Object(o)) = raw {
        let name = ["name", "display_name", "mail_name"]
            .iter()
            .find_map(|k| o.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_owned();
        let addr = ["mail_address", "email", "address", "mail"]
            .iter()
            .find_map(|k| o.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        return (name, addr);
    }
    let text = raw.map(text_of).unwrap_or_default();
    if let (Some(lt), Some(gt)) = (text.find('<'), text.rfind('>'))
        && lt < gt
    {
        return (
            text[..lt].trim().trim_matches('"').to_owned(),
            text[lt + 1..gt].trim().to_ascii_lowercase(),
        );
    }
    if text.contains('@') {
        (String::new(), text.to_ascii_lowercase())
    } else {
        (text, String::new())
    }
}

fn attachment_names(m: &Value) -> Vec<String> {
    m.get("attachments")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter(|x| !x.get("is_inline").and_then(Value::as_bool).unwrap_or(false))
                .map(|x| match x {
                    Value::Object(o) => ["filename", "file_name", "name"]
                        .iter()
                        .find_map(|k| o.get(*k).and_then(Value::as_str))
                        .unwrap_or("")
                        .trim()
                        .to_owned(),
                    other => text_of(other),
                })
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn mail_record_from_json(
    m: &Value,
    kb_db: &Path,
    default_folder: &str,
) -> Option<MailRecord> {
    let id = str_field(m, "message_id");
    if id.is_empty() {
        return None;
    }
    let (from_name, from_addr) = sender_parts(m);
    let subject = {
        let s = str_field(m, "subject");
        if s.is_empty() {
            "(no subject)".to_owned()
        } else {
            s
        }
    };
    let thread_id = {
        let t = str_field(m, "thread_id");
        if t.is_empty() {
            super::mail_lifecycle::canonical_subject_thread_key(&subject, &id)
        } else {
            t
        }
    };
    let folder = {
        let f = str_field(m, "folder_id");
        if f.is_empty() {
            default_folder.to_owned()
        } else {
            f
        }
    };
    let date = str_field(m, "date_formatted");
    let ts_ms = m
        .get("internal_date")
        .map(text_of)
        .and_then(|s| parse_ts(&s))
        .or_else(|| parse_ts(&date))
        .unwrap_or_else(crate::store::now_ms);
    let plain = str_field(m, "body_plain_text");
    let preview = str_field(m, "body_preview");
    let body = if plain.trim().is_empty() {
        preview
    } else {
        plain
    };
    let unread = m
        .get("label_ids")
        .and_then(Value::as_array)
        .is_some_and(|labels| {
            labels
                .iter()
                .any(|l| l.as_str().is_some_and(|s| s.eq_ignore_ascii_case("UNREAD")))
        });
    let aid = artifact_id(&id);
    let archive = digest::archive_file_path(
        kb_db,
        "work:main",
        "feishu_mail",
        ts_ms / 1000,
        &aid,
        &subject,
    );
    let source_path = archive.is_file().then(|| archive.display().to_string());
    Some(MailRecord {
        message_id: id,
        thread_id,
        folder,
        from_name,
        from_addr,
        to: field_addrs(m, "to"),
        cc: field_addrs(m, "cc"),
        subject,
        body,
        ts_ms,
        attachments: attachment_names(m),
        unread,
        source_path,
    })
}

async fn resolve_owner_email(
    ctx: &SourcesContext,
    a: &MailAccountConfig,
    home: &Path,
    mailbox: &str,
) -> Option<String> {
    let key = format!("source.mail.{}.owner_email", a.id);
    if let Some(cached) = ctx.kv_get(&key).await
        && let Ok(email) = serde_json::from_str::<String>(&cached)
        && email.contains('@')
    {
        return Some(email);
    }
    let out = run_cmd(&lark_spec(
        a,
        home,
        vec![
            "mail".into(),
            "user_mailboxes".into(),
            "profile".into(),
            "--as".into(),
            "user".into(),
            "--format".into(),
            "json".into(),
            "--params".into(),
            serde_json::json!({"user_mailbox_id": mailbox}).to_string(),
        ],
    ))
    .await
    .ok()?;
    let v: Value = serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).ok()?;
    let email = v
        .get("data")
        .and_then(|d| d.get("primary_email_address"))
        .or_else(|| v.get("primary_email_address"))
        .and_then(Value::as_str)?
        .trim()
        .to_ascii_lowercase();
    if email.contains('@') {
        if let Ok(encoded) = serde_json::to_string(&email) {
            ctx.kv_set(&key, encoded).await;
        }
        return Some(email);
    }
    None
}

async fn fetch_sent_lifecycle_records(
    ctx: &SourcesContext,
    a: &MailAccountConfig,
    home: &Path,
    mailbox: &str,
    owner: &OwnerIdentity,
) -> Vec<MailRecord> {
    let Ok(out) = run_cmd(&lark_spec(
        a,
        home,
        vec![
            "mail".into(),
            "+triage".into(),
            "--as".into(),
            "user".into(),
            "--format".into(),
            "json".into(),
            "--folder".into(),
            "SENT".into(),
            "--mailbox".into(),
            mailbox.to_owned(),
            "--max".into(),
            "20".into(),
        ],
    ))
    .await
    else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(String::from_utf8_lossy(&out.stdout).trim()) else {
        return Vec::new();
    };
    let Some(list) = v
        .get("messages")
        .or_else(|| v.get("data").and_then(|d| d.get("messages")))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let owner_addr = owner.emails.iter().next().cloned().unwrap_or_default();
    let mut records = Vec::new();
    for row in list {
        let folder = str_field(row, "folder");
        // Guard against mocks that ignore `--folder SENT` and return INBOX rows.
        if !folder.is_empty() && !folder.eq_ignore_ascii_case("SENT") {
            continue;
        }
        let message_id = str_field(row, "message_id");
        if message_id.is_empty() {
            continue;
        }
        let subject = str_field(row, "subject");
        let thread_id = {
            let raw = str_field(row, "thread_id");
            if raw.is_empty() {
                super::mail_lifecycle::canonical_subject_thread_key(&subject, &message_id)
            } else {
                raw
            }
        };
        let ts_ms = row
            .get("internal_date")
            .map(text_of)
            .and_then(|s| parse_ts(&s))
            .or_else(|| parse_ts(&str_field(row, "date")))
            .unwrap_or_else(crate::store::now_ms);
        records.push(MailRecord {
            message_id,
            thread_id,
            folder: "SENT".into(),
            from_name: String::new(),
            from_addr: owner_addr.clone(),
            to: Vec::new(),
            cc: Vec::new(),
            subject,
            body: String::new(),
            ts_ms,
            attachments: Vec::new(),
            unread: false,
            source_path: None,
        });
    }
    let _ = ctx;
    records
}

async fn lark_pass(
    ctx: &SourcesContext,
    a: &MailAccountConfig,
    status: &mut SourceStatus,
) -> Result<(), String> {
    let home = a
        .lark_cli_home
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .map_or_else(|| ctx.lark_cli_home.clone(), PathBuf::from);
    let mailbox = a.mailbox().to_owned();
    let triage = run_cmd(&lark_spec(
        a,
        &home,
        [
            "mail",
            "+triage",
            "--as",
            "user",
            "--format",
            "json",
            "--mailbox",
        ]
        .into_iter()
        .map(String::from)
        .chain([mailbox.clone(), "--max".into(), a.max_fetch().to_string()])
        .collect(),
    ))
    .await
    .map_err(|e| cmd_error("+triage", e))?;
    let entries = parse_triage(&String::from_utf8_lossy(&triage.stdout))?;
    status.fetched = entries.len() as u64;
    let wanted: Vec<&TriageEntry> = entries
        .iter()
        .filter(|e| !excluded(&e.from, &a.exclude_senders))
        .collect();
    status.skipped += (entries.len() - wanted.len()) as u64;
    let ids: Vec<String> = wanted.iter().map(|e| artifact_id(&e.message_id)).collect();
    let kb = ctx.kb_db.clone();
    let have = tokio::task::spawn_blocking(move || existing_artifact_ids(&kb, &ids))
        .await
        .unwrap_or_default();
    let new: Vec<&str> = wanted
        .iter()
        .filter(|e| !have.contains(&artifact_id(&e.message_id)))
        .map(|e| e.message_id.as_str())
        .collect();
    status.skipped += (wanted.len() - new.len()) as u64;
    let mut errors = Vec::new();
    let mut lifecycle_records: Vec<MailRecord> = Vec::new();
    for batch in new.chunks(FETCH_BATCH) {
        let args: Vec<String> = [
            "mail",
            "+messages",
            "--as",
            "user",
            "--format",
            "json",
            "--html=false",
            "--mailbox",
        ]
        .into_iter()
        .map(String::from)
        .chain([mailbox.clone(), "--message-ids".into(), batch.join(",")])
        .collect();
        let out = match run_cmd(&lark_spec(a, &home, args)).await {
            Ok(o) => o,
            Err(e) => {
                errors.push(cmd_error("+messages", e));
                continue;
            }
        };
        let msgs = match parse_messages(&String::from_utf8_lossy(&out.stdout)) {
            Ok(m) => m,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let filtered: Vec<&Value> = msgs
            .iter()
            .filter(|m| !excluded(&str_field(m, "head_from"), &a.exclude_senders))
            .collect();
        let items: Vec<SourceItem> = filtered.iter().filter_map(|m| message_item(a, m)).collect();
        match ctx.apply(items).await {
            Ok(r) => status.written(&r),
            Err(e) => errors.push(format!("write: {e}")),
        }
        if a.domain == SourceDomain::Work {
            for m in filtered {
                if let Some(rec) = mail_record_from_json(m, &ctx.kb_db, "INBOX") {
                    lifecycle_records.push(rec);
                }
            }
        }
    }

    // Work mail lifecycle: route actionable mail (contract reviews, hard deadlines) into
    // `ut.db` `events` + `waiting`, check SENT replies for `reply -> watch`, and run a
    // one-time 14-day KB backfill so recent mails already in KB before upgrade are not missed.
    if a.domain == SourceDomain::Work
        && let Some(hub) = ctx.hub.clone()
    {
        let owner_email = resolve_owner_email(ctx, a, &home, &mailbox).await;
        let hub_for_id = hub.clone();
        let owner = tokio::task::spawn_blocking(move || {
            load_owner_identity_from_hub(&hub_for_id, owner_email.as_deref())
        })
        .await
        .unwrap_or_default();

        let backfill_key = format!("source.mail.{}.lifecycle_backfill_v2", a.id);
        let needs_backfill = ctx.kv_get(&backfill_key).await.is_none();
        let mut backfill_ok = true;
        if needs_backfill {
            let kb_path = ctx.kb_db.clone();
            match tokio::task::spawn_blocking(move || load_recent_kb_work_mails(&kb_path)).await {
                Ok(Ok(backfilled)) => lifecycle_records.extend(backfilled),
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "mail lifecycle KB backfill query failed; will retry next sync");
                    backfill_ok = false;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "mail lifecycle KB backfill worker failed; will retry next sync");
                    backfill_ok = false;
                }
            }
        }

        let sent_records = fetch_sent_lifecycle_records(ctx, a, &home, &mailbox, &owner).await;
        lifecycle_records.extend(sent_records);

        if !lifecycle_records.is_empty() {
            let tz = resolve_tz();
            let res = tokio::task::spawn_blocking(move || {
                ingest_mail_records(&hub, &lifecycle_records, &owner, &tz)
            })
            .await;
            match res {
                Ok(Ok(rep)) => {
                    if rep.created + rep.reopened + rep.transitioned_watch + rep.queued_triage > 0 {
                        tracing::info!(
                            account = %a.id,
                            created = rep.created,
                            updated = rep.updated,
                            reopened = rep.reopened,
                            watched = rep.transitioned_watch,
                            queued_triage = rep.queued_triage,
                            "mail lifecycle synced"
                        );
                    }
                    if needs_backfill && backfill_ok {
                        ctx.kv_set(&backfill_key, "true".into()).await;
                    }
                }
                Ok(Err(e)) => tracing::warn!(error = %e, "mail lifecycle ingest failed"),
                Err(e) => tracing::warn!(error = %e, "mail lifecycle worker failed"),
            }
        } else if needs_backfill && backfill_ok {
            ctx.kv_set(&backfill_key, "true".into()).await;
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

pub async fn run_account(ctx: &SourcesContext, a: &MailAccountConfig) -> SyncLine {
    let mut status = SourceStatus::started();
    let mut errors = Vec::new();
    match a.kind {
        MailAccountKind::LarkCli => {
            if let Err(e) = lark_pass(ctx, a, &mut status).await {
                errors.push(e);
            }
        }
        other => errors.push(format!(
            "{} accounts are not implemented yet; nothing was read",
            other.as_str()
        )),
    }
    let status = status.finish(&errors);
    ctx.save_status(&mail_status_key(&a.id), &status).await;
    SyncLine {
        source: format!("mail:{}", a.id),
        status,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::sources::kb_writer::project_event_id;
    use crate::sources::testutil::{hub_with_projects, kb_count, script};
    use crate::sources::{SourceDomain, SourcesConfig, kv_get};
    use ut_kb::model::AccessScope;

    const TRIAGE: &str = r#"{"count":3,"has_more":false,"mailbox_id":"me","messages":[
      {"message_id":"m-1","thread_id":"t-1","date":"2026-12-01 09:00","folder":"INBOX","from":"Alice <alice@localhost>","subject":"PRJ-9001 berth plan v2","labels":[]},
      {"message_id":"m-2","thread_id":"t-2","date":"2026-12-01 10:00","folder":"INBOX","from":{"name":"Digest","email":"digest@localhost"},"subject":"Weekly digest","labels":[]},
      {"message_id":"m-3","thread_id":"t-3","date":"2026-12-01 11:00","folder":"INBOX","from":"Bob <bob@localhost>","subject":"Lunch","labels":[]}]}"#;

    const MESSAGES: &str = r#"{"ok":true,"data":{"messages":[
      {"message_id":"m-1","thread_id":"t-1","internal_date":"1764579600000","date_formatted":"2026-12-01 09:00","head_from":{"name":"Alice","email":"alice@localhost"},"to":["owner@localhost"],"cc":[],"subject":"PRJ-9001 berth plan v2","body_plain_text":"Berth allocation draft attached for review.","body_preview":"Berth allocation draft attached","attachments":[{"filename":"berth-plan.xlsx"}],"folder_id":"INBOX","label_ids":[]},
      {"message_id":"m-3","thread_id":"t-3","internal_date":"1764583200000","date_formatted":"2026-12-01 11:00","head_from":"Bob <bob@localhost>","to":"owner@localhost","subject":"Lunch","body_plain_text":"Canteen at noon?","body_preview":"","attachments":[],"folder_id":"INBOX","label_ids":[]}]}}"#;

    #[test]
    fn parses_triage_and_messages_shapes() {
        let t = parse_triage(TRIAGE).unwrap();
        assert_eq!(t.len(), 3);
        assert_eq!(t[1].from, "Digest <digest@localhost>");
        assert!(excluded(&t[1].from, &["DIGEST@localhost".into()]));
        let m = parse_messages(MESSAGES).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(
            parse_messages(r#"{"messages":[{"message_id":"x"}]}"#)
                .unwrap()
                .len(),
            1
        );
        assert!(parse_messages(r#"{"ok":false}"#).is_err());
        let cfg = SourcesConfig::parse("mail:\n  accounts:\n    - id: work\n")
            .unwrap()
            .unwrap();
        let item = message_item(&cfg.mail.accounts[0], &m[0]).unwrap();
        assert_eq!(item.id, "feishu:mail:m-1");
        assert_eq!(item.ts_ms, Some(1_764_579_600_000));
        assert!(item.body.contains("From: Alice <alice@localhost>"));
        assert!(item.body.contains("Attachments: berth-plan.xlsx"));
        assert!(
            item.body
                .ends_with("Berth allocation draft attached for review.")
        );
        assert_eq!(item.summary, "Berth allocation draft attached for review.");
    }

    /// A fake `lark-cli`: logs every call, answers `+triage` and `+messages` from fixture files.
    fn fake_cli(dir: &std::path::Path) -> String {
        std::fs::write(dir.join("triage.json"), TRIAGE).unwrap();
        std::fs::write(dir.join("messages.json"), MESSAGES).unwrap();
        let d = dir.display();
        script(
            dir,
            "lark-cli",
            &format!(
                r#"echo "$*" >> {d}/calls.log
echo "tip: run with --help" >&2
case "$2" in
  +triage) cat {d}/triage.json ;;
  +messages) cat {d}/messages.json ;;
  *) exit 9 ;;
esac"#
            ),
        )
    }

    #[tokio::test]
    async fn work_mail_is_fetched_once_attributed_and_on_the_timeline() {
        let (dir, hub) = hub_with_projects().await;
        let bin = fake_cli(dir.path());
        let yaml = format!(
            "mail:\n  enabled: true\n  accounts:\n    - id: work\n      lark_cli_bin: {bin}\n      exclude_senders: [digest@]\n"
        );
        let cfg = SourcesConfig::parse(&yaml).unwrap().unwrap();
        let ctx = SourcesContext {
            hub: Some(hub.clone()),
            ..SourcesContext::for_cli(dir.path(), dir.path().join("lark"))
        };
        let line = run_account(&ctx, &cfg.mail.accounts[0]).await;
        assert!(line.status.ok, "{:?}", line.status);
        assert_eq!(
            (line.status.fetched, line.status.skipped, line.status.added),
            (3, 1, 2)
        );
        assert_eq!(line.status.project_events, 1);
        let calls = std::fs::read_to_string(dir.path().join("calls.log")).unwrap();
        assert!(
            calls.contains("mail +triage --as user --format json --mailbox me --max 30"),
            "{calls}"
        );
        assert!(
            calls.contains("--html=false --mailbox me --message-ids m-1,m-3"),
            "{calls}"
        );

        let pool = ut_kb::store::ReadPool::open(&ctx.kb_db).unwrap();
        let hits = ut_kb::search::search(
            &pool,
            AccessScope::WorkOnly,
            "berth allocation",
            None,
            10,
            0,
        )
        .unwrap();
        assert_eq!(hits.hits[0].domain, "work:project:harbor-roster");
        let lunch: String = pool
            .connection()
            .unwrap()
            .query_row(
                "SELECT domain FROM artifacts WHERE id='feishu:mail:m-3'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(lunch, "work:main");
        let pid: String = hub
            .read(|c| {
                c.query_row(
                    "SELECT project_id FROM project_events WHERE id = ?1",
                    [project_event_id("feishu:mail:m-1")],
                    |r| r.get(0),
                )
            })
            .unwrap();
        assert_eq!(pid, "pj_harbor");
        assert_eq!(kb_count(&ctx.kb_db, "claims"), 0);
        assert!(
            hub.read(|c| kv_get(c, &mail_status_key("work")))
                .unwrap()
                .is_some()
        );

        // Second pass: everything already in the KB, so no body is fetched again.
        std::fs::remove_file(dir.path().join("calls.log")).unwrap();
        let line = run_account(&ctx, &cfg.mail.accounts[0]).await;
        assert!(line.status.ok);
        assert_eq!((line.status.skipped, line.status.added), (3, 0));
        let calls = std::fs::read_to_string(dir.path().join("calls.log")).unwrap();
        assert!(!calls.contains("+messages"), "{calls}");
    }

    #[tokio::test]
    async fn personal_mail_stays_private_and_other_kinds_report_not_implemented() {
        let (dir, hub) = hub_with_projects().await;
        let bin = fake_cli(dir.path());
        let yaml = format!(
            "mail:\n  enabled: true\n  accounts:\n    - id: home\n      domain: personal\n      lark_cli_bin: {bin}\n    - id: gm\n      kind: gmail\n      domain: personal\n"
        );
        let cfg = SourcesConfig::parse(&yaml).unwrap().unwrap();
        assert_eq!(cfg.mail.accounts[0].domain, SourceDomain::Personal);
        let ctx = SourcesContext {
            hub: Some(hub.clone()),
            ..SourcesContext::for_cli(dir.path(), dir.path().join("lark"))
        };
        let line = run_account(&ctx, &cfg.mail.accounts[0]).await;
        assert!(line.status.ok);
        assert_eq!(line.status.project_events, 0);
        let pool = ut_kb::store::ReadPool::open(&ctx.kb_db).unwrap();
        assert!(
            ut_kb::search::search(
                &pool,
                AccessScope::WorkOnly,
                "berth allocation",
                None,
                10,
                0
            )
            .unwrap()
            .hits
            .is_empty()
        );
        let n: i64 = pool
            .connection()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM artifacts WHERE domain='personal:mail' AND sensitivity='private_self' AND entity_id IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        // m-1 and m-3 (the fixture's `+messages` has no m-2).
        assert_eq!(n, 2);
        let n: i64 = hub
            .read(|c| c.query_row("SELECT count(*) FROM project_events", [], |r| r.get(0)))
            .unwrap();
        assert_eq!(n, 0);

        let line = run_account(&ctx, &cfg.mail.accounts[1]).await;
        assert!(!line.status.ok);
        assert!(
            line.status
                .error
                .unwrap()
                .contains("gmail accounts are not implemented")
        );
    }

    #[tokio::test]
    async fn missing_cli_is_a_clean_error() {
        let d = tempfile::TempDir::new().unwrap();
        let cfg = SourcesConfig::parse(
            "mail:\n  accounts:\n    - id: w\n      lark_cli_bin: /nonexistent/lark-cli\n",
        )
        .unwrap()
        .unwrap();
        let ctx = SourcesContext::for_cli(d.path(), d.path().join("lark"));
        let line = run_account(&ctx, &cfg.mail.accounts[0]).await;
        assert_eq!(
            line.status.error.as_deref(),
            Some("+triage: /nonexistent/lark-cli not installed")
        );
    }
}
