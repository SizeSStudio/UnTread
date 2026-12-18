//! Feishu in (12 §6): the long connection, startup catch-up and reconnect backfill.
//!
//! - Started only with both app keys in `secrets.env` and `feishu.mode = live`; otherwise skipped with one
//!   log line saying why.
//! - Every message lands in `ut.db` before its ack ([`FeishuInbound`]); the owner's own words in the
//!   owner↔bot DM become a `kind = user` input on the main lane (`payload.data.message_row`); the rest
//!   waits for triage (`messages.triage_status = pending`, [`super::triage`]).
//! - Feishu does not redeliver (log.md P3): once connected, every chat is re-read from its own cursor, and
//!   after a reconnect from just before the drop or its cursor, whichever is older ([`Backfiller`]). Further reconnect hooks (re-pushing pending
//!   approval cards) are chained after it.
//! - Card clicks go through the given sink wrapped in [`BudgetedSink`], so the 3 s ack holds however slow
//!   the decision is.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;

use crate::feishu::ack::{BudgetedSink, CardMessageUpdate};
use crate::feishu::client::{
    ConnectionState, FeishuWsClient, FeishuWsConfig, FeishuWsHandle, ReconnectBackfillHook,
};
use crate::feishu::hooks::HookChain;
use crate::feishu::ingest::{
    Backfiller, CardActionSink, FeishuInbound, Ingest, IngestConfig, MAIN_LANE,
};
use crate::feishu::openapi::OpenApi;
use crate::feishu::redact::{Redactor, SecretString};
use crate::store::{Store, now_ms};

use super::BootError;
use super::settings::{FeishuMode, Settings};

/// Bot OpenAPI request timeout.
const API_TIMEOUT: Duration = Duration::from_secs(15);

/// Why Feishu is not running, for logs and `ut status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeishuOff {
    NoCredentials,
    Shadow,
}

impl FeishuOff {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoCredentials => "off (no FEISHU_APP_ID / FEISHU_APP_SECRET in secrets.env)",
            Self::Shadow => "off (channels.yaml feishu.mode = shadow)",
        }
    }
}

/// The bot-side Feishu clients, built once and shared by in and out.
#[derive(Clone)]
pub struct FeishuApp {
    pub api: OpenApi,
    pub app_id: String,
    pub app_secret: SecretString,
    pub domain: Option<String>,
    pub redactor: Redactor,
}

impl FeishuApp {
    /// `Err(off)` when Feishu should not run; the reason is logged by the caller.
    pub fn from_boot(
        settings: &Settings,
        creds: Option<(String, SecretString)>,
        redactor: Redactor,
    ) -> Result<Result<Self, FeishuOff>, BootError> {
        if settings.feishu_mode == FeishuMode::Shadow {
            return Ok(Err(FeishuOff::Shadow));
        }
        let Some((app_id, app_secret)) = creds else {
            return Ok(Err(FeishuOff::NoCredentials));
        };
        let domain = settings.hub.feishu.domain.clone();
        let api = OpenApi::new(
            domain.as_deref(),
            app_id.clone(),
            app_secret.clone(),
            API_TIMEOUT,
        )
        .map_err(|e| {
            BootError::Start(format!("feishu api: {}", redactor.redact(&e.to_string())))
        })?;
        Ok(Ok(Self {
            api,
            app_id,
            app_secret,
            domain,
            redactor,
        }))
    }
}

/// The running inbound side.
pub struct FeishuIn {
    pub ingest: Arc<Ingest>,
    pub backfiller: Arc<Backfiller>,
    pub handle: FeishuWsHandle,
    catchup: tokio::task::JoinHandle<()>,
    watcher: tokio::task::JoinHandle<()>,
}

impl Drop for FeishuIn {
    fn drop(&mut self) {
        self.handle.shutdown();
        self.catchup.abort();
        self.watcher.abort();
    }
}

impl FeishuIn {
    pub fn state(&self) -> watch::Receiver<ConnectionState> {
        self.handle.subscribe_state()
    }

