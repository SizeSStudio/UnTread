//! 分寸总闸门 (DESIGN §寸1–6, §触1.1): one pure, deterministic decision per outgoing push.
//!
//! Nothing here touches SQLite, Feishu or FCM. The caller gathers a [`PushContext`] (presence,
//! last chat activity, today's proactive count, water level…) and gets back a [`PushDecision`];
//! the next PR wires it into the outbox and the routers. Keeping it pure keeps every rule
//! testable at the night/timezone/DST edges.
//!
//! Urgency is decided by [`PushCategory`] alone: a model saying "this is urgent" can never make
//! a message go out at night (§触1.1「急不急由代码按类别定」).

pub mod dismissal;
pub mod snooze;

#[cfg(test)]
mod tests;

use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

pub use dismissal::{
    DEFAULT_DISMISS_THRESHOLD, DEFAULT_DISMISS_WINDOW, DismissalKind, DismissalMatcher,
    DismissalRecord, DismissalVerdict, bigram_jaccard, check_dismissal, normalize_fingerprint,
    record_dismissal,
};
pub use snooze::{SnoozePreset, available_snooze_presets, compute_snooze_until};

const MINUTE_MS: i64 = 60_000;

/// §寸6 水位. Only the owner switches it (a message they typed, or one tap in the client).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "level", rename_all = "snake_case")]
pub enum WaterLevel {
    #[default]
    Normal,
    /// 省心: narrows what is pushed, never what can be seen.
    Rest { since_ms: i64 },
}

impl WaterLevel {
    pub fn is_rest(&self) -> bool {
        matches!(self, Self::Rest { .. })
    }

    /// 「省心中 · 第 N 天」: civil days in the owner's zone, the switch day being day 1.
    /// `0` in [`WaterLevel::Normal`].
    pub fn days_in_rest(&self, now_ms: i64, tz: &TimeZone) -> u32 {
        let Self::Rest { since_ms } = *self else {
            return 0;
        };
        let (Some(start), Some(today)) = (local_date(since_ms, tz), local_date(now_ms, tz)) else {
            return 1;
        };
        let days = start.duration_until(today).as_secs() / 86_400;
        u32::try_from(days.max(0)).unwrap_or(u32::MAX - 1) + 1
    }
}

/// One row of the §触1.1 routing table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushCategory {
    /// 等我回 coming due.
    WaitReplyDue,
    /// Draft approval card coming due.
    DraftApprovalDue,
    /// Any other approval card / 要我拍板.
    Approval,
    /// A follow-up the owner set a time for.
    OwnerFollowup,
    /// A follow-up the agent set for itself.
    AgentFollowup,
    /// 安全告警 (public login, rate limit, gate/auth anomaly, secret problems, cost spike).
    AlertSecurity,
    /// 运维告警 (rollback, backup, upstream).
    AlertOps,
    /// 不拦人的通知 (「派到别的机器了」「CI 第 3 次红」).
    Notice,
    /// A task the owner started finished, failed or got stuck.
    OwnerTaskTerminal,
    MorningBriefing,
    TidyCard,
    /// 知道就好的提醒、群摘要、建议.
    Suggestion,
    /// 复盘、前瞻开场.
    ReviewOpening,
    /// `personal` proactive message (main chat, `self/`, charts, body).
    PersonalProactive,
}

impl PushCategory {
    /// Fixed per category; nothing a model says can change it.
    pub fn is_urgent(self) -> bool {
        matches!(
            self,
            Self::WaitReplyDue
                | Self::DraftApprovalDue
                | Self::Approval
                | Self::OwnerFollowup
                | Self::AlertSecurity
        )
    }

    /// 夜里照发 (§触1.1). Everything else is held for the end of the night.
    pub fn allowed_during_night(self) -> bool {
        matches!(
            self,
            Self::WaitReplyDue
                | Self::DraftApprovalDue
                | Self::OwnerFollowup
                | Self::OwnerTaskTerminal
                | Self::AlertSecurity
        )
    }

