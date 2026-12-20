//! Owner-identity Feishu IM observer (`DESIGN §读2.2`, `docs/tech/12-rust-migration.md §6 D11`).
//!
//! Complements the bot WebSocket long connection by polling `lark-cli im +messages-search --as user`
//! on a single-flight incremental cursor stored in `kv`:
//! 1. Captures groups where the owner is present but the bot is not (including topic replies).
//! 2. Captures 1-on-1 DMs with colleagues (always excluding the owner↔bot DM to avoid loopback).
//! 3. Captures the owner's own messages sent in the Feishu client (`sender_kind = 'owner'`,
//!    `triage_status = 'skipped'`) so `triage` (`answered_by` / `close_answered` / `load_reviews`)
//!    immediately sees owner replies and settles open events.
//! 4. Enriches newly touched chats on demand via `lark-cli im +chat-messages-list --as user` to fill
//!    `mentions`, `parent_id`, `root_id`, `thread_id`, and `names` without polluting `source_cursors`
//!    (which belongs to the bot OpenAPI `Backfiller`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use jiff::tz::{Offset, TimeZone};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use tracing::{debug, info, warn};
use ut_protocol::api::views::EntityKind;

use crate::feishu::internal_id::contains_internal_id;
use crate::feishu::message::{MENTION_ALL, Mention, render_content};
use crate::feishu::openapi::BoxFut;
use crate::feishu::redact::Redactor;
use crate::kb::timeline::parse_ts;
use crate::lane::{Lanes, MAIN_LANE, ensure_main_lane};
use crate::sources::exec::{CmdError, CmdSpec, run as run_cmd};
use crate::store::{ChangeOp, Store, StoreError, WriteTx, now_ms};

pub const CURSOR_KV_KEY: &str = "feishu.observer.cursor_ms";
pub const STATUS_KV_KEY: &str = "feishu.observer.status";
pub const UAT_ALERT_KV_KEY: &str = "feishu.observer.uat_alert_at";
pub const FAILURE_ALERT_KV_KEY: &str = "feishu.observer.fail_alert_at";

const DEFAULT_INTERVAL: Duration = Duration::from_secs(120);
const DEFAULT_INITIAL_LOOKBACK: Duration = Duration::from_secs(3600);
const DEFAULT_OVERLAP: Duration = Duration::from_secs(120);
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const END_SLACK_MS: i64 = 60_000;
/// Cap each search pass to 24h so recovery after a multi-day UAT outage catches up cleanly in
/// bounded slices without timing out a single giant query.
const MAX_WINDOW_PER_PASS_MS: i64 = 24 * 3600 * 1000;
const MAX_PAGES_PER_PASS: usize = 5;
const MAX_ENRICH_CHATS: usize = 15;
const UAT_ALERT_COOLDOWN_MS: i64 = 6 * 3600 * 1000;
const CONSECUTIVE_FAILURE_ALERT_THRESHOLD: u32 = 5;
const INITIAL_DELAY: Duration = Duration::from_secs(12);

/// Settings for [`FeishuUserObserver`].
#[derive(Debug, Clone)]
pub struct ObserverConfig {
    pub bin: PathBuf,
    pub home: PathBuf,
    pub timeout: Duration,
    pub owner_open_id: Option<String>,
    pub owner_dm_chat: Option<String>,
    /// Observe groups where the owner is present (default on).
    pub observe_groups: bool,
    /// Observe 1-on-1 DMs with others (default off per DESIGN §读2.2; owner↔bot DM always excluded).
    pub observe_dm: bool,
    /// Chat IDs or display names to ignore silently.
    pub mute_chats: BTreeSet<String>,
    pub interval: Duration,
    pub initial_lookback: Duration,
    pub overlap: Duration,
    /// Fallback fixed timezone offset in minutes when [`Self::tz`] is `None`.
    pub tz_offset_min: i32,
    /// Dynamic IANA timezone when available (prevents stale offset across DST transitions).
    pub tz: Option<TimeZone>,
}

impl Default for ObserverConfig {
    fn default() -> Self {
        Self {
            bin: PathBuf::from("lark-cli"),
            home: PathBuf::new(),
            timeout: DEFAULT_TIMEOUT,
            owner_open_id: None,
            owner_dm_chat: None,
            observe_groups: true,
            observe_dm: false,
            mute_chats: BTreeSet::new(),
            interval: DEFAULT_INTERVAL,
            initial_lookback: DEFAULT_INITIAL_LOOKBACK,
            overlap: DEFAULT_OVERLAP,
            tz_offset_min: 8 * 60,
            tz: None,
        }
    }
}

impl ObserverConfig {
    fn offset_min_at(&self, ts_ms: i64) -> i32 {
        if let Some(tz) = &self.tz
            && let Ok(ts) = Timestamp::from_millisecond(ts_ms)
        {
            return tz.to_offset(ts).seconds() / 60;
        }
        self.tz_offset_min
    }
}

/// Result of one [`FeishuUserObserver::run_once`] pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObserverReport {
    pub skipped_reentrant: bool,
    pub fetched: usize,
    pub inserted: usize,
    pub owner_inserted: usize,
    pub enriched_chats: usize,
    pub uat_expired: bool,
    pub error: Option<String>,
}

/// Persisted diagnostics snapshot stored under `kv[feishu.observer.status]` (secret-free).
#[derive(Debug, Clone, Serialize)]
pub struct ObserverStatus {
    pub ok: bool,
    pub last_run_at: i64,
    pub last_ok_at: Option<i64>,
    pub fetched: usize,
    pub inserted: usize,
    pub enriched_chats: usize,
    pub uat_expired: bool,
    pub consecutive_failures: u32,
    pub error: Option<String>,
}

/// Abstraction over running `lark-cli` so unit tests stay deterministic and offline.
pub trait LarkCliRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        bin: &'a Path,
        home: &'a Path,
        args: Vec<String>,
        timeout: Duration,
    ) -> BoxFut<'a, Result<String, String>>;
}

/// Production CLI runner backed by [`crate::sources::exec::run`] (cleared env, bounded time/stdout).
#[derive(Debug, Default, Clone, Copy)]
pub struct ExecLarkCliRunner;

impl LarkCliRunner for ExecLarkCliRunner {
    fn run<'a>(
        &'a self,
        bin: &'a Path,
        home: &'a Path,
        args: Vec<String>,
        timeout: Duration,
    ) -> BoxFut<'a, Result<String, String>> {
        Box::pin(async move {
            let mut spec = CmdSpec::new(bin.display().to_string(), args, timeout);
            if !home.as_os_str().is_empty() {
                spec = spec.env("HOME", home.display().to_string());
            }
            match run_cmd(&spec).await {
                Ok(out) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
                Err(CmdError::Failed { code, stderr }) => {
                    let tail: Vec<&str> = stderr
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty() && !l.to_ascii_lowercase().starts_with("tip:"))
                        .collect();
                    Err(format!("exited with {code:?}: {}", tail.join(" ")))
                }
                Err(e) => Err(e.to_string()),
            }
        })
    }
}

/// Single-flight guard released automatically on drop.
struct FlightGuard(Arc<AtomicBool>);

impl Drop for FlightGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Normalized message row parsed from `lark-cli im +messages-search` / `+chat-messages-list`.
#[derive(Debug, Clone)]
struct CliMessage {
    message_id: String,
    chat_id: String,
    chat_name: Option<String>,
    chat_type: Option<String>,
    thread_id: Option<String>,
    root_id: Option<String>,
    parent_id: Option<String>,
    sender_id: Option<String>,
    sender_name: Option<String>,
    sender_type: String,
    ts_ms: i64,
    msg_type: String,
    content: String,
    mentions: Vec<Mention>,
    partner_id: Option<String>,
    partner_name: Option<String>,
    deleted: bool,
}

/// Owner-identity incremental Feishu IM observer.
pub struct FeishuUserObserver {
    store: Store,
    lanes: Option<Lanes>,
    cfg: ObserverConfig,
    runner: Arc<dyn LarkCliRunner>,
    redactor: Redactor,
    in_flight: Arc<AtomicBool>,
    /// Owner `open_id` resolved from `lark-cli auth status --json` (may differ from bot app's `ou_`).
    cli_owner_open_id: Mutex<Option<String>>,
}

impl FeishuUserObserver {
    pub fn new(
        store: Store,
        lanes: Option<Lanes>,
        cfg: ObserverConfig,
        redactor: Redactor,
    ) -> Self {
        Self::with_runner(store, lanes, cfg, Arc::new(ExecLarkCliRunner), redactor)
    }

