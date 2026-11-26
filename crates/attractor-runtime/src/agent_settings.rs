//! The one place an agent node's harness, model and controls are resolved:
//! when a run launches (a start, a child flow's launch, a continuation), from
//! the unflattened layers that set them. The runtime executes every agent node
//! from the stored result and never resolves again.

use std::collections::BTreeMap;

use attractor_core::{
    AgentSettings, ContextMap, ExecutionConfig, FlowDefaults, FlowDefinition, NodeKind, RunRecord,
};
use serde_json::Value;
use spark_agent_adapter::provider_identity;
use spark_common::settings::ModelSettings;
use unified_llm_adapter::{
    is_display_model_placeholder, DISPLAY_MODEL_PLACEHOLDER, RUNTIME_LAUNCH_MODEL_KEY,
    RUNTIME_LAUNCH_PROFILE_KEY, RUNTIME_LAUNCH_PROVIDER_KEY, RUNTIME_LAUNCH_REASONING_EFFORT_KEY,
};

/// The workspace or project model settings a launch captured.
pub const MODEL_DEFAULTS_SNAPSHOT_KEY: &str = "internal.model_defaults_snapshot";
/// The LLM profiles a launch captured, by ID.
pub const LLM_PROFILES_SNAPSHOT_KEY: &str = "internal.llm_profiles_snapshot";
/// The launch requests of the runs a continuation continues, highest
/// priority first, below its own (`_attractor.runtime.launch_*`).
const LAUNCH_INHERITED_KEY: &str = "_attractor.runtime.launch_inherited";

/// Resolves one agent's settings from `layers`, highest priority first.
///
/// The harness is the highest-priority selection: a layer's LLM profile, else
/// its provider, with aliases of one harness (`claude_code`, `claude-code`)
/// the same harness, and a layer that names both a profile and a provider
/// must name the profile's provider. Every other setting belongs to a harness: the one its
/// layer selects, else the one the layers below it select. Each setting comes
/// from the highest-priority layer that sets it and belongs to the resolved
/// harness. `profile_provider` names the provider a profile runs on.
pub fn resolve_agent_settings(
    layers: &[&ExecutionConfig],
    profile_provider: impl Fn(&str) -> Option<String>,
) -> Result<AgentSettings, String> {
    let defaults = AgentSettings::default();
    let selections = layers
        .iter()
        .map(|layer| harness(layer))
        .collect::<Result<Vec<_>, _>>()?;
    // A layer that names both a profile and a provider must agree with itself.
    for layer in layers
        .iter()
        .filter(|l| text(&l.llm_profile).is_some() && text(&l.llm_provider).is_some())
    {
        layer_provider(layer, &profile_provider)?;
    }
    // Each layer's harness: its own, else the one the layers below it select.
    let mut inherited = defaults.provider.clone();
    let mut owners = selections
        .iter()
        .rev()
        .map(|selection| {
            if let Some(selection) = selection {
                inherited = selection.clone();
            }
            inherited.clone()
        })
        .collect::<Vec<_>>();
    owners.reverse();
    let resolved = owners.first().cloned().unwrap_or(inherited);
    let provider = match layers.iter().zip(&selections).find(|(_, s)| s.is_some()) {
        None => defaults.provider,
        Some((layer, _)) => layer_provider(layer, &profile_provider)?.unwrap_or_default(),
    };
    let own = || {
        layers
            .iter()
            .zip(&owners)
            .filter(|(_, owner)| **owner == resolved)
            .map(|(layer, _)| *layer)
    };
    let first_text =
        |field: fn(&ExecutionConfig) -> &Option<String>| own().find_map(|l| text(field(l)));
    let thinking = first_text(|l| &l.thinking).map(str::to_string);
    // Native CLI harnesses take lowercase efforts; other providers' effort
    // IDs (ACP thought levels, compatible endpoints) are opaque and kept.
    let native = matches!(provider.as_str(), "codex" | "claude-code");
    Ok(AgentSettings {
        llm_profile: own().find_map(|l| text(&l.llm_profile)).map(str::to_string),
        model: own()
            .find_map(|l| text(&l.llm_model).filter(|m| !is_display_model_placeholder(m)))
            .map(str::to_string),
        reasoning_effort: first_text(|l| &l.reasoning_effort).map(|effort| {
            if native {
                effort.to_lowercase()
            } else {
                effort.to_string()
            }
        }),
        // A budget applies only to budget thinking.
        thinking_budget_tokens: own()
            .find_map(|l| l.thinking_budget_tokens)
            .filter(|_| thinking.as_deref().is_none_or(|t| t == "budget")),
        thinking,
        reasoning_mode: first_text(|l| &l.reasoning_mode).map(str::to_string),
        reasoning_summary: first_text(|l| &l.reasoning_summary).map(str::to_string),
        session_config: own()
            .map(|l| &l.session_config)
            .find(|controls| !controls.is_empty())
            .cloned()
            .unwrap_or_default(),
        provider,
    })
}