    /// §寸2: messages that are not answering the owner count against the daily cap. Urgent ones,
    /// the briefing itself, review/outlook openings (counted separately) and admin ops alerts do
    /// not.
    pub fn consumes_daily_cap(self) -> bool {
        matches!(
            self,
            Self::AgentFollowup
                | Self::Notice
                | Self::OwnerTaskTerminal
                | Self::TidyCard
                | Self::Suggestion
                | Self::PersonalProactive
        )
    }

    /// Admin notification outlet instead of the owner's DM.
    pub fn is_admin_alert(self) -> bool {
        matches!(self, Self::AlertSecurity | Self::AlertOps)
    }

    /// 省心 only keeps these in the client (§寸6「只在看」).
    fn quiet_during_rest(self) -> bool {
        matches!(
            self,
            Self::TidyCard | Self::Suggestion | Self::Notice | Self::AgentFollowup
        )
    }
}

/// Defaults are the §触1.1 / §寸2 numbers; the owner may change them in `measure` / `gate.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PushConfig {
    pub quiet_minutes: u32,
    pub max_delay_minutes: u32,
    /// Local `(hour, minute)` the night starts.
    pub night_from: (u8, u8),
    /// Local `(hour, minute)` the night ends.
    pub night_to: (u8, u8),
    /// After the owner writes at night, this long counts as daytime.
    pub awake_minutes: u32,
    /// Foreground client idle longer than this = not present.
    pub presence_away_secs: u32,
    /// §寸2 每日主动消息上限 (default 6 there).
    pub daily_cap: u32,
    pub snooze_tonight_hour: u8,
    pub morning_hour: u8,
    pub morning_minute: u8,
}

impl Default for PushConfig {
    fn default() -> Self {
        Self {
            quiet_minutes: 5,
            max_delay_minutes: 30,
            night_from: (22, 30),
            night_to: (8, 0),
            awake_minutes: 30,
            presence_away_secs: 180,
            daily_cap: 6,
            snooze_tonight_hour: 20,
            morning_hour: 8,
            morning_minute: 30,
        }
    }
}

/// Snapshot the caller gathers before asking [`evaluate_push`].
#[derive(Debug, Clone)]
pub struct PushContext {
    pub now_ms: i64,
    /// The owner's zone (`UT_TZ` / system).
    pub tz: TimeZone,
    /// When the push was first queued or its timer fired; the 30-minute delay cap counts from here.
    pub enqueued_at_ms: i64,
    /// `send_by` (§底3.3): past it the push is void.
    pub send_by_ms: Option<i64>,
    pub water_level: WaterLevel,
    /// Last input on any foreground client (presence is per person, not per device).
    pub foreground_last_active_ms: Option<i64>,
    /// A foreground client is showing this very item.
    pub viewing_same_item: bool,
    /// Last message the owner typed (any surface); opens the night "awake" window.
    pub last_owner_message_ms: Option<i64>,
    /// Last owner message or reply in the conversation (the post-chat quiet window).
    pub last_chat_activity_ms: Option<i64>,
    /// A run is in progress in the owner's conversation.
    pub run_active: bool,
    /// Proactive pushes already sent today (§寸2).
    pub proactive_sent_today: u32,
    /// The phone app registered an FCM token that is still valid.
    pub has_fcm_token: bool,
    /// This is a snoozed card coming back; `Tonight` takes one cap slot, the other two merge into
    /// the morning briefing (§触1.1 暂缓).
    pub snoozed: Option<SnoozePreset>,
}

impl PushContext {
    /// A daytime, nobody-around context; tests and callers override fields.
    pub fn new(now_ms: i64, tz: TimeZone) -> Self {
        Self {
            now_ms,
            tz,
            enqueued_at_ms: now_ms,
            send_by_ms: None,
            water_level: WaterLevel::Normal,
            foreground_last_active_ms: None,
            viewing_same_item: false,
            last_owner_message_ms: None,
            last_chat_activity_ms: None,
            run_active: false,
            proactive_sent_today: 0,
            has_fcm_token: false,
            snoozed: None,
        }
    }

    fn present(&self, cfg: &PushConfig) -> bool {
        self.foreground_last_active_ms.is_some_and(|t| {
            self.now_ms.saturating_sub(t) < i64::from(cfg.presence_away_secs) * 1_000
        })
    }
}

