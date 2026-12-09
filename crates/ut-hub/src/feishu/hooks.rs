//! Several reconnect hooks on one client (backfill messages, re-push pending cards …). The WS client takes
//! one hook; this runs each in order and reports the first failure after running them all.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::feishu::FeishuError;
use crate::feishu::client::{ReconnectBackfillHook, ReconnectContext};

pub struct HookChain(pub Vec<Arc<dyn ReconnectBackfillHook>>);

impl ReconnectBackfillHook for HookChain {
    fn on_reconnected(
        &self,
        ctx: ReconnectContext,
    ) -> Pin<Box<dyn Future<Output = Result<(), FeishuError>> + Send + '_>> {
        Box::pin(async move {
            let mut first_err = None;
            for h in &self.0 {
                if let Err(e) = h.on_reconnected(ctx.clone()).await {
                    first_err.get_or_insert(e);
                }
            }
            first_err.map_or(Ok(()), Err)
        })
    }
}
