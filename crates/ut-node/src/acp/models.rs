//! Model and thinking-strength options an agent advertises in its `session/new` result.
//!
//! ACP has two places for this: `models.availableModels` (the older model list, set through
//! `session/set_model` or the `model` config option) and `configOptions` (select options, each with an
//! optional `category`: `model`, `thought_level` …). Agents differ in which id they give thinking strength
//! (`thought_level` for agy, `effort` for claude-agent-acp), so the node reads it from the session rather
//! than hard-coding one; the hard-coded id is only the fallback when the session lists none.

use serde_json::Value;
use ut_protocol::api::types::AgentModelOption;

/// Config option ids that mean "thinking strength", in lookup order.
const THINKING_IDS: [&str; 4] = ["thought_level", "effort", "reasoning_effort", "thinking"];
/// `category` values that mean the same (ACP `SessionConfigOptionCategory::ThoughtLevel`, plus a
/// custom `reasoning` some agents use).
const THINKING_CATEGORIES: [&str; 2] = ["thought_level", "reasoning"];
/// Canonical ordering of thinking suffixes some agents (e.g. `agy 1.5.30`) bake into `modelId`s
/// (`gemini-4-neon-high`, `gemini-4-neon-xhigh`) alongside a separate `thought_level` config option.
const CANONICAL_LEVELS: [&str; 8] = [
    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max",
];

fn level_rank(level: &str) -> usize {
    CANONICAL_LEVELS
        .iter()
        .position(|&l| l.eq_ignore_ascii_case(level))
        .unwrap_or(CANONICAL_LEVELS.len())
}

/// Drops `"default"` (the client supplies its own localized default row) and deduplicates levels.
fn clean_thinking_levels(levels: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in levels {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            continue;
        }
        if !out.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

/// Splits `<base>-<level>` when `<level>` is a known thinking suffix (e.g. `gemini-4-neon-xhigh`).
fn split_thinking_suffix(id: &str) -> Option<(&str, &str)> {
    let (base, suffix) = id.rsplit_once('-')?;
    if base.is_empty() {
        return None;
    }
    let canonical = CANONICAL_LEVELS
        .iter()
        .copied()
        .find(|l| l.eq_ignore_ascii_case(suffix))?;
    Some((base, canonical))
}

/// Strips a trailing ` (Low)` / ` (XHigh)` / … label suffix added by suffixed model variants.
fn strip_level_from_label(label: &str, level: &str) -> String {
    let trimmed = label.trim();
    if let Some(open) = trimmed.rfind(" (")
        && let Some(inner) = trimmed[open + 2..].strip_suffix(')')
        && inner.eq_ignore_ascii_case(level)
    {
        return trimmed[..open].trim_end().to_owned();
    }
    trimmed.to_owned()
}

fn raw_models_from_info(info: &Value) -> Vec<(String, Option<String>)> {
    let mut models: Vec<(String, Option<String>)> = info
        .pointer("/models/availableModels")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m.get("modelId").and_then(Value::as_str)?;
            Some((
                id.to_string(),
                m.get("name").and_then(Value::as_str).map(str::to_string),
            ))
        })
        .collect();
    if models.is_empty()
        && let Some(opt) = config_options(info).find(|o| {
            o.get("id").and_then(Value::as_str) == Some("model")
                || o.get("category").and_then(Value::as_str) == Some("model")
        })
    {
        models = select_values(opt);
    }
    models
}

fn config_options(info: &Value) -> impl Iterator<Item = &Value> {
    info.get("configOptions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// Every value of a select option, flattening grouped options (`{ group, name, options: [...] }`).
fn select_values(opt: &Value) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for o in opt
        .get("options")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(inner) = o.get("options").and_then(Value::as_array) {
            for i in inner {
                if let Some(v) = i.get("value").and_then(Value::as_str) {
                    out.push((
                        v.to_string(),
                        i.get("name").and_then(Value::as_str).map(str::to_string),
                    ));
                }
            }
        } else if let Some(v) = o.get("value").and_then(Value::as_str) {
            out.push((
                v.to_string(),
                o.get("name").and_then(Value::as_str).map(str::to_string),
            ));
        }
    }
    out
}

