//! Feishu out (12 §3.3, §6): the outbox sender and the approval cards (send and glance).
//!
//! - One [`Outbox`] for the whole hub: the MCP layer enqueues through it (`OutboxPort`), the cards and the
//!   sender watch its signals. It exists even without Feishu (client approvals still work).
//! - [`Sender`] is the only code that sends. Owner-identity sends go through `lark-cli` (the owner's login
//!   under `$UT_HOME/lark` by default; started with a cleared environment), bot sends through the bot
//!   OpenAPI. Without Feishu credentials bot sends fail permanently with a clear reason.
//! - [`ApprovalCards`] posts a card in the owner's DM for each pending send/glance approval, keeps cards in
//!   step with the database, takes the clicks (behind the 3 s ack budget, see `feishu_in`) and re-pushes
//!   pending cards after a reconnect. It needs the owner's `open_id` (`people.yaml`); without it no card
//!   is posted and approvals are decided in the client.
//! - `shadow` mode: nothing here runs (no sends, no cards), as in TS.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use ut_protocol::api::views::Identity;

use crate::feishu::ack::CardMessageUpdate;
use crate::feishu::client::ReconnectBackfillHook;
use crate::feishu::ingest::CardActionSink;
use crate::feishu::openapi::BoxFut;
use crate::outbox::Outbox;
use crate::outbox::cards::{
    ApprovalCards, BotCardPoster, CardPoster, PosterUpdater, RepushOnReconnect,
};
use crate::outbox::git_comment::GitCommentTransport;
use crate::outbox::lark_cli::{LarkCli, LarkCliConfig};
use crate::outbox::sender::Sender;
use crate::outbox::transport::{
    AuthProblem, AuthState, BotTransport, OutboundMessage, Router, SendError, Transport,
};

use super::feishu_in::FeishuApp;
use super::settings::Settings;

/// Bot transport when the app is not configured: every bot send fails with the reason.
struct NoBot;

impl Transport for NoBot {
    fn send<'a>(&'a self, _msg: &'a OutboundMessage) -> BoxFut<'a, Result<String, SendError>> {
        Box::pin(async {
            Err(SendError::Permanent(
                "no Feishu app configured (FEISHU_APP_ID / FEISHU_APP_SECRET)".into(),
            ))
        })
    }

    fn renew<'a>(&'a self, _identity: Identity) -> BoxFut<'a, AuthState> {
        Box::pin(async { AuthState::NotReady(AuthProblem::Missing) })
    }
}

pub struct FeishuOut {
    pub sender: Arc<Sender>,
    pub cards: Option<Arc<ApprovalCards>>,
    pub poster: Option<Arc<dyn CardPoster>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for FeishuOut {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

impl FeishuOut {
    /// Builds the sender and (with Feishu and an owner id) the approval cards; `run` starts their loops.
    pub fn build(
        outbox: &Outbox,
        settings: &Settings,
        app: Option<&FeishuApp>,
        transport: Option<Arc<dyn Transport>>,
    ) -> Self {
        let transport = transport.unwrap_or_else(|| {
            let redactor = app
                .map(|a| a.redactor.clone())
                .unwrap_or_else(|| crate::feishu::redact::Redactor::new(Vec::<String>::new()));
            let owner: Arc<dyn Transport> = Arc::new(LarkCli::new(
                LarkCliConfig {
                    bin: settings.lark_cli_bin(),
                    home: settings.lark_cli_home(),
                    timeout: settings.hub.lark_cli.timeout_s.map_or(
                        crate::outbox::lark_cli::DEFAULT_TIMEOUT,
                        Duration::from_secs,
                    ),
                },
                redactor.clone(),
            ));
            let bot: Arc<dyn Transport> = match app {
                Some(a) => Arc::new(BotTransport::new(a.api.clone())),
                None => Arc::new(NoBot),
            };
            let git_comment: Arc<dyn Transport> = Arc::new(GitCommentTransport::new(
                settings.ut_home.clone(),
                redactor,
            ));
            Arc::new(Router {
                owner,
                bot,
                git_comment: Some(git_comment),
            })
        });
        let sender = Arc::new(Sender::new(outbox.clone(), transport, settings.sender()));
        let (cards, poster) = match (app, settings.owner_feishu.clone()) {
            (Some(a), Some(owner)) => {
                let poster: Arc<dyn CardPoster> =
                    Arc::new(BotCardPoster::new(a.api.clone(), owner.clone()));
                let cards = Arc::new(ApprovalCards::new(
                    outbox.clone(),
                    poster.clone(),
                    Some(owner),
                    Some(sender.kicker()),
                ));
                (Some(cards), Some(poster))
            }
            (Some(_), None) => {
                tracing::warn!(
                    "people.yaml has no owner.ids.feishu: approval cards are off; approve in the client"
                );
                (None, None)
            }
            _ => (None, None),
        };
        Self {
            sender,
            cards,
            poster,
            tasks: Vec::new(),
        }
    }

    pub fn run(&mut self, settings: &Settings) {
        self.tasks.push(tokio::spawn(
            self.sender.clone().run(settings.outbox_tick()),
        ));
        if let Some(c) = &self.cards {
            self.tasks
                .push(tokio::spawn(c.clone().run(settings.card_tick())));
        }
        tracing::info!(cards = self.cards.is_some(), "outbox sender started");
    }

    /// Waits for the sender's current pass to end, then stops the loops (dropping `self`).
    pub async fn quiesce(self) {
        let sender = self.sender.clone();
        let _pass = sender.pass_lock().await;
        drop(self);
    }

    pub fn kicker(&self) -> Arc<Notify> {
        self.sender.kicker()
    }

    /// What the long connection needs from this side.
    pub fn card_sink(&self) -> Option<Arc<dyn CardActionSink>> {
        self.cards.clone().map(|c| c as Arc<dyn CardActionSink>)
    }

    pub fn updater(&self) -> Option<Arc<dyn CardMessageUpdate>> {
        self.poster
            .clone()
            .map(|p| Arc::new(PosterUpdater(p)) as Arc<dyn CardMessageUpdate>)
    }

    pub fn reconnect_hooks(&self) -> Vec<Arc<dyn ReconnectBackfillHook>> {
        self.cards
            .clone()
            .map(|c| Arc::new(RepushOnReconnect(c)) as Arc<dyn ReconnectBackfillHook>)
            .into_iter()
            .collect()
    }
}
