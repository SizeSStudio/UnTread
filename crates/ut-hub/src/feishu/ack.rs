//! Card callbacks must be acked within 3 seconds or Feishu shows the clicker an error (12 §6, P3). The WS
//! client already answers 500 at 2.5 s; this wrapper answers *200 with a neutral toast* earlier, so a slow
//! decision (busy writer, slow disk) still looks fine on the phone. The wrapped work keeps running to
//! completion in the background, and its result is not dropped: a late success puts the card on the
//! message (through the message API, the ack is gone) as the sink re-renders it from what is stored now,
//! a late failure is logged and the card says the click did not go through so the owner clicks again.
//! The sink decides whether the clicked message is its own ([`LateCard::Leave`] otherwise).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::oneshot;
use tracing::{debug, warn};

use crate::feishu::FeishuError;
use crate::feishu::event::{CardActionTrigger, EventHeader};
use crate::feishu::ingest::{CardActionSink, LateCard};
use crate::feishu::openapi::{ApiCallError, BoxFut};

/// Leaves 500 ms under the WS client's 2.5 s handler budget for encoding and the wire.
pub const DEFAULT_CARD_ACK_BUDGET: Duration = Duration::from_millis(2_000);

/// Replaces a card message's content after the ack is gone (the bot's message-update API).
pub trait CardMessageUpdate: Send + Sync {
    fn update_card_message<'a>(
        &'a self,
        msg_ref: &'a str,
        card: &'a Value,
    ) -> BoxFut<'a, Result<(), ApiCallError>>;
}

pub struct BudgetedSink {
    inner: Arc<dyn CardActionSink>,
    pub budget: Duration,
    /// Where late results go. Without it a late result is only logged.
    updater: Option<Arc<dyn CardMessageUpdate>>,
}

impl BudgetedSink {
    pub fn new(inner: Arc<dyn CardActionSink>) -> Self {
        Self {
            inner,
            budget: DEFAULT_CARD_ACK_BUDGET,
            updater: None,
        }
    }

    pub fn with_budget(inner: Arc<dyn CardActionSink>, budget: Duration) -> Self {
        Self {
            inner,
            budget,
            updater: None,
        }
    }

    /// Late results update the clicked card message through `updater`.
    pub fn with_updater(mut self, updater: Arc<dyn CardMessageUpdate>) -> Self {
        self.updater = Some(updater);
        self
    }
}

/// Generic "did not go through" card when the sink has no better rendering.
pub fn failed_notice() -> Value {
    json!({
        "config": { "wide_screen_mode": true, "update_multi": true },
        "elements": [{ "tag": "markdown", "content": "刚才的点击没处理成功，请再点一次。" }],
    })
}

/// The click's result arrived after the ack: put it on the card message.
async fn deliver_late(
    inner: &dyn CardActionSink,
    updater: Option<&dyn CardMessageUpdate>,
    action: &CardActionTrigger,
    result: Result<Option<Value>, FeishuError>,
) {
    let msg_ref = action
        .context
        .as_ref()
        .and_then(|c| c.open_message_id.clone());
    // A success is re-rendered by the sink from what is stored now (another click may have landed in
    // between); a failure gets the card as it stands plus "click again".
    let card = match result {
        Ok(None) => return,
        Ok(Some(resp)) => match inner.late_card(action, false).await {
            LateCard::Show(card) => card,
            LateCard::Leave => return,
            LateCard::Default => match resp.pointer("/card/data") {
                Some(card) => card.clone(),
                None => return,
            },
        },
        Err(e) => {
            warn!(error = %e, "card action failed after the ack; asking for another click");
            match inner.late_card(action, true).await {
                LateCard::Show(card) => card,
                LateCard::Leave => return,
                LateCard::Default => failed_notice(),
            }
        }
    };
    let (Some(updater), Some(msg_ref)) = (updater, msg_ref) else {
        warn!("late card result has nowhere to go (no updater or message id)");
        return;
    };
    if let Err(e) = updater.update_card_message(&msg_ref, &card).await {
        warn!(error = %e, "late card result not delivered");
    }
}

/// What the clicker sees when the decision is still being written: no claim either way.
pub fn pending_toast() -> Value {
    json!({ "toast": { "type": "info", "content": "已收到，处理中" } })
}

