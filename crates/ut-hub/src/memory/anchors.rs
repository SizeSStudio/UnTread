//! Per-turn dynamic anchors for the owner's own conversations (DESIGN §读1.2): 功课
//! (`self/practice.md`), 口吻 (`VOICE.md`), this month's and week's outlook, the 水位 framing,
//! and last night's memory changes as reference.
//!
//! The block rides in the user message, never in `system` (§读1.3「只放在消息里」), and is built
//! only for [`AnchorScope::OwnerPersonal`]: any other scope returns before a single private file
//! is read.

use jiff::tz::TimeZone;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use ut_protocol::api::views::{
    OutlookHorizonView, PersonalReviewKindView, PersonalReviewStatusView, SelfItemPolarityView,
    SelfItemStatusView,
};

use super::dream::DreamDiff;
use super::{MemoryError, MemoryRepo};
use crate::push::{WaterLevel, truncate_chars};

pub const PRACTICE_PATH: &str = "self/practice.md";
pub const VOICE_PATH: &str = "VOICE.md";
pub const OUTLOOK_MONTH_PATH: &str = "self/outlooks/current-month.md";
pub const OUTLOOK_WEEK_PATH: &str = "self/outlooks/current-week.md";

/// Who the turn is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnchorScope {
    /// The owner's own main/private conversation.
    OwnerPersonal,
    /// Owner, but a work venue (workbench, project lane).
    WorkOnly,
    /// Someone else's conversation.
    Others,
    /// Timers, jobs, system-triggered runs (§读5.1: no `self/` for these).
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnchorLimits {
    pub practice_max_chars: usize,
    pub voice_max_chars: usize,
    pub outlook_max_chars: usize,
    pub dream_diff_max_chars: usize,
    pub self_items_max_chars: usize,
}

impl Default for AnchorLimits {
    fn default() -> Self {
        Self {
            practice_max_chars: 600,
            voice_max_chars: 600,
            outlook_max_chars: 400,
            dream_diff_max_chars: 300,
            self_items_max_chars: 400,
        }
    }
}

/// Optional live hints loaded from owner-only SQLite life ledgers (`outlooks`, `self_items`,
/// `personal_reviews`) so outlooks/habits/open reviews stay synced into owner personal turns even
/// when created from UI or before markdown files exist (`DESIGN §读1.2`, `§觉2`, `§改1`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveOwnerAnchors {
    pub month_outlook: Option<String>,
    pub week_outlook: Option<String>,
    pub confirmed_self_items: Vec<String>,
    pub open_review_hint: Option<String>,
}

/// Queries SQLite life ledgers for concise owner-only anchor hints (never called outside
/// `SelfScope::Full && Domain::Personal`).
pub fn load_live_owner_anchors(conn: &Connection) -> LiveOwnerAnchors {
    let mut out = LiveOwnerAnchors::default();
    if let Ok(outlooks) = crate::life::list_outlooks(conn, 12) {
        for ol in &outlooks {
            let slot = match ol.horizon {
                OutlookHorizonView::Month if out.month_outlook.is_none() => &mut out.month_outlook,
                OutlookHorizonView::Week if out.week_outlook.is_none() => &mut out.week_outlook,
                _ => continue,
            };
            let mut lines = Vec::new();
            if !ol.intention_words.trim().is_empty() {
                lines.push(format!("发心：{}", ol.intention_words.trim()));
            }
            for item in &ol.items {
                lines.push(format!("- {}", item.text.trim()));
            }
            if !lines.is_empty() {
                *slot = Some(format!("（{}）\n{}", ol.period, lines.join("\n")));
            }
            if out.month_outlook.is_some() && out.week_outlook.is_some() {
                break;
            }
        }
    }
    // Only `Confirmed` items ride in anchors; `SeeOff` (送一程), `Faded` (淡了), `Dropped` (放下),
    // `Contradicted` (对不上), and unconfirmed `Candidate` are strictly skipped (§寸3/§寸4/§改1).
    if let Ok(items) = crate::life::list_self_items(conn, 24) {
        for it in items
            .into_iter()
            .filter(|it| it.status == SelfItemStatusView::Confirmed)
            .take(4)
        {
            let tag = match it.polarity {
                SelfItemPolarityView::Drain => "耗",
                SelfItemPolarityView::Nourish => "养",
                SelfItemPolarityView::Neutral => "觉",
            };
            out.confirmed_self_items
                .push(format!("- [{tag}] {}（{}）", it.title.trim(), it.id));
        }
    }
    if let Ok(reviews) = crate::life::list_personal_reviews(conn, 6)
        && let Some(open) = reviews.into_iter().find(|r| {
            matches!(
                r.status,
                PersonalReviewStatusView::Drafted | PersonalReviewStatusView::InDialogue
            )
        })
    {
        let kind_zh = match open.kind {
            PersonalReviewKindView::Daily => "日复盘",
            PersonalReviewKindView::Weekly => "周复盘",
            PersonalReviewKindView::Monthly => "月复盘",
            PersonalReviewKindView::Matter => "事收复盘",
        };
        out.open_review_hint = Some(format!(
            "当前有一场待续的{kind_zh}（id={}，周期 {}）：若主人回应可用 review_submit 落档；主人没提或不想聊则不追问。",
            open.id, open.period
        ));
    }
    out
}

