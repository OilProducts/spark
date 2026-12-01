//! The one place an agent node's harness, model and controls are resolved:
//! when a run launches (a start, a child flow's launch, a continuation), from
//! the unflattened layers that set them. The runtime executes every agent node
//! from the stored result and never resolves again.

use std::collections::BTreeMap;
use std::path::Path;

use attractor_core::{
    AgentSettings, ContextMap, ExecutionConfig, FlowDefaults, FlowDefinition, NodeKind, RunRecord,
};
use serde_json::Value;
use spark_agent_adapter::provider_identity;
use spark_common::agent_settings::{
    is_acp_harness_default_model, HarnessIdentity, ACP_HARNESS_DEFAULT_MODEL,
};
use spark_common::settings::ModelSettings;
use unified_llm_adapter::{
    LlmProfile, RUNTIME_LAUNCH_MODEL_KEY, RUNTIME_LAUNCH_PROFILE_KEY, RUNTIME_LAUNCH_PROVIDER_KEY,
    RUNTIME_LAUNCH_REASONING_EFFORT_KEY,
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
/// its provider. Selectors the adapter routes alike are one harness: aliases
/// (`claude_code`, `claude-code`, `google`, `gemini`), and a profile's ID in
/// any case, or as a provider. A layer that names both a profile and a
/// provider must name the profile or the provider it runs on. Every other
/// setting belongs to a harness: the one its layer selects, else the one the
/// layers below it select. Each setting comes from the highest-priority layer
/// that sets it and belongs to the resolved harness. `profiles` finds the
/// captured profile a selector names: its ID and the provider it runs on.
pub fn resolve_agent_settings(
    layers: &[&ExecutionConfig],
    profiles: impl Fn(&str) -> Option<(String, String)>,
) -> Result<AgentSettings, String> {
    let selections = layers
        .iter()
        .map(|layer| selection(layer, &profiles))
        .collect::<Result<Vec<_>, _>>()?;
    let owners = owners(&selections);
    let resolved = owners
        .first()
        .cloned()
        .unwrap_or_else(|| AgentSettings::default().provider);
    let (provider, llm_profile) = match selections.iter().flatten().next() {
        Some(selected) => (selected.provider.clone(), selected.profile.clone()),
        None => (AgentSettings::default().provider, None),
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
    let own_layers: Vec<&ExecutionConfig> = own().collect();
    let resolved_model = own_layers.iter().find_map(|l| text(&l.llm_model));
    // A tier belongs to the model its layer resolves to: a layer keeps a lower
    // layer's tier when both resolve to the same model (e.g. an untouched
    // Re-run forwarding the flow's model), drops it when switching models, and
    // overrides it when setting its own tier (including explicit "standard").
    let mut service_tier = None;
    for (index, layer) in own_layers.iter().enumerate() {
        let Some(tier) = text(&layer.service_tier) else {
            continue;
        };
        let layer_model = own_layers[index..].iter().find_map(|l| text(&l.llm_model));
        if layer_model == resolved_model {
            service_tier = Some(tier.to_string());
            break;
        }
    }
    // Native CLI harnesses take lowercase efforts; other providers' effort
    // IDs (ACP thought levels, compatible endpoints) are opaque and kept.
    let native = matches!(provider.as_str(), "codex" | "claude-code");
    Ok(AgentSettings {
        llm_profile,
        model: resolved_model.map(str::to_string),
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
        service_tier,
        session_config: own()
            .map(|l| &l.session_config)
            .find(|controls| !controls.is_empty())
            .cloned()
            .unwrap_or_default(),
        provider,
    })
}

/// What a layer selects: its harness, and the provider and profile that run it.
#[derive(Clone)]
struct Selection {
    harness: String,
    provider: String,
    profile: Option<String>,
}

/// Each layer's harness: its own, else the one the layers below it select.
fn owners(selections: &[Option<Selection>]) -> Vec<String> {
    let mut inherited = AgentSettings::default().provider;
    let mut owners = selections
        .iter()
        .rev()
        .map(|selection| {
            if let Some(selection) = selection {
                inherited = selection.harness.clone();
            }
            inherited.clone()
        })
        .collect::<Vec<_>>();
    owners.reverse();
    owners
}

/// The harness a layer selects: its profile, else its provider.
fn selection(
    layer: &ExecutionConfig,
    profiles: &impl Fn(&str) -> Option<(String, String)>,
) -> Result<Option<Selection>, String> {
    let named = text(&layer.llm_provider)
        .map(|provider| provider_selection(provider, profiles))
        .transpose()?
        .flatten();
    let Some(profile) = text(&layer.llm_profile) else {
        return Ok(named);
    };
    let selected = match profiles(profile) {
        Some((id, runs_on)) => profile_selection(id, &runs_on)?,
        // A profile the launch did not capture runs on the provider named
        // beside it; with none, the launch rejects it.
        None => Selection {
            harness: format!("profile:{profile}"),
            provider: named
                .as_ref()
                .map(|n| n.provider.clone())
                .unwrap_or_default(),
            profile: Some(profile.to_string()),
        },
    };
    match named {
        Some(named) if named.harness != selected.harness && named.provider != selected.provider => {
            Err(format!(
                "LLM profile '{profile}' runs on provider '{}', not '{}'; select the profile or a provider, not both",
                selected.provider, named.provider
            ))
        }
        _ => Ok(Some(selected)),
    }
}

/// A provider selector's harness: a CLI or ACP harness, else the captured
/// profile its normalized selector names, else the provider, as the adapter
/// routes it.
fn provider_selection(
    provider: &str,
    profiles: &impl Fn(&str) -> Option<(String, String)>,
) -> Result<Option<Selection>, String> {
    if let Some(harness) = HarnessIdentity::parse(provider)? {
        let selector = harness.selector();
        return Ok(Some(Selection {
            harness: selector.clone(),
            provider: selector,
            profile: None,
        }));
    }
    let Some(normalized) = provider_identity(provider)? else {
        return Ok(None);
    };
    if let Some((id, runs_on)) = profiles(&normalized) {
        return profile_selection(id, &runs_on).map(Some);
    }
    Ok(Some(Selection {
        harness: normalized.clone(),
        provider: normalized,
        profile: None,
    }))
}

fn profile_selection(id: String, runs_on: &str) -> Result<Selection, String> {
    Ok(Selection {
        harness: format!("profile:{id}"),
        provider: provider_identity(runs_on)?.unwrap_or_default(),
        profile: Some(id),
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
    let work_area = context
        .get("internal.run_workdir")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(Path::new);
    resolve_launch_in(flow, overrides, roles, context, work_area)
}

fn resolve_launch_in(
    flow: &FlowDefinition,
    overrides: &BTreeMap<String, ExecutionConfig>,
    roles: &BTreeMap<String, ExecutionConfig>,
    context: &ContextMap,
    work_area: Option<&Path>,
) -> Result<(AgentSettings, BTreeMap<String, AgentSettings>), String> {
    let launch = launch_layers(context);
    let defaults = defaults_layer(&flow.defaults);
    let group = context
        .get(MODEL_DEFAULTS_SNAPSHOT_KEY)
        .and_then(|snapshot| snapshot.get("group"))
        .map(|group| serde_json::from_value::<ModelSettings>(group.clone()))
        .transpose()
        .map_err(|error| format!("Invalid captured model settings: {error}"))?;
    let workspace = group.as_ref().map(workspace_layer).unwrap_or_default();
    let profiles = |selector: &str| captured_profile(context, selector);
    let mut below = launch;
    below.extend([defaults, workspace]);
    let selections = below
        .iter()
        .map(|layer| selection(layer, &profiles))
        .collect::<Result<Vec<_>, _>>()?;
    let chosen = below.len() - 1;
    // A launch's chosen effort (its request's, the flow's default) is
    // normalized as a stored setting is: known levels are lowercased for
    // every harness but ACP, and other effort IDs are opaque and kept.
    for (layer, owner) in below[..chosen].iter_mut().zip(owners(&selections)) {
        layer.reasoning_effort = layer
            .reasoning_effort
            .as_deref()
            .map(|effort| {
                spark_agent_adapter::config::validate_reasoning_effort(effort, Some(&owner))
            })
            .transpose()?;
    }
    let below = below.iter().collect::<Vec<_>>();
    let resolve = |layers: &[&ExecutionConfig]| {
        let settings = resolve_agent_settings(layers, profiles)?;
        match (&settings.llm_profile, settings.provider.is_empty()) {
            (Some(profile), true) => Err(format!("LLM profile '{profile}' does not exist.")),
            _ => Ok(settings),
        }
    };
    let none = ExecutionConfig::default();
    let node_layers = flow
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
            (id, layers)
        })
        .collect::<Vec<_>>();
    let mut run = resolve(&below)?;
    let mut nodes = node_layers
        .iter()
        .map(|(id, layers)| {
            resolve(layers)
                .map(|settings| ((*id).clone(), settings))
                .map_err(|error| format!("node '{id}': {error}"))
        })
        .collect::<Result<BTreeMap<_, _>, String>>()?;
    let captured = captured_llm_profiles(context)?;
    // The stored workspace or project settings must still be valid when a
    // resolution takes anything from them (its harness, model or a control),
    // and bind no launch that takes nothing. Probing an ACP harness is left to
    // check_models, for the settings that resolve to it.
    if let Some(group) = group {
        let mut inherited = false;
        for (settings, layers) in std::iter::once((&run, &below))
            .chain(node_layers.iter().map(|(id, layers)| (&nodes[*id], layers)))
        {
            let above = &layers[..layers.len() - 1];
            inherited |= *settings != resolve_agent_settings(above, profiles)?;
        }
        if inherited {
            spark_agent_adapter::config::validate_model_settings_with_profiles(&captured, &group)?;
        }
    }
    check_models(&mut run, &mut nodes, context, &captured, work_area)?;
    check_sessions(flow, &nodes)?;
    Ok((run, nodes))
}

#[derive(Clone)]
enum AcpModelDiscovery {
    OffersChoice,
    Revealed(String),
    Opaque,
}

/// Refuses the launch when any agent node or the run-wide settings resolve to
/// a harness that offers a choice of model with no resolvable model (or with
/// the opaque harness-default marker), to a captured LLM profile with a model
/// it does not list, or when probing an uncached ACP harness fails. For an ACP
/// harness that offers no model choice, stores either the model it revealed at
/// discovery or the explicit harness-default marker.
fn check_models(
    run: &mut AgentSettings,
    nodes: &mut BTreeMap<String, AgentSettings>,
    context: &ContextMap,
    profiles: &BTreeMap<String, LlmProfile>,
    work_area: Option<&Path>,
) -> Result<(), String> {
    let mut acp_cache: BTreeMap<String, Result<AcpModelDiscovery, String>> = BTreeMap::new();
    let mut probe_errors: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut unsupported: Vec<String> = Vec::new();
    let mut no_selection = false;
    let mut no_harness = false;

    let mut check = |label: String, settings: &mut AgentSettings| {
        if settings.provider.is_empty() && settings.llm_profile.is_none() {
            if *settings == AgentSettings::default() {
                no_selection = true;
            } else {
                no_harness = true;
            }
            return;
        }
        let is_marker = settings
            .model
            .as_deref()
            .is_some_and(is_acp_harness_default_model);
        if let (Some(profile), Some(model)) = (
            settings.llm_profile.as_deref(),
            settings.model.as_deref().filter(|_| !is_marker),
        ) {
            // A profile the launch did not capture runs on the provider named
            // beside it, which lists no models here.
            if let Some(captured) = profiles.get(profile) {
                if let Err(error) =
                    spark_agent_adapter::config::validate_profile_model(captured, Some(model))
                {
                    unsupported.push(format!(
                        "{label} (profile '{profile}', model '{model}'): {error}"
                    ));
                }
            }
            return;
        }
        if settings.model.is_some() && !is_marker {
            return;
        }
        if let Some(profile) = settings.llm_profile.as_deref() {
            if !is_marker && captured_profile_default_model(context, profile).is_some() {
                return;
            }
            missing.push(format!("{label} (profile '{profile}')"));
            return;
        }
        if let Ok(Some(HarnessIdentity::Acp(harness_id))) =
            HarnessIdentity::parse(&settings.provider)
        {
            let discovery = match acp_cache.entry(harness_id.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.get().clone(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let probed = probe_acp_model(context, work_area, &harness_id);
                    if let Err(ref error) = probed {
                        probe_errors.push(error.clone());
                    }
                    entry.insert(probed).clone()
                }
            };
            match discovery {
                Ok(AcpModelDiscovery::OffersChoice) => {
                    missing.push(format!("{label} ({})", settings.provider));
                }
                Ok(AcpModelDiscovery::Revealed(model)) => {
                    settings.model = Some(model);
                }
                Ok(AcpModelDiscovery::Opaque) => {
                    settings.model = Some(ACP_HARNESS_DEFAULT_MODEL.to_string());
                }
                Err(_) => {}
            }
            return;
        }
        missing.push(format!("{label} ({})", settings.provider));
    };

    check("run settings".to_string(), run);
    for (id, settings) in nodes.iter_mut() {
        check(format!("node '{id}'"), settings);
    }

    let mut errors = probe_errors;
    if no_harness {
        errors.push(spark_common::settings::NO_HARNESS_SELECTED_ERROR.to_string());
    } else if no_selection {
        errors.push(spark_common::settings::NO_MODEL_SELECTED_ERROR.to_string());
    }
    if !missing.is_empty() {
        errors.push(format!(
            "No model resolved for {}: select a model for each harness that offers a choice.",
            missing.join(", ")
        ));
    }
    errors.extend(unsupported);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

/// What registered ACP harness `harness_id` reports about its model, reusing
/// the shared discovery cache and probing on a cache miss.
fn probe_acp_model(
    context: &ContextMap,
    work_area: Option<&Path>,
    harness_id: &str,
) -> Result<AcpModelDiscovery, String> {
    let (harness, inheritance) = resolve_acp_harness(context, harness_id)?;
    let cwd = spark_agent_adapter::config::existing_work_area(
        work_area,
        context
            .get("internal.run_workdir")
            .and_then(Value::as_str)
            .map(Path::new),
    );
    let discovery =
        spark_agent_adapter::acp::discover_cached(harness_id, &harness, inheritance, &cwd);
    if discovery.setup_status != "ready" {
        return Err(spark_agent_adapter::acp::probe_error(
            harness_id, &discovery,
        ));
    }
    if discovery.offers_model_selection() {
        Ok(AcpModelDiscovery::OffersChoice)
    } else if let Some(model) = discovery.revealed_model() {
        Ok(AcpModelDiscovery::Revealed(model.to_string()))
    } else {
        Ok(AcpModelDiscovery::Opaque)
    }
}

fn resolve_acp_harness(
    context: &ContextMap,
    harness_id: &str,
) -> Result<
    (
        spark_common::agent_settings::AcpHarness,
        spark_common::agent_settings::EnvironmentInheritancePolicy,
    ),
    String,
> {
    let Some(config_dir) = context
        .get("internal.execution_configuration_snapshot")
        .and_then(|value| value.get("config_dir"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|dir| !dir.is_empty())
    else {
        return Err(format!(
            "Cannot resolve ACP harness 'acp:{harness_id}': the run's execution configuration has no config location."
        ));
    };
    let configuration = spark_storage::settings::read_execution_configuration(
        Path::new(config_dir),
        &spark_common::paths::ProcessEnvironment,
    )
    .map_err(|error| error.to_string())?;
    if let Some(misconfigured) = configuration.misconfigured_acp_harnesses.get(harness_id) {
        return Err(format!(
            "ACP harness 'acp:{harness_id}' is misconfigured: {}",
            misconfigured.error
        ));
    }
    if let Some(harness) = configuration.agents.acp_harnesses.get(harness_id) {
        return Ok((
            harness.clone(),
            configuration.agents.environment_inheritance,
        ));
    }
    Err(format!("ACP harness 'acp:{harness_id}' is not registered."))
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
    let work_area = [
        record.project_path.as_str(),
        record.working_directory.as_str(),
    ]
    .into_iter()
    .map(str::trim)
    .find(|path| !path.is_empty())
    .map(Path::new);
    let (run, nodes) = resolve_launch_in(flow, &overrides, &roles, context, work_area)?;
    record.model = run
        .model
        .clone()
        .or_else(|| {
            run.llm_profile
                .as_deref()
                .and_then(|id| captured_profile_default_model(context, id))
        })
        .unwrap_or_default();
    record.provider = run.provider.clone();
    record.llm_provider = run.provider.clone();
    record.llm_profile = run.llm_profile.clone();
    record.reasoning_effort = run.reasoning_effort.clone();
    record.thinking = run.thinking.clone();
    record.thinking_budget_tokens = run.thinking_budget_tokens;
    record.reasoning_mode = run.reasoning_mode.clone();
    record.reasoning_summary = run.reasoning_summary.clone();
    record.service_tier = run.service_tier.clone();
    record.run_settings = Some(run.clone());
    record.agent_settings = nodes;
    record.node_overrides = overrides;
    record.role_settings = roles;
    Ok(run)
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

/// The LLM profiles a launch captured, by ID.
fn captured_llm_profiles(context: &ContextMap) -> Result<BTreeMap<String, LlmProfile>, String> {
    context
        .get(LLM_PROFILES_SNAPSHOT_KEY)
        .map(|profiles| serde_json::from_value(profiles.clone()))
        .transpose()
        .map(Option::unwrap_or_default)
        .map_err(|error| format!("Invalid captured LLM profiles: {error}"))
}

/// The captured LLM profile `selector` names, matched as the adapter matches
/// it (trimmed, in any case): its ID and the provider it runs on.
fn captured_profile(context: &ContextMap, selector: &str) -> Option<(String, String)> {
    let (id, profile) = captured_profile_entry(context, selector)?;
    Some((id.clone(), profile.get("provider")?.as_str()?.to_string()))
}

/// The captured LLM profile `selector` names, by ID, matched as
/// [`captured_profile`] matches it.
fn captured_profile_entry<'a>(
    context: &'a ContextMap,
    selector: &str,
) -> Option<(&'a String, &'a Value)> {
    let selector = selector.trim();
    context
        .get(LLM_PROFILES_SNAPSHOT_KEY)?
        .as_object()?
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(selector))
}

fn captured_profile_default_model(context: &ContextMap, selector: &str) -> Option<String> {
    captured_profile_entry(context, selector)?
        .1
        .get("default_model")?
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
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
        service_tier: defaults.service_tier.clone(),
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
        service_tier: settings.service_tier.clone(),
        session_config: settings.session_config.clone(),
    }
}

fn text(value: &Option<String>) -> Option<&str> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}