/// Puts a continuation's launch request over the launch requests of the run
/// it continues, which `context` carries. Each stays its own layer, so the
/// target flow's defaults and the workspace settings resolve below all of
/// them, as at any launch.
pub fn continue_launch_request(context: &mut ContextMap, request: &ExecutionConfig) {
    let layers = launch_layers(context);
    context.insert(
        LAUNCH_INHERITED_KEY.to_string(),
        serde_json::to_value(&layers).expect("launch layers serialize"),
    );
    set_launch_layer(context, request);
}

/// Resolves a launch: the run-wide settings (no node layers) and each agent
/// node's, from its launch override, the node, its role, the launch request,
/// the flow's defaults, then the workspace or project settings. `context`
/// carries the launch request (`_attractor.runtime.launch_*`, over the
/// requests of the runs a continuation continues) and the captured workspace
/// settings and LLM profiles. A child flow launches under its parent's.
pub fn resolve_launch(
    flow: &FlowDefinition,
    overrides: &BTreeMap<String, ExecutionConfig>,
    roles: &BTreeMap<String, ExecutionConfig>,
    context: &ContextMap,
) -> Result<(AgentSettings, BTreeMap<String, AgentSettings>), String> {
    let launch = launch_layers(context);
    let defaults = defaults_layer(&flow.defaults);
    let workspace = context
        .get(MODEL_DEFAULTS_SNAPSHOT_KEY)
        .and_then(|snapshot| snapshot.get("group"))
        .map(|group| serde_json::from_value::<ModelSettings>(group.clone()))
        .transpose()
        .map_err(|error| format!("Invalid captured model settings: {error}"))?
        .map(|group| workspace_layer(&group))
        .unwrap_or_default();
    let profile_provider = |id: &str| profile_provider(context, id);
    let below = launch
        .iter()
        .chain([&defaults, &workspace])
        .collect::<Vec<_>>();
    let run = resolve_agent_settings(&below, profile_provider)?;
    let none = ExecutionConfig::default();
    let nodes = flow
        .nodes
        .iter()
        .filter(|(_, node)| node.kind == NodeKind::AgentTask)
        .map(|(id, node)| {
            let layers = [
                overrides.get(id).unwrap_or(&none),
                node.execution.as_ref().unwrap_or(&none),
                roles.get(id).unwrap_or(&none),
            ]
            .into_iter()
            .chain(below.iter().copied())
            .collect::<Vec<_>>();
            resolve_agent_settings(&layers, profile_provider)
                .map(|settings| (id.clone(), settings))
                .map_err(|error| format!("node '{id}': {error}"))
        })
        .collect::<Result<BTreeMap<_, _>, String>>()?;
    check_sessions(flow, &nodes)?;
    Ok((run, nodes))
}

