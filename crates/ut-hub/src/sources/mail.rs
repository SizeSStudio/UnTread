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
use super::exec::{CmdError, CmdSpec, run as run_cmd};
use super::kb_writer::{SourceItem, existing_artifact_ids};
use super::{MailAccountConfig, SourceStatus, SourcesContext, SyncLine, mail_status_key};
use crate::kb::timeline::parse_ts;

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

fn clip_chars(s: &str, n: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= n {
        s.to_owned()
    } else {
        let mut o: String = s.chars().take(n).collect();
        o.push('…');
        o
    }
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
    let summary_src = if preview.trim().is_empty() {
        &plain
    } else {
        &preview
    };
    Some(SourceItem {
        id: artifact_id(&id),
        kind: "feishu_mail".into(),
        title,
        summary: clip_chars(
            &summary_src.split_whitespace().collect::<Vec<_>>().join(" "),
            PREVIEW_CHARS,
        ),
        body,
        url: None,
        ts_ms,
        domain: account.domain,
        project_hint: None,
        category: None,
        emit_project_event: true,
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
        let items: Vec<SourceItem> = msgs
            .iter()
            .filter(|m| !excluded(&str_field(m, "head_from"), &a.exclude_senders))
            .filter_map(|m| message_item(a, m))
            .collect();
        match ctx.apply(items).await {
            Ok(r) => status.written(&r),
            Err(e) => errors.push(format!("write: {e}")),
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
      {"message_id":"m-1","thread_id":"t-1","date":"2026-12-01 09:00","folder":"INBOX","from":"Alice <alice@example.test>","subject":"PRJ-9001 berth plan v2","labels":[]},
      {"message_id":"m-2","thread_id":"t-2","date":"2026-12-01 10:00","folder":"INBOX","from":{"name":"Digest","email":"digest@example.test"},"subject":"Weekly digest","labels":[]},
      {"message_id":"m-3","thread_id":"t-3","date":"2026-12-01 11:00","folder":"INBOX","from":"Bob <bob@example.test>","subject":"Lunch","labels":[]}]}"#;

    const MESSAGES: &str = r#"{"ok":true,"data":{"messages":[
      {"message_id":"m-1","thread_id":"t-1","internal_date":"1764579600000","date_formatted":"2026-12-01 09:00","head_from":{"name":"Alice","email":"alice@example.test"},"to":["owner@example.test"],"cc":[],"subject":"PRJ-9001 berth plan v2","body_plain_text":"Berth allocation draft attached for review.","body_preview":"Berth allocation draft attached","attachments":[{"filename":"berth-plan.xlsx"}],"folder_id":"INBOX","label_ids":[]},
      {"message_id":"m-3","thread_id":"t-3","internal_date":"1764583200000","date_formatted":"2026-12-01 11:00","head_from":"Bob <bob@example.test>","to":"owner@example.test","subject":"Lunch","body_plain_text":"Canteen at noon?","body_preview":"","attachments":[],"folder_id":"INBOX","label_ids":[]}]}}"#;

    #[test]
    fn parses_triage_and_messages_shapes() {
        let t = parse_triage(TRIAGE).unwrap();
        assert_eq!(t.len(), 3);
        assert_eq!(t[1].from, "Digest <digest@example.test>");
        assert!(excluded(&t[1].from, &["DIGEST@example.test".into()]));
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
        assert!(item.body.contains("From: Alice <alice@example.test>"));
        assert!(item.body.contains("Attachments: berth-plan.xlsx"));
        assert!(
            item.body
                .ends_with("Berth allocation draft attached for review.")
        );
        assert_eq!(item.summary, "Berth allocation draft attached");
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