    /// Connects and starts the startup catch-up. `cards` takes card clicks (behind the ack budget);
    /// `updater` puts late click results on the card; `hooks` run after the backfill on each reconnect.
    pub fn start(
        app: &FeishuApp,
        settings: &Settings,
        store: Store,
        cards: Arc<dyn CardActionSink>,
        updater: Option<Arc<dyn CardMessageUpdate>>,
        hooks: Vec<Arc<dyn ReconnectBackfillHook>>,
    ) -> Result<Self, BootError> {
        let f = &settings.hub.feishu;
        let ingest = Arc::new(Ingest::new(
            store,
            IngestConfig {
                owner_open_id: settings.owner_feishu.clone(),
                owner_dm_chat: f.owner_dm_chat.clone(),
                main_lane: MAIN_LANE.to_owned(),
                tz: settings.hub.tz.clone(),
                bot_open_id: None,
                bot_name: None,
            },
        ));
        {
            let ingest_bg = ingest.clone();
            let api_bg = app.api.clone();
            tokio::spawn(async move {
                match api_bg.bot_info().await {
                    Ok((open_id, name)) => {
                        ingest_bg.set_bot_identity(open_id, name);
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "failed fetching Feishu bot info for @mention matching");
                    }
                }
            });
        }
        let mut backfiller = Backfiller::new(
            ingest.clone(),
            Arc::new(app.api.clone()),
            app.redactor.clone(),
        );
        if let Some(s) = f.backfill_slack_s {
            backfiller.slack = Duration::from_secs(s);
        }
        if let Some(s) = f.backfill_max_lookback_s {
            backfiller.max_lookback = Duration::from_secs(s);
        }
        let backfiller = Arc::new(backfiller);

        let mut sink = BudgetedSink::new(cards);
        if let Some(u) = updater {
            sink = sink.with_updater(u);
        }
        let mut chain: Vec<Arc<dyn ReconnectBackfillHook>> = vec![backfiller.clone()];
        chain.extend(hooks);

        let mut cfg = FeishuWsConfig::new(app.app_id.clone(), app.app_secret.clone());
        if let Some(d) = &app.domain {
            cfg.domain = d.clone();
        }
        if let Some(ms) = f.timing_unit_ms {
            cfg.timing_unit = Duration::from_millis(ms.max(1));
        }
        let client = FeishuWsClient::new(
            cfg,
            Arc::new(FeishuInbound::new(ingest.clone(), Arc::new(sink))),
            Arc::new(HookChain(chain)),
        )
        .map_err(|e| {
            BootError::Start(format!(
                "feishu client: {}",
                app.redactor.redact(&e.to_string())
            ))
        })?;
        let handle = client.start();
        let watcher = tokio::spawn(log_states(handle.subscribe_state()));

        // Startup catch-up: messages sent while the hub was down (no event will ever come for them). Only
        // once the long connection is up: the window must reach the moment live events start arriving,
        // and the client's reconnect backfill only covers drops after a first connect.
        let bf = backfiller.clone();
        let redactor = app.redactor.clone();
        let mut state = handle.subscribe_state();
        let catchup = tokio::spawn(async move {
            if state
                .wait_for(|s| *s == ConnectionState::Connected)
                .await
                .is_err()
            {
                return;
            }
            match bf.backfill_since_cursors(now_ms()).await {
                Ok(r) => tracing::info!(
                    chats = r.chats,
                    fetched = r.fetched,
                    inserted = r.inserted,
                    failed_chats = r.failed_chats,
                    "feishu startup catch-up done"
                ),
                Err(e) => tracing::warn!(
                    error = %redactor.redact(&e.to_string()),
                    "feishu startup catch-up failed; the next reconnect re-reads from each chat's cursor"
                ),
            }
        });
        tracing::info!(
            owner = settings.owner_feishu.is_some(),
            "feishu long connection starting"
        );
        Ok(Self {
            ingest,
            backfiller,
            handle,
            catchup,
            watcher,
        })
    }
}

async fn log_states(mut rx: watch::Receiver<ConnectionState>) {
    let mut last = *rx.borrow();
    while rx.changed().await.is_ok() {
        let now = *rx.borrow();
        if now != last {
            match now {
                ConnectionState::Connected => tracing::info!("feishu connected"),
                ConnectionState::Reconnecting => {
                    tracing::warn!("feishu disconnected; reconnecting")
                }
                ConnectionState::Failed => tracing::error!("feishu long connection gave up"),
                s => tracing::debug!(state = ?s, "feishu state"),
            }
            last = now;
        }
    }
}
