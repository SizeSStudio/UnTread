//! Session supervisor for §4.1 automatic continuation, backoff, and fingerprint circuit-breaking.
//!
//! Classifies failures using P2-measured error wordings (`acp::errors::classify`):
//! - `Network` / `Upstream5xx`: exponential backoff and auto-continue in the same session
//!   (respawning + resuming if the child process died). Circuit-breaks after N consecutive identical
//!   error fingerprints (default 5※) or `max_total_retries` (default 20) and escalates to a card.
//! - `NoCapacity`: retries in-place with exponential backoff WITHOUT tripping the fingerprint
//!   circuit breaker while `fallback_available` and within `no_capacity_fallback_after` (default
//!   10 min※); once sustained past that threshold, recommends §4.2 fallback.
//! - `Quota`: parses reset delay; signals fallback immediately when fallback is available, or waits
//!   for the subscription window when bounded.
//! - `AuthExpired` / `Banned`: never retried; escalates immediately naming the exact agent.
//! - Observes cancellation and seat-lease fencing (`TurnControl`) before every attempt, during
//!   backoff sleeps, and around reconnects (Invariant S3).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_client_protocol::v1::schema::{ContentBlock, TextContent};
use tokio::sync::{Notify, mpsc};
use ut_protocol::api::types::{ErrorClass as ProtoErrorClass, TsMs};
use ut_protocol::node::{AgentEvent, SessionMode, StopReason};

use crate::acp::errors::parse_reset_delay;
use crate::acp::patch::{AgentPatch, ToolPolicy};
use crate::acp::session::{Lane, PROMPT_TIMEOUT, SessionSpec, SharedPermissionPolicy, TurnOutcome};
use crate::acp::{AcpError, ErrorClass};
use crate::redact::Redactor;

/// Tunable defaults for §4.1 session supervision (matching 12 §4.1 & §4.2 ※ values).
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Consecutive failures with the same error fingerprint before opening a card (12 §4.1 default 5※).
    pub max_identical_fingerprint: u32,
    /// Upper bound on total retries for `Network` / `Server` (or `NoCapacity` without fallback),
    /// even when error fingerprints vary across attempts.
    pub max_total_retries: u32,
    /// Initial retry backoff for Network / 5xx / NoCapacity.
    pub initial_backoff: Duration,
    /// Ceiling for exponential retry backoff.
    pub max_backoff: Duration,
    /// Duration of sustained `NoCapacity` after which fallback handoff is recommended (12 §4.2 default 10m※).
    pub no_capacity_fallback_after: Duration,
    /// Maximum quota reset delay the supervisor will sleep locally when fallback is unavailable.
    pub max_inline_quota_wait: Duration,
    /// Continuation prompt sent inside the same session on auto-retry.
    pub continue_prompt: String,
    /// Per-attempt `session/prompt` timeout.
    pub prompt_timeout: Duration,
    /// Whether a fallback seat/agent is available (changes `Quota` handling from wait → fallback).
    pub fallback_available: bool,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            max_identical_fingerprint: 5,
            max_total_retries: 20,
            initial_backoff: Duration::from_secs(2),
            max_backoff: Duration::from_secs(60),
            no_capacity_fallback_after: Duration::from_secs(10 * 60),
            max_inline_quota_wait: Duration::from_secs(5 * 60),
            continue_prompt: "继续".to_string(),
            prompt_timeout: PROMPT_TIMEOUT,
            fallback_available: true,
        }
    }
}

type CanStartCheck = Arc<dyn Fn() -> Result<(), StopReason> + Send + Sync>;

/// External cancellation and lease-fence control observed by [`TurnSupervisor::run_turn`].
#[derive(Clone, Default)]
pub struct TurnControl {
    cancelled: Arc<AtomicBool>,
    fenced: Arc<AtomicBool>,
    notify: Arc<Notify>,
    can_start_check: Option<CanStartCheck>,
}

impl std::fmt::Debug for TurnControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnControl")
            .field("cancelled", &self.is_cancelled())
            .field("fenced", &self.is_fenced())
            .finish()
    }
}

