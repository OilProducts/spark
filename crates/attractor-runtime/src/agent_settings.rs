//! The one place an agent node's harness, model and controls are resolved:
//! when a run launches (a start, a child flow's launch, a continuation), from
//! the unflattened layers that set them. The runtime executes every agent node
//! from the stored result and never resolves again.

use std::collections::BTreeMap;
use std::path::Path;

use attractor_core::{
    AgentSettings, ContextMap, ExecutionConfig, FlowDefaults, FlowDefinition, NodeKind, RunRecord,
    RUNTIME_LAUNCH_MODEL_KEY, RUNTIME_LAUNCH_PROVIDER_KEY, RUNTIME_LAUNCH_REASONING_EFFORT_KEY,
};
use serde_json::Value;
use spark_agent_adapter::provider_identity;
use spark_common::agent_settings::{
    is_acp_harness_default_model, HarnessIdentity, ACP_HARNESS_DEFAULT_MODEL,
};
use spark_common::settings::ModelSettings;

/// The workspace model settings a launch captured.
pub const MODEL_DEFAULTS_SNAPSHOT_KEY: &str = "internal.model_defaults_snapshot";
/// The launch requests of the runs a continuation continues, highest
/// priority first, below its own (`_attractor.runtime.launch_*`).
const LAUNCH_INHERITED_KEY: &str = "_attractor.runtime.launch_inherited";
/// Launch-layer fields beyond provider/model/reasoning_effort (`reasoning_summary`,
/// `service_tier`, `session_config`).
const LAUNCH_EXTRAS_KEY: &str = "_attractor.runtime.launch_extras";