    pub fn with_runner(
        store: Store,
        lanes: Option<Lanes>,
        cfg: ObserverConfig,
        runner: Arc<dyn LarkCliRunner>,
        redactor: Redactor,
    ) -> Self {
        Self {
            store,
            lanes,
            cfg,
            runner,
            redactor,
            in_flight: Arc::new(AtomicBool::new(false)),
            cli_owner_open_id: Mutex::new(None),
        }
    }

    /// Resolves the CLI app's user `openId` via `lark-cli auth status --json` so owner messages
    /// are still recognized as `"owner"` even when `lark-cli` uses a different Feishu app from the bot.
    async fn owner_open_ids(&self) -> Vec<String> {
        let mut ids = Vec::new();
        if let Some(id) = self
            .cfg
            .owner_open_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ids.push(id.to_owned());
        }
        let cached = self.cli_owner_open_id.lock().ok().and_then(|g| g.clone());
        if let Some(id) = cached {
            if !ids.iter().any(|x| x == &id) {
                ids.push(id);
            }
            return ids;
        }
        let args = vec!["auth".to_owned(), "status".to_owned(), "--json".to_owned()];
        if let Ok(out) = self
            .runner
            .run(&self.cfg.bin, &self.cfg.home, args, Duration::from_secs(5))
            .await
            && let Some(id) = parse_auth_status_open_id(&out)
        {
            if let Ok(mut g) = self.cli_owner_open_id.lock() {
                *g = Some(id.clone());
            }
            if !ids.iter().any(|x| x == &id) {
                ids.push(id);
            }
        }
        ids
    }

    /// Runs one single-flight incremental poll pass.
    pub async fn run_once(&self) -> ObserverReport {
        self.run_once_at(now_ms()).await
    }

    pub async fn run_once_at(&self, now: i64) -> ObserverReport {
        self.run_once_at_with_cfg(now, &self.cfg).await
    }

    pub async fn run_once_at_with_cfg(&self, now: i64, cfg: &ObserverConfig) -> ObserverReport {
        if !cfg.observe_groups && !cfg.observe_dm {
            return ObserverReport::default();
        }
        if self
            .in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return ObserverReport {
                skipped_reentrant: true,
                ..ObserverReport::default()
            };
        }
        let _guard = FlightGuard(Arc::clone(&self.in_flight));

        let owner_ids = self.owner_open_ids().await;
        if owner_ids.is_empty() {
            return self
                .record_failure(
                    now,
                    "owner open_id unresolved; set people.yaml owner.ids.feishu or log in via lark-cli"
                        .to_owned(),
                )
                .await;
        }
        let cursor_ms = self
            .read_cursor()
            .await
            .unwrap_or_else(|| now.saturating_sub(cfg.initial_lookback.as_millis() as i64));
        let overlap_ms = cfg.overlap.as_millis() as i64;
        let window_start = cursor_ms.saturating_sub(overlap_ms).max(0);
        // Bounded slice per pass so a multi-day outage recovers smoothly without timing out.
        let effective_end = cursor_ms.saturating_add(MAX_WINDOW_PER_PASS_MS).min(now);
        let window_end = effective_end.saturating_add(END_SLACK_MS);

        let start_tz = cfg.offset_min_at(window_start);
        let end_tz = cfg.offset_min_at(window_end);
        let start_iso = format_iso_offset(window_start, start_tz);
        let end_iso = format_iso_offset(window_end, end_tz);

        // Explicitly paginate with `page_token` + `has_more` so truncated passes never silently
        // jump the cursor past unread messages.
        let mut messages: Vec<CliMessage> = Vec::new();
        let mut page_token: Option<String> = None;
        let mut truncated = false;
        for page_idx in 0..MAX_PAGES_PER_PASS {
            let mut search_args = vec![
                "im".to_owned(),
                "+messages-search".to_owned(),
                "--as".to_owned(),
                "user".to_owned(),
                "--query".to_owned(),
                String::new(),
                "--exclude-sender-type".to_owned(),
                "bot".to_owned(),
                "--start".to_owned(),
                start_iso.clone(),
                "--end".to_owned(),
                end_iso.clone(),
                "--no-reactions".to_owned(),
                "--page-size".to_owned(),
                "50".to_owned(),
                "--format".to_owned(),
                "json".to_owned(),
            ];
            if let Some(tok) = &page_token {
                search_args.push("--page-token".to_owned());
                search_args.push(tok.clone());
            }
            let raw_stdout = match self
                .runner
                .run(&self.cfg.bin, &self.cfg.home, search_args, self.cfg.timeout)
                .await
            {
                Ok(out) => out,
                Err(err) => {
                    return self.record_failure(now, err).await;
                }
            };
            let page = match parse_cli_page(&raw_stdout, end_tz, None) {
                Ok(p) => p,
                Err(err) => {
                    return self.record_failure(now, err).await;
                }
            };
            messages.extend(page.messages);
            if page.has_more
                && let Some(next) = page.page_token.filter(|s| !s.is_empty())
            {
                if page_idx + 1 == MAX_PAGES_PER_PASS {
                    truncated = true;
                    break;
                }
                page_token = Some(next);
            } else {
                break;
            }
        }
        if truncated {
            warn!(
                fetched = messages.len(),
                pages = MAX_PAGES_PER_PASS,
                "feishu user observer search page limit reached; holding cursor to avoid drops"
            );
        }

        let fetched = messages.len();

        // Detect any p2p chat where an app/bot spoke or that belongs to bot ingest (owner↔bot DM loopback guard).
        let mut bot_p2p_chats: HashSet<String> = HashSet::new();
        if let Some(dm) = self
            .cfg
            .owner_dm_chat
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            bot_p2p_chats.insert(dm.to_owned());
        }
        for m in &messages {
            if m.chat_type.as_deref() == Some("p2p") && !is_user_sender_type(&m.sender_type) {
                bot_p2p_chats.insert(m.chat_id.clone());
            }
        }
        // Query previously known bot-p2p chats (including any p2p chat ever seen by bot ingest via
        // `source_cursors` or `inputs`), known human-partner p2p chats, and existing IDs.
        // Never swallow store errors here — a failed read must fail the pass rather than emptying guards.
        let candidate_ids: Vec<String> = messages.iter().map(|m| m.message_id.clone()).collect();
        let (db_bot_p2p, db_human_p2p, existing_ids, chat_names) = match self
            .store
            .read(move |c| {
                let mut bot_chats = HashSet::new();
                let mut stmt = c.prepare(
                    "SELECT DISTINCT chat_ref FROM messages
                     WHERE surface = 'feishu'
                       AND json_extract(media_json, '$.chat_type') = 'p2p'
                       AND (sender_kind = 'bot'
                            OR COALESCE(json_extract(media_json, '$.via'), '') <> 'user_observer')
                     UNION
                     SELECT DISTINCT m.chat_ref FROM messages m
                     JOIN source_cursors sc ON sc.surface = 'feishu' AND sc.chat_ref = m.chat_ref
                     WHERE m.surface = 'feishu' AND json_extract(m.media_json, '$.chat_type') = 'p2p'
                     UNION
                     SELECT DISTINCT m.chat_ref FROM inputs i
                     JOIN messages m ON m.id = CAST(json_extract(i.payload_json, '$.data.message_row') AS INTEGER)
                     WHERE i.source = 'feishu' AND m.surface = 'feishu'",
                )?;
                for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
                    bot_chats.insert(row?);
                }
                let mut human_p2p = HashSet::new();
                let mut hstmt = c.prepare(
                    "SELECT DISTINCT chat_ref FROM messages
                     WHERE surface = 'feishu'
                       AND json_extract(media_json, '$.chat_type') = 'p2p'
                       AND sender_kind IN ('known', 'other')",
                )?;
                for row in hstmt.query_map([], |r| r.get::<_, String>(0))? {
                    human_p2p.insert(row?);
                }
                let mut have = HashSet::new();
                let mut chk = c.prepare_cached(
                    "SELECT 1 FROM messages WHERE surface = 'feishu' AND msg_ref = ?1 LIMIT 1",
                )?;
                for id in &candidate_ids {
                    if chk.exists([id])? {
                        have.insert(id.clone());
                    }
                }
                let mut names = HashMap::new();
                let mut nstmt = c.prepare_cached("SELECT ref, display FROM names WHERE kind = 'chat'")?;
                for row in nstmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
                    let (k, v) = row?;
                    names.insert(k, v);
                }
                Ok::<_, StoreError>((bot_chats, human_p2p, have, names))
            })
            .await
        {
            Ok(v) => v,
            Err(e) => {
                return self
                    .record_failure(now, format!("store read guard: {e}"))
                    .await;
            }
        };
        bot_p2p_chats.extend(db_bot_p2p);

        let mut known_human_p2p = db_human_p2p;
        for m in &messages {
            if m.chat_type.as_deref() == Some("p2p")
                && is_user_sender_type(&m.sender_type)
                && !is_owner_sender(&owner_ids, m.sender_id.as_deref())
            {
                known_human_p2p.insert(m.chat_id.clone());
            }
        }
        let has_explicit_owner_dm = cfg
            .owner_dm_chat
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());

        // Filter messages according to D11 privacy/loopback rules and user toggles.
        messages.retain(|m| {
            if m.deleted || m.message_id.is_empty() || m.chat_id.is_empty() {
                return false;
            }
            if !is_user_sender_type(&m.sender_type) || m.msg_type.eq_ignore_ascii_case("system") {
                return false;
            }
            let effective_chat_name = m
                .chat_name
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| chat_names.get(&m.chat_id).map(String::as_str));
            if is_muted_with(cfg, &m.chat_id, effective_chat_name) {
                return false;
            }
            if bot_p2p_chats.contains(&m.chat_id) {
                return false;
            }
            let is_p2p = m.chat_type.as_deref() == Some("p2p");
            if is_p2p {
                // Without an explicit `owner_dm_chat`, skip owner-only p2p chats with no known
                // human partner so a brand-new owner↔bot DM is never intercepted before bot ingest.
                if !has_explicit_owner_dm
                    && is_owner_sender(&owner_ids, m.sender_id.as_deref())
                    && !known_human_p2p.contains(&m.chat_id)
                {
                    return false;
                }
                cfg.observe_dm
            } else {
                cfg.observe_groups
            }
        });

        // Identify newly seen group chats (and p2p chats with same-minute owner+other collisions)
        // that benefit from `+chat-messages-list --order asc` enrichment.
        let mut same_minute_p2p: HashSet<String> = HashSet::new();
        {
            let mut by_chat_min: HashMap<(&str, i64), (bool, bool)> = HashMap::new();
            for m in &messages {
                if m.chat_type.as_deref() == Some("p2p") && m.ts_ms % 60_000 == 0 {
                    let e = by_chat_min
                        .entry((m.chat_id.as_str(), m.ts_ms))
                        .or_insert((false, false));
                    if is_owner_sender(&owner_ids, m.sender_id.as_deref()) {
                        e.0 = true;
                    } else {
                        e.1 = true;
                    }
                }
            }
            for ((cid, _), (has_owner, has_other)) in by_chat_min {
                if has_owner && has_other {
                    same_minute_p2p.insert(cid.to_owned());
                }
            }
        }
        let mut chats_to_enrich: Vec<String> = Vec::new();
        let mut seen_enrich = HashSet::new();
        for m in &messages {
            let needs_enrich = !existing_ids.contains(&m.message_id)
                && (m.chat_type.as_deref() != Some("p2p") || same_minute_p2p.contains(&m.chat_id));
            if needs_enrich && seen_enrich.insert(m.chat_id.clone()) {
                chats_to_enrich.push(m.chat_id.clone());
                if chats_to_enrich.len() >= MAX_ENRICH_CHATS {
                    break;
                }
            }
        }

        let mut enriched_map: HashMap<String, CliMessage> = HashMap::new();
        let mut enriched_order: HashMap<String, usize> = HashMap::new();
        let mut enriched_chats = 0usize;
        for cid in &chats_to_enrich {
            let list_args = vec![
                "im".to_owned(),
                "+chat-messages-list".to_owned(),
                "--as".to_owned(),
                "user".to_owned(),
                "--chat-id".to_owned(),
                cid.clone(),
                "--start".to_owned(),
                start_iso.clone(),
                "--end".to_owned(),
                end_iso.clone(),
                "--order".to_owned(),
                "asc".to_owned(),
                "--no-reactions".to_owned(),
                "--page-size".to_owned(),
                "50".to_owned(),
                "--page-all".to_owned(),
                "--page-limit".to_owned(),
                "5".to_owned(),
                "--format".to_owned(),
                "json".to_owned(),
            ];
            match self
                .runner
                .run(&self.cfg.bin, &self.cfg.home, list_args, self.cfg.timeout)
                .await
            {
                Ok(out) => {
                    if let Ok(page) = parse_cli_page(&out, end_tz, Some(cid)) {
                        enriched_chats += 1;
                        for (idx, item) in page.messages.into_iter().enumerate() {
                            enriched_order.insert(item.message_id.clone(), idx);
                            enriched_map.insert(item.message_id.clone(), item);
                        }
                    }
                }
                Err(e) => {
                    debug!(
                        error = %self.redactor.redact(&e),
                        "feishu observer chat enrichment failed; keeping search payload"
                    );
                }
            }
        }

        for m in &mut messages {
            if let Some(rich) = enriched_map.get(&m.message_id) {
                merge_enrichment(m, rich);
            }
        }
        // Sort oldest-first (respecting ascending order from `+chat-messages-list` on equal timestamps).
        messages.sort_by_key(|m| {
            (
                m.ts_ms,
                enriched_order
                    .get(&m.message_id)
                    .copied()
                    .unwrap_or(usize::MAX),
                m.message_id.clone(),
            )
        });
        // Preserve strictly-increasing ms when minute-precision CLI timestamps collapse a
        // colleague ask and the owner's subsequent reply into the same minute.
        adjust_same_minute_owner_replies(&mut messages, &owner_ids, &enriched_order);

        let max_seen_ts = messages
            .iter()
            .map(|m| m.ts_ms)
            .max()
            .unwrap_or(effective_end);
        let next_cursor = if truncated {
            // Never jump past unread pages when search results were truncated.
            cursor_ms
        } else {
            max_seen_ts.max(effective_end).max(cursor_ms).min(now)
        };
        let owner_ids_tx = owner_ids.clone();

        let write_res = self
            .store
            .write(move |tx| {
                let mut inserted = 0usize;
                let mut owner_inserted = 0usize;
                for m in &messages {
                    let (did_insert, is_owner) = store_observed_message(tx, &owner_ids_tx, m, now)?;
                    if did_insert {
                        inserted += 1;
                        if is_owner {
                            owner_inserted += 1;
                        }
                    }
                }
                save_kv(tx, CURSOR_KV_KEY, &next_cursor.to_string(), now)?;
                let status = ObserverStatus {
                    ok: true,
                    last_run_at: now,
                    last_ok_at: Some(now),
                    fetched,
                    inserted,
                    enriched_chats,
                    uat_expired: false,
                    consecutive_failures: 0,
                    error: None,
                };
                if let Ok(json) = serde_json::to_string(&status) {
                    save_kv(tx, STATUS_KV_KEY, &json, now)?;
                }
                Ok::<_, StoreError>((inserted, owner_inserted))
            })
            .await;

        match write_res {
            Ok((inserted, owner_inserted)) => {
                if inserted > 0 {
                    info!(
                        fetched,
                        inserted,
                        owner_inserted,
                        enriched_chats,
                        "feishu user observer ingested messages"
                    );
                }
                ObserverReport {
                    skipped_reentrant: false,
                    fetched,
                    inserted,
                    owner_inserted,
                    enriched_chats,
                    uat_expired: false,
                    error: None,
                }
            }
            Err(e) => self.record_failure(now, format!("store: {e}")).await,
        }
    }

    /// Background polling loop decoupled from the bot WebSocket connection.
    pub fn spawn(
        self: Arc<Self>,
        mut shutdown: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let interval = self.cfg.interval.max(Duration::from_secs(10));
        let initial = INITIAL_DELAY.min(interval);
        tokio::spawn(async move {
            if *shutdown.borrow() {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep(initial) => {}
                _ = shutdown.changed() => return,
            }
            loop {
                if *shutdown.borrow() {
                    break;
                }
                let _ = self.run_once().await;
                tokio::select! {
                    () = tokio::time::sleep(interval) => {}
                    _ = shutdown.changed() => break,
                }
            }
        })
    }

    /// Hot-reloading background polling loop driven by [`crate::boot::runtime_settings::RuntimeSettings`].
    pub fn spawn_with_settings(
        self: Arc<Self>,
        mut rt_rx: watch::Receiver<crate::boot::runtime_settings::RuntimeSettings>,
        mut shutdown: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            if *shutdown.borrow() {
                return;
            }
            let initial = INITIAL_DELAY.min(
                rt_rx
                    .borrow()
                    .feishu_observer_interval
                    .max(Duration::from_secs(10)),
            );
            tokio::select! {
                () = tokio::time::sleep(initial) => {}
                _ = shutdown.changed() => return,
            }
            loop {
                if *shutdown.borrow() {
                    break;
                }
                let rt = rt_rx.borrow_and_update().clone();
                let enabled = rt.feishu_observer_available && (rt.feishu_observe || rt.feishu_dm);
                if !enabled {
                    tokio::select! {
                        res = rt_rx.changed() => {
                            if res.is_err() {
                                break;
                            }
                        }
                        _ = shutdown.changed() => break,
                    }
                    continue;
                }
                let mut live_cfg = self.cfg.clone();
                live_cfg.observe_groups = rt.feishu_observe;
                live_cfg.observe_dm = rt.feishu_dm;
                live_cfg.mute_chats = rt.feishu_mute_chats.clone();
                live_cfg.interval = rt.feishu_observer_interval.max(Duration::from_secs(10));
                live_cfg.tz = Some(rt.tz.clone());
                live_cfg.tz_offset_min = rt.effective_tz_offset_min();

                let _ = self.run_once_at_with_cfg(now_ms(), &live_cfg).await;

                let wait_until = tokio::time::Instant::now() + live_cfg.interval;
                loop {
                    tokio::select! {
                        () = tokio::time::sleep_until(wait_until) => break,
                        res = rt_rx.changed() => {
                            if res.is_err() {
                                return;
                            }
                            let next = rt_rx.borrow().clone();
                            let next_enabled = next.feishu_observer_available
                                && (next.feishu_observe || next.feishu_dm);
                            let newly_enabled = (!rt.feishu_observe && next.feishu_observe)
                                || (!rt.feishu_dm && next.feishu_dm);
                            if !next_enabled
                                || newly_enabled
                                || next.feishu_observer_interval != rt.feishu_observer_interval
                            {
                                break;
                            }
                        }
                        _ = shutdown.changed() => return,
                    }
                }
            }
        })
    }

    #[allow(dead_code)]
    fn is_muted(&self, chat_id: &str, chat_name: Option<&str>) -> bool {
        is_muted_with(&self.cfg, chat_id, chat_name)
    }

    async fn read_cursor(&self) -> Option<i64> {
        self.store
            .read(|c| {
                let raw: Option<String> = c
                    .query_row(
                        "SELECT value_json FROM kv WHERE key = ?1",
                        [CURSOR_KV_KEY],
                        |r| r.get(0),
                    )
                    .optional()?;
                Ok::<_, StoreError>(raw.and_then(|s| s.trim().parse::<i64>().ok()))
            })
            .await
            .ok()
            .flatten()
    }

    async fn record_failure(&self, now: i64, raw_error: String) -> ObserverReport {
        let clean = self.redactor.redact(&raw_error);
        let clean = clip_str(&clean, 300);
        let uat_expired = looks_like_uat_expired(&clean);
        warn!(
            uat_expired,
            error = %clean,
            "feishu user observer pass failed"
        );
        let err_clone = clean.clone();
        let emit_notice = self.lanes.is_some();
        let _ = self
            .store
            .write(move |tx| {
                let prev_val: Option<Value> = tx
                    .query_row(
                        "SELECT value_json FROM kv WHERE key = ?1",
                        [STATUS_KV_KEY],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok());
                let prev_ok = prev_val
                    .as_ref()
                    .and_then(|v| v.get("last_ok_at").and_then(Value::as_i64));
                let prev_fails = prev_val
                    .as_ref()
                    .and_then(|v| v.get("consecutive_failures").and_then(Value::as_u64))
                    .unwrap_or(0) as u32;
                let consecutive_failures = prev_fails.saturating_add(1);
                let status = ObserverStatus {
                    ok: false,
                    last_run_at: now,
                    last_ok_at: prev_ok,
                    fetched: 0,
                    inserted: 0,
                    enriched_chats: 0,
                    uat_expired,
                    consecutive_failures,
                    error: Some(err_clone.clone()),
                };
                if let Ok(json) = serde_json::to_string(&status) {
                    save_kv(tx, STATUS_KV_KEY, &json, now)?;
                }
                let kv_key = if uat_expired {
                    UAT_ALERT_KV_KEY
                } else if consecutive_failures >= CONSECUTIVE_FAILURE_ALERT_THRESHOLD {
                    FAILURE_ALERT_KV_KEY
                } else {
                    return Ok::<_, StoreError>(());
                };
                let last_alert: Option<i64> = tx
                    .query_row("SELECT value_json FROM kv WHERE key = ?1", [kv_key], |r| {
                        r.get::<_, String>(0)
                    })
                    .optional()?
                    .and_then(|s| s.trim().parse::<i64>().ok());
                let due = last_alert.is_none_or(|t| now.saturating_sub(t) >= UAT_ALERT_COOLDOWN_MS);
                if due && emit_notice {
                    // Record cooldown timestamp + passive notice atomically in one transaction.
                    save_kv(tx, kv_key, &now.to_string(), now)?;
                    let (node_item, notice) = if uat_expired {
                        (
                            format!("feishu-observer-uat:{now}"),
                            "【飞书本人观察者登录已失效】`lark-cli` 用户授权（UAT）已过期或未登录，观察群与 1v1 飞书私聊的增量同步已暂停。请在本机终端重新执行 `lark-cli auth login` 续期，主流程和机器人长连接不受影响。".to_owned(),
                        )
                    } else {
                        (
                            format!("feishu-observer-fail:{now}"),
                            format!(
                                "【飞书本人观察者连续 {consecutive_failures} 次同步失败】最近错误：{err_clone}。观察群与 1v1 私聊增量同步暂未推进，请检查 `lark-cli` 网络或授权状态。"
                            ),
                        )
                    };
                    ensure_main_lane(tx)
                        .map_err(|e| StoreError::Io(std::io::Error::other(e.to_string())))?;
                    let ts = tx.now();
                    tx.execute(
                        "INSERT INTO run_items(lane, run_id, node_item, kind, status, ts, ended_at, text)
                         VALUES (?1, NULL, ?2, 'notice', 'done', ?3, ?3, ?4)",
                        params![MAIN_LANE, node_item, ts, notice],
                    )?;
                    tx.execute(
                        "UPDATE lanes SET last_item_at = MAX(COALESCE(last_item_at, 0), ?2) WHERE id = ?1",
                        params![MAIN_LANE, ts],
                    )?;
                    tx.emit(EntityKind::Thread, MAIN_LANE, ChangeOp::Upsert)?;
                } else if due {
                    save_kv(tx, kv_key, &now.to_string(), now)?;
                }
                Ok(())
            })
            .await;

        ObserverReport {
            skipped_reentrant: false,
            fetched: 0,
            inserted: 0,
            owner_inserted: 0,
            enriched_chats: 0,
            uat_expired,
            error: Some(clean),
        }
    }
}