/// Where a delivered push goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushChannels {
    /// Client 「等你 N」 / inbox count.
    pub app_count: bool,
    pub fcm: bool,
    pub feishu_dm: bool,
    /// D15: Feishu only if FCM did not accept it. `false` for urgent ones (D1: both, no receipt).
    pub feishu_only_if_fcm_fails: bool,
    /// Admin notification outlet (the Feishu admin group is one).
    pub admin_channel: bool,
    /// External previews (FCM, Feishu) carry no content: 「有一条私人的」/「客户端有新消息」.
    pub redact_external_preview: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum PushDecision {
    Deliver {
        channels: PushChannels,
        /// Count it into `proactive_sent_today`.
        consumes_cap: bool,
    },
    /// Post-chat quiet window: ask again at `until_ms`.
    Delay { until_ms: i64 },
    /// Held for the morning (night batch, or over the daily cap); merged into that briefing.
    BufferForMorning { at_ms: i64 },
    /// Count it in the client only; no FCM, no Feishu.
    AppCountOnly,
    /// The owner is looking at it right now.
    Suppress,
    /// Past `send_by`.
    Expired,
}

/// Applies §触1.1 in order: void → being looked at → presence → 水位 → night → daily cap →
/// post-chat quiet → deliver.
pub fn evaluate_push(category: PushCategory, ctx: &PushContext, cfg: &PushConfig) -> PushDecision {
    if ctx.send_by_ms.is_some_and(|by| ctx.now_ms >= by) {
        return PushDecision::Expired;
    }
    let present = ctx.present(cfg);
    if present && ctx.viewing_same_item {
        return PushDecision::Suppress;
    }
    if present {
        // 在场没看：只计数. Admin alerts still go to the admin outlet (路由表「管理通知出口照发」).
        if category.is_admin_alert() {
            return PushDecision::Deliver {
                channels: PushChannels {
                    app_count: true,
                    admin_channel: true,
                    ..PushChannels::default()
                },
                consumes_cap: false,
            };
        }
        return PushDecision::AppCountOnly;
    }
    if ctx.water_level.is_rest() && category.quiet_during_rest() {
        return PushDecision::AppCountOnly;
    }

    let awake = ctx
        .last_owner_message_ms
        .is_some_and(|t| ctx.now_ms.saturating_sub(t) < i64::from(cfg.awake_minutes) * MINUTE_MS);
    if !awake && is_night(ctx.now_ms, &ctx.tz, cfg) && !category.allowed_during_night() {
        return buffer_until_night_end(ctx.now_ms, &ctx.tz, cfg);
    }

    let consumes_cap = match ctx.snoozed {
        Some(SnoozePreset::Tonight) => true,
        Some(SnoozePreset::TomorrowMorning | SnoozePreset::NextMonday) => false,
        None => category.consumes_daily_cap(),
    };
    if consumes_cap && ctx.proactive_sent_today >= cfg.daily_cap {
        // 超过的合并进下一次早报 (§寸2).
        return next_morning_ms(ctx.now_ms, &ctx.tz, cfg)
            .map_or(PushDecision::AppCountOnly, |at_ms| {
                PushDecision::BufferForMorning { at_ms }
            });
    }

    if !category.is_urgent() {
        let quiet_ms = i64::from(cfg.quiet_minutes) * MINUTE_MS;
        let quiet_end = if ctx.run_active {
            Some(ctx.now_ms + quiet_ms)
        } else {
            ctx.last_chat_activity_ms
                .map(|t| t.saturating_add(quiet_ms))
                .filter(|end| *end > ctx.now_ms)
        };
        if let Some(quiet_end) = quiet_end {
            let latest = ctx
                .enqueued_at_ms
                .saturating_add(i64::from(cfg.max_delay_minutes) * MINUTE_MS);
            if ctx.now_ms < latest {
                let until_ms = quiet_end.min(latest);
                let awake_at_until = ctx.last_owner_message_ms.is_some_and(|t| {
                    until_ms.saturating_sub(t) < i64::from(cfg.awake_minutes) * MINUTE_MS
                });
                if !awake_at_until
                    && is_night(until_ms, &ctx.tz, cfg)
                    && !category.allowed_during_night()
                {
                    return buffer_until_night_end(until_ms, &ctx.tz, cfg);
                }
                return PushDecision::Delay { until_ms };
            }
        }
    }

    PushDecision::Deliver {
        channels: channels_for(category, ctx.has_fcm_token),
        consumes_cap,
    }
}

