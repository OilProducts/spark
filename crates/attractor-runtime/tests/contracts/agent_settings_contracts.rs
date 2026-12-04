//! The highest-priority layer that selects an agent node's harness owns its
//! settings wholesale; harness-less layers above it tweak them.

use std::collections::BTreeMap;

use attractor_core::ExecutionConfig;
use attractor_runtime::agent_settings::resolve_agent_settings;

fn layer(provider: Option<&str>, model: Option<&str>) -> ExecutionConfig {
    ExecutionConfig {
        llm_provider: provider.map(str::to_string),
        llm_model: model.map(str::to_string),
        ..ExecutionConfig::default()
    }
}

fn resolve(layers: &[ExecutionConfig]) -> (String, Option<String>) {
    let layers = layers.iter().collect::<Vec<_>>();
    let settings = resolve_agent_settings(&layers).unwrap();
    (settings.provider, settings.model)
}

fn expect(provider: &str, model: Option<&str>) -> (String, Option<String>) {
    (provider.to_string(), model.map(str::to_string))
}

#[test]
fn the_layer_that_selects_the_harness_owns_the_selection() {
    // Nothing selected: no harness or model.
    assert_eq!(resolve(&[]), expect("", None));
    // A model-only layer tweaks the harness below it.
    assert_eq!(
        resolve(&[layer(None, Some("m")), layer(Some("claude_code"), None)]),
        expect("claude-code", Some("m"))
    );
    // A switch drops the lower harness's model, and so does naming the same
    // harness again: the lower layer contributes nothing.
    let low = layer(Some("codex"), Some("gpt"));
    assert_eq!(
        resolve(&[layer(Some("claude-code"), None), low.clone()]),
        expect("claude-code", None)
    );
    assert_eq!(
        resolve(&[layer(Some("codex"), None), low.clone()]),
        expect("codex", None)
    );
    assert_eq!(
        resolve(&[
            layer(Some("codex"), None),
            layer(Some("claude-code"), Some("claude")),
            low.clone()
        ]),
        expect("codex", None)
    );
    // A blank selection selects nothing; aliases name one harness.
    assert_eq!(
        resolve(&[layer(Some("  "), None), low]),
        expect("codex", Some("gpt"))
    );
    assert_eq!(
        resolve(&[
            layer(Some("claude_code"), Some("claude")),
            layer(Some("codex"), Some("gpt"))
        ]),
        expect("claude-code", Some("claude"))
    );
}

