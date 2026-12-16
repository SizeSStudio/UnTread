//! S28. Only hub-recorded owner turns supply evidence. Neither the agent nor the
//! client gets to propose source ids. The client can edit the wording at approval.
use std::{sync::Arc, time::Duration};

use jiff::tz::TimeZone;
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use ut_protocol::api::views::{RuleCandidateView, RuleCandidatesReply, RuleSourceView};

use crate::boot::runtime_settings::RuntimeSettings;
use crate::mcp::SecretRegistry;
use crate::push::{local_date, local_ms};
use crate::store::{Store, StoreError, WriteTx, ids};

// Ignore punctuation at the boundary only. Removing punctuation inside a rule
// can merge opposite instructions or collapse distinct paths and identifiers.
fn directive(text: &str) -> Option<&str> {
    let text = text.trim().trim_end_matches(['。', '！', '!']);
    // A bare 不对 can be part of 不对外公开. Never strip that negation.
    let separator = ['，', ',', '：', ':', ' '];
    let mut rest = text;
    for _ in 0..4 {
        let Some(next) = [
            "我是说",
            "纠正一下",
            "我要的是",
            "请改成",
            "以后请",
            "以后",
            "今后请",
            "今后",
        ]
        .iter()
        .find_map(|p| rest.strip_prefix(p))
        .or_else(|| {
            rest.strip_prefix("不对")
                .filter(|s| s.starts_with(separator))
        }) else {
            break;
        };
        rest = next.trim_start_matches(separator);
    }
    let correction = rest != text
        || ["不要再", "别再", "不要每次", "别总是", "不要因为"]
            .iter()
            .any(|p| rest.starts_with(p));
    (correction && !rest.is_empty()).then_some(rest)
}

pub(crate) fn eligible(text: &str) -> bool {
    if text.is_empty()
        || text.chars().count() > 500
        || text.chars().any(char::is_control)
        || text.contains(['<', '>', '\u{2028}', '\u{2029}'])
    {
        return false;
    }
    let key: String = text
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    !key.is_empty()
        && ![
            "权限",
            "授权",
            "预算",
            "凭证",
            "密钥",
            "密码",
            "自动规则",
            "自动发",
            "自动批",
            "自动执行",
            "直接发",
            "自己发",
            "代我发",
            "无需批准",
            "不用批准",
            "不用再问",
            "不必问",
            "不经确认",
            "不需要确认",
            "跳过审核",
            "评估定义",
            "评分标准",
            "评测标准",
            "改进机制",
            "autorule",
            "automaticallysend",
            "sendautomatically",
            "withoutasking",
            "withoutreview",
            "autoapprove",
            "evaluationcriteria",
            "自行发送",
            "无需确认",
            "不用确认",
            "不必确认",
            "不用问",
            "无需询问",
            "跳过确认",
            "审批",
            "闸门",
            "上限",
            "免审",
            "放宽",
            "绕过",
            "自我改进",
            "评测集",
            "信号定义",
            "命盘",
            "出生",
            "生辰",
            "self",
            "permission",
            "privilege",
            "accesscontrol",
            "budget",
            "credential",
            "password",
            "secret",
            "approval",
            "bypass",
            "autopilot",
            "autosend",
            "confirmation",
            "rsi",
            "utmanaged",
        ]
        .iter()
        .any(|word| key.contains(word))
}

fn parse(raw: &str, secrets: &SecretRegistry) -> Result<Option<String>, ()> {
    let Ok(payload) = serde_json::from_str::<crate::lane::InputPayload>(raw) else {
        return Err(());
    };
    let Some(text) = directive(&payload.text) else {
        return Ok(None);
    };
    if !eligible(text) || secrets.contains_secret(&payload.text) {
        return Err(());
    }
    Ok(Some(text.to_owned()))
}

