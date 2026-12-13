//! Model + thinking-strength choices for the composer pickers.
//!
//! Nodes report what each agent offers (`AgentProbe.models`, read from the agent's ACP `session/new`).
//! Until a node has reported (older node, probe not run yet, demo), the built-in list below stands in for
//! the two agents UT drives, so the pickers are never empty. The value is passed to the agent as is.

use ut_protocol::api::roles::AgentChoice;
use ut_protocol::api::types::{AgentId, AgentModelOption, AgentSpec};

use super::{AGENT_PRESET_DEFAULT, DesktopAppState, agent_spec_from_value};
use crate::store::ClientStore;

/// Picker value of "agent default strength".
pub const THINKING_DEFAULT: &str = "default";

/// Agents listed first, in this order, with their display names.
const KNOWN_AGENTS: [(&str, &str); 2] = [
    ("agy", "Antigravity (agy)"),
    ("claude-agent-acp", "Claude Code (claude-agent-acp)"),
];

const AGY_LEVELS: [&str; 4] = ["low", "medium", "high", "xhigh"];
const CLAUDE_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// `(agent, [(model id, label)], thinking levels)`.
type FallbackAgent = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static [&'static str],
);

/// Built-in fallback per agent.
const FALLBACK: [FallbackAgent; 2] = [
    (
        "agy",
        &[
            ("gemini-4-neon", "Gemini 4 Neon"),
            ("gemini-4-carbon", "Gemini 4 Carbon"),
            ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
            ("claude-opus-5-5", "Claude Opus 5.5"),
            ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
        ],
        &AGY_LEVELS,
    ),
    (
        "claude-agent-acp",
        &[
            ("claude-opus-5-5", "Claude Opus 5.5"),
            ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
            ("claude-haiku-5-5", "Claude Haiku 5.5"),
        ],
        &CLAUDE_LEVELS,
    ),
];

/// One pickable model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    pub agent: AgentId,
    pub model: String,
    pub label: String,
    pub thinking_levels: Vec<String>,
    pub default_thinking: Option<String>,
}

impl ModelChoice {
    /// Picker value (`agent:model`, the same encoding as [`super::agent_spec_value`]).
    pub fn value(&self) -> String {
        format!("{}:{}", self.agent.0, self.model)
    }
}

/// One agent's models.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentModelGroup {
    pub agent: AgentId,
    pub label: String,
    pub models: Vec<ModelChoice>,
    /// `true` when a node reported this list; `false` for the built-in fallback.
    pub reported: bool,
}

impl AgentModelGroup {
    /// Levels any of this agent's models accept, in first-seen order.
    pub fn thinking_levels(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for m in &self.models {
            for l in &m.thinking_levels {
                if !out.contains(l) {
                    out.push(l.clone());
                }
            }
        }
        out
    }
}

/// Display name of an agent id.
pub fn agent_display_name(agent: &str) -> String {
    KNOWN_AGENTS
        .iter()
        .find(|(id, _)| *id == agent)
        .map_or_else(|| agent.to_owned(), |(_, label)| (*label).to_owned())
}

/// Chinese label of a thinking level (`high` → `高`); unknown levels show as reported.
pub fn thinking_label(level: &str) -> String {
    match level {
        "none" | "off" => "关闭",
        "minimal" => "极低",
        "low" => "低",
        "medium" => "中",
        "high" => "高",
        "xhigh" => "超高",
        "max" => "极限",
        other => other,
    }
    .to_owned()
}

fn from_reported(agent: &AgentId, options: &[AgentModelOption]) -> Vec<ModelChoice> {
    options
        .iter()
        .map(|o| ModelChoice {
            agent: agent.clone(),
            model: o.id.clone(),
            label: o.label.clone().unwrap_or_else(|| o.id.clone()),
            thinking_levels: o.thinking_levels.clone(),
            default_thinking: o.default_thinking.clone(),
        })
        .collect()
}

fn fallback(agent: &str) -> Option<Vec<ModelChoice>> {
    let (_, models, levels) = FALLBACK.iter().find(|(id, _, _)| *id == agent)?;
    Some(
        models
            .iter()
            .map(|(id, label)| ModelChoice {
                agent: AgentId::from(agent),
                model: (*id).to_owned(),
                label: (*label).to_owned(),
                thinking_levels: levels.iter().map(|l| (*l).to_owned()).collect(),
                default_thinking: None,
            })
            .collect(),
    )
}