fn is_thinking_option(opt: &Value) -> bool {
    let id = opt.get("id").and_then(Value::as_str).unwrap_or_default();
    let category = opt
        .get("category")
        .and_then(Value::as_str)
        .unwrap_or_default();
    THINKING_IDS.contains(&id) || THINKING_CATEGORIES.contains(&category)
}

fn thinking_option(info: &Value) -> Option<&Value> {
    // An exact id wins over a category match, so `effort` beats some unrelated `reasoning` toggle.
    THINKING_IDS
        .iter()
        .find_map(|want| {
            config_options(info).find(|o| o.get("id").and_then(Value::as_str) == Some(want))
        })
        .or_else(|| config_options(info).find(|o| is_thinking_option(o)))
}

/// The config option id that sets thinking strength for this session: the one the session lists,
/// else the agent's known id (`agy` → `thought_level`, `claude-agent-acp` → `effort`).
pub fn thinking_config_id(info: &Value, agent: &str) -> Option<String> {
    if let Some(id) = thinking_option(info)
        .and_then(|o| o.get("id"))
        .and_then(Value::as_str)
    {
        return Some(id.to_string());
    }
    match agent {
        "agy" => Some("thought_level".to_string()),
        "claude-agent-acp" => Some("effort".to_string()),
        _ => None,
    }
}