impl TurnControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach a live lease/seat guard (e.g. `SeatController::can_start_turn`) invoked before every retry.
    pub fn with_can_start_check<F>(mut self, check: F) -> Self
    where
        F: Fn() -> Result<(), StopReason> + Send + Sync + 'static,
    {
        self.can_start_check = Some(Arc::new(check));
        self
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn fence(&self) {
        self.fenced.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn is_fenced(&self) -> bool {
        self.fenced.load(Ordering::SeqCst)
    }

    /// Check whether a new attempt / retry is allowed right now (fenced takes precedence over cancel).
    pub fn check(&self) -> Result<(), StopReason> {
        if self.is_fenced() {
            return Err(StopReason::Fenced);
        }
        if self.is_cancelled() {
            return Err(StopReason::Cancelled);
        }
        if let Some(ref check) = self.can_start_check {
            check()?;
        }
        Ok(())
    }

    /// Sleep for `dur`, waking immediately if cancelled or fenced.
    async fn sleep_interruptible(&self, dur: Duration) -> Result<(), StopReason> {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        self.check()?;
        tokio::select! {
            biased;
            _ = &mut notified => self.check(),
            _ = tokio::time::sleep(dur) => self.check(),
        }
    }

    /// Wait until a running attempt must be terminated. The notification is armed before checking
    /// the flags so a signal racing the first poll cannot be lost.
    pub(crate) async fn wait_for_stop(&self) -> StopReason {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Err(reason) = self.check() {
            return reason;
        }
        notified.await;
        match self.check() {
            Err(reason) => reason,
            Ok(()) => StopReason::Cancelled,
        }
    }
}

/// Metrics accumulated across all attempts of one supervised turn (counted into usage, 12 §4.1).
#[derive(Debug, Clone, Default)]
pub struct SupervisedMetrics {
    pub attempts: u32,
    pub retries: u32,
    pub reconnects: u32,
    pub last_fingerprint: Option<String>,
    pub consecutive_same_fingerprint: u32,
}

/// Result of running a prompt under the §4.1 supervisor.
#[derive(Debug)]
pub enum SupervisedOutcome {
    /// Turn completed (possibly after automatic retries/continuations).
    Completed {
        outcome: Box<TurnOutcome>,
        metrics: SupervisedMetrics,
    },
    /// Turn was cancelled by the user/hub (either mid-attempt or during retry backoff).
    Cancelled {
        outcome: Option<Box<TurnOutcome>>,
        metrics: SupervisedMetrics,
    },
    /// Turn was stopped because the seat lease expired or the seat was revoked (Invariant S3).
    Fenced {
        outcome: Option<Box<TurnOutcome>>,
        metrics: SupervisedMetrics,
    },
    /// Sustained `NoCapacity` (>10m) or `Quota` with fallback available → trigger §4.2 fallback.
    FallbackRecommended {
        agent: String,
        class: ErrorClass,
        fingerprint: String,
        message: String,
        retry_at: Option<TsMs>,
        metrics: SupervisedMetrics,
    },
    /// Quota exhausted with no fallback and reset window too long to sleep inline.
    QuotaWait {
        agent: String,
        resets: Option<String>,
        retry_at: Option<TsMs>,
        message: String,
        metrics: SupervisedMetrics,
    },
    /// Circuit breaker tripped (N identical fingerprints / retry ceiling) or terminal auth/ban failure → card.
    EscalateCard {
        agent: String,
        class: ProtoErrorClass,
        fingerprint: String,
        message: String,
        /// `true` when Q2 says the seat should immediately fall back too (`AuthExpired` / `Banned`).
        immediate_fallback: bool,
        metrics: SupervisedMetrics,
    },
    /// Non-retryable `Other` error.
    Failed {
        error: AcpError,
        metrics: SupervisedMetrics,
    },
}

/// Coordinates §4.1 retries on a live [`Lane`].
#[derive(Debug, Clone)]
pub struct TurnSupervisor {
    pub config: SupervisorConfig,
}

impl TurnSupervisor {
    pub fn new(config: SupervisorConfig) -> Self {
        Self { config }
    }

    /// Run `initial_prompt` on `lane`, retrying transient failures in-place with backoff and
    /// respawning/resuming if the child process dies mid-turn.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_turn<F>(
        &self,
        lane: &mut Lane,
        spec: &SessionSpec,
        session_mode: SessionMode,
        model: Option<&str>,
        initial_prompt: &str,
        policy: &SharedPermissionPolicy,
        event_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        redactor: &Redactor,
        make_reconnect_patch: F,
    ) -> SupervisedOutcome
    where
        F: FnMut() -> AgentPatch,
    {
        let control = TurnControl::new();
        self.run_turn_controlled(
            lane,
            spec,
            session_mode,
            model,
            initial_prompt,
            None,
            policy,
            event_tx,
            redactor,
            &control,
            make_reconnect_patch,
            |_| {},
        )
        .await
    }

    /// Run a supervised turn with cancellation/fencing (`control`), optional fresh-session progress
    /// recovery context (`fresh_session_context`, used when both `resume` and `load` fail during
    /// respawn), and an `on_lane_replaced` hook so callers immediately update `LaneHandle` and
    /// `session_ref` after a reconnect swap.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_turn_controlled<F, H>(
        &self,
        lane: &mut Lane,
        spec: &SessionSpec,
        session_mode: SessionMode,
        model: Option<&str>,
        initial_prompt: &str,
        fresh_session_context: Option<&str>,
        policy: &SharedPermissionPolicy,
        event_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        redactor: &Redactor,
        control: &TurnControl,
        make_reconnect_patch: F,
        on_lane_replaced: H,
    ) -> SupervisedOutcome
    where
        F: FnMut() -> AgentPatch,
        H: FnMut(&Lane),
    {
        self.run_turn_controlled_with_blocks(
            lane,
            spec,
            session_mode,
            model,
            initial_prompt,
            Vec::new(),
            fresh_session_context,
            policy,
            event_tx,
            redactor,
            control,
            make_reconnect_patch,
            on_lane_replaced,
        )
        .await
    }

    /// [`Self::run_turn_controlled`] with extra content blocks (attachment images) after the prompt
    /// text. They go with the first attempt only: a retry sends「继续」into the same session, which
    /// already has them, and the text still names every attachment by path.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_turn_controlled_with_blocks<F, H>(
        &self,
        lane: &mut Lane,
        spec: &SessionSpec,
        session_mode: SessionMode,
        model: Option<&str>,
        initial_prompt: &str,
        initial_blocks: Vec<ContentBlock>,
        fresh_session_context: Option<&str>,
        policy: &SharedPermissionPolicy,
        event_tx: Option<&mpsc::UnboundedSender<AgentEvent>>,
        redactor: &Redactor,
        control: &TurnControl,
        mut make_reconnect_patch: F,
        mut on_lane_replaced: H,
    ) -> SupervisedOutcome
    where
        F: FnMut() -> AgentPatch,
        H: FnMut(&Lane),
    {
        let mut initial_blocks = Some(initial_blocks);
        let agent_name = lane.patch.kind.canonical_id().to_string();
        let mut metrics = SupervisedMetrics::default();
        let mut no_capacity_since: Option<Instant> = None;
        let mut backoff = self.config.initial_backoff;
        let mut current_prompt = initial_prompt.to_string();
        let mut accumulated_text = String::new();

        loop {
            if let Err(stop) = control.check() {
                return match stop {
                    StopReason::Fenced => SupervisedOutcome::Fenced {
                        outcome: None,
                        metrics,
                    },
                    _ => SupervisedOutcome::Cancelled {
                        outcome: None,
                        metrics,
                    },
                };
            }

            metrics.attempts += 1;
            let mut blocks = vec![ContentBlock::Text(TextContent::new(current_prompt.clone()))];
            blocks.extend(initial_blocks.take().unwrap_or_default());
            let mut out = lane
                .prompt_streamed_controlled(
                    blocks,
                    policy,
                    self.config.prompt_timeout,
                    event_tx,
                    redactor,
                    Some(control),
                )
                .await;

            if !out.text.is_empty() {
                accumulated_text.push_str(&out.text);
            }

            // Fence / Cancel checks run BEFORE any error classification or retry so a cancelled or
            // lease-fenced turn is never overwritten by an automatic "继续" retry (Invariant S3).
            if control.is_fenced() {
                out.text = accumulated_text;
                return SupervisedOutcome::Fenced {
                    outcome: Some(Box::new(out)),
                    metrics,
                };
            }
            if control.is_cancelled() || out.stop_reason.as_deref() == Some("cancelled") {
                out.text = accumulated_text;
                return SupervisedOutcome::Cancelled {
                    outcome: Some(Box::new(out)),
                    metrics,
                };
            }

            let Some(err) = out.error.take() else {
                out.text = accumulated_text;
                return SupervisedOutcome::Completed {
                    outcome: Box::new(out),
                    metrics,
                };
            };

            let fp = err.fingerprint();
            if metrics.last_fingerprint.as_deref() == Some(fp.as_str()) {
                metrics.consecutive_same_fingerprint += 1;
            } else {
                metrics.last_fingerprint = Some(fp.clone());
                metrics.consecutive_same_fingerprint = 1;
            }

            let retry_at = match &err.class {
                ErrorClass::Quota { resets: Some(hint) } => {
                    parse_reset_delay(hint).map(|d| now_ms().saturating_add(d.as_millis() as i64))
                }
                _ => None,
            };

            if let Some(tx) = event_tx {
                let mut ev = AgentEvent::Error {
                    class: err.class.to_protocol(),
                    fingerprint: fp.clone(),
                    message: err.message.clone(),
                    retry_at,
                };
                redactor.redact_event(&mut ev);
                let _ = tx.send(ev);
            }

            match &err.class {
                ErrorClass::AuthExpired => {
                    let msg = format!(
                        "{agent_name} login expired or missing: {}",
                        redactor.redact(&err.message)
                    );
                    return SupervisedOutcome::EscalateCard {
                        agent: agent_name,
                        class: ProtoErrorClass::AuthExpired,
                        fingerprint: fp,
                        message: msg,
                        immediate_fallback: true,
                        metrics,
                    };
                }
                ErrorClass::Banned => {
                    let msg = format!(
                        "{agent_name} account suspended/banned: {}",
                        redactor.redact(&err.message)
                    );
                    return SupervisedOutcome::EscalateCard {
                        agent: agent_name,
                        class: ProtoErrorClass::Banned,
                        fingerprint: fp,
                        message: msg,
                        immediate_fallback: true,
                        metrics,
                    };
                }
                ErrorClass::Quota { resets } => {
                    if self.config.fallback_available {
                        return SupervisedOutcome::FallbackRecommended {
                            agent: agent_name,
                            class: err.class.clone(),
                            fingerprint: fp,
                            message: redactor.redact(&err.message),
                            retry_at,
                            metrics,
                        };
                    }
                    if let Some(delay) = resets.as_deref().and_then(parse_reset_delay)
                        && delay <= self.config.max_inline_quota_wait
                    {
                        metrics.retries += 1;
                        if let Err(stop) = control.sleep_interruptible(delay).await {
                            return match stop {
                                StopReason::Fenced => SupervisedOutcome::Fenced {
                                    outcome: None,
                                    metrics,
                                },
                                _ => SupervisedOutcome::Cancelled {
                                    outcome: None,
                                    metrics,
                                },
                            };
                        }
                        current_prompt = self.config.continue_prompt.clone();
                        continue;
                    }
                    return SupervisedOutcome::QuotaWait {
                        agent: agent_name,
                        resets: resets.clone(),
                        retry_at,
                        message: redactor.redact(&err.message),
                        metrics,
                    };
                }
                ErrorClass::Network | ErrorClass::Server | ErrorClass::NoCapacity => {
                    let in_no_capacity_window = if err.class == ErrorClass::NoCapacity {
                        let since = *no_capacity_since.get_or_insert_with(Instant::now);
                        if self.config.fallback_available {
                            if since.elapsed() >= self.config.no_capacity_fallback_after {
                                return SupervisedOutcome::FallbackRecommended {
                                    agent: agent_name,
                                    class: ErrorClass::NoCapacity,
                                    fingerprint: fp,
                                    message: redactor.redact(&err.message),
                                    retry_at: None,
                                    metrics,
                                };
                            }
                            true
                        } else {
                            false
                        }
                    } else {
                        no_capacity_since = None;
                        false
                    };

                    // NoCapacity within the 10-minute fallback window must NOT trip the
                    // identical-fingerprint circuit breaker (otherwise 5 retries at ~30s would
                    // escalate before the 10-minute fallback branch is ever reachable).
                    if !in_no_capacity_window {
                        if metrics.consecutive_same_fingerprint
                            >= self.config.max_identical_fingerprint
                        {
                            let msg = format!(
                                "{agent_name} failed {} times consecutively ({fp}): {}",
                                metrics.consecutive_same_fingerprint,
                                redactor.redact(&err.message)
                            );
                            return SupervisedOutcome::EscalateCard {
                                agent: agent_name,
                                class: err.class.to_protocol(),
                                fingerprint: fp,
                                message: msg,
                                immediate_fallback: false,
                                metrics,
                            };
                        }
                        if metrics.retries >= self.config.max_total_retries {
                            let msg = format!(
                                "{agent_name} exceeded max total retries ({}) ({fp}): {}",
                                self.config.max_total_retries,
                                redactor.redact(&err.message)
                            );
                            return SupervisedOutcome::EscalateCard {
                                agent: agent_name,
                                class: err.class.to_protocol(),
                                fingerprint: fp,
                                message: msg,
                                immediate_fallback: false,
                                metrics,
                            };
                        }
                    }

                    metrics.retries += 1;
                    if let Err(stop) = control.sleep_interruptible(backoff).await {
                        return match stop {
                            StopReason::Fenced => SupervisedOutcome::Fenced {
                                outcome: None,
                                metrics,
                            },
                            _ => SupervisedOutcome::Cancelled {
                                outcome: None,
                                metrics,
                            },
                        };
                    }
                    backoff = (backoff * 2).min(self.config.max_backoff);

                    // If the agent process exited or transport closed, respawn and reattach the session.
                    let mut started_fresh = false;
                    if lane.closed.is_some() || err.class == ErrorClass::Network {
                        let old_sid = lane.session_id.clone();
                        let new_patch = make_reconnect_patch();
                        let thinking = lane.thinking.clone();
                        match reconnect_lane(
                            new_patch,
                            &old_sid,
                            spec,
                            session_mode,
                            model,
                            thinking.as_deref(),
                        )
                        .await
                        {
                            Ok((reconnected, fresh)) => {
                                started_fresh = fresh;
                                if let Err(stop) = control.check() {
                                    reconnected.shutdown().await;
                                    return match stop {
                                        StopReason::Fenced => SupervisedOutcome::Fenced {
                                            outcome: None,
                                            metrics,
                                        },
                                        _ => SupervisedOutcome::Cancelled {
                                            outcome: None,
                                            metrics,
                                        },
                                    };
                                }
                                let dead = std::mem::replace(lane, reconnected);
                                on_lane_replaced(lane);
                                dead.shutdown().await;
                                metrics.reconnects += 1;
                            }
                            Err(conn_err) => {
                                tracing::warn!(
                                    agent = %agent_name,
                                    error = %conn_err,
                                    "failed to reconnect agent during §4.1 retry"
                                );
                                if metrics.retries >= self.config.max_identical_fingerprint
                                    || metrics.retries >= self.config.max_total_retries
                                {
                                    return SupervisedOutcome::EscalateCard {
                                        agent: agent_name,
                                        class: ProtoErrorClass::Network,
                                        fingerprint: fp,
                                        message: redactor.redact(&conn_err.message),
                                        immediate_fallback: false,
                                        metrics,
                                    };
                                }
                            }
                        }
                    }

                    current_prompt = if started_fresh {
                        match fresh_session_context.filter(|s| !s.trim().is_empty()) {
                            Some(ctx) => {
                                format!("{ctx}\n\n{}", self.config.continue_prompt)
                            }
                            None => format!(
                                "Previous session could not be resumed. Original request:\n{initial_prompt}\n\n{}",
                                self.config.continue_prompt
                            ),
                        }
                    } else {
                        self.config.continue_prompt.clone()
                    };
                }
                ErrorClass::Other => {
                    return SupervisedOutcome::Failed {
                        error: err,
                        metrics,
                    };
                }
            }
        }
    }
}