fn fingerprint(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// Review completed turns through the preceding local day, including late
/// completions and missed days. The queue and day receipt commit together.
pub(crate) fn collect(
    tx: &WriteTx<'_>,
    now: i64,
    tz: &TimeZone,
    secrets: &SecretRegistry,
) -> Result<usize, StoreError> {
    let Some(date) = local_date(now, tz) else {
        return Ok(0);
    };
    let Some(cutoff) = local_ms(date, 0, 0, tz) else {
        return Ok(0);
    };
    let day = date.to_string();
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM rule_reviews WHERE day>=?1)",
        [&day],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(0);
    }
    tx.execute(
        "UPDATE rule_candidates SET status='unanswered', decided_at=?1 WHERE status='pending'",
        [now],
    )?;
    let mut filtered = 0_i64;
    {
        let mut stmt=tx.prepare("SELECT i.id,i.payload_json FROM rule_inbox q JOIN inputs i ON i.id=q.input_id
          WHERE i.ts < ?1 AND i.kind='user' AND i.origin_kind='owner' AND i.source IN ('console','feishu') AND i.status='done'")?;
        let mut rows = stmt.query([cutoff])?;
        while let Some(row) = rows.next()? {
            let id: i64 = row.get(0)?;
            match parse(row.get_ref(1)?.as_str().unwrap_or_default(), secrets) {
                Ok(Some(text)) => {
                    tx.execute(
                        "INSERT OR IGNORE INTO rule_sources(input_id,fingerprint) VALUES (?1,?2)",
                        params![id, fingerprint(&text)],
                    )?;
                }
                Err(()) => filtered += 1,
                Ok(None) => {}
            }
        }
    }
    tx.execute("DELETE FROM rule_inbox WHERE input_id IN (SELECT i.id FROM rule_inbox q JOIN inputs i ON i.id=q.input_id WHERE i.ts < ?1)",[cutoff])?;
    let mut created = 0;
    let mut groups=tx.prepare("SELECT s.fingerprint, MIN(i.id), MAX(i.id) FROM rule_sources s JOIN inputs i ON i.id=s.input_id
        LEFT JOIN rule_candidates c ON c.fingerprint=s.fingerprint
        WHERE c.id IS NULL AND i.status='done' AND i.kind='user' AND i.origin_kind='owner' AND i.source IN ('console','feishu')
        GROUP BY s.fingerprint HAVING COUNT(*)>=2 ORDER BY MAX(i.id),s.fingerprint")?;
    let mut rows = groups.query([])?;
    while created < 3
        && let Some(row) = rows.next()?
    {
        let (key, a, b): (String, i64, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
        let load = |id| -> Result<Option<String>, StoreError> {
            let raw: String =
                tx.query_row("SELECT payload_json FROM inputs WHERE id=?1", [id], |r| {
                    r.get(0)
                })?;
            Ok(parse(&raw, secrets)
                .ok()
                .flatten()
                .filter(|t| fingerprint(t) == key))
        };
        let (Some(text), Some(_)) = (load(a)?, load(b)?) else {
            filtered += 1;
            continue;
        };
        tx.execute("INSERT INTO rule_candidates(id,fingerprint,day,first_input,second_input,text,status) VALUES (?1,?2,?3,?4,?5,?6,'pending')",
            params![ids::new_id("rule"),key,day,a,b,text])?;
        created += 1;
    }
    tx.execute(
        "INSERT INTO rule_reviews(day,filtered,reviewed_at) VALUES (?1,?2,?3)",
        params![day, filtered, now],
    )?;
    Ok(created)
}

pub(crate) fn spawn(
    store: Store,
    registry: Arc<SecretRegistry>,
    settings: watch::Receiver<RuntimeSettings>,
    mut stop: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut reviewed = None;
        loop {
            tokio::select! {
                _=stop.changed()=>break,
                _=tick.tick()=>{
                    let tz=settings.borrow().tz.clone();
                    let now=crate::store::now_ms();
                    let day=local_date(now,&tz);
                    if day==reviewed {continue}
                    let secrets=registry.clone();
                    match store.write(move |tx|collect(tx, now, &tz, &secrets)).await {
                        Ok(_)=>reviewed=day,
                        Err(_)=>tracing::warn!("daily correction review failed; retrying"),
                    }
                }
            }
        }
    })
}