/// Resolves one agent's settings from `layers`, highest priority first.
///
/// The highest-priority layer that selects a harness (provider) owns the
/// selection wholesale: its harness, model and controls. Layers below it
/// contribute nothing, even when they name the same harness. Harness-less
/// layers above it apply their settings over it, each setting from the
/// highest-priority layer that sets it.
pub fn resolve_agent_settings(layers: &[&ExecutionConfig]) -> Result<AgentSettings, String> {
    // The owning layer and every (harness-less) layer above it; all layers
    // when none selects a harness. Layers below an owning layer contribute
    // nothing and are not validated.
    let mut owner = None;
    let mut provider = AgentSettings::default().provider;
    for (index, layer) in layers.iter().enumerate() {
        if let Some(selected) = selection(layer)? {
            owner = Some(index);
            provider = selected;
            break;
        }
    }
    let own = || {
        layers[..owner.map_or(layers.len(), |index| index + 1)]
            .iter()
            .copied()
    };
    let first_text =
        |field: fn(&ExecutionConfig) -> &Option<String>| own().find_map(|l| text(field(l)));
    // A tier is chosen with its model, and unset means Standard: a layer that
    // names a model takes no tier from the layers below it.
    let mut service_tier = None;
    for layer in own() {
        if let Some(tier) = text(&layer.service_tier) {
            service_tier = Some(tier.to_string());
            break;
        }
        if text(&layer.llm_model).is_some() {
            break;
        }
    }
    let reasoning_effort = first_text(|l| &l.reasoning_effort)
        .map(|effort| {
            spark_agent_adapter::config::validate_reasoning_effort(effort, Some(&provider))
        })
        .transpose()?;
    Ok(AgentSettings {
        model: first_text(|l| &l.llm_model).map(str::to_string),
        reasoning_effort,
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

/// The harness (provider selector) a layer selects, if any.
fn selection(layer: &ExecutionConfig) -> Result<Option<String>, String> {
    let Some(provider) = text(&layer.llm_provider) else {
        return Ok(None);
    };
    provider_identity(provider)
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
/// the flow's defaults, then the workspace settings. `context`
/// carries the launch request (`_attractor.runtime.launch_*`, over the
/// requests of the runs a continuation continues) and the captured workspace
/// settings. A child flow launches under its parent's.
pub fn resolve_launch(
    flow: &FlowDefinition,
    overrides: &BTreeMap<String, ExecutionConfig>,
    roles: &BTreeMap<String, ExecutionConfig>,
    context: &ContextMap,
) -> Result<(AgentSettings, BTreeMap<String, AgentSettings>), String> {
    resolve_launch_with_map_item_execution(flow, overrides, roles, None, context)
}

/// Like [`resolve_launch`], with an optional `type: map` item flat execution
/// layer resolved above `role` and below `node.execution` and `node_overrides`.
pub fn resolve_launch_with_map_item_execution(
    flow: &FlowDefinition,
    overrides: &BTreeMap<String, ExecutionConfig>,
    roles: &BTreeMap<String, ExecutionConfig>,
    map_item_execution: Option<&ExecutionConfig>,
    context: &ContextMap,
) -> Result<(AgentSettings, BTreeMap<String, AgentSettings>), String> {
    let work_area = context
        .get("internal.run_workdir")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(Path::new);
    resolve_launch_in(
        flow,
        overrides,
        roles,
        map_item_execution,
        context,
        work_area,
    )
}

fn resolve_launch_in(
    flow: &FlowDefinition,
    overrides: &BTreeMap<String, ExecutionConfig>,
    roles: &BTreeMap<String, ExecutionConfig>,
    map_item_execution: Option<&ExecutionConfig>,
    context: &ContextMap,
    work_area: Option<&Path>,
) -> Result<(AgentSettings, BTreeMap<String, AgentSettings>), String> {
    let map_item = map_item_execution.filter(|layer| **layer != ExecutionConfig::default());
    let map_item_selected = map_item.map(selection).transpose()?.flatten();
    let group = context
        .get(MODEL_DEFAULTS_SNAPSHOT_KEY)
        .and_then(|snapshot| snapshot.get("group"))
        .map(|group| serde_json::from_value::<ModelSettings>(group.clone()))
        .transpose()
        .map_err(|error| format!("Invalid captured model settings: {error}"))?;
    let mut below = Vec::new();
    let mut below_uses_workspace = false;
    if map_item_selected.is_none() {
        let launch = launch_layers(context);
        let defaults = defaults_layer(&flow.defaults);
        let workspace = group.as_ref().map(workspace_layer).unwrap_or_default();
        below = launch;
        below.extend([defaults, workspace]);
        let chosen = below.len() - 1;
        // Stop at the first run-wide layer that selects a harness: layers below it
        // (including an invalid or removed workspace default) are unreachable by
        // the run and every node, so they are neither resolved nor validated.
        let mut selections = Vec::with_capacity(below.len());
        let mut below_owner = None;
        for (index, layer) in below.iter().enumerate() {
            let selected = selection(layer)?;
            let is_owner = selected.is_some();
            selections.push(selected);
            if is_owner {
                below_owner = Some(index);
                break;
            }
        }
        let active_below = below_owner.map_or(below.len(), |index| index + 1);
        below_uses_workspace = below_owner.is_none() || below_owner == Some(chosen);
        // A launch's chosen effort (its request's, the flow's default) is
        // normalized as a stored setting is, for the harness it applies to (its
        // layer's, else the one below): known levels are lowercased for every
        // harness but ACP, and other effort IDs are opaque and kept.
        let mut harness = AgentSettings::default().provider;
        for (index, (layer, selection)) in below[..active_below]
            .iter_mut()
            .zip(&selections)
            .enumerate()
            .rev()
        {
            if let Some(selection) = selection {
                harness = selection.clone();
            }
            if index == chosen {
                continue;
            }
            layer.reasoning_effort = layer
                .reasoning_effort
                .as_deref()
                .map(|effort| {
                    spark_agent_adapter::config::validate_reasoning_effort(effort, Some(&harness))
                })
                .transpose()?;
        }
        below.truncate(active_below);
    }
    let below = below.iter().collect::<Vec<_>>();
    let none = ExecutionConfig::default();
    let run_layers = map_item
        .into_iter()
        .chain(below.iter().copied())
        .collect::<Vec<_>>();
    let node_layers = flow
        .nodes
        .iter()
        .filter(|(_, node)| node.kind == NodeKind::AgentTask)
        .map(|(id, node)| {
            let layers = [
                overrides.get(id).unwrap_or(&none),
                node.execution.as_ref().unwrap_or(&none),
                map_item.unwrap_or(&none),
                roles.get(id).unwrap_or(&none),
            ]
            .into_iter()
            .chain(below.iter().copied())
            .collect::<Vec<_>>();
            (id, layers)
        })
        .collect::<Vec<_>>();
    let mut run = resolve_agent_settings(&run_layers)?;
    let mut nodes = node_layers
        .iter()
        .map(|(id, layers)| {
            resolve_agent_settings(layers)
                .map(|settings| ((*id).clone(), settings))
                .map_err(|error| format!("node '{id}': {error}"))
        })
        .collect::<Result<BTreeMap<_, _>, String>>()?;
    // The stored workspace settings must still be valid when a resolution
    // takes from them, and bind no launch that takes nothing. Every resolution
    // runs over the run-wide layers, so one takes from them exactly when no
    // run-wide layer above them selects a harness. Probing an ACP harness is
    // left to check_models, for the settings that resolve to it.
    if let Some(group) = group.filter(|_| below_uses_workspace) {
        spark_agent_adapter::config::validate_model_settings_fields(&group)?;
    }
    check_models(&mut run, &mut nodes, context, work_area)?;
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
/// the opaque harness-default marker), or when probing an uncached ACP harness
/// fails. For an ACP harness that offers no model choice, stores either the
/// model it revealed at discovery or the explicit harness-default marker.
fn check_models(
    run: &mut AgentSettings,
    nodes: &mut BTreeMap<String, AgentSettings>,
    context: &ContextMap,
    work_area: Option<&Path>,
) -> Result<(), String> {
    let mut acp_cache: BTreeMap<String, Result<AcpModelDiscovery, String>> = BTreeMap::new();
    let mut probe_errors: Vec<String> = Vec::new();
    let mut missing: Vec<String> = Vec::new();
    let mut no_selection = false;
    let mut no_harness = false;

    let mut check = |label: String, settings: &mut AgentSettings| {
        if settings.provider.is_empty() {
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
        if settings.model.is_some() && !is_marker {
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
/// resolve to the same provider and model.
fn check_sessions(
    flow: &FlowDefinition,
    nodes: &BTreeMap<String, AgentSettings>,
) -> Result<(), String> {
    for (session, members) in flow.sessions() {
        let members = members
            .iter()
            .filter_map(|id| nodes.get(id).map(|settings| (id, settings)))
            .collect::<Vec<_>>();
        let key = |s: &AgentSettings| (s.provider.clone(), s.model.clone());
        if members.iter().all(|(_, s)| key(s) == key(members[0].1)) {
            continue;
        }
        let listed = members
            .iter()
            .map(|(id, s)| {
                format!(
                    "{id}={}/{}",
                    s.provider,
                    s.model.as_deref().unwrap_or("default")
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "session '{session}' members must use the same provider and model: {listed}; set the same values on every member through node_overrides"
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
    launch_record_with_map_item_execution(record, flow, overrides, roles, None, context)
}

/// Like [`launch_record`], with an optional `type: map` item flat execution
/// layer resolved above `role` and below `node.execution` and `node_overrides`.
pub fn launch_record_with_map_item_execution(
    record: &mut RunRecord,
    flow: &FlowDefinition,
    overrides: BTreeMap<String, ExecutionConfig>,
    roles: BTreeMap<String, ExecutionConfig>,
    map_item_execution: Option<&ExecutionConfig>,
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
    let (run, nodes) = resolve_launch_in(
        flow,
        &overrides,
        &roles,
        map_item_execution,
        context,
        work_area,
    )?;
    record.model = run.model.clone().unwrap_or_default();
    record.provider = run.provider.clone();
    record.llm_provider = run.provider.clone();
    record.reasoning_effort = run.reasoning_effort.clone();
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
    let extras = context
        .get(LAUNCH_EXTRAS_KEY)
        .and_then(|value| serde_json::from_value::<ExecutionConfig>(value.clone()).ok())
        .unwrap_or_default();
    let own = ExecutionConfig {
        llm_provider: value(RUNTIME_LAUNCH_PROVIDER_KEY),
        llm_model: value(RUNTIME_LAUNCH_MODEL_KEY),
        reasoning_effort: value(RUNTIME_LAUNCH_REASONING_EFFORT_KEY),
        reasoning_summary: extras.reasoning_summary,
        service_tier: extras.service_tier,
        session_config: extras.session_config,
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
        (RUNTIME_LAUNCH_MODEL_KEY, &layer.llm_model),
        (RUNTIME_LAUNCH_REASONING_EFFORT_KEY, &layer.reasoning_effort),
    ] {
        match text(value) {
            Some(value) => context.insert(key.to_string(), Value::String(value.to_string())),
            None => context.remove(key),
        };
    }
    let extras = ExecutionConfig {
        reasoning_summary: text(&layer.reasoning_summary).map(str::to_string),
        service_tier: text(&layer.service_tier).map(str::to_string),
        session_config: layer.session_config.clone(),
        ..ExecutionConfig::default()
    };
    if extras == ExecutionConfig::default() {
        context.remove(LAUNCH_EXTRAS_KEY);
    } else {
        context.insert(
            LAUNCH_EXTRAS_KEY.to_string(),
            serde_json::to_value(&extras).expect("launch extras serialize"),
        );
    }
}

fn defaults_layer(defaults: &FlowDefaults) -> ExecutionConfig {
    ExecutionConfig {
        llm_provider: defaults.llm_provider.clone(),
        llm_model: defaults.llm_model.clone(),
        reasoning_effort: defaults.reasoning_effort.clone(),
        reasoning_summary: defaults.reasoning_summary.clone(),
        service_tier: defaults.service_tier.clone(),
        session_config: defaults.session_config.clone(),
    }
}

fn workspace_layer(settings: &ModelSettings) -> ExecutionConfig {
    ExecutionConfig {
        llm_provider: settings.provider.clone(),
        llm_model: settings.model.clone(),
        reasoning_effort: settings.reasoning_effort.clone(),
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