fn is_muted_with(cfg: &ObserverConfig, chat_id: &str, chat_name: Option<&str>) -> bool {
    if cfg.mute_chats.contains(chat_id) {
        return true;
    }
    if let Some(name) = chat_name
        && !name.trim().is_empty()
        && cfg.mute_chats.contains(name.trim())
    {
        return true;
    }
    false
}

fn save_kv(tx: &WriteTx<'_>, key: &str, val: &str, now: i64) -> rusqlite::Result<()> {
    tx.prepare_cached(
        "INSERT INTO kv(key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
    )?
    .execute(params![key, val, now])?;
    Ok(())
}

fn upsert_name(
    tx: &WriteTx<'_>,
    kind: &str,
    ref_id: &str,
    display: &str,
    now: i64,
) -> rusqlite::Result<()> {
    let display = display.trim();
    if ref_id.trim().is_empty() || display.is_empty() || contains_internal_id(display) {
        return Ok(());
    }
    tx.prepare_cached(
        "INSERT INTO names(kind, ref, display, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(kind, ref) DO UPDATE SET display = excluded.display, updated_at = excluded.updated_at",
    )?
    .execute(params![kind, ref_id, display, now])?;
    Ok(())
}

fn is_user_sender_type(sender_type: &str) -> bool {
    sender_type.trim().eq_ignore_ascii_case("user")
}

