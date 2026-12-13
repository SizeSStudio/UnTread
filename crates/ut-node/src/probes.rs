//! When the node probes its agents, and what it reports (`NodeHello.agents`, `NodeFrame::Probes`).
//!
//! Why this exists: the hub picks nodes for light roles and seats from the last probe it got. A probe
//! that failed once (a slow cold start, a network blip at boot) used to stay the hub's view until the next
//! reconnect, so triage stopped for good (live 12-10). Now:
//! - **Connect**: agents whose last result is not ready, or older than `fresh_for`, are probed; a recent
//!   ready result is reused, so a hub restart or relay blip costs no model call. The full list goes out
//!   as one `Probes` frame either way.
//! - **Retry**: an agent whose probe failed is probed again after `retry_base`, doubling to `retry_cap`
//!   (README Q6: probes every 5 min), until it passes; each result goes out at once. Ready agents are not
//!   probed on a timer: real turns are better evidence, and each probe is a model call.
//! - **`NodeCmd::Probe`**: probes that one agent now.
//!
//! Every `Probes` frame carries the full list (the hub replaces same-agent entries).

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ut_protocol::api::types::{AgentId, AgentProbe};

use crate::version::ProbeBudget;

/// Probe timings (README Q6 ※ defaults).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeOptions {
    pub budget: ProbeBudget,
    /// First retry after a failed probe; doubles per failure in a row.
    pub retry_base: Duration,
    pub retry_cap: Duration,
    /// A ready result younger than this is reused on reconnect.
    pub fresh_for: Duration,
}

impl Default for ProbeOptions {
    fn default() -> Self {
        Self {
            budget: ProbeBudget::default(),
            retry_base: Duration::from_secs(30),
            retry_cap: Duration::from_secs(5 * 60),
            fresh_for: Duration::from_secs(10 * 60),
        }
    }
}

impl ProbeOptions {
    /// Wait before the next try after `failures` failed probes in a row (`failures >= 1`).
    pub fn retry_delay(&self, failures: u32) -> Duration {
        let shift = failures.saturating_sub(1).min(16);
        self.retry_base
            .saturating_mul(1u32 << shift)
            .min(self.retry_cap)
    }
}

#[derive(Debug, Clone)]
struct Entry {
    probe: AgentProbe,
    at: Instant,
    failures: u32,
    next_retry: Option<Instant>,
}

/// Last result per agent and the retry schedule.
#[derive(Debug, Default)]
pub(crate) struct ProbeBook {
    entries: BTreeMap<AgentId, Entry>,
}

impl ProbeBook {
    pub(crate) fn record(&mut self, probe: AgentProbe, now: Instant, opts: &ProbeOptions) {
        let failures = if probe.ready {
            0
        } else {
            self.entries
                .get(&probe.agent)
                .map_or(0, |e| e.failures)
                .saturating_add(1)
        };
        let next_retry = (!probe.ready).then(|| now + opts.retry_delay(failures));
        self.entries.insert(
            probe.agent.clone(),
            Entry {
                probe,
                at: now,
                failures,
                next_retry,
            },
        );
    }

    /// Every agent's last result, by agent id.
    pub(crate) fn list(&self) -> Vec<AgentProbe> {
        self.entries.values().map(|e| e.probe.clone()).collect()
    }

    /// Agents to probe on (re)connect: never probed, not ready, or ready but stale.
    pub(crate) fn due_on_connect<'a>(
        &self,
        agents: impl Iterator<Item = &'a AgentId>,
        now: Instant,
        opts: &ProbeOptions,
    ) -> Vec<AgentId> {
        let mut due: Vec<AgentId> = agents
            .filter(|id| match self.entries.get(*id) {
                Some(e) => !e.probe.ready || now.duration_since(e.at) >= opts.fresh_for,
                None => true,
            })
            .cloned()
            .collect();
        due.sort();
        due
    }

    /// Failed agents whose retry time has come.
    pub(crate) fn due_retries(&self, now: Instant) -> Vec<AgentId> {
        self.entries
            .iter()
            .filter(|(_, e)| e.next_retry.is_some_and(|t| t <= now))
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(crate) fn next_retry_at(&self) -> Option<Instant> {
        self.entries.values().filter_map(|e| e.next_retry).min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_protocol::api::types::AgentCapabilities;

    fn p(agent: &str, ready: bool) -> AgentProbe {
        AgentProbe {
            agent: AgentId(agent.into()),
            version: None,
            ready,
            capabilities: AgentCapabilities::default(),
            reason: (!ready).then(|| "down".into()),
            models: Vec::new(),
        }
    }

    #[test]
    fn retry_backs_off_to_the_cap_and_clears_on_success() {
        let opts = ProbeOptions::default();
        assert_eq!(opts.retry_delay(1), Duration::from_secs(30));
        assert_eq!(opts.retry_delay(2), Duration::from_secs(60));
        assert_eq!(opts.retry_delay(4), Duration::from_secs(240));
        assert_eq!(opts.retry_delay(5), Duration::from_secs(300));
        assert_eq!(opts.retry_delay(40), Duration::from_secs(300));

        let t0 = Instant::now();
        let mut book = ProbeBook::default();
        book.record(p("claude-agent-acp", false), t0, &opts);
        assert_eq!(book.next_retry_at(), Some(t0 + Duration::from_secs(30)));
        assert!(book.due_retries(t0).is_empty());
        let t1 = t0 + Duration::from_secs(30);
        assert_eq!(
            book.due_retries(t1),
            vec![AgentId("claude-agent-acp".into())]
        );
        book.record(p("claude-agent-acp", false), t1, &opts);
        assert_eq!(book.next_retry_at(), Some(t1 + Duration::from_secs(60)));
        book.record(p("claude-agent-acp", true), t1, &opts);
        assert_eq!(book.next_retry_at(), None);
        // Failures in a row start over after a success.
        book.record(p("claude-agent-acp", false), t1, &opts);
        assert_eq!(book.next_retry_at(), Some(t1 + Duration::from_secs(30)));
    }

    #[test]
    fn reconnect_reuses_fresh_ready_results_only() {
        let opts = ProbeOptions::default();
        let t0 = Instant::now();
        let mut book = ProbeBook::default();
        book.record(p("agy", true), t0, &opts);
        book.record(p("claude-agent-acp", false), t0, &opts);
        let ids = [
            AgentId("agy".into()),
            AgentId("claude-agent-acp".into()),
            AgentId("pi".into()),
        ];
        assert_eq!(
            book.due_on_connect(ids.iter(), t0 + Duration::from_secs(60), &opts),
            vec![AgentId("claude-agent-acp".into()), AgentId("pi".into())]
        );
        assert_eq!(
            book.due_on_connect(ids.iter(), t0 + opts.fresh_for, &opts)
                .len(),
            3
        );
        assert_eq!(
            book.list()
                .iter()
                .map(|p| p.agent.0.as_str())
                .collect::<Vec<_>>(),
            ["agy", "claude-agent-acp"]
        );
    }
}
