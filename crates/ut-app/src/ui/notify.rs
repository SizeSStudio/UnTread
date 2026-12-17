//! Native desktop Dock badge and quiet local notifications over `nsh_core`'s `Notifications` API
//! (`huacnlee/noop/app/notify.ts` pattern, `DESIGN §底线` & `12 §5.1`).
//!
//! - Dock badge (`set_badge`) follows `waiting_count` automatically (needs no OS permission on
//!   macOS; `0` clears the badge).
//! - Local system notifications honor `UserPreferences::notification_mode` (`Off` / `Banner` /
//!   `Sound` / `BannerAndSound`), only fire for newly arriving items on live paired sessions after
//!   the initial snapshot seeds, only send when OS notification permission is already granted
//!   (never prompting unrequested OS dialogs on boot), close automatically once resolved, and
//!   never include raw `self/` or secret material.

use std::collections::HashSet;

use nsh_core::{
    element::desktop::current_window,
    notifications::{Notification, NotificationPermission},
    prelude::*,
};
use ut_client::preferences::NotificationMode;
use ut_protocol::api::types::Domain;
use ut_protocol::api::views::{WaitingKind, WaitingView};

use crate::store::AppStore;

const WAITING_NOTIF_PREFIX: &str = "ut-waiting:";
const MAX_BODY_CHARS: usize = 120;

/// Stable notification ID for a waiting item.
pub(crate) fn waiting_notification_id(waiting_id: &str) -> String {
    format!("{WAITING_NOTIF_PREFIX}{waiting_id}")
}

/// Extracts the underlying waiting item ID from a pressed notification ID.
pub(crate) fn parse_waiting_notification_id(notif_id: &str) -> Option<&str> {
    notif_id.strip_prefix(WAITING_NOTIF_PREFIX)
}

/// Short human-readable title for a waiting kind.
fn waiting_notification_title(kind: WaitingKind) -> &'static str {
    match kind {
        WaitingKind::Approval | WaitingKind::OutboxConfirm | WaitingKind::AwaitingAuth => {
            "需要你确认"
        }
        WaitingKind::Ask | WaitingKind::NeedsYou => "等你回复",
        WaitingKind::MailDeadline => "有时效邮件待处理",
        WaitingKind::ReviewVerdict => "评审结论待定夺",
        WaitingKind::SeatAlert => "席位状态提醒",
        WaitingKind::NotInstalled => "新版本待更新",
        WaitingKind::Glance => "有一条新提醒",
    }
}