fn channels_for(category: PushCategory, has_fcm: bool) -> PushChannels {
    let mut ch = PushChannels {
        app_count: true,
        fcm: has_fcm,
        ..PushChannels::default()
    };
    if category.is_admin_alert() {
        ch.admin_channel = true;
    } else {
        ch.feishu_dm = true;
        // D1: urgent → FCM and Feishu together. D15: otherwise Feishu only when FCM failed.
        ch.feishu_only_if_fcm_fails = has_fcm && !category.is_urgent();
    }
    if category == PushCategory::PersonalProactive {
        ch.redact_external_preview = true;
    }
    ch
}

fn buffer_until_night_end(from_ms: i64, tz: &TimeZone, cfg: &PushConfig) -> PushDecision {
    let (h, m) = cfg.night_to;
    next_local_time_after(from_ms, tz, h, m).map_or(PushDecision::AppCountOnly, |at_ms| {
        PushDecision::BufferForMorning { at_ms }
    })
}

/// The next morning-briefing time strictly after `now_ms`.
pub fn next_morning_ms(now_ms: i64, tz: &TimeZone, cfg: &PushConfig) -> Option<i64> {
    next_local_time_after(now_ms, tz, cfg.morning_hour, cfg.morning_minute)
}

/// `true` inside the night window (`night_from`..`night_to`, owner's zone, wraps midnight).
pub fn is_night(ts_ms: i64, tz: &TimeZone, cfg: &PushConfig) -> bool {
    let Some(dt) = local_datetime(ts_ms, tz) else {
        return false;
    };
    let t = i32::from(dt.hour()) * 60 + i32::from(dt.minute());
    let from = i32::from(cfg.night_from.0) * 60 + i32::from(cfg.night_from.1);
    let to = i32::from(cfg.night_to.0) * 60 + i32::from(cfg.night_to.1);
    if from == to {
        false
    } else if from > to {
        t >= from || t < to
    } else {
        t >= from && t < to
    }
}

// ---- local-time helpers (shared with snooze, dream, anchors) ----

pub(crate) fn local_datetime(ts_ms: i64, tz: &TimeZone) -> Option<DateTime> {
    let ts = Timestamp::from_millisecond(ts_ms).ok()?;
    Some(ts.to_zoned_datetime(tz.clone()).datetime())
}

pub(crate) fn local_date(ts_ms: i64, tz: &TimeZone) -> Option<Date> {
    local_datetime(ts_ms, tz).map(|dt| dt.date())
}

/// `YYYY-MM-DD` of `ts_ms` in `tz` (falls back to UTC epoch day text on out-of-range input).
pub(crate) fn local_date_string(ts_ms: i64, tz: &TimeZone) -> String {
    local_date(ts_ms, tz).map_or_else(|| "1970-01-01".to_owned(), |d| d.to_string())
}

/// Epoch ms of `date hh:mm` in `tz`; a time skipped by DST resolves forward (jiff "compatible").
pub(crate) fn local_ms(date: Date, hour: u8, minute: u8, tz: &TimeZone) -> Option<i64> {
    let h = i8::try_from(hour).ok()?;
    let m = i8::try_from(minute).ok()?;
    let time = Time::new(h, m, 0, 0).ok()?;
    let ts = tz.to_timestamp(date.to_datetime(time)).ok()?;
    Some(ts.as_millisecond())
}

/// First `hh:mm` local time strictly after `from_ms`.
pub(crate) fn next_local_time_after(
    from_ms: i64,
    tz: &TimeZone,
    hour: u8,
    minute: u8,
) -> Option<i64> {
    let today = local_date(from_ms, tz)?;
    let candidate = local_ms(today, hour, minute, tz)?;
    if candidate > from_ms {
        return Some(candidate);
    }
    local_ms(today.tomorrow().ok()?, hour, minute, tz)
}

/// Char-safe truncation: at most `max_chars` chars, ending in `…` when cut.
pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_owned();
    }
    if max_chars == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}