/// Respawn and reattach a session. Returns `(lane, started_fresh)` where `started_fresh == true`
/// when both `session/resume` and `session/load` were unavailable or failed and a brand-new
/// session was opened.
async fn reconnect_lane(
    patch: AgentPatch,
    old_session_id: &str,
    spec: &SessionSpec,
    mode: SessionMode,
    model: Option<&str>,
    thinking: Option<&str>,
) -> Result<(Lane, bool), AcpError> {
    let ro_enforced = patch.tool_policy == ToolPolicy::ReadOnly;
    let mut new_lane = Lane::connect(patch, &spec.cwd).await?;
    let mut started_fresh = false;
    let attached = if !old_session_id.is_empty() && new_lane.caps.resume {
        new_lane.resume_session(old_session_id, spec).await.is_ok()
    } else {
        false
    };
    if !attached {
        if !old_session_id.is_empty() && new_lane.caps.load {
            if new_lane.load_session(old_session_id, spec).await.is_err() {
                new_lane.new_session(spec).await?;
                started_fresh = true;
            }
        } else {
            new_lane.new_session(spec).await?;
            started_fresh = true;
        }
    }
    if mode == SessionMode::ReadOnly && ro_enforced {
        if let Err(e) = new_lane.apply_session_mode(mode).await {
            new_lane.shutdown().await;
            return Err(e);
        }
    } else {
        let _ = new_lane.apply_session_mode(mode).await;
    }
    let _ = new_lane.apply_model(model).await;
    let _ = new_lane.apply_thinking(thinking).await;
    Ok((new_lane, started_fresh))
}