fn truncate_body(raw: &str) -> String {
    let compact: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = compact.chars();
    let head: String = chars.by_ref().take(MAX_BODY_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// Returns `true` when a waiting item touches personal / `self/` context whose text must stay
/// redacted on OS notification banners and lock screens (`DESIGN §读5.1`).
fn redact_waiting(item: &WaitingView, domain: Option<Domain>) -> bool {
    domain != Some(Domain::Work)
        || item.lane.as_ref().is_some_and(|l| {
            l.0 == "personal"
                || l.0.starts_with("personal:")
                || l.0 == "console:main"
                || l.0.starts_with("console:personal:")
        })
        || item
            .source_path
            .as_deref()
            .is_some_and(|p| p == "self" || p.starts_with("self/"))
}

/// Formats one waiting item into a quiet, redacted local [`Notification`], or `None` when
/// notifications are turned off by the user's preference.
///
/// `nsh` exposes banner notifications with an optional `silent` flag, so `Banner` maps to silent
/// delivery while `Sound` and `BannerAndSound` deliver with the system alert sound.
pub(crate) fn format_waiting_notification(
    item: &WaitingView,
    mode: NotificationMode,
    domain: Option<Domain>,
) -> Option<Notification> {
    if mode == NotificationMode::Off {
        return None;
    }
    let (title, body) = if redact_waiting(item, domain) {
        ("UnTread", "有新的待办，请打开查看".to_owned())
    } else {
        let title = waiting_notification_title(item.kind);
        let body = truncate_body(if item.title.trim().is_empty() {
            item.detail.as_deref().unwrap_or("")
        } else {
            item.title.as_str()
        });
        (title, body)
    };
    let silent = matches!(mode, NotificationMode::Banner);
    Some(Notification::new(waiting_notification_id(&item.id), title, body).silent(silent))
}

/// Installs reactive Dock badge sync and live local notifications on the desktop workbench owner.
pub(crate) fn install_desktop_notifications(store: AppStore) {
    let waiting_count = computed(move || store.read(|app| app.waiting_count()));
    effect(move || {
        let count = u32::try_from(waiting_count.get()).unwrap_or(u32::MAX);
        set_badge(count);
    });

    // Track waiting IDs across live snapshots so only newly arriving items notify and resolved
    // items auto-close. Demo / unpaired sessions never emit OS notifications.
    let seeded = stored(false);
    let seen = stored(HashSet::<String>::new());
    let shown = stored(HashSet::<String>::new());

    effect(move || {
        let (is_live_connected, mode, items) = store.read(|app| {
            let live = !app.is_demo_mode
                && !app.is_unpaired()
                && app.session.connection.state().is_connected();
            (
                live,
                app.preferences.notification_mode,
                app.session.store.waiting_sorted().into_iter().cloned().collect::<Vec<_>>(),
            )
        });

        if !is_live_connected {
            seeded.replace(false);
            seen.with(|s| s.clear());
            return;
        }

        let current_ids: HashSet<String> = items.iter().map(|w| w.id.clone()).collect();

        // Auto-close any previously shown notifications whose waiting item was resolved.
        let resolved: Vec<String> = shown.with(|s| {
            let done: Vec<String> = s
                .iter()
                .filter(|id| !current_ids.contains(*id))
                .cloned()
                .collect();
            for id in &done {
                s.remove(id);
            }
            done
        });
        for id in resolved {
            close_notification(waiting_notification_id(&id));
        }

        // First connected snapshot only seeds known IDs so launching never blasts old backlog.
        if !seeded.get() {
            seeded.replace(true);
            seen.with(|s| {
                s.clear();
                s.extend(current_ids);
            });
            return;
        }

        let mut fresh = Vec::new();
        seen.with(|s| {
            for item in &items {
                if s.insert(item.id.clone()) {
                    fresh.push(item.clone());
                }
            }
            s.retain(|id| current_ids.contains(id));
        });

        if fresh.is_empty() || mode == NotificationMode::Off {
            return;
        }

        let pending: Vec<(String, Notification)> = fresh
            .iter()
            .filter_map(|item| {
                let domain = store.read(|app| {
                    let lane = item.lane.as_ref()?;
                    app.session.store.threads.get(lane).map(|t| t.domain)
                });
                format_waiting_notification(item, mode, domain).map(|n| (item.id.clone(), n))
            })
            .collect();
        if pending.is_empty() {
            return;
        }

        spawn(async move {
            // Only deliver when OS permission is already granted; never pop an unexpected prompt.
            if notification_permission().await != NotificationPermission::Granted {
                return;
            }
            for (waiting_id, notif) in pending {
                if show_notification(notif).await {
                    shown.with(|s| {
                        s.insert(waiting_id);
                    });
                }
            }
        });
    });

    // Clicking a system notification brings the window to front and jumps straight to that item.
    let press_win = current_window();
    spawn(async move {
        loop {
            let id = next_notification_press().await;
            let Some(waiting_id) = parse_waiting_notification_id(&id).map(str::to_owned) else {
                continue;
            };
            press_win.show();
            press_win.focus();
            let target = store.read_untracked(|app| {
                app.session
                    .store
                    .waiting_sorted()
                    .into_iter()
                    .find(|w| w.id == waiting_id)
                    .cloned()
            });
            store.open_waiting();
            if let Some(item) = target {
                crate::views::today::open_waiting_in_inspector(store, &item);
            }
        }
    });

    cleanup(|| {
        set_badge(0);
    });
}

#[cfg(test)]
mod tests {
    use ut_protocol::api::views::{EntityKind, EntityRef};

    use super::*;

    fn sample_waiting(kind: WaitingKind, title: &str) -> WaitingView {
        WaitingView {
            id: "w_sample_1".to_owned(),
            kind,
            title: title.to_owned(),
            target: EntityRef {
                entity: EntityKind::Approval,
                id: "ap_1".to_owned(),
            },
            lane: None,
            project_id: None,
            since: 0,
            rank: 10,
            due_at: None,
            silent_consent: false,
            suggested_project: None,
            detail: Some("补充详情".to_owned()),
            source_path: None,
            snoozed_until: None,
            snooze_options: Vec::new(),
        }
    }

    #[test]
    fn notification_respects_mode_and_truncates_long_titles() {
        let item = sample_waiting(WaitingKind::OutboxConfirm, "请确认发送给合作方的进度回复");
        assert!(
            format_waiting_notification(&item, NotificationMode::Off, Some(Domain::Work)).is_none()
        );

        let banner =
            format_waiting_notification(&item, NotificationMode::Banner, Some(Domain::Work))
                .expect("banner mode builds notification");
        assert_eq!(banner.id, "ut-waiting:w_sample_1");
        assert_eq!(banner.title, "需要你确认");
        assert!(banner.silent);

        let loud = format_waiting_notification(
            &item,
            NotificationMode::BannerAndSound,
            Some(Domain::Work),
        )
        .expect("banner+sound mode builds notification");
        assert!(!loud.silent);

        let long_item = sample_waiting(WaitingKind::Ask, &"字".repeat(150));
        let truncated =
            format_waiting_notification(&long_item, NotificationMode::Banner, Some(Domain::Work))
                .expect("long title truncates cleanly");
        assert_eq!(truncated.body.chars().count(), MAX_BODY_CHARS + 1);
        assert!(truncated.body.ends_with('…'));
    }

    #[test]
    fn notification_id_round_trips() {
        let nid = waiting_notification_id("approval:ap_42");
        assert_eq!(parse_waiting_notification_id(&nid), Some("approval:ap_42"));
        assert_eq!(parse_waiting_notification_id("other:id"), None);
    }

    #[test]
    fn personal_waiting_items_are_redacted_for_os_banners() {
        let mut personal = sample_waiting(WaitingKind::Ask, "私人记录原文不应上锁屏");
        personal.lane = Some(ut_protocol::api::types::LaneId("personal".to_owned()));
        let notif =
            format_waiting_notification(&personal, NotificationMode::Banner, Some(Domain::Work))
                .expect("personal waiting still notifies gently");
        assert_eq!(notif.title, "UnTread");
        assert_eq!(notif.body, "有新的待办，请打开查看");
        assert!(!notif.body.contains("私人记录原文"));

        for (lane, domain) in [
            ("console:main", Some(Domain::Work)),
            ("private-thread", Some(Domain::Personal)),
            ("not-loaded", None),
        ] {
            personal.lane = Some(ut_protocol::api::types::LaneId::from(lane));
            let banner =
                format_waiting_notification(&personal, NotificationMode::Banner, domain).unwrap();
            assert_eq!(banner.body, "有新的待办，请打开查看");
        }

        let mut self_path = sample_waiting(WaitingKind::Glance, "命盘细节不应上锁屏");
        self_path.source_path = Some("self/notes.md".to_owned());
        let self_notif = format_waiting_notification(
            &self_path,
            NotificationMode::BannerAndSound,
            Some(Domain::Work),
        )
        .expect("self path waiting redacted");
        assert_eq!(self_notif.title, "UnTread");
        assert_eq!(self_notif.body, "有新的待办，请打开查看");
    }
}