#[test]
fn controls_follow_the_owning_layer() {
    let acp = ExecutionConfig {
        llm_provider: Some("acp:fake".into()),
        reasoning_effort: Some("Deep".into()),
        session_config: BTreeMap::from([("Mode".into(), "Auto".into())]),
        ..ExecutionConfig::default()
    };
    let codex = ExecutionConfig {
        llm_provider: Some("codex".into()),
        reasoning_effort: Some("HIGH".into()),
        reasoning_summary: Some("detailed".into()),
        service_tier: Some("fast".into()),
        ..layer(Some("codex"), Some("gpt"))
    };
    let on_acp = resolve_agent_settings(&[&acp, &codex]).unwrap();
    assert_eq!(on_acp.reasoning_effort.as_deref(), Some("Deep"));
    assert_eq!(on_acp.session_config, acp.session_config);
    assert_eq!(on_acp.reasoning_summary, None);
    // A layer naming the same harness again owns it: none of the lower
    // layer's model, controls or tier reach it.
    let again = resolve_agent_settings(&[&layer(Some("acp:fake"), None), &acp]).unwrap();
    assert_eq!(again.reasoning_effort, None);
    assert!(again.session_config.is_empty());
    let codex_again = resolve_agent_settings(&[&layer(Some("codex"), None), &codex]).unwrap();
    assert_eq!(
        (
            codex_again.model,
            codex_again.reasoning_effort,
            codex_again.reasoning_summary,
            codex_again.service_tier
        ),
        (None, None, None, None)
    );
    let on_codex = resolve_agent_settings(&[&codex, &acp]).unwrap();
    assert_eq!(on_codex.reasoning_effort.as_deref(), Some("high"));
    assert!(on_codex.session_config.is_empty());
    assert_eq!(on_codex.reasoning_summary.as_deref(), Some("detailed"));
    // Harness-less layers above the owner tweak its model and controls.
    let tweak = ExecutionConfig {
        reasoning_effort: Some("LOW".into()),
        ..layer(None, Some("gpt-mini"))
    };
    let tweaked = resolve_agent_settings(&[&tweak, &codex]).unwrap();
    assert_eq!(
        (
            tweaked.provider.as_str(),
            tweaked.model.as_deref(),
            tweaked.reasoning_effort.as_deref(),
            tweaked.reasoning_summary.as_deref()
        ),
        ("codex", Some("gpt-mini"), Some("low"), Some("detailed"))
    );
    // Only native CLI harnesses normalize effort; an ACP harness's IDs are opaque.
    let acp = ExecutionConfig {
        llm_provider: Some("acp:custom".into()),
        reasoning_effort: Some("FutureEffort".into()),
        ..ExecutionConfig::default()
    };
    let on_acp = resolve_agent_settings(&[&acp]).unwrap();
    assert_eq!(on_acp.reasoning_effort.as_deref(), Some("FutureEffort"));
    // Direct-API providers are rejected.
    let direct = ExecutionConfig {
        llm_provider: Some("openai_compatible".into()),
        ..ExecutionConfig::default()
    };
    assert!(resolve_agent_settings(&[&direct]).is_err());
    let concise = ExecutionConfig {
        reasoning_summary: Some("concise".into()),
        ..ExecutionConfig::default()
    };
    let on_concise = resolve_agent_settings(&[&concise, &codex]).unwrap();
    assert_eq!(on_concise.reasoning_summary.as_deref(), Some("concise"));
}

#[test]
fn a_service_tier_stays_with_the_model_it_was_chosen_for() {
    let tier = |layers: &[&ExecutionConfig]| resolve_agent_settings(layers).unwrap().service_tier;
    let fast = ExecutionConfig {
        service_tier: Some("fast".into()),
        ..layer(Some("codex"), Some("gpt-5.5"))
    };
    let effort_only = ExecutionConfig {
        reasoning_effort: Some("high".into()),
        ..ExecutionConfig::default()
    };
    // A harness-less layer naming no model keeps the model below and so its
    // tier; a layer selecting a harness, even the same one, takes none.
    assert_eq!(tier(&[&effort_only, &fast]).as_deref(), Some("fast"));
    assert_eq!(tier(&[&layer(Some("codex"), None), &fast]), None);
    assert_eq!(tier(&[&layer(Some("claude-code"), None), &fast]), None);
    // A harness-less layer naming a model (even the same one) takes no tier
    // from below; unset means Standard.
    assert_eq!(tier(&[&layer(None, Some("gpt-5.4")), &fast]), None);
    assert_eq!(tier(&[&layer(None, Some("gpt-5.5")), &fast]), None);
    // A harness-less layer's own tier applies to the model below it, and to
    // a model named by a harness-less layer below it.
    let flex = ExecutionConfig {
        service_tier: Some("flex".into()),
        ..ExecutionConfig::default()
    };
    assert_eq!(tier(&[&flex, &fast]).as_deref(), Some("flex"));
    assert_eq!(
        tier(&[&flex, &layer(None, Some("gpt-5.4")), &fast]).as_deref(),
        Some("flex")
    );
}