fn is_owner_sender(owner_ids: &[String], sender_id: Option<&str>) -> bool {
    let Some(sid) = sender_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    owner_ids.iter().any(|o| o == sid)
}

fn parse_auth_status_open_id(stdout: &str) -> Option<String> {
    let v: Value = serde_json::from_str(stdout.trim()).ok()?;
    let user = v.get("identities")?.get("user")?;
    if user.get("available").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    str_at(user, "openId")
        .or_else(|| str_at(user, "open_id"))
        .filter(|s| !s.is_empty())
}

fn adjust_same_minute_owner_replies(
    messages: &mut [CliMessage],
    owner_ids: &[String],
    enriched_order: &HashMap<String, usize>,
) {
    let mut latest_other_by_chat: HashMap<String, (i64, Option<usize>)> = HashMap::new();
    for m in messages.iter_mut() {
        let ord = enriched_order.get(&m.message_id).copied();
        if is_owner_sender(owner_ids, m.sender_id.as_deref()) {
            if let Some(&(other_ts, other_ord)) = latest_other_by_chat.get(&m.chat_id)
                && m.ts_ms == other_ts
                && m.ts_ms % 60_000 == 0
            {
                let after = match (other_ord, ord) {
                    (Some(a), Some(b)) => b > a,
                    _ => true,
                };
                if after {
                    m.ts_ms = m.ts_ms.saturating_add(1);
                }
            }
        } else {
            latest_other_by_chat.insert(m.chat_id.clone(), (m.ts_ms, ord));
        }
    }
}