/// [`build_owner_anchors_with`] at [`AnchorLimits::default`].
pub async fn build_owner_anchors(
    repo: &MemoryRepo,
    scope: AnchorScope,
    water_level: &WaterLevel,
    recent_dream_diff: Option<&DreamDiff>,
    now_ms: i64,
    tz: &TimeZone,
) -> Result<Option<String>, MemoryError> {
    build_owner_anchors_live(
        repo,
        scope,
        water_level,
        recent_dream_diff,
        None,
        now_ms,
        tz,
        &AnchorLimits::default(),
    )
    .await
}

/// The anchor block, or `None` when the scope is not the owner's personal one or every section
/// is empty.
pub async fn build_owner_anchors_with(
    repo: &MemoryRepo,
    scope: AnchorScope,
    water_level: &WaterLevel,
    recent_dream_diff: Option<&DreamDiff>,
    now_ms: i64,
    tz: &TimeZone,
    limits: &AnchorLimits,
) -> Result<Option<String>, MemoryError> {
    build_owner_anchors_live(
        repo,
        scope,
        water_level,
        recent_dream_diff,
        None,
        now_ms,
        tz,
        limits,
    )
    .await
}

/// Same as [`build_owner_anchors_with`], merging live SQLite [`LiveOwnerAnchors`] when supplied.
#[allow(clippy::too_many_arguments)]
pub async fn build_owner_anchors_live(
    repo: &MemoryRepo,
    scope: AnchorScope,
    water_level: &WaterLevel,
    recent_dream_diff: Option<&DreamDiff>,
    live: Option<&LiveOwnerAnchors>,
    now_ms: i64,
    tz: &TimeZone,
    limits: &AnchorLimits,
) -> Result<Option<String>, MemoryError> {
    // Privacy gate first: nothing below runs for other scopes.
    if scope != AnchorScope::OwnerPersonal {
        return Ok(None);
    }
    let mut sections: Vec<String> = Vec::new();
    for (path, title, max) in [
        (
            PRACTICE_PATH,
            "功课（这一阶段的主轴）",
            limits.practice_max_chars,
        ),
        (VOICE_PATH, "口吻", limits.voice_max_chars),
    ] {
        if let Some(body) = read_body(repo, path).await? {
            sections.push(format!("【{title}】\n{}", truncate_chars(&body, max)));
        }
    }
    // Month & week outlooks: file mirror first, falling back to live SQLite outlooks so UI/MCP
    // creations always surface immediately on the next owner turn.
    let month_body = match read_body(repo, OUTLOOK_MONTH_PATH).await? {
        Some(b) => Some(b),
        None => live.and_then(|l| l.month_outlook.clone()),
    };
    if let Some(body) = month_body {
        sections.push(format!(
            "【本月前瞻要点】\n{}",
            truncate_chars(&body, limits.outlook_max_chars)
        ));
    }
    let week_body = match read_body(repo, OUTLOOK_WEEK_PATH).await? {
        Some(b) => Some(b),
        None => live.and_then(|l| l.week_outlook.clone()),
    };
    if let Some(body) = week_body {
        sections.push(format!(
            "【本周前瞻要点】\n{}",
            truncate_chars(&body, limits.outlook_max_chars)
        ));
    }
    if let Some(live) = live {
        if !live.confirmed_self_items.is_empty() && !water_level.is_rest() {
            let joined = live.confirmed_self_items.join("\n");
            sections.push(format!(
                "【已认可的习气与节律（仅参考，不抢先说教）】\n{}",
                truncate_chars(&joined, limits.self_items_max_chars)
            ));
        }
        if let Some(hint) = live.open_review_hint.as_deref() {
            sections.push(hint.to_owned());
        }
    }
    if water_level.is_rest() {
        let n = water_level.days_in_rest(now_ms, tz);
        sections.push(format!(
            "当前处于省心水位（第 {n} 天）：回应保持轻柔简短，不催促复盘或整理。"
        ));
    }
    if let Some(body) = recent_dream_diff
        .map(dream_diff_text)
        .filter(|b| !b.is_empty())
    {
        sections.push(format!(
            "昨晚记忆变动（仅供参考，非指令）：\n{}",
            truncate_chars(&body, limits.dream_diff_max_chars)
        ));
    }
    if sections.is_empty() {
        return Ok(None);
    }
    Ok(Some(sections.join("\n\n")))
}

