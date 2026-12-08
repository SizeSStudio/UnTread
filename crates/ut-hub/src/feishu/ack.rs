//! Card callbacks must be acked within 3 seconds or Feishu shows the clicker an error (12 §6, P3). The WS
//! client already answers 500 at 2.5 s; this wrapper answers *200 with a neutral toast* earlier, so a slow
//! decision (busy writer, slow disk) still looks fine on the phone. The wrapped work keeps running to
//! completion in the background; the click is recorded once it commits.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::oneshot;
use tracing::debug;

use crate::feishu::FeishuError;
use crate::feishu::event::{CardActionTrigger, EventHeader};
use crate::feishu::ingest::CardActionSink;
use crate::feishu::openapi::BoxFut;

/// Leaves 500 ms under the WS client's 2.5 s handler budget for encoding and the wire.
pub const DEFAULT_CARD_ACK_BUDGET: Duration = Duration::from_millis(2_000);

pub struct BudgetedSink {
    inner: Arc<dyn CardActionSink>,
    pub budget: Duration,
}

impl BudgetedSink {
    pub fn new(inner: Arc<dyn CardActionSink>) -> Self {
        Self {
            inner,
            budget: DEFAULT_CARD_ACK_BUDGET,
        }
    }

    pub fn with_budget(inner: Arc<dyn CardActionSink>, budget: Duration) -> Self {
        Self { inner, budget }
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
            let (tx, rx) = oneshot::channel();
            tokio::spawn(async move {
                let _ = tx.send(inner.on_card_action(header, action).await);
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
            serde_json::from_value(json!({ "operator": {}, "action": { "tag": "button" } }))
                .unwrap(),
        )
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