fn store_observed_message(
    tx: &WriteTx<'_>,
    owner_open_ids: &[String],
    m: &CliMessage,
    now: i64,
) -> Result<(bool, bool), StoreError> {
    // Always backfill human-readable display names (D11: never leak oc_/ou_/om_).
    if let Some(cname) = m.chat_name.as_deref().or(m.partner_name.as_deref()) {
        upsert_name(tx, "chat", &m.chat_id, cname, now)?;
    }
    if let (Some(pid), Some(pname)) = (m.partner_id.as_deref(), m.partner_name.as_deref()) {
        upsert_name(tx, "person", pid, pname, now)?;
    }
    if let (Some(sid), Some(sname)) = (m.sender_id.as_deref(), m.sender_name.as_deref()) {
        upsert_name(tx, "person", sid, sname, now)?;
    }
    for mention in &m.mentions {
        if let Some(id) = mention.open_id.as_deref() {
            upsert_name(tx, "person", id, &mention.name, now)?;
        }
    }

    let existing: Option<i64> = tx
        .prepare_cached("SELECT id FROM messages WHERE surface = 'feishu' AND msg_ref = ?1")?
        .query_row([&m.message_id], |r| r.get(0))
        .optional()?;
    if existing.is_some() {
        return Ok((false, false));
    }

    let sender_ref = m.sender_id.clone().unwrap_or_else(|| "unknown".to_owned());
    let is_owner = is_owner_sender(owner_open_ids, Some(sender_ref.as_str()));
    let sender_kind = if is_owner {
        "owner"
    } else {
        let known = tx
            .prepare_cached("SELECT 1 FROM names WHERE kind = 'person' AND ref = ?1")?
            .exists([&sender_ref])?;
        if known { "known" } else { "other" }
    };
    // Owner's own messages sent in the Feishu client enter `messages` with `triage_status = 'skipped'`
    // so `triage` immediately detects owner replies and settles/closes answered events.
    let triage_status = if is_owner { "skipped" } else { "pending" };

    let (rendered_text, inline_mentions) = render_cli_content(&m.msg_type, &m.content, &m.mentions);
    let mut mention_ids: Vec<String> = Vec::new();
    for mention in m.mentions.iter().chain(inline_mentions.iter()) {
        if let Some(id) = mention.open_id.as_deref() {
            upsert_name(tx, "person", id, &mention.name, now)?;
            if !mention_ids.iter().any(|x| x == id) {
                mention_ids.push(id.to_owned());
            }
        }
        if mention.key == MENTION_ALL && !mention_ids.iter().any(|x| x == MENTION_ALL) {
            mention_ids.push(MENTION_ALL.to_owned());
        }
    }
    if (m.content.contains(MENTION_ALL) || rendered_text.contains("@所有人"))
        && !mention_ids.iter().any(|x| x == MENTION_ALL)
    {
        mention_ids.push(MENTION_ALL.to_owned());
    }
    let mention_refs = (!mention_ids.is_empty())
        .then(|| serde_json::to_string(&mention_ids))
        .transpose()
        .map_err(StoreError::from)?;

    let media = json!({
        "msg_type": m.msg_type,
        "chat_type": m.chat_type.as_deref().unwrap_or("group"),
        "via": "user_observer",
    });

    let rows = tx
        .prepare_cached(
            "INSERT OR IGNORE INTO messages(
                surface, chat_ref, thread_ref, msg_ref, sender_ref, sender_kind,
                ts, text, media_json, triage_status, parent_ref, root_ref, mention_refs
             ) VALUES ('feishu', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?
        .execute(params![
            m.chat_id,
            m.thread_id,
            m.message_id,
            sender_ref,
            sender_kind,
            m.ts_ms,
            rendered_text,
            media.to_string(),
            triage_status,
            m.parent_id,
            m.root_id,
            mention_refs,
        ])?;
    Ok((rows > 0, is_owner))
}

/// Merges fields fetched via `+chat-messages-list` into a `+messages-search` item.
fn merge_enrichment(dst: &mut CliMessage, rich: &CliMessage) {
    if dst.parent_id.is_none() {
        dst.parent_id = rich.parent_id.clone();
    }
    if dst.root_id.is_none() {
        dst.root_id = rich.root_id.clone();
    }
    if dst.thread_id.is_none() {
        dst.thread_id = rich.thread_id.clone();
    }
    if dst.sender_id.is_none() {
        dst.sender_id = rich.sender_id.clone();
    }
    if dst.sender_name.is_none() {
        dst.sender_name = rich.sender_name.clone();
    }
    if dst.chat_name.is_none() {
        dst.chat_name = rich.chat_name.clone();
    }
    if dst.mentions.is_empty() && !rich.mentions.is_empty() {
        dst.mentions = rich.mentions.clone();
    }
    if dst.content.trim().is_empty() && !rich.content.trim().is_empty() {
        dst.content = rich.content.clone();
    }
}

/// Renders `lark-cli` message content cleanly (handles both JSON Feishu content and CLI-rendered text)
/// and extracts any `<at user_id="ou_...">Name</at>` inline tags into structured mentions.
fn render_cli_content(
    msg_type: &str,
    content: &str,
    mentions: &[Mention],
) -> (String, Vec<Mention>) {
    let trimmed = content.trim();
    let base = if trimmed.starts_with('{') {
        render_content(msg_type, trimmed, mentions)
    } else if !trimmed.is_empty() {
        let mut s = trimmed.to_owned();
        for m in mentions {
            if !m.key.is_empty() && !m.name.is_empty() {
                s = s.replace(&m.key, &format!("@{}", m.name));
            }
        }
        s
    } else {
        render_content(msg_type, content, mentions)
    };
    strip_at_tags(&base)
}

/// Parses `<at user_id="ou_...">Display Name</at>` tags emitted by `lark-cli` into `@Display Name`
/// while returning extracted `(open_id, name)` mentions so internal IDs never stay in text.
fn strip_at_tags(input: &str) -> (String, Vec<Mention>) {
    let mut out = String::with_capacity(input.len());
    let mut extracted = Vec::new();
    let mut rest = input;
    while let Some(start) = rest.find("<at ") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 4..];
        let Some(gt) = after_open.find('>') else {
            // Unclosed literal `<at ` without `>`: emit literally and keep scanning.
            out.push_str("<at ");
            rest = after_open;
            continue;
        };
        let attrs = &after_open[..gt];
        if attrs.contains('<') {
            // Malformed fragment before a later real tag: emit literal prefix and resume.
            out.push_str("<at ");
            rest = after_open;
            continue;
        }
        let body_start = &after_open[gt + 1..];
        let Some(close) = body_start.find("</at>") else {
            out.push_str("<at ");
            rest = after_open;
            continue;
        };
        let raw_name = body_start[..close].trim();
        let uid = extract_attr(attrs, "user_id").or_else(|| extract_attr(attrs, "id"));
        let is_raw_id = contains_internal_id(raw_name) || uid.as_deref() == Some(raw_name);
        let safe_name = if raw_name.is_empty() || is_raw_id {
            if uid.as_deref() == Some("all") {
                "所有人"
            } else {
                "某人"
            }
        } else {
            raw_name
        };
        if let Some(id) = uid {
            if id == "all" {
                extracted.push(Mention {
                    key: MENTION_ALL.to_owned(),
                    open_id: None,
                    name: safe_name.to_owned(),
                });
            } else {
                extracted.push(Mention {
                    key: String::new(),
                    open_id: Some(id),
                    name: if is_raw_id {
                        String::new()
                    } else {
                        raw_name.to_owned()
                    },
                });
            }
        }
        if !safe_name.starts_with('@') {
            out.push('@');
        }
        out.push_str(safe_name);
        rest = &body_start[close + 5..];
    }
    out.push_str(rest);
    (out, extracted)
}