fn now_ms() -> TsMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as TsMs)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn turn_control_sleep_interruptible_wakes_immediately_on_fence_and_cancel() {
        // Pre-fenced before sleep starts.
        let ctrl = TurnControl::new();
        ctrl.fence();
        let res = tokio::time::timeout(
            Duration::from_secs(2),
            ctrl.sleep_interruptible(Duration::from_secs(60)),
        )
        .await
        .expect("pre-fenced sleep must not block");
        assert_eq!(res, Err(StopReason::Fenced));

        // Fenced concurrently after sleep starts.
        let ctrl2 = TurnControl::new();
        let c2 = ctrl2.clone();
        let sleeper =
            tokio::spawn(async move { c2.sleep_interruptible(Duration::from_secs(60)).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        ctrl2.fence();
        let res2 = tokio::time::timeout(Duration::from_secs(2), sleeper)
            .await
            .expect("concurrently fenced sleep must wake immediately")
            .unwrap();
        assert_eq!(res2, Err(StopReason::Fenced));

        // Cancelled before first poll of the future.
        let ctrl3 = TurnControl::new();
        let fut = ctrl3.sleep_interruptible(Duration::from_secs(60));
        ctrl3.cancel();
        let res3 = tokio::time::timeout(Duration::from_secs(2), fut)
            .await
            .expect("cancelled-before-poll sleep must wake immediately");
        assert_eq!(res3, Err(StopReason::Cancelled));
    }
}