impl CardActionSink for BudgetedSink {
    fn on_card_action(
        &self,
        header: EventHeader,
        action: CardActionTrigger,
    ) -> BoxFut<'_, Result<Option<Value>, FeishuError>> {
        Box::pin(async move {
            // Run the work on its own task so missing the budget does not cancel it half-way.
            let inner = self.inner.clone();
            let updater = self.updater.clone();
            let (tx, rx) = oneshot::channel();
            tokio::spawn(async move {
                let late_action = action.clone();
                let result = inner.on_card_action(header, action).await;
                // The receiver is gone once the budget ran out: the result is late, deliver it ourselves.
                if let Err(result) = tx.send(result) {
                    deliver_late(inner.as_ref(), updater.as_deref(), &late_action, result).await;
                }
            });
            match tokio::time::timeout(self.budget, rx).await {
                Ok(Ok(result)) => result,
                Ok(Err(_)) => Err(FeishuError::Handler(
                    "card action task ended without a result".into(),
                )),
                Err(_) => {
                    debug!("card action over budget; acked with a pending toast");
                    Ok(Some(pending_toast()))
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    struct Slow(Duration, Arc<AtomicBool>);

    impl CardActionSink for Slow {
        fn on_card_action(
            &self,
            _header: EventHeader,
            _action: CardActionTrigger,
        ) -> BoxFut<'_, Result<Option<Value>, FeishuError>> {
            Box::pin(async move {
                tokio::time::sleep(self.0).await;
                self.1.store(true, Ordering::SeqCst);
                Ok(Some(
                    json!({ "toast": { "type": "success", "content": "done" } }),
                ))
            })
        }
    }

    fn click() -> (EventHeader, CardActionTrigger) {
        (
            serde_json::from_value(
                json!({ "event_id": "ev_fake", "event_type": "card.action.trigger" }),
            )
            .unwrap(),
            serde_json::from_value(json!({
                "operator": {}, "action": { "tag": "button" },
                "context": { "open_message_id": "om_fake_card" }
            }))
            .unwrap(),
        )
    }

    /// Fails after a delay; renders its own "try again" card.
    struct SlowFail(Duration);

    impl CardActionSink for SlowFail {
        fn on_card_action(
            &self,
            _header: EventHeader,
            _action: CardActionTrigger,
        ) -> BoxFut<'_, Result<Option<Value>, FeishuError>> {
            Box::pin(async move {
                tokio::time::sleep(self.0).await;
                Err(FeishuError::Handler("disk full".into()))
            })
        }
        fn late_card<'a>(
            &'a self,
            _action: &'a CardActionTrigger,
            failed: bool,
        ) -> BoxFut<'a, LateCard> {
            Box::pin(async move {
                assert!(failed);
                LateCard::Show(json!({ "retry": true }))
            })
        }
    }

    struct SlowCard(Duration);

    impl CardActionSink for SlowCard {
        fn on_card_action(
            &self,
            _header: EventHeader,
            _action: CardActionTrigger,
        ) -> BoxFut<'_, Result<Option<Value>, FeishuError>> {
            Box::pin(async move {
                tokio::time::sleep(self.0).await;
                Ok(Some(
                    json!({ "toast": {}, "card": { "type": "raw", "data": { "decided": true } } }),
                ))
            })
        }
    }

    #[derive(Default)]
    struct Updates(std::sync::Mutex<Vec<(String, Value)>>);

    impl CardMessageUpdate for Updates {
        fn update_card_message<'a>(
            &'a self,
            msg_ref: &'a str,
            card: &'a Value,
        ) -> BoxFut<'a, Result<(), ApiCallError>> {
            Box::pin(async move {
                self.0
                    .lock()
                    .unwrap()
                    .push((msg_ref.to_owned(), card.clone()));
                Ok(())
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn late_success_updates_the_card_through_the_message_api() {
        let up = Arc::new(Updates::default());
        let sink =
            BudgetedSink::new(Arc::new(SlowCard(Duration::from_secs(4)))).with_updater(up.clone());
        let (h, a) = click();
        assert_eq!(
            sink.on_card_action(h, a).await.unwrap(),
            Some(pending_toast())
        );
        assert!(up.0.lock().unwrap().is_empty());
        tokio::time::sleep(Duration::from_secs(3)).await;
        let got = up.0.lock().unwrap().clone();
        assert_eq!(
            got,
            [("om_fake_card".to_owned(), json!({ "decided": true }))]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn late_failure_asks_for_another_click() {
        let up = Arc::new(Updates::default());
        let sink =
            BudgetedSink::new(Arc::new(SlowFail(Duration::from_secs(4)))).with_updater(up.clone());
        let (h, a) = click();
        assert_eq!(
            sink.on_card_action(h, a).await.unwrap(),
            Some(pending_toast())
        );
        tokio::time::sleep(Duration::from_secs(3)).await;
        let got = up.0.lock().unwrap().clone();
        assert_eq!(got, [("om_fake_card".to_owned(), json!({ "retry": true }))]);
        // A sink without its own rendering gets the generic notice.
        let up = Arc::new(Updates::default());
        let sink = BudgetedSink::new(Arc::new(Slow(Duration::from_secs(4), Arc::default())))
            .with_updater(up.clone());
        let (h, a) = click();
        sink.on_card_action(h, a).await.unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        // Slow succeeds with a toast only: nothing to put on the card.
        assert!(up.0.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn slow_work_gets_a_pending_toast_in_budget_and_still_finishes() {
        let finished = Arc::new(AtomicBool::new(false));
        let sink = BudgetedSink::new(Arc::new(Slow(Duration::from_secs(5), finished.clone())));
        let t0 = tokio::time::Instant::now();
        let (h, a) = click();
        let resp = sink.on_card_action(h, a).await.unwrap();
        assert_eq!(resp, Some(pending_toast()));
        assert_eq!(t0.elapsed(), DEFAULT_CARD_ACK_BUDGET);
        assert!(t0.elapsed() < Duration::from_secs(3));
        assert!(!finished.load(Ordering::SeqCst));
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(
            finished.load(Ordering::SeqCst),
            "the work is not cancelled by the early ack"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn fast_work_passes_its_own_response_through() {
        let finished = Arc::new(AtomicBool::new(false));
        let sink = BudgetedSink::new(Arc::new(Slow(Duration::from_millis(30), finished)));
        let (h, a) = click();
        let resp = sink.on_card_action(h, a).await.unwrap().unwrap();
        assert_eq!(resp["toast"]["content"], "done");
    }
}