fn extract_attr(attrs: &str, name: &str) -> Option<String> {
    let pat = format!("{name}=\"");
    let idx = attrs.find(&pat)?;
    let val = &attrs[idx + pat.len()..];
    let end = val.find('"')?;
    let s = val[..end].trim();
    (!s.is_empty()).then(|| s.to_owned())
}

struct CliPage {
    messages: Vec<CliMessage>,
    has_more: bool,
    page_token: Option<String>,
}

fn parse_cli_page(
    stdout: &str,
    tz_offset_min: i32,
    fallback_chat_id: Option<&str>,
) -> Result<CliPage, String> {
    let v: Value = serde_json::from_str(stdout.trim())
        .map_err(|e| format!("lark-cli JSON parse error: {e}"))?;
    if v.get("ok").and_then(Value::as_bool) == Some(false) {
        let msg = v
            .get("error")
            .and_then(|e| {
                e.as_str()
                    .map(str::to_owned)
                    .or_else(|| e.get("message").and_then(Value::as_str).map(str::to_owned))
            })
            .or_else(|| v.get("msg").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| "ok=false".to_owned());
        return Err(msg);
    }
    let data = v.get("data");
    let has_more = data
        .and_then(|d| d.get("has_more"))
        .or_else(|| v.get("has_more"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let page_token = data
        .and_then(|d| str_at(d, "page_token"))
        .or_else(|| str_at(&v, "page_token"))
        .filter(|s| !s.is_empty());
    let list = data
        .and_then(|d| d.get("messages").or_else(|| d.get("items")))
        .or_else(|| v.get("messages"))
        .and_then(Value::as_array)
        .ok_or_else(|| "lark-cli output missing data.messages array".to_owned())?;

    let mut out = Vec::with_capacity(list.len());
    for item in list {
        parse_cli_item_into(
            item,
            tz_offset_min,
            fallback_chat_id,
            None,
            None,
            None,
            None,
            &mut out,
        );
    }
    Ok(CliPage {
        messages: out,
        has_more,
        page_token,
    })
}

#[allow(clippy::too_many_arguments)]
fn parse_cli_item_into(
    item: &Value,
    tz_offset_min: i32,
    fallback_chat_id: Option<&str>,
    fallback_chat_name: Option<&str>,
    fallback_chat_type: Option<&str>,
    fallback_root_id: Option<&str>,
    fallback_thread_id: Option<&str>,
    out: &mut Vec<CliMessage>,
) {
    let message_id = str_at(item, "message_id").unwrap_or_default();
    if message_id.is_empty() {
        return;
    }
    let chat_id = str_at(item, "chat_id")
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_chat_id.map(str::to_owned))
        .unwrap_or_default();
    if chat_id.is_empty() {
        return;
    }
    let sender = item.get("sender");
    let sender_id = sender
        .and_then(|s| str_at(s, "id").or_else(|| str_at(s, "open_id")))
        .filter(|s| !s.is_empty());
    let sender_name = sender
        .and_then(|s| str_at(s, "name"))
        .filter(|s| !s.is_empty());
    let sender_type = sender
        .and_then(|s| str_at(s, "sender_type"))
        .unwrap_or_else(|| "user".to_owned());
    let raw_ts = item
        .get("create_time")
        .and_then(|t| {
            t.as_str()
                .map(str::to_owned)
                .or_else(|| t.as_i64().map(|n| n.to_string()))
        })
        .unwrap_or_default();
    // Never forge `now_ms()` for missing/unparseable timestamps: skip the malformed row.
    let Some(ts_ms) = parse_cli_ts(&raw_ts, tz_offset_min) else {
        debug!(msg_id = %message_id, "feishu observer skipping row with unparseable create_time");
        return;
    };
    let msg_type = str_at(item, "msg_type")
        .or_else(|| str_at(item, "message_type"))
        .unwrap_or_else(|| "text".to_owned());
    let content = str_at(item, "content")
        .or_else(|| item.get("body").and_then(|b| str_at(b, "content")))
        .unwrap_or_default();
    let mentions = parse_cli_mentions(item.get("mentions"));
    let partner = item.get("chat_partner");
    let partner_id = partner
        .and_then(|p| str_at(p, "open_id").or_else(|| str_at(p, "id")))
        .filter(|s| !s.is_empty());
    let partner_name = partner
        .and_then(|p| str_at(p, "name"))
        .filter(|s| !s.is_empty());
    let chat_name = str_at(item, "chat_name")
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_chat_name.map(str::to_owned));
    let chat_type = str_at(item, "chat_type")
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_chat_type.map(str::to_owned));
    let thread_id = str_at(item, "thread_id")
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_thread_id.map(str::to_owned));
    let root_id = str_at(item, "root_id")
        .filter(|s| !s.is_empty())
        .or_else(|| fallback_root_id.map(str::to_owned));
    // `lark-cli` IM shortcuts emit `reply_to` in addition to or instead of `parent_id`.
    let parent_id = str_at(item, "parent_id")
        .filter(|s| !s.is_empty())
        .or_else(|| str_at(item, "reply_to").filter(|s| !s.is_empty()));

    let root_for_replies = message_id.clone();
    let chat_id_for_replies = chat_id.clone();
    let chat_name_for_replies = chat_name.clone();
    let chat_type_for_replies = chat_type.clone();
    let thread_for_replies = thread_id.clone();

    out.push(CliMessage {
        message_id,
        chat_id,
        chat_name,
        chat_type,
        thread_id,
        root_id,
        parent_id,
        sender_id,
        sender_name,
        sender_type,
        ts_ms,
        msg_type,
        content,
        mentions,
        partner_id,
        partner_name,
        deleted: item
            .get("deleted")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    });

    // Flatten nested `thread_replies` arrays emitted by `lark-cli im +chat-messages-list`.
    if let Some(replies) = item.get("thread_replies").and_then(Value::as_array) {
        for reply in replies {
            parse_cli_item_into(
                reply,
                tz_offset_min,
                Some(&chat_id_for_replies),
                chat_name_for_replies.as_deref(),
                chat_type_for_replies.as_deref(),
                Some(&root_for_replies),
                thread_for_replies.as_deref(),
                out,
            );
        }
    }
}

fn parse_cli_mentions(raw: Option<&Value>) -> Vec<Mention> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|m| {
            let key = str_at(m, "key").unwrap_or_default();
            let name = str_at(m, "name").unwrap_or_default();
            let open_id = str_at(m, "open_id")
                .or_else(|| {
                    let id_type = str_at(m, "id_type").unwrap_or_else(|| "open_id".to_owned());
                    if id_type == "open_id" {
                        str_at(m, "id")
                    } else {
                        None
                    }
                })
                .filter(|s| !s.is_empty());
            if key.is_empty() && open_id.is_none() && name.is_empty() {
                return None;
            }
            Some(Mention { key, open_id, name })
        })
        .collect()
}

fn str_at(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .map(str::to_owned)
}