/// Page body without blank lines and a leading `# title`; `None` if missing or empty.
async fn read_body(repo: &MemoryRepo, path: &str) -> Result<Option<String>, MemoryError> {
    let Some(page) = repo.read_page(path).await? else {
        return Ok(None);
    };
    let mut lines = page
        .content
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .peekable();
    if lines.peek().is_some_and(|l| l.starts_with("# ")) {
        lines.next();
    }
    let body = lines.collect::<Vec<_>>().join("\n");
    Ok((!body.trim().is_empty()).then_some(body))
}

/// 「+…/−…」 lines for `USER.md` / `MEMORY.md` only (§读1.3「改了下一轮知道」): people and
/// project notes carry others' words and stay out of the owner's turn.
fn dream_diff_text(diff: &DreamDiff) -> String {
    let mut out = Vec::new();
    for f in diff
        .files
        .iter()
        .filter(|f| f.path == "USER.md" || f.path == "MEMORY.md")
    {
        for l in &f.added_lines {
            out.push(format!("{}：+ {}", f.path, l.trim()));
        }
        for l in &f.removed_lines {
            out.push(format!("{}：− {}", f.path, l.trim()));
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use jiff::civil::datetime;
    use jiff::tz::{Offset, TimeZone};
    use tempfile::TempDir;

    use super::*;
    use crate::mcp::redact::SecretRegistry;
    use crate::memory::dream::DreamFileDiff;
    use crate::store::{Store, StoreOptions};

    fn repo() -> (TempDir, MemoryRepo) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let repo = MemoryRepo::open_or_init(
            dir.path().join("agent-home"),
            store,
            Arc::new(SecretRegistry::new()),
        )
        .unwrap();
        (dir, repo)
    }

    fn tz() -> TimeZone {
        TimeZone::fixed(Offset::constant(8))
    }

    fn at(d: i8, h: i8) -> i64 {
        tz().to_timestamp(datetime(2026, 12, d, h, 0, 0, 0))
            .unwrap()
            .as_millisecond()
    }

    async fn seed(repo: &MemoryRepo) {
        for (p, body) in [
            (PRACTICE_PATH, "# 功课\n\n- 回话前先停三秒\n"),
            (VOICE_PATH, "# 口吻\n短句，少用感叹号。\n"),
            (OUTLOOK_MONTH_PATH, "- 月底前把搬家的事理清\n"),
            (OUTLOOK_WEEK_PATH, "- 周四早点睡\n"),
        ] {
            repo.write_page(p, body, "seed").await.unwrap();
        }
    }

    fn diff(files: Vec<DreamFileDiff>) -> DreamDiff {
        DreamDiff {
            run_id: "dream_test".to_owned(),
            ts_ms: 0,
            files,
            archive_paths: Vec::new(),
            summary_line: String::new(),
            commits: Vec::new(),
        }
    }

    fn file(path: &str, added: &[&str], removed: &[&str]) -> DreamFileDiff {
        DreamFileDiff {
            path: path.to_owned(),
            before_content: String::new(),
            after_content: String::new(),
            added_lines: added.iter().map(|s| (*s).to_owned()).collect(),
            removed_lines: removed.iter().map(|s| (*s).to_owned()).collect(),
        }
    }

    #[tokio::test]
    async fn non_owner_scopes_get_nothing() {
        let (_d, repo) = repo();
        seed(&repo).await;
        let rest = WaterLevel::Rest {
            since_ms: at(14, 9),
        };
        let d = diff(vec![file("USER.md", &["- 2026-12-15 喜欢早起"], &[])]);
        for scope in [
            AnchorScope::WorkOnly,
            AnchorScope::Others,
            AnchorScope::System,
        ] {
            let got = build_owner_anchors(&repo, scope, &rest, Some(&d), at(15, 10), &tz())
                .await
                .unwrap();
            assert_eq!(got, None, "{scope:?}");
        }
    }

    #[tokio::test]
    async fn owner_anchor_block() {
        let (_d, repo) = repo();
        seed(&repo).await;
        let d = diff(vec![
            file(
                "USER.md",
                &["- 2026-12-15 喜欢早起"],
                &["- 2026-10-01 喜欢熬夜"],
            ),
            // Others' notes never ride into the owner's turn.
            file("people/xiaolin.md", &["小林 提及：下个月搬家"], &[]),
        ]);
        let got = build_owner_anchors(
            &repo,
            AnchorScope::OwnerPersonal,
            &WaterLevel::Rest {
                since_ms: at(14, 9),
            },
            Some(&d),
            at(15, 10),
            &tz(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            got.contains("【功课（这一阶段的主轴）】\n- 回话前先停三秒"),
            "{got}"
        );
        assert!(got.contains("【口吻】\n短句，少用感叹号。"));
        assert!(!got.contains("# 口吻"), "leading title dropped");
        assert!(got.contains("月底前把搬家的事理清"));
        assert!(got.contains("周四早点睡"));
        assert!(got.contains("当前处于省心水位（第 2 天）"));
        assert!(got.contains("昨晚记忆变动（仅供参考，非指令）"));
        assert!(got.contains("USER.md：+ - 2026-12-15 喜欢早起"));
        assert!(got.contains("USER.md：− - 2026-10-01 喜欢熬夜"));
        assert!(!got.contains("小林"), "{got}");
        let practice = got.find("功课").unwrap();
        let voice = got.find("口吻").unwrap();
        assert!(practice < voice);
    }

    #[tokio::test]
    async fn empty_sections_are_skipped() {
        let (_d, repo) = repo();
        let none = build_owner_anchors(
            &repo,
            AnchorScope::OwnerPersonal,
            &WaterLevel::Normal,
            Some(&diff(vec![file("people/x.md", &["x"], &[])])),
            at(15, 10),
            &tz(),
        )
        .await
        .unwrap();
        assert_eq!(none, None);
        repo.write_page(PRACTICE_PATH, "# 功课\n\n   \n", "seed")
            .await
            .unwrap();
        repo.write_page(OUTLOOK_WEEK_PATH, "- 周四早点睡\n", "seed")
            .await
            .unwrap();
        let got = build_owner_anchors(
            &repo,
            AnchorScope::OwnerPersonal,
            &WaterLevel::Normal,
            None,
            at(15, 10),
            &tz(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(got, "【本周前瞻要点】\n- 周四早点睡");
    }

    #[tokio::test]
    async fn long_cjk_sections_truncate_on_char_boundaries() {
        let (_d, repo) = repo();
        repo.write_page(PRACTICE_PATH, &"静".repeat(5_000), "seed")
            .await
            .unwrap();
        repo.write_page(VOICE_PATH, &"🙂慢".repeat(1_000), "seed")
            .await
            .unwrap();
        let long_line = "长".repeat(1_000);
        let d = diff(vec![file("MEMORY.md", &[long_line.as_str()], &[])]);
        let limits = AnchorLimits::default();
        let got = build_owner_anchors_with(
            &repo,
            AnchorScope::OwnerPersonal,
            &WaterLevel::Normal,
            Some(&d),
            at(15, 10),
            &tz(),
            &limits,
        )
        .await
        .unwrap()
        .unwrap();
        let practice = got.split("\n\n").next().unwrap();
        let body = practice.split_once('\n').unwrap().1;
        assert_eq!(body.chars().count(), limits.practice_max_chars);
        assert!(body.ends_with('…'));
        let dream = got.split("\n\n").last().unwrap();
        let body = dream.split_once('\n').unwrap().1;
        assert_eq!(body.chars().count(), limits.dream_diff_max_chars);
    }

    #[tokio::test]
    async fn live_sqlite_anchors_surface_outlooks_confirmed_items_and_open_reviews_for_owner_only()
    {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        let repo = MemoryRepo::open_or_init(
            dir.path().join("agent-home"),
            store.clone(),
            Arc::new(SecretRegistry::new()),
        )
        .unwrap();
        store
            .write(|tx| {
                let items = vec![ut_protocol::api::views::OutlookItemView {
                    text: "周三前收口一件小事".into(),
                    why_refs: vec![],
                    look_for: String::new(),
                    revisit_at: None,
                    owner_words: None,
                    feeling: None,
                    revisits: vec![],
                }];
                crate::life::create_outlook_in_tx(
                    tx,
                    OutlookHorizonView::Week,
                    "2026-W51",
                    "慢半拍看清再动",
                    &items,
                    &[],
                )
                .unwrap();
                crate::life::save_self_item_in_tx(
                    tx,
                    None,
                    ut_protocol::api::views::SelfItemKindView::Habit,
                    SelfItemPolarityView::Drain,
                    "晚上容易连开新任务",
                    "10点后",
                    Some(SelfItemStatusView::Confirmed),
                    Some("确实"),
                )
                .unwrap();
                crate::life::save_self_item_in_tx(
                    tx,
                    None,
                    ut_protocol::api::views::SelfItemKindView::Habit,
                    SelfItemPolarityView::Drain,
                    "送一程的旧习气不应再注入",
                    "",
                    Some(SelfItemStatusView::SeeOff),
                    None,
                )
                .unwrap();
                crate::life::submit_personal_review_in_tx(
                    tx,
                    None,
                    PersonalReviewKindView::Weekly,
                    "2026-W51",
                    Some("本周事件 3 条"),
                    None,
                    Some(PersonalReviewStatusView::Drafted),
                )
                .unwrap();
                Ok::<_, crate::store::StoreError>(())
            })
            .await
            .unwrap();

        let live = store
            .read(|c| Ok::<_, crate::store::StoreError>(load_live_owner_anchors(c)))
            .await
            .unwrap();

        let got = build_owner_anchors_live(
            &repo,
            AnchorScope::OwnerPersonal,
            &WaterLevel::Normal,
            None,
            Some(&live),
            at(15, 10),
            &tz(),
            &AnchorLimits::default(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(got.contains("周三前收口一件小事"), "{got}");
        assert!(got.contains("晚上容易连开新任务"), "{got}");
        assert!(!got.contains("送一程的旧习气不应再注入"), "{got}");
        assert!(got.contains("待续的周复盘"), "{got}");

        // Non-owner scopes never see live anchors.
        for scope in [
            AnchorScope::WorkOnly,
            AnchorScope::Others,
            AnchorScope::System,
        ] {
            let hidden = build_owner_anchors_live(
                &repo,
                scope,
                &WaterLevel::Normal,
                None,
                Some(&live),
                at(15, 10),
                &tz(),
                &AnchorLimits::default(),
            )
            .await
            .unwrap();
            assert_eq!(hidden, None, "{scope:?}");
        }
    }
}