/// A shared session continues one provider session, so its members must
/// resolve to the same provider, profile and model.
fn check_sessions(
    flow: &FlowDefinition,
    nodes: &BTreeMap<String, AgentSettings>,
) -> Result<(), String> {
    for (session, members) in flow.sessions() {
        let members = members
            .iter()
            .filter_map(|id| nodes.get(id).map(|settings| (id, settings)))
            .collect::<Vec<_>>();
        let key = |s: &AgentSettings| (s.provider.clone(), s.llm_profile.clone(), s.model.clone());
        if members.iter().all(|(_, s)| key(s) == key(members[0].1)) {
            continue;
        }
        let listed = members
            .iter()
            .map(|(id, s)| {
                format!(
                    "{id}={}/{}/{}",
                    s.provider,
                    s.llm_profile.as_deref().unwrap_or("-"),
                    s.model.as_deref().unwrap_or("default")
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "session '{session}' members must use the same provider, profile and model: {listed}; set the same values on every member through node_overrides"
        ));
    }
    Ok(())
}

/// Resolves a launch into `record`: its run-wide fields, each agent node's
/// settings, and the override and role layers it resolved them from.
pub fn launch_record(
    record: &mut RunRecord,
    flow: &FlowDefinition,
    overrides: BTreeMap<String, ExecutionConfig>,
    roles: BTreeMap<String, ExecutionConfig>,
    context: &ContextMap,
) -> Result<AgentSettings, String> {
    let (run, nodes) = resolve_launch(flow, &overrides, &roles, context)?;
    record.model = run
        .model
        .clone()
        .unwrap_or_else(|| DISPLAY_MODEL_PLACEHOLDER.to_string());
    record.provider = run.provider.clone();
    record.llm_provider = run.provider.clone();
    record.llm_profile = run.llm_profile.clone();
    record.reasoning_effort = run.reasoning_effort.clone();
    record.thinking = run.thinking.clone();
    record.thinking_budget_tokens = run.thinking_budget_tokens;
    record.reasoning_mode = run.reasoning_mode.clone();
    record.reasoning_summary = run.reasoning_summary.clone();
    record.agent_settings = nodes;
    record.node_overrides = overrides;
    record.role_settings = roles;
    Ok(run)
}

/// The run-wide settings `record` stored at launch, for an agent the flow
/// does not declare (the result summary).
pub fn run_agent_settings(record: &RunRecord) -> AgentSettings {
    AgentSettings {
        provider: record.llm_provider.clone(),
        llm_profile: record.llm_profile.clone(),
        model: Some(record.model.clone()).filter(|model| !is_display_model_placeholder(model)),
        reasoning_effort: record.reasoning_effort.clone(),
        thinking: record.thinking.clone(),
        thinking_budget_tokens: record.thinking_budget_tokens,
        reasoning_mode: record.reasoning_mode.clone(),
        reasoning_summary: record.reasoning_summary.clone(),
        session_config: BTreeMap::new(),
    }
}

/// The launch requests `context` carries, highest priority first: the
/// launch's own, then those of the runs it continues. Only explicit requests
/// are layers; no launch's resolved selection is.
fn launch_layers(context: &ContextMap) -> Vec<ExecutionConfig> {
    let value = |key| context.get(key).and_then(Value::as_str).map(str::to_string);
    let own = ExecutionConfig {
        llm_provider: value(RUNTIME_LAUNCH_PROVIDER_KEY),
        llm_profile: value(RUNTIME_LAUNCH_PROFILE_KEY),
        llm_model: value(RUNTIME_LAUNCH_MODEL_KEY),
        reasoning_effort: value(RUNTIME_LAUNCH_REASONING_EFFORT_KEY),
        ..ExecutionConfig::default()
    };
    let inherited = context
        .get(LAUNCH_INHERITED_KEY)
        .and_then(|layers| serde_json::from_value::<Vec<ExecutionConfig>>(layers.clone()).ok())
        .unwrap_or_default();
    std::iter::once(own)
        .chain(inherited)
        .filter(|layer| *layer != ExecutionConfig::default())
        .collect()
}

fn set_launch_layer(context: &mut ContextMap, layer: &ExecutionConfig) {
    for (key, value) in [
        (RUNTIME_LAUNCH_PROVIDER_KEY, &layer.llm_provider),
        (RUNTIME_LAUNCH_PROFILE_KEY, &layer.llm_profile),
        (RUNTIME_LAUNCH_MODEL_KEY, &layer.llm_model),
        (RUNTIME_LAUNCH_REASONING_EFFORT_KEY, &layer.reasoning_effort),
    ] {
        match text(value) {
            Some(value) => context.insert(key.to_string(), Value::String(value.to_string())),
            None => context.remove(key),
        };
    }
}

/// The provider a captured LLM profile runs on.
fn profile_provider(context: &ContextMap, id: &str) -> Option<String> {
    context
        .get(LLM_PROFILES_SNAPSHOT_KEY)?
        .get(id)?
        .get("provider")?
        .as_str()
        .map(str::to_string)
}

fn defaults_layer(defaults: &FlowDefaults) -> ExecutionConfig {
    ExecutionConfig {
        llm_provider: defaults.llm_provider.clone(),
        llm_profile: defaults.llm_profile.clone(),
        llm_model: defaults.llm_model.clone(),
        reasoning_effort: defaults.reasoning_effort.clone(),
        thinking: defaults.thinking.clone(),
        thinking_budget_tokens: defaults.thinking_budget_tokens,
        reasoning_mode: defaults.reasoning_mode.clone(),
        reasoning_summary: defaults.reasoning_summary.clone(),
        session_config: defaults.session_config.clone(),
    }
}

fn workspace_layer(settings: &ModelSettings) -> ExecutionConfig {
    ExecutionConfig {
        llm_provider: settings.provider.clone(),
        llm_profile: settings.llm_profile.clone(),
        llm_model: settings.model.clone(),
        reasoning_effort: settings.reasoning_effort.clone(),
        thinking: settings.thinking.clone(),
        thinking_budget_tokens: settings.thinking_budget_tokens,
        reasoning_mode: settings.reasoning_mode.clone(),
        reasoning_summary: settings.reasoning_summary.clone(),
        session_config: settings.session_config.clone(),
    }
}

/// The harness a layer selects: its profile, else its provider.
fn harness(layer: &ExecutionConfig) -> Result<Option<String>, String> {
    if let Some(profile) = text(&layer.llm_profile) {
        return Ok(Some(format!("profile:{profile}")));
    }
    Ok(text(&layer.llm_provider)
        .map(provider_identity)
        .transpose()?
        .flatten())
}

/// The provider a layer runs on: its profile's, which a provider the layer
/// also names must match, else the provider it names. A profile the launch
/// did not capture runs on the provider named beside it.
fn layer_provider(
    layer: &ExecutionConfig,
    profile_provider: &impl Fn(&str) -> Option<String>,
) -> Result<Option<String>, String> {
    let named = text(&layer.llm_provider)
        .map(provider_identity)
        .transpose()?
        .flatten();
    let Some(profile) = text(&layer.llm_profile) else {
        return Ok(named);
    };
    let Some(runs_on) = profile_provider(profile) else {
        return named
            .map(Some)
            .ok_or_else(|| format!("LLM profile '{profile}' does not exist."));
    };
    Ok(match (named, provider_identity(&runs_on)?) {
        (Some(named), Some(runs_on)) if named != runs_on => {
            return Err(format!(
                "LLM profile '{profile}' runs on provider '{runs_on}', not '{named}'; select the profile or a provider, not both"
            ))
        }
        (named, runs_on) => runs_on.or(named),
    })
}

fn text(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}