/// Parses `lark-cli` timestamps: epoch ms/s, RFC-3339, or local naive `"YYYY-MM-DD HH:MM[:SS]"`.
/// UTF-8 safe (never slices across multi-byte codepoints) and rejects non-positive epochs.
fn parse_cli_ts(raw: &str, tz_offset_min: i32) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        if n <= 0 {
            return None;
        }
        return Some(if n < 10_000_000_000 { n * 1000 } else { n });
    }
    // If string carries timezone offset or `Z`, parse directly; otherwise attach local offset.
    if trimmed.ends_with('Z')
        || trimmed.contains('+')
        || trimmed.get(10..).is_some_and(|tail| tail.contains('-'))
    {
        return parse_ts(trimmed);
    }
    let sign = if tz_offset_min < 0 { '-' } else { '+' };
    let abs = tz_offset_min.unsigned_abs();
    let offset = format!("{sign}{:02}:{:02}", abs / 60, abs % 60);
    let iso = if let (Some(date), Some(time)) = (trimmed.get(..10), trimmed.get(11..))
        && trimmed.as_bytes().get(10) == Some(&b' ')
        && (trimmed.len() == 16 || trimmed.len() == 19)
    {
        if trimmed.len() == 16 {
            format!("{date}T{time}:00{offset}")
        } else {
            format!("{date}T{time}{offset}")
        }
    } else {
        trimmed.to_owned()
    };
    parse_ts(&iso)
}

/// Formats epoch ms into ISO-8601 with explicit timezone offset (`2026-12-15T14:35:00+08:00`).
pub(crate) fn format_iso_offset(ts_ms: i64, tz_offset_min: i32) -> String {
    let offset = Offset::from_seconds(tz_offset_min * 60).unwrap_or(Offset::UTC);
    let dt = Timestamp::from_millisecond(ts_ms)
        .unwrap_or(Timestamp::UNIX_EPOCH)
        .to_zoned_datetime(offset.to_time_zone());
    let sign = if tz_offset_min < 0 { '-' } else { '+' };
    let abs = tz_offset_min.unsigned_abs();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        abs / 60,
        abs % 60
    )
}

