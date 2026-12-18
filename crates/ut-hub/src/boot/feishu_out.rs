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

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::{Mutex, Notify};
use ut_protocol::api::views::Identity;

use crate::feishu::ack::CardMessageUpdate;
use crate::feishu::client::ReconnectBackfillHook;
use crate::feishu::ingest::CardActionSink;
use crate::feishu::openapi::{BoxFut, OpenApi};
use crate::outbox::Outbox;
use crate::outbox::cards::{
    ApprovalCards, BotCardPoster, CardPoster, PosterUpdater, RepushOnReconnect,
};
use crate::outbox::git_comment::GitCommentTransport;
use crate::outbox::lark_cli::{LarkCli, LarkCliConfig};
use crate::outbox::mentions::{MentionCandidate, parse_feishu_chat_members_json};
use crate::outbox::sender::{ChatMemberResolver, Sender};
use crate::outbox::transport::{
    AuthProblem, AuthState, BotTransport, OutboundMessage, Router, SendError, Transport,
};

use super::feishu_in::FeishuApp;
use super::settings::Settings;

const CHAT_MEMBERS_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const CHAT_MEMBERS_CACHE_MAX_CHATS: usize = 256;

/// Live Feishu chat member fetcher with a bounded 5-minute TTL cache.
struct FeishuChatMemberResolver {
    lark_cli: LarkCli,
    bot_api: Option<OpenApi>,
    cache: Mutex<HashMap<String, (Instant, Vec<MentionCandidate>)>>,
}

impl FeishuChatMemberResolver {
    fn new(lark_cli: LarkCli, bot_api: Option<OpenApi>) -> Self {
        Self {
            lark_cli,
            bot_api,
            cache: Mutex::new(HashMap::new()),
        }
    }

    async fn fetch_via_bot(&self, chat_id: &str) -> Result<Vec<MentionCandidate>, String> {
        let Some(api) = &self.bot_api else {
            return Err("bot OpenApi not configured".into());
        };
        let items = api
            .list_chat_members(chat_id)
            .await
            .map_err(|e| e.to_string())?;
        Ok(parse_feishu_chat_members_json(&json!({ "items": items })))
    }
}

impl ChatMemberResolver for FeishuChatMemberResolver {
    fn fetch_chat_members<'a>(
        &'a self,
        identity: Identity,
        chat_id: &'a str,
    ) -> BoxFut<'a, Result<Vec<MentionCandidate>, String>> {
        Box::pin(async move {
            {
                let cache = self.cache.lock().await;
                if let Some((fetched_at, members)) = cache.get(chat_id)
                    && fetched_at.elapsed() < CHAT_MEMBERS_CACHE_TTL
                {
                    return Ok(members.clone());
                }
            }
            let fetched = match identity {
                Identity::Owner => match self.lark_cli.chat_members_as_user(chat_id).await {
                    Ok(m) => Ok(m),
                    Err(owner_err) => match self.fetch_via_bot(chat_id).await {
                        Ok(m) => Ok(m),
                        Err(_) => Err(owner_err.to_string()),
                    },
                },
                Identity::Bot => match self.fetch_via_bot(chat_id).await {
                    Ok(m) => Ok(m),
                    Err(bot_err) => match self.lark_cli.chat_members_as_user(chat_id).await {
                        Ok(m) => Ok(m),
                        Err(_) => Err(bot_err),
                    },
                },
            }?;
            let mut cache = self.cache.lock().await;
            if cache.len() >= CHAT_MEMBERS_CACHE_MAX_CHATS && !cache.contains_key(chat_id) {
                let now = Instant::now();
                cache.retain(|_, (ts, _)| now.saturating_duration_since(*ts) < CHAT_MEMBERS_CACHE_TTL);
                if cache.len() >= CHAT_MEMBERS_CACHE_MAX_CHATS
                    && let Some(oldest_key) = cache
                        .iter()
                        .min_by_key(|(_, (ts, _))| *ts)
                        .map(|(k, _)| k.clone())
                {
                    cache.remove(&oldest_key);
                }
            }
            cache.insert(chat_id.to_owned(), (Instant::now(), fetched.clone()));
            Ok(fetched)
        })
    }
}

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
        let mut member_resolver: Option<Arc<dyn ChatMemberResolver>> = None;
        let transport = transport.unwrap_or_else(|| {
            let redactor = app
                .map(|a| a.redactor.clone())
                .unwrap_or_else(|| crate::feishu::redact::Redactor::new(Vec::<String>::new()));
            let lark_cli = LarkCli::new(
                LarkCliConfig {
                    bin: settings.lark_cli_bin(),
                    home: settings.lark_cli_home(),
                    timeout: settings.hub.lark_cli.timeout_s.map_or(
                        crate::outbox::lark_cli::DEFAULT_TIMEOUT,
                        Duration::from_secs,
                    ),
                },
                redactor.clone(),
            );
            member_resolver = Some(Arc::new(FeishuChatMemberResolver::new(
                lark_cli.clone(),
                app.map(|a| a.api.clone()),
            )));
            let owner: Arc<dyn Transport> = Arc::new(lark_cli);
            let bot: Arc<dyn Transport> = match app {
                Some(a) => Arc::new(
                    BotTransport::new(a.api.clone()).with_blobs_dir(settings.ut_home.join("blobs")),
                ),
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
        let mut sender = Sender::new(outbox.clone(), transport, settings.sender());
        if let Some(resolver) = member_resolver {
            sender = sender.with_member_resolver(resolver);
        }
        let sender = Arc::new(sender);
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