/// The models (with their thinking levels) a `session/new` result advertises. Empty when the agent
/// reports none; the client then falls back to its built-in list.
///
/// Agents that bake thinking strength into `modelId`s (e.g. `agy` listing `gemini-4-neon-low`,
/// `gemini-4-neon-high`, `gemini-4-neon-xhigh`) are collapsed into one base model entry carrying the
/// exact levels that model supports, so the model and thinking pickers never duplicate each other.
pub fn parse_model_options(info: &Value) -> Vec<AgentModelOption> {
    let thinking = thinking_option(info);
    let thinking_config_id = thinking
        .and_then(|o| o.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let session_thinking_levels = clean_thinking_levels(
        thinking
            .map(|o| select_values(o).into_iter().map(|(v, _)| v).collect())
            .unwrap_or_default(),
    );
    let default_thinking = thinking
        .and_then(|o| o.get("currentValue"))
        .and_then(Value::as_str)
        .filter(|v| !v.eq_ignore_ascii_case("default"))
        .map(str::to_string);

    let mut seen = std::collections::BTreeSet::new();
    let raw: Vec<(String, Option<String>)> = raw_models_from_info(info)
        .into_iter()
        .filter(|(id, _)| seen.insert(id.clone()))
        .collect();

    // Count how many suffixed variants exist per base id so we only collapse genuine variant families.
    let mut variant_counts: std::collections::HashMap<&str, usize> =
        std::collections::HashMap::new();
    for (id, _) in &raw {
        if let Some((base, _)) = split_thinking_suffix(id) {
            *variant_counts.entry(base).or_insert(0) += 1;
        }
    }

    let mut out: Vec<AgentModelOption> = Vec::new();
    let mut base_index: std::collections::HashMap<String, usize> = std::collections::HashMap::new();

    for (id, label) in &raw {
        if let Some((base, level)) = split_thinking_suffix(id) {
            let has_siblings = variant_counts.get(base).copied().unwrap_or(0) >= 2;
            let label_has_level = label
                .as_deref()
                .is_some_and(|l| strip_level_from_label(l, level) != l.trim());
            if has_siblings || label_has_level {
                let clean_label = label
                    .as_deref()
                    .map(|l| strip_level_from_label(l, level))
                    .filter(|l| l != base);
                if let Some(&idx) = base_index.get(base) {
                    let entry = &mut out[idx];
                    if !entry.thinking_levels.iter().any(|l| l == level) {
                        entry.thinking_levels.push(level.to_owned());
                    }
                    if entry.label.is_none() {
                        entry.label = clean_label;
                    }
                } else {
                    base_index.insert(base.to_owned(), out.len());
                    out.push(AgentModelOption {
                        id: base.to_owned(),
                        label: clean_label,
                        thinking_config_id: thinking_config_id.clone(),
                        thinking_levels: vec![level.to_owned()],
                        default_thinking: default_thinking.clone(),
                    });
                }
                continue;
            }
        }
        out.push(AgentModelOption {
            label: label.clone().filter(|l| l != id),
            id: id.clone(),
            thinking_config_id: thinking_config_id.clone(),
            thinking_levels: session_thinking_levels.clone(),
            default_thinking: default_thinking.clone(),
        });
    }

    for entry in &mut out {
        if base_index.contains_key(&entry.id) {
            entry
                .thinking_levels
                .sort_by(|a, b| level_rank(a).cmp(&level_rank(b)).then_with(|| a.cmp(b)));
            // Keep default_thinking only if this base model actually supports that level.
            if let Some(def) = &entry.default_thinking
                && !entry.thinking_levels.iter().any(|l| l == def)
            {
                entry.default_thinking = ["high", "medium", "low"]
                    .iter()
                    .find(|&&l| entry.thinking_levels.iter().any(|x| x == l))
                    .map(|&l| l.to_owned())
                    .or_else(|| entry.thinking_levels.first().cloned());
            }
        }
    }

    out
}

/// Resolves a `(model, thinking)` choice back to the exact `modelId` advertised in `session_info`.
///
/// For agents with suffixed model variants (like `agy`: `gemini-4-neon-xhigh`), passing base
/// `model = "gemini-4-neon"` + `thinking = Some("xhigh")` resolves to `"gemini-4-neon-xhigh"`.
/// For agents whose models are plain (`opus` + separate `effort` option), returns `model` verbatim.
pub fn resolve_model_for_session(info: &Value, model: &str, thinking: Option<&str>) -> String {
    let raw_ids: Vec<String> = raw_models_from_info(info)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    if raw_ids.is_empty() {
        return model.to_owned();
    }
    let level = thinking
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"));
    // Normalize if the caller already passed a suffixed model id and now wants a different level.
    let base = split_thinking_suffix(model).map_or(model, |(b, _)| b);
    if let Some(lvl) = level {
        let suffixed = format!("{base}-{lvl}");
        if let Some(found) = raw_ids.iter().find(|id| id.eq_ignore_ascii_case(&suffixed)) {
            return found.clone();
        }
    }
    if let Some(exact) = raw_ids.iter().find(|id| id.as_str() == model) {
        return exact.clone();
    }
    // No explicit level (default): prefer the session's current thinking level, then high/medium.
    let session_def = thinking_option(info)
        .and_then(|o| o.get("currentValue"))
        .and_then(Value::as_str)
        .filter(|v| !v.eq_ignore_ascii_case("default"));
    for candidate_level in session_def.into_iter().chain(["high", "medium", "low"]) {
        let suffixed = format!("{base}-{candidate_level}");
        if let Some(found) = raw_ids.iter().find(|id| id.eq_ignore_ascii_case(&suffixed)) {
            return found.clone();
        }
    }
    let prefix = format!("{base}-");
    if let Some(first) = raw_ids
        .iter()
        .find(|id| id.starts_with(&prefix) && split_thinking_suffix(id).is_some())
    {
        return first.clone();
    }
    model.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_available_models_and_thinking_levels() {
        let info = json!({
            "sessionId": "s1",
            "models": {
                "currentModelId": "model-a",
                "availableModels": [
                    { "modelId": "model-a", "name": "Model A" },
                    { "modelId": "model-b", "name": "model-b" },
                    { "modelId": "model-a", "name": "dup" }
                ]
            },
            "configOptions": [
                { "id": "mode", "name": "Mode", "category": "mode", "type": "select",
                  "currentValue": "default", "options": [{ "value": "default", "name": "Default" }] },
                { "id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
                  "currentValue": "medium",
                  "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High" }
                  ] }
            ]
        });
        let models = parse_model_options(&info);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "model-a");
        assert_eq!(models[0].label.as_deref(), Some("Model A"));
        assert_eq!(
            models[1].label, None,
            "a label equal to the id adds nothing"
        );
        assert_eq!(models[0].thinking_config_id.as_deref(), Some("effort"));
        assert_eq!(models[0].thinking_levels, ["low", "medium", "high"]);
        assert_eq!(models[0].default_thinking.as_deref(), Some("medium"));
        assert_eq!(thinking_config_id(&info, "agy").as_deref(), Some("effort"));
    }

    #[test]
    fn falls_back_to_model_config_option_with_grouped_values() {
        let info = json!({
            "configOptions": [
                { "id": "model", "name": "Model", "type": "select", "currentValue": "x",
                  "options": [
                    { "group": "fast", "name": "Fast", "options": [{ "value": "x", "name": "X" }] },
                    { "group": "deep", "name": "Deep", "options": [{ "value": "y", "name": "Y" }] }
                  ] },
                { "id": "thought_level", "name": "Thinking", "type": "select", "currentValue": "high",
                  "options": [{ "value": "low", "name": "Low" }, { "value": "high", "name": "High" }] }
            ]
        });
        let models = parse_model_options(&info);
        let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["x", "y"]);
        assert_eq!(
            models[1].thinking_config_id.as_deref(),
            Some("thought_level")
        );
        assert_eq!(models[1].thinking_levels, ["low", "high"]);
    }

    #[test]
    fn thinking_id_falls_back_per_agent_when_session_lists_none() {
        let info = json!({ "sessionId": "s" });
        assert!(parse_model_options(&info).is_empty());
        assert_eq!(
            thinking_config_id(&info, "agy").as_deref(),
            Some("thought_level")
        );
        assert_eq!(
            thinking_config_id(&info, "claude-agent-acp").as_deref(),
            Some("effort")
        );
        assert_eq!(thinking_config_id(&info, "pi"), None);
        // A category-only match is found too.
        let custom = json!({ "configOptions": [
            { "id": "brain", "category": "reasoning", "type": "select", "currentValue": "a",
              "options": [{ "value": "a", "name": "A" }] }
        ] });
        assert_eq!(thinking_config_id(&custom, "agy").as_deref(), Some("brain"));
    }

    #[test]
    fn collapses_suffixed_agy_variants_and_resolves_back_to_variant_ids() {
        let info = json!({
            "models": {
                "availableModels": [
                    { "modelId": "gemini-4-neon-high", "name": "Gemini 4 Neon (High)" },
                    { "modelId": "gemini-4-neon-xhigh", "name": "Gemini 4 Neon (XHigh)" },
                    { "modelId": "gemini-4-neon-low", "name": "Gemini 4 Neon (Low)" },
                    { "modelId": "gemini-4-neon-medium", "name": "Gemini 4 Neon (Medium)" },
                    { "modelId": "gemini-4-carbon-high", "name": "Gemini 4 Carbon (High)" },
                    { "modelId": "gemini-4-carbon-low", "name": "Gemini 4 Carbon (Low)" },
                    { "modelId": "gemini-4-carbon-medium", "name": "Gemini 4 Carbon (Medium)" }
                ]
            },
            "configOptions": [
                { "id": "thought_level", "category": "thought_level", "type": "select",
                  "currentValue": "high",
                  "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "medium", "name": "Medium" },
                    { "value": "high", "name": "High" },
                    { "value": "xhigh", "name": "XHigh" }
                  ] }
            ]
        });
        let models = parse_model_options(&info);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gemini-4-neon");
        assert_eq!(models[0].label.as_deref(), Some("Gemini 4 Neon"));
        assert_eq!(
            models[0].thinking_levels,
            ["low", "medium", "high", "xhigh"]
        );
        assert_eq!(models[1].id, "gemini-4-carbon");
        assert_eq!(models[1].label.as_deref(), Some("Gemini 4 Carbon"));
        assert_eq!(models[1].thinking_levels, ["low", "medium", "high"]);

        assert_eq!(
            resolve_model_for_session(&info, "gemini-4-neon", Some("xhigh")),
            "gemini-4-neon-xhigh"
        );
        assert_eq!(
            resolve_model_for_session(&info, "gemini-4-carbon", None),
            "gemini-4-carbon-high"
        );
        assert_eq!(
            resolve_model_for_session(&info, "gemini-4-neon-low", Some("xhigh")),
            "gemini-4-neon-xhigh"
        );
    }

    #[test]
    fn strips_default_from_thinking_levels() {
        let info = json!({
            "models": { "availableModels": [{ "modelId": "opus", "name": "Opus 5.5" }] },
            "configOptions": [
                { "id": "effort", "category": "thought_level", "type": "select",
                  "currentValue": "high",
                  "options": [
                    { "value": "default", "name": "Default" },
                    { "value": "low", "name": "Low" },
                    { "value": "high", "name": "High" },
                    { "value": "max", "name": "Max" }
                  ] }
            ]
        });
        let models = parse_model_options(&info);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].thinking_levels, ["low", "high", "max"]);
        assert_eq!(
            resolve_model_for_session(&info, "opus", Some("max")),
            "opus"
        );
    }
}
