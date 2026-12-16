//! 暂缓 three presets on 「等你」 cards (§触1.1): 今晚 / 明早 / 下周一.

use jiff::civil::Weekday;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use super::{PushConfig, local_date, local_datetime, local_ms};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SnoozePreset {
    /// 20:00 today, pushed once alone, takes one cap slot. Hidden from 20:00 on.
    Tonight,
    /// Merged into tomorrow's morning briefing; no cap slot.
    TomorrowMorning,
    /// Merged into next Monday's morning briefing; no cap slot.
    NextMonday,
}

/// When a card snoozed with `preset` at `now_ms` comes back; `None` when the preset is not
/// offered now (今晚 once local time reaches `snooze_tonight_hour`).
pub fn compute_snooze_until(
    preset: SnoozePreset,
    now_ms: i64,
    tz: &TimeZone,
    cfg: &PushConfig,
) -> Option<i64> {
    let now = local_datetime(now_ms, tz)?;
    let today = now.date();
    match preset {
        SnoozePreset::Tonight => {
            if i32::from(now.hour()) >= i32::from(cfg.snooze_tonight_hour) {
                return None;
            }
            local_ms(today, cfg.snooze_tonight_hour, 0, tz).filter(|t| *t > now_ms)
        }
        SnoozePreset::TomorrowMorning => local_ms(
            today.tomorrow().ok()?,
            cfg.morning_hour,
            cfg.morning_minute,
            tz,
        ),
        SnoozePreset::NextMonday => {
            // Strictly after today: snoozing on a Monday means the Monday after.
            let mut d = today.tomorrow().ok()?;
            while d.weekday() != Weekday::Monday {
                d = d.tomorrow().ok()?;
            }
            local_ms(d, cfg.morning_hour, cfg.morning_minute, tz)
        }
    }
}

/// Presets to show on a card now, with their target time. A preset landing at or after
/// `send_by_ms` is left out (截止早于暂缓时间的档不显示).
pub fn available_snooze_presets(
    now_ms: i64,
    tz: &TimeZone,
    send_by_ms: Option<i64>,
    cfg: &PushConfig,
) -> Vec<(SnoozePreset, i64)> {
    if local_date(now_ms, tz).is_none() {
        return Vec::new();
    }
    [
        SnoozePreset::Tonight,
        SnoozePreset::TomorrowMorning,
        SnoozePreset::NextMonday,
    ]
    .into_iter()
    .filter_map(|p| compute_snooze_until(p, now_ms, tz, cfg).map(|t| (p, t)))
    .filter(|(_, t)| send_by_ms.is_none_or(|by| *t < by))
    .collect()
}