/// All agents and models the pickers offer: what online nodes report first, then the built-in list for
/// the known agents no node has reported models for yet.
pub fn model_catalog(store: &ClientStore) -> Vec<AgentModelGroup> {
    let mut groups: Vec<AgentModelGroup> = Vec::new();
    let mut nodes: Vec<_> = store.nodes.values().collect();
    // Online nodes win: an offline node's list may be stale.
    nodes.sort_by_key(|n| !n.online);
    for node in nodes {
        for probe in &node.agents {
            if probe.models.is_empty() || groups.iter().any(|g| g.agent == probe.agent) {
                continue;
            }
            groups.push(AgentModelGroup {
                agent: probe.agent.clone(),
                label: agent_display_name(&probe.agent.0),
                models: from_reported(&probe.agent, &probe.models),
                reported: true,
            });
        }
    }
    for (agent, _) in KNOWN_AGENTS {
        if groups.iter().any(|g| g.agent.0 == agent) {
            continue;
        }
        if let Some(models) = fallback(agent) {
            groups.push(AgentModelGroup {
                agent: AgentId::from(agent),
                label: agent_display_name(agent),
                models,
                reported: false,
            });
        }
    }
    let rank = |a: &AgentId| {
        KNOWN_AGENTS
            .iter()
            .position(|(id, _)| *id == a.0)
            .unwrap_or(KNOWN_AGENTS.len())
    };
    groups.sort_by(|a, b| {
        rank(&a.agent)
            .cmp(&rank(&b.agent))
            .then(a.agent.cmp(&b.agent))
    });
    groups
}

/// Levels the given choice accepts: the model's own, else its agent's, else every known level.
pub fn thinking_levels_for(catalog: &[AgentModelGroup], spec: Option<&AgentSpec>) -> Vec<String> {
    let all = || {
        let mut out: Vec<String> = Vec::new();
        for g in catalog {
            for l in g.thinking_levels() {
                if !out.contains(&l) {
                    out.push(l);
                }
            }
        }
        out
    };
    let Some(spec) = spec else {
        return all();
    };
    let Some(group) = catalog.iter().find(|g| g.agent == spec.agent) else {
        return all();
    };
    if let Some(model) = spec.model.as_deref()
        && let Some(m) = group.models.iter().find(|m| m.model == model)
        && !m.thinking_levels.is_empty()
    {
        return m.thinking_levels.clone();
    }
    group.thinking_levels()
}

impl DesktopAppState {
    /// Composer picker catalog (live node reports + built-in fallback).
    pub fn model_catalog(&self) -> Vec<AgentModelGroup> {
        model_catalog(&self.session.store)
    }

    /// The active thread's own agent choice (`None` = the role decides).
    pub fn active_thread_agent_override(&self) -> Option<AgentSpec> {
        self.session
            .store
            .threads
            .get(&self.active_lane)
            .and_then(|t| t.agent_override.clone())
    }

    /// The agent the active thread runs on: its override, else its role's fixed agent.
    fn active_thread_effective_agent(&self) -> Option<AgentSpec> {
        if let Some(spec) = self.active_thread_agent_override() {
            return Some(spec);
        }
        let thread = self.session.store.threads.get(&self.active_lane)?;
        let binding = self.session.store.roles.as_ref()?.roles.get(&thread.role)?;
        match &binding.agent {
            AgentChoice::Fixed(agent) => Some(AgentSpec {
                agent: agent.clone(),
                model: binding.model.clone(),
                thinking: None,
            }),
            AgentChoice::OtherThanProducer(_) => None,
        }
    }

    /// Thinking levels the active thread's agent/model accepts.
    pub fn active_thread_thinking_levels(&self) -> Vec<String> {
        let spec = self.active_thread_effective_agent();
        thinking_levels_for(&self.model_catalog(), spec.as_ref())
    }

