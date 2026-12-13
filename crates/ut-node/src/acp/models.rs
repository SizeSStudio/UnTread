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
pub fn parse_model_options(info: &Value) -> Vec<AgentModelOption> {
    let thinking = thinking_option(info);
    let thinking_config_id = thinking
        .and_then(|o| o.get("id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let thinking_levels: Vec<String> = thinking
        .map(|o| select_values(o).into_iter().map(|(v, _)| v).collect())
        .unwrap_or_default();
    let default_thinking = thinking
        .and_then(|o| o.get("currentValue"))
        .and_then(Value::as_str)
        .map(str::to_string);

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
    let mut seen = std::collections::BTreeSet::new();
    models
        .into_iter()
        .filter(|(id, _)| seen.insert(id.clone()))
        .map(|(id, label)| AgentModelOption {
            label: label.filter(|l| l != &id),
            id,
            thinking_config_id: thinking_config_id.clone(),
            thinking_levels: thinking_levels.clone(),
            default_thinking: default_thinking.clone(),
        })
        .collect()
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
}