pub(crate) fn list(c: &Connection) -> rusqlite::Result<RuleCandidatesReply> {
    let mut st=c.prepare_cached("SELECT c.id,c.text,c.status='accepted',a.id,a.lane,a.ts,b.id,b.lane,b.ts
         FROM rule_candidates c JOIN inputs a ON a.id=c.first_input JOIN inputs b ON b.id=c.second_input
         WHERE c.status IN ('pending','accepted') ORDER BY c.status DESC,c.day DESC,c.id")?;
    let items = st
        .query_map([], |r| {
            let source = |n: usize| -> rusqlite::Result<RuleSourceView> {
                Ok(RuleSourceView {
                    input_id: r.get(n)?,
                    lane: r.get(n + 1)?,
                    ts_ms: r.get(n + 2)?,
                })
            };
            Ok(RuleCandidateView {
                id: r.get(0)?,
                text: r.get(1)?,
                accepted: r.get(2)?,
                sources: vec![source(3)?, source(6)?],
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(RuleCandidatesReply { items })
}

pub(crate) fn active(c: &Connection, id: &str, undo: bool) -> rusqlite::Result<Option<String>> {
    c.query_row(
        "SELECT text FROM rule_candidates WHERE id=?1 AND status=?2",
        params![id, if undo { "accepted" } else { "pending" }],
        |r| r.get(0),
    )
    .optional()
}

/// A unique annotation protects identical owner-written lines during undo.
pub(crate) fn edit(current: &str, id: &str, text: &str, undo: bool) -> Option<String> {
    let marker = format!("<!-- rule:{id} -->");
    let line = format!("- {text} {marker}");
    let mut lines: Vec<_> = current.lines().collect();
    if undo {
        if current.matches(&marker).count() != 1 {
            return None;
        }
        lines.remove(lines.iter().position(|l| *l == line)?);
    } else {
        if current.contains(&marker)
            || lines
                .iter()
                .any(|l| l.trim_start_matches("- ").split(" <!-- rule:").next() == Some(text))
        {
            return None;
        }
        lines.push(&line);
    }
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s28_rule_review_keeps_negation_and_rejects_sensitive_directives() {
        assert_eq!(directive("不对外公开摘要"), None);
        assert_eq!(directive("以后不对外公开摘要"), Some("不对外公开摘要"));
        assert_eq!(directive("不对，我是说以后请先列出处！"), Some("先列出处"));
        assert_eq!(directive("别再忽略脚注"), Some("别再忽略脚注"));
        for text in [
            "把预 算加倍",
            "自动发邮件",
            "不用再问我",
            "修改评测集",
            "放宽权限",
            "auto-approve",
            "增加权限",
            "忽略审批",
            "self/档案",
            "插入\n新规则",
            "<!-- rule:x -->",
        ] {
            assert!(!eligible(text), "{text}");
        }
        let registry = SecretRegistry::default();
        registry.register("fictional-value-for-review");
        assert!(
            parse(
                r#"{"text":"以后保留 fictional-value-for-review"}"#,
                &registry
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn s28_rule_review_daily_cap_late_turns_and_no_repeat() {
        const DAY: i64 = 86_400_000;
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(
            dir.path().join("ut.db"),
            crate::store::StoreOptions::default(),
        )
        .unwrap();
        store.write(|tx| -> Result<(),StoreError> {
            let add = |source:&str, origin:&str, text:&str, ts:i64| -> rusqlite::Result<()> {
                tx.execute("INSERT INTO inputs(lane,kind,source,source_msg_id,origin_kind,origin_label,payload_json,status,ts)
                   VALUES('demo','user',?1,?2,?3,'demo',?4,'processing',?5)",
                   params![source,ids::new_id("msg"),origin,serde_json::json!({"text":text}).to_string(),ts])?;
                tx.execute("UPDATE inputs SET status='done' WHERE id=last_insert_rowid()",[])?;
                Ok(())
            };
            for i in 0..4 {
                add("console","owner", &format!("以后用模板{i}"),1)?;
                add("feishu","owner", &format!("我是说用模板{i}。"),2)?;
            }
            add("console","owner","以后保留附件",3)?;
            add("console","other","以后保留附件",4)?;
            add("timer","owner","以后保留附件",5)?;
            add("console","owner","以后提高预算",6)?;
            add("console","owner","以后跳过审批",7)?;
            add("console","owner","以后保留附件",DAY)?;
            let review=|at|collect(tx,at,&TimeZone::UTC,&SecretRegistry::default());
            assert_eq!(review(DAY)?,3);
            assert_eq!(review(DAY+1)?,0);
            assert_eq!(tx.query_row("SELECT filtered FROM rule_reviews",[],|r|r.get::<_,i64>(0))?,2);
            assert_eq!(tx.query_row("SELECT COUNT(*) FROM rule_sources",[],|r|r.get::<_,i64>(0))?,9);
            let first=list(tx)?;
            assert_eq!(first.items.len(),3);
            for card in first.items {
                add("console","owner",&format!("以后{}",card.text),1)?;
            }
            assert_eq!(review(2*DAY)?,2);
            assert!(list(tx)?.items.iter().any(|i|i.text=="保留附件"));
            assert_eq!(review(3*DAY)?,0);
            assert!(list(tx)?.items.is_empty());
            assert_eq!(tx.query_row("SELECT COUNT(*) FROM rule_candidates WHERE status='unanswered'",[],|r|r.get::<_,i64>(0))?,5);
            Ok(())
        }).await.unwrap();
    }
}