fn looks_like_uat_expired(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    [
        "user_access_token",
        "uat expired",
        "uat invalid",
        "uat_expired",
        "token expired",
        "token invalid",
        "not logged in",
        "auth login",
        "unauthorized",
        "99991668",
        "99991677",
        "99991663",
        "99991672",
        "99991679",
        "230027",
        "20005",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

fn clip_str(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::store::StoreOptions;

    struct MockCli {
        calls: Mutex<Vec<Vec<String>>>,
        auth_reply: Mutex<Result<String, String>>,
        search_reply: Mutex<Result<String, String>>,
        chat_replies: Mutex<HashMap<String, Result<String, String>>>,
    }

    impl MockCli {
        fn ok(search_json: &str) -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                auth_reply: Mutex::new(Ok("{}".to_owned())),
                search_reply: Mutex::new(Ok(search_json.to_owned())),
                chat_replies: Mutex::new(HashMap::new()),
            })
        }

        fn with_auth(self: &Arc<Self>, json: &str) {
            *self.auth_reply.lock().unwrap() = Ok(json.to_owned());
        }

        fn with_chat(self: &Arc<Self>, chat_id: &str, json: &str) {
            self.chat_replies
                .lock()
                .unwrap()
                .insert(chat_id.to_owned(), Ok(json.to_owned()));
        }

        fn set_search(self: &Arc<Self>, reply: Result<String, String>) {
            *self.search_reply.lock().unwrap() = reply;
        }
    }

    impl LarkCliRunner for MockCli {
        fn run<'a>(
            &'a self,
            _bin: &'a Path,
            _home: &'a Path,
            args: Vec<String>,
            _timeout: Duration,
        ) -> BoxFut<'a, Result<String, String>> {
            self.calls.lock().unwrap().push(args.clone());
            let res = if args.first().map(String::as_str) == Some("auth") {
                self.auth_reply.lock().unwrap().clone()
            } else if args.iter().any(|a| a == "+chat-messages-list") {
                let cid = args
                    .windows(2)
                    .find(|w| w[0] == "--chat-id")
                    .map(|w| w[1].clone())
                    .unwrap_or_default();
                self.chat_replies
                    .lock()
                    .unwrap()
                    .get(&cid)
                    .cloned()
                    .unwrap_or_else(|| Ok(r#"{"ok":true,"data":{"messages":[]}}"#.to_owned()))
            } else {
                self.search_reply.lock().unwrap().clone()
            };
            Box::pin(async move { res })
        }
    }

    fn test_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("ut.db"), StoreOptions::default()).unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn captures_observer_group_p2p_dm_and_owner_reply_while_excluding_bot_dm() {
        let (_dir, store) = test_store();
        let now = 1_797_300_000_000_i64;
        let search_json = json!({
            "ok": true,
            "data": {
                "messages": [
                    {
                        "message_id": "om_obs_grp_1",
                        "chat_id": "oc_obs_group_1",
                        "chat_name": "Alpha Ops Watch",
                        "chat_type": "group",
                        "msg_type": "text",
                        "create_time": (now - 120_000).to_string(),
                        "content": "@_user_1 could you help review the release checklist?",
                        "sender": {
                            "id": "ou_colleague_1",
                            "id_type": "open_id",
                            "name": "Alex Chen",
                            "sender_type": "user"
                        }
                    },
                    {
                        "message_id": "om_obs_dm_1",
                        "chat_id": "oc_dm_colleague_2",
                        "chat_name": "Sam Lin",
                        "chat_type": "p2p",
                        "msg_type": "text",
                        "create_time": (now - 90_000).to_string(),
                        "content": "Could you take a quick look at my draft?",
                        "sender": {
                            "id": "ou_colleague_2",
                            "id_type": "open_id",
                            "name": "Sam Lin",
                            "sender_type": "user"
                        }
                    },
                    {
                        "message_id": "om_owner_reply_1",
                        "chat_id": "oc_dm_colleague_2",
                        "chat_name": "Sam Lin",
                        "chat_type": "p2p",
                        "msg_type": "text",
                        "create_time": (now - 30_000).to_string(),
                        "content": "Reviewed and left comments, looks good to ship.",
                        "sender": {
                            "id": "ou_owner_demo",
                            "id_type": "open_id",
                            "name": "Owner",
                            "sender_type": "user"
                        }
                    },
                    {
                        "message_id": "om_bot_dm_loop",
                        "chat_id": "oc_owner_bot_dm",
                        "chat_name": "Bot",
                        "chat_type": "p2p",
                        "msg_type": "text",
                        "create_time": (now - 60_000).to_string(),
                        "content": "echo back to bot",
                        "sender": {
                            "id": "ou_owner_demo",
                            "id_type": "open_id",
                            "name": "Owner",
                            "sender_type": "user"
                        }
                    }
                ]
            }
        });
        let chat_list_json = json!({
            "ok": true,
            "data": {
                "messages": [
                    {
                        "message_id": "om_obs_grp_1",
                        "chat_id": "oc_obs_group_1",
                        "parent_id": "om_parent_0",
                        "thread_id": "omt_topic_1",
                        "msg_type": "text",
                        "create_time": (now - 120_000).to_string(),
                        "content": "@_user_1 could you help review the release checklist?",
                        "mentions": [
                            { "key": "@_user_1", "id": "ou_owner_demo", "id_type": "open_id", "name": "Owner" }
                        ],
                        "sender": {
                            "id": "ou_colleague_1",
                            "id_type": "open_id",
                            "name": "Alex Chen",
                            "sender_type": "user"
                        }
                    }
                ]
            }
        });

        let mock = MockCli::ok(&search_json.to_string());
        mock.with_chat("oc_obs_group_1", &chat_list_json.to_string());

        let cfg = ObserverConfig {
            owner_open_id: Some("ou_owner_demo".into()),
            owner_dm_chat: Some("oc_owner_bot_dm".into()),
            observe_dm: true,
            ..ObserverConfig::default()
        };
        let observer = FeishuUserObserver::with_runner(
            store.clone(),
            None,
            cfg,
            mock.clone(),
            Redactor::new(Vec::<String>::new()),
        );

        let r1 = observer.run_once_at(now).await;
        assert_eq!(r1.inserted, 3);
        assert_eq!(r1.owner_inserted, 1);
        assert_eq!(r1.enriched_chats, 1);
        assert!(r1.error.is_none());

        // Second pass over overlapping window is strictly idempotent.
        let r2 = observer.run_once_at(now + 10_000).await;
        assert_eq!(r2.inserted, 0);

        // Verify stored messages, mentions, parent_id, names, and exclusion of owner↔bot DM.
        store
            .read(|c| {
                let grp: (String, String, Option<String>, Option<String>, Option<String>) = c
                    .query_row(
                        "SELECT sender_kind, triage_status, parent_ref, thread_ref, mention_refs
                         FROM messages WHERE surface = 'feishu' AND msg_ref = 'om_obs_grp_1'",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                    )?;
                assert_eq!(grp.0, "known");
                assert_eq!(grp.1, "pending");
                assert_eq!(grp.2.as_deref(), Some("om_parent_0"));
                assert_eq!(grp.3.as_deref(), Some("omt_topic_1"));
                assert!(grp.4.as_deref().unwrap_or("").contains("ou_owner_demo"));

                let owner_row: (String, String) = c.query_row(
                    "SELECT sender_kind, triage_status FROM messages WHERE msg_ref = 'om_owner_reply_1'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                assert_eq!(owner_row, ("owner".into(), "skipped".into()));

                let bot_dm_count: i64 = c.query_row(
                    "SELECT count(*) FROM messages WHERE msg_ref = 'om_bot_dm_loop'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(bot_dm_count, 0, "owner↔bot DM must never be re-ingested by observer");

                let chat_name: String = c.query_row(
                    "SELECT display FROM names WHERE kind = 'chat' AND ref = 'oc_obs_group_1'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(chat_name, "Alpha Ops Watch");

                let source_cursors: i64 = c.query_row(
                    "SELECT count(*) FROM source_cursors WHERE chat_ref = 'oc_obs_group_1'",
                    [],
                    |r| r.get(0),
                )?;
                assert_eq!(source_cursors, 0, "observer must not pollute bot Backfiller source_cursors");
                Ok::<_, StoreError>(())
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn respects_mute_chats_toggles_and_records_uat_expiry_without_advancing_cursor() {
        let (_dir, store) = test_store();
        let now = 1_797_300_000_000_i64;
        let search_json = json!({
            "ok": true,
            "data": {
                "messages": [
                    {
                        "message_id": "om_muted_1",
                        "chat_id": "oc_muted_chat",
                        "chat_name": "Noisy Bot Alerts",
                        "chat_type": "group",
                        "msg_type": "text",
                        "create_time": (now - 30_000).to_string(),
                        "content": "ping",
                        "sender": { "id": "ou_1", "name": "A", "sender_type": "user" }
                    },
                    {
                        "message_id": "om_dm_disabled",
                        "chat_id": "oc_dm_x",
                        "chat_type": "p2p",
                        "msg_type": "text",
                        "create_time": (now - 20_000).to_string(),
                        "content": "hi",
                        "sender": { "id": "ou_2", "name": "B", "sender_type": "user" }
                    }
                ]
            }
        });
        let mock = MockCli::ok(&search_json.to_string());
        let mut mute = BTreeSet::new();
        mute.insert("oc_muted_chat".to_owned());
        let cfg = ObserverConfig {
            owner_open_id: Some("ou_owner_demo".into()),
            observe_groups: true,
            observe_dm: false,
            mute_chats: mute,
            ..ObserverConfig::default()
        };
        let observer = FeishuUserObserver::with_runner(
            store.clone(),
            None,
            cfg,
            mock.clone(),
            Redactor::new(Vec::<String>::new()),
        );
        let r1 = observer.run_once_at(now).await;
        assert_eq!(r1.inserted, 0);

        let cursor_before = observer.read_cursor().await.unwrap();
        mock.set_search(Err("user_access_token expired (code 99991668)".into()));
        let r2 = observer.run_once_at(now + 60_000).await;
        assert!(r2.uat_expired);
        assert!(r2.error.is_some());
        assert_eq!(observer.read_cursor().await.unwrap(), cursor_before);
    }

    #[test]
    fn strip_at_tags_removes_internal_ids_and_extracts_mentions() {
        let (text, mentions) = strip_at_tags(
            r#"prefix <at broken then <at user_id="ou_12345">Alex</at> please check <at user_id="all">所有人</at> and <at user_id="ou_999">ou_999</at>"#,
        );
        assert_eq!(
            text,
            "prefix <at broken then @Alex please check @所有人 and @某人"
        );
        assert!(!contains_internal_id(&text));
        assert_eq!(mentions.len(), 3);
        assert_eq!(mentions[0].open_id.as_deref(), Some("ou_12345"));
        assert_eq!(mentions[1].key, MENTION_ALL);
        assert!(!looks_like_uat_expired("failed to evaluate expression"));
        assert!(looks_like_uat_expired(
            "user_access_token expired (99991668)"
        ));
        assert!(looks_like_uat_expired("code 230027 token invalid"));
        // Non-ASCII timestamps must never panic on UTF-8 boundaries; epoch 0 must be rejected.
        assert_eq!(parse_cli_ts("2026年12月15日 14:35", 480), None);
        assert_eq!(parse_cli_ts("0", 480), None);
    }

    #[tokio::test]
    async fn real_cli_shape_resolves_cli_open_id_excludes_bot_type_and_handles_same_minute_reply() {
        let (_dir, store) = test_store();
        let now = parse_ts("2026-12-15T14:35:00+08:00").unwrap();
        let search_json = json!({
            "ok": true,
            "identity": "user",
            "data": {
                "has_more": false,
                "page_token": "",
                "total": 4,
                "messages": [
                    {
                        "message_id": "om_real_ask_1",
                        "chat_id": "oc_real_dm_1",
                        "chat_name": "Riley Chen",
                        "chat_type": "p2p",
                        "msg_type": "text",
                        "create_time": "2026-12-15 14:30",
                        "content": "Can you approve the doc today?",
                        "sender": { "id": "ou_riley", "name": "Riley Chen", "sender_type": "user" }
                    },
                    {
                        "message_id": "om_real_owner_reply",
                        "chat_id": "oc_real_dm_1",
                        "chat_name": "Riley Chen",
                        "chat_type": "p2p",
                        "msg_type": "text",
                        "create_time": "2026-12-15 14:30",
                        "content": "Approved and left notes.",
                        "sender": { "id": "ou_cli_app_owner", "name": "Owner", "sender_type": "user" }
                    },
                    {
                        "message_id": "om_bot_type_msg",
                        "chat_id": "oc_some_bot_dm",
                        "chat_type": "p2p",
                        "msg_type": "text",
                        "create_time": "2026-12-15 14:31",
                        "content": "automated bot ping",
                        "sender": { "id": "cli_bot_1", "sender_type": "bot" }
                    },
                    {
                        "message_id": "om_bad_ts_row",
                        "chat_id": "oc_real_dm_1",
                        "chat_type": "p2p",
                        "msg_type": "text",
                        "create_time": "not-a-timestamp",
                        "content": "corrupt row",
                        "sender": { "id": "ou_riley", "sender_type": "user" }
                    }
                ]
            }
        });
        let auth_json = json!({
            "identities": {
                "user": {
                    "available": true,
                    "openId": "ou_cli_app_owner",
                    "tokenStatus": "valid"
                }
            }
        });
        let mock = MockCli::ok(&search_json.to_string());
        mock.with_auth(&auth_json.to_string());
        // Configured `owner_open_id` belongs to a DIFFERENT Feishu app than `lark-cli`.
        let cfg = ObserverConfig {
            owner_open_id: Some("ou_bot_app_owner".into()),
            observe_dm: true,
            ..ObserverConfig::default()
        };
        let observer = FeishuUserObserver::with_runner(
            store.clone(),
            None,
            cfg,
            mock,
            Redactor::new(Vec::<String>::new()),
        );
        let rep = observer.run_once_at(now).await;
        assert_eq!(
            rep.inserted, 2,
            "bot row and bad-timestamp row must be skipped"
        );
        assert_eq!(
            rep.owner_inserted, 1,
            "CLI app openId must be recognized as owner"
        );

        let (ask_ts, reply_ts, reply_kind, reply_status): (i64, i64, String, String) = store
            .read(|c| {
                let ask_ts: i64 = c.query_row(
                    "SELECT ts FROM messages WHERE msg_ref = 'om_real_ask_1'",
                    [],
                    |r| r.get(0),
                )?;
                let (reply_ts, reply_kind, reply_status): (i64, String, String) = c.query_row(
                    "SELECT ts, sender_kind, triage_status FROM messages WHERE msg_ref = 'om_real_owner_reply'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
                Ok::<_, StoreError>((ask_ts, reply_ts, reply_kind, reply_status))
            })
            .await
            .unwrap();
        assert_eq!(reply_kind, "owner");
        assert_eq!(reply_status, "skipped");
        assert!(
            reply_ts > ask_ts,
            "same-minute owner reply ({reply_ts}) must sort strictly after colleague ask ({ask_ts})"
        );
    }
}
