//! Session supervisor for §4.1 automatic continuation, backoff, and fingerprint circuit-breaking.
//!
//! Classifies failures using P2-measured error wordings (`acp::errors::classify`):
//! - `Network` / `Upstream5xx` / `NoCapacity`: exponential backoff and auto-continue in the same
//!   session (respawning + resuming if the child process died). Circuit-breaks after N consecutive
//!   identical error fingerprints (default 5※) and escalates to a card.
//! - `NoCapacity` persisting longer than `no_capacity_fallback_after` (default 10 min※): signals
//!   fallback eligibility for §4.2.
//! - `Quota`: parses reset delay; signals fallback immediately when fallback is available, or waits
//!   for the subscription window when bounded.
//! - `AuthExpired` / `Banned`: never retried; escalates immediately naming the exact agent.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_client_protocol::v1::schema::{ContentBlock, TextContent};
use tokio::sync::mpsc;
use ut_protocol::api::types::{ErrorClass as ProtoErrorClass, TsMs};
use ut_protocol::node::{AgentEvent, SessionMode};

use crate::acp::errors::parse_reset_delay;
use crate::acp::patch::AgentPatch;
use crate::acp::session::{Lane, PROMPT_TIMEOUT, SessionSpec, SharedPermissionPolicy, TurnOutcome};
use crate::acp::{AcpError, ErrorClass};
use crate::redact::Redactor;

/// Tunable defaults for §4.1 session supervision (matching 12 §4.1 & §4.2 ※ values).
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    /// Consecutive failures with the same error fingerprint before opening a card (12 §4.1 default 5※).
    pub max_identical_fingerprint: u32,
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
    /// Circuit breaker tripped (N identical fingerprints) or terminal auth/ban failure → card.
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
        mut make_reconnect_patch: F,
    ) -> SupervisedOutcome
    where
        F: FnMut() -> AgentPatch,
    {
        let agent_name = lane.patch.kind.canonical_id().to_string();
        let mut metrics = SupervisedMetrics::default();
        let mut no_capacity_since: Option<Instant> = None;
        let mut backoff = self.config.initial_backoff;
        let mut current_prompt = initial_prompt.to_string();
        let mut accumulated_text = String::new();

        loop {
            metrics.attempts += 1;
            let mut out = lane
                .prompt_streamed(
                    vec![ContentBlock::Text(TextContent::new(current_prompt.clone()))],
                    policy,
                    self.config.prompt_timeout,
                    event_tx,
                    redactor,
                )
                .await;

            if !out.text.is_empty() {
                accumulated_text.push_str(&out.text);
            }

            let Some(err) = out.error.take() else {
                out.text = accumulated_text;
                return SupervisedOutcome::Completed {
                    outcome: Box::new(out),
                    metrics,
                };
            };

            let fp = err.class.fingerprint(err.code, &err.message);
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
                        tokio::time::sleep(delay).await;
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
                    if err.class == ErrorClass::NoCapacity {
                        let since = *no_capacity_since.get_or_insert_with(Instant::now);
                        if self.config.fallback_available
                            && since.elapsed() >= self.config.no_capacity_fallback_after
                        {
                            return SupervisedOutcome::FallbackRecommended {
                                agent: agent_name,
                                class: ErrorClass::NoCapacity,
                                fingerprint: fp,
                                message: redactor.redact(&err.message),
                                retry_at: None,
                                metrics,
                            };
                        }
                    } else {
                        no_capacity_since = None;
                    }

                    if metrics.consecutive_same_fingerprint >= self.config.max_identical_fingerprint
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

                    metrics.retries += 1;
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(self.config.max_backoff);

                    // If the agent process exited or transport closed, respawn and reattach the session.
                    if lane.closed.is_some() || err.class == ErrorClass::Network {
                        let old_sid = lane.session_id.clone();
                        let new_patch = make_reconnect_patch();
                        match reconnect_lane(new_patch, &old_sid, spec, session_mode, model).await {
                            Ok(reconnected) => {
                                let dead = std::mem::replace(lane, reconnected);
                                dead.shutdown().await;
                                metrics.reconnects += 1;
                            }
                            Err(conn_err) => {
                                // Failed reconnect counts toward the same retry loop on next check.
                                tracing::warn!(
                                    agent = %agent_name,
                                    error = %conn_err,
                                    "failed to reconnect agent during §4.1 retry"
                                );
                                // Let the circuit breaker stop infinite reconnect loops.
                                if metrics.retries >= self.config.max_identical_fingerprint {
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

                    current_prompt = self.config.continue_prompt.clone();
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

async fn reconnect_lane(
    patch: AgentPatch,
    old_session_id: &str,
    spec: &SessionSpec,
    mode: SessionMode,
    model: Option<&str>,
) -> Result<Lane, AcpError> {
    let mut new_lane = Lane::connect(patch, &spec.cwd).await?;
    let attached = if !old_session_id.is_empty() && new_lane.caps.resume {
        new_lane.resume_session(old_session_id, spec).await.is_ok()
    } else {
        false
    };
    if !attached {
        if !old_session_id.is_empty() && new_lane.caps.load {
            if new_lane.load_session(old_session_id, spec).await.is_err() {
                new_lane.new_session(spec).await?;
            }
        } else {
            new_lane.new_session(spec).await?;
        }
    }
    let _ = new_lane.apply_session_mode(mode).await;
    let _ = new_lane.apply_model(model).await;
    Ok(new_lane)
}

fn now_ms() -> TsMs {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as TsMs)
        .unwrap_or(0)
}