#[test]
fn flow_defaults_resolve_below_a_harness_less_launch_and_a_model_override_drops_their_tier() {
    use attractor_core::{ContextMap, FlowDefinition};
    use attractor_core::{RUNTIME_LAUNCH_MODEL_KEY, RUNTIME_LAUNCH_PROVIDER_KEY};
    use attractor_runtime::agent_settings::resolve_launch;
    use serde_json::json;

    let flow: FlowDefinition = serde_json::from_value(json!({
        "schema_version": "2",
        "id": "fast_flow",
        "defaults": {"llm_provider": "codex", "llm_model": "gpt-5.5", "service_tier": "fast"},
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {"next": {"to": "task", "description": "Start."}}
            },
            "task": {
                "kind": "agent_task",
                "config": {"kind": "agent_task", "prompt": "Work."},
                "contracts": {"response": "decision_envelope"},
                "routes": {"done": {"to": "done", "description": "Done."}}
            },
            "done": {
                "kind": "exit",
                "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
            }
        }
    }))
    .unwrap();
    let launch = |provider: Option<&str>, model: Option<&str>| {
        let mut context = ContextMap::new();
        if let Some(provider) = provider {
            context.insert(RUNTIME_LAUNCH_PROVIDER_KEY.into(), json!(provider));
        }
        if let Some(model) = model {
            context.insert(RUNTIME_LAUNCH_MODEL_KEY.into(), json!(model));
        }
        let (run, nodes) =
            resolve_launch(&flow, &BTreeMap::new(), &BTreeMap::new(), &context).unwrap();
        (
            run.model.clone(),
            run.service_tier,
            nodes["task"].service_tier.clone(),
        )
    };
    // The Run button sends only a typed model override.
    let flow_model = Some("gpt-5.5".to_string());
    assert_eq!(
        launch(None, None),
        (flow_model, Some("fast".into()), Some("fast".into()))
    );
    assert_eq!(
        launch(None, Some("gpt-5.5")),
        (Some("gpt-5.5".into()), None, None)
    );
    assert_eq!(
        launch(None, Some("gpt-5.4")),
        (Some("gpt-5.4".into()), None, None)
    );
    // A launch naming the flow's harness owns it, taking none of its tier.
    assert_eq!(
        launch(Some("codex"), Some("gpt-5.5")),
        (Some("gpt-5.5".into()), None, None)
    );
}

#[test]
fn resolving_acp_harness_without_config_dir_returns_error_instead_of_using_redacted_snapshot() {
    use attractor_core::{ContextMap, FlowDefinition};
    use attractor_runtime::agent_settings::resolve_launch;
    use serde_json::json;

    let temp = tempfile::tempdir().unwrap();
    let probe_log = temp.path().join("redacted-probe.log");
    let flow: FlowDefinition = serde_json::from_value(json!({
        "schema_version": "2",
        "id": "acp_without_config_dir",
        "defaults": {"llm_provider": "codex", "llm_model": "gpt-5.4"},
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {"next": {"to": "task", "description": "Start."}}
            },
            "task": {
                "kind": "agent_task",
                "execution": {"llm_provider": "acp:redacted"},
                "config": {"kind": "agent_task", "prompt": "Work."},
                "contracts": {"response": "decision_envelope"},
                "routes": {"done": {"to": "done", "description": "Done."}}
            },
            "done": {
                "kind": "exit",
                "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
            }
        }
    }))
    .unwrap();

    let agents_snapshot = json!({
        "acp_harnesses": {
            "redacted": {
                "name": "Redacted ACP",
                "executable": env!("CARGO_BIN_EXE_attractor-runtime-fake-acp"),
                "env": {
                    "SPARK_FAKE_ACP": json!({"log": probe_log}).to_string(),
                    "API_TOKEN": spark_common::agent_settings::HIDDEN_ENV_VALUE
                }
            }
        }
    });

    for snapshot in [
        Some(json!({"agents": agents_snapshot})),
        Some(json!({"config_dir": "   ", "agents": agents_snapshot})),
        None,
    ] {
        spark_agent_adapter::acp::clear_discovery_cache();
        let mut context = ContextMap::new();
        if let Some(snapshot) = snapshot {
            context.insert("internal.execution_configuration_snapshot".into(), snapshot);
        }
        let error = resolve_launch(&flow, &BTreeMap::new(), &BTreeMap::new(), &context)
            .expect_err("snapshot without config_dir must fail instead of falling back to agents");
        assert!(
            error.contains("acp:redacted") && error.contains("no config location"),
            "expected missing config location error for acp:redacted, got: {error}"
        );
        assert!(
            !probe_log.exists(),
            "ACP harness must not be launched from redacted snapshot agents"
        );
    }
}