    /// Model picker: `default`, `agent` or `agent:model`. The thinking strength already chosen stays
    /// when the new model accepts it.
    pub fn set_active_thread_model_value(&mut self, value: &str) {
        let Some(mut spec) = agent_spec_from_value(value) else {
            self.set_active_thread_agent_spec(None);
            return;
        };
        if let Some(level) = self
            .active_thread_agent_override()
            .and_then(|cur| cur.thinking)
            && thinking_levels_for(&self.model_catalog(), Some(&spec)).contains(&level)
        {
            spec.thinking = Some(level);
        }
        self.set_active_thread_agent_spec(Some(spec));
    }

    /// Thinking picker: `default` or a level. With no thread override yet, the role's agent (agy when the
    /// role picks per producer) gets the strength, so the choice is saved as a full `AgentSpec`.
    pub fn set_active_thread_thinking(&mut self, level: &str) {
        let level = level.trim();
        let thinking =
            (!level.is_empty() && level != THINKING_DEFAULT && level != AGENT_PRESET_DEFAULT)
                .then(|| level.to_owned());
        let current = self.active_thread_agent_override();
        if thinking.is_none() && current.as_ref().is_none_or(|c| c.thinking.is_none()) {
            return;
        }
        let mut spec = current
            .or_else(|| self.active_thread_effective_agent())
            .unwrap_or_else(|| AgentSpec {
                agent: AgentId::from(KNOWN_AGENTS[0].0),
                model: None,
                thinking: None,
            });
        spec.thinking = thinking;
        self.set_active_thread_agent_spec(Some(spec));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ut_protocol::api::types::{AgentCapabilities, AgentProbe, DeviceId, HubId};
    use ut_protocol::api::views::NodeView;

    fn node(agents: Vec<AgentProbe>) -> NodeView {
        NodeView {
            device_id: DeviceId::from("node-1"),
            name: "mac".into(),
            online: true,
            seat_rank: None,
            agents,
            running_sessions: 0,
            warm_sessions: 0,
            max_parallel: None,
            last_heartbeat: None,
        }
    }

    #[test]
    fn falls_back_to_built_in_models_until_a_node_reports() {
        let store = ClientStore::new(HubId::from("hub"));
        let cat = model_catalog(&store);
        let agents: Vec<_> = cat.iter().map(|g| g.agent.0.as_str()).collect();
        assert_eq!(agents, ["agy", "claude-agent-acp"]);
        assert!(cat.iter().all(|g| !g.reported));
        assert!(cat[0].models.iter().any(|m| m.model == "gemini-4-neon"));
        assert_eq!(cat[0].thinking_levels(), ["low", "medium", "high", "xhigh"]);
        assert_eq!(
            cat[1].thinking_levels(),
            ["low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(cat[1].models[0].value(), "claude-agent-acp:claude-opus-5-5");
    }

    #[test]
    fn node_reported_models_replace_the_fallback_and_drive_levels() {
        let mut store = ClientStore::new(HubId::from("hub"));
        store.nodes.insert(
            DeviceId::from("node-1"),
            node(vec![AgentProbe {
                agent: AgentId::from("claude-agent-acp"),
                version: None,
                ready: true,
                capabilities: AgentCapabilities::default(),
                reason: None,
                models: vec![AgentModelOption {
                    id: "m-live".into(),
                    label: Some("Live".into()),
                    thinking_config_id: Some("effort".into()),
                    thinking_levels: vec!["low".into(), "high".into()],
                    default_thinking: Some("low".into()),
                }],
            }]),
        );
        let cat = model_catalog(&store);
        let claude = cat
            .iter()
            .find(|g| g.agent.0 == "claude-agent-acp")
            .unwrap();
        assert!(claude.reported);
        assert_eq!(claude.models.len(), 1);
        assert_eq!(claude.models[0].label, "Live");
        let spec = AgentSpec {
            agent: AgentId::from("claude-agent-acp"),
            model: Some("m-live".into()),
            thinking: None,
        };
        assert_eq!(thinking_levels_for(&cat, Some(&spec)), ["low", "high"]);
        // agy still shows its fallback list.
        assert!(cat.iter().any(|g| g.agent.0 == "agy" && !g.reported));
    }

    #[test]
    fn thinking_labels_are_chinese() {
        assert_eq!(thinking_label("xhigh"), "超高");
        assert_eq!(thinking_label("max"), "极限");
        assert_eq!(thinking_label("turbo"), "turbo");
    }
}
