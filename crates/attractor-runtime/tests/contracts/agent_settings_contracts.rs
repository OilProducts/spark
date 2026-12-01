//! An agent node's settings resolve from the layers of its own harness only.

use std::collections::BTreeMap;

use attractor_core::ExecutionConfig;
use attractor_runtime::agent_settings::resolve_agent_settings;

fn layer(provider: Option<&str>, profile: Option<&str>, model: Option<&str>) -> ExecutionConfig {
    ExecutionConfig {
        llm_provider: provider.map(str::to_string),
        llm_profile: profile.map(str::to_string),
        llm_model: model.map(str::to_string),
        ..ExecutionConfig::default()
    }
}

fn resolve(layers: &[ExecutionConfig]) -> (String, Option<String>) {
    let layers = layers.iter().collect::<Vec<_>>();
    let settings = resolve_agent_settings(&layers, |selector| {
        selector
            .trim()
            .eq_ignore_ascii_case("local")
            .then(|| ("local".to_string(), "openai_compatible".to_string()))
    })
    .unwrap();
    (settings.provider, settings.model)
}

fn expect(provider: &str, model: Option<&str>) -> (String, Option<String>) {
    (provider.to_string(), model.map(str::to_string))
}

#[test]
fn a_setting_applies_only_from_a_layer_of_the_resolved_harness() {
    // Nothing selected: no harness or model.
    assert_eq!(resolve(&[]), expect("", None));
    // A model-only layer belongs to the harness below it.
    assert_eq!(
        resolve(&[
            layer(None, None, Some("m")),
            layer(Some("claude_code"), None, None)
        ]),
        expect("claude-code", Some("m"))
    );
    // A switch drops the lower harness's model; a return takes it back.
    let low = layer(Some("codex"), None, Some("gpt"));
    assert_eq!(
        resolve(&[layer(Some("claude-code"), None, None), low.clone()]),
        expect("claude-code", None)
    );
    assert_eq!(
        resolve(&[
            layer(Some("codex"), None, None),
            layer(Some("claude-code"), None, Some("claude")),
            low.clone()
        ]),
        expect("codex", Some("gpt"))
    );
    // A blank selection selects nothing; aliases are one harness.
    assert_eq!(
        resolve(&[layer(Some("  "), None, None), low.clone()]),
        expect("codex", Some("gpt"))
    );
    assert_eq!(
        resolve(&[
            layer(Some("claude_code"), None, None),
            layer(Some("claude-code"), None, Some("claude"))
        ]),
        expect("claude-code", Some("claude"))
    );
    // A profile is its own harness and runs on its provider.
    assert_eq!(
        resolve(&[layer(None, Some("local"), None), low]),
        expect("openai_compatible", None)
    );
    // A profile's ID in any case, or as a provider, is that profile.
    assert_eq!(
        resolve(&[
            layer(None, Some("LOCAL"), None),
            layer(Some("local"), None, Some("local-model"))
        ]),
        expect("openai_compatible", Some("local-model"))
    );
    // A provider alias whose normalized ID names a profile resolves to that
    // profile and inherits the profile layer's model.
    let alias_profile = resolve_agent_settings(
        &[
            &layer(Some("google"), None, None),
            &layer(None, Some("gemini"), Some("profile-model")),
        ],
        |selector| {
            selector
                .trim()
                .eq_ignore_ascii_case("gemini")
                .then(|| ("gemini".to_string(), "openai_compatible".to_string()))
        },
    )
    .unwrap();
    assert_eq!(alias_profile.provider, "openai_compatible");
    assert_eq!(alias_profile.llm_profile.as_deref(), Some("gemini"));
    assert_eq!(alias_profile.model.as_deref(), Some("profile-model"));
    // A layer naming a profile and another provider is rejected.
    assert!(
        resolve_agent_settings(&[&layer(Some("codex"), Some("local"), None)], |_| Some((
            "local".to_string(),
            "openai_compatible".to_string()
        )))
        .is_err()
    );
}

#[test]
fn controls_follow_the_harness_and_budget_follows_budget_thinking() {
    let acp = ExecutionConfig {
        llm_provider: Some("acp:fake".into()),
        reasoning_effort: Some("Deep".into()),
        session_config: BTreeMap::from([("Mode".into(), "Auto".into())]),
        ..ExecutionConfig::default()
    };
    let codex = ExecutionConfig {
        llm_provider: Some("codex".into()),
        reasoning_effort: Some("HIGH".into()),
        thinking: Some("budget".into()),
        thinking_budget_tokens: Some(1000),
        ..ExecutionConfig::default()
    };
    let none = |_: &str| None;
    let on_acp =
        resolve_agent_settings(&[&layer(Some("acp:fake"), None, None), &acp, &codex], none)
            .unwrap();
    assert_eq!(on_acp.reasoning_effort.as_deref(), Some("Deep"));
    assert_eq!(on_acp.session_config, acp.session_config);
    assert_eq!(on_acp.thinking, None);
    let on_codex = resolve_agent_settings(&[&codex, &acp], none).unwrap();
    assert_eq!(on_codex.reasoning_effort.as_deref(), Some("high"));
    assert!(on_codex.session_config.is_empty());
    assert_eq!(on_codex.thinking_budget_tokens, Some(1000));
    // Only native CLI harnesses normalize effort; a compatible endpoint's IDs are opaque.
    let compatible = ExecutionConfig {
        llm_provider: Some("openai_compatible".into()),
        reasoning_effort: Some("FutureEffort".into()),
        ..ExecutionConfig::default()
    };
    let on_compatible = resolve_agent_settings(&[&compatible], none).unwrap();
    assert_eq!(
        on_compatible.reasoning_effort.as_deref(),
        Some("FutureEffort")
    );
    let adaptive = ExecutionConfig {
        thinking: Some("adaptive".into()),
        ..ExecutionConfig::default()
    };
    let on_adaptive = resolve_agent_settings(&[&adaptive, &codex], none).unwrap();
    assert_eq!(on_adaptive.thinking.as_deref(), Some("adaptive"));
    assert_eq!(on_adaptive.thinking_budget_tokens, None);
    // A profile the launch did not capture runs on no known provider (a
    // launch rejects it).
    let gone = resolve_agent_settings(&[&layer(None, Some("gone"), None)], none).unwrap();
    assert_eq!(
        (gone.provider.as_str(), gone.llm_profile.as_deref()),
        ("", Some("gone"))
    );
}

#[test]
fn a_service_tier_stays_with_the_model_it_was_chosen_for() {
    let tier = |layers: &[&ExecutionConfig]| {
        resolve_agent_settings(layers, |_: &str| None)
            .unwrap()
            .service_tier
    };
    let fast = ExecutionConfig {
        service_tier: Some("fast".into()),
        ..layer(Some("codex"), None, Some("gpt-5.5"))
    };
    let effort_only = ExecutionConfig {
        reasoning_effort: Some("high".into()),
        ..ExecutionConfig::default()
    };
    // A layer that selects nothing, or only restates the harness, keeps the
    // model below and so its tier; another harness takes none.
    assert_eq!(tier(&[&effort_only, &fast]).as_deref(), Some("fast"));
    assert_eq!(
        tier(&[&layer(Some("codex"), None, None), &fast]).as_deref(),
        Some("fast")
    );
    assert_eq!(
        tier(&[&layer(Some("claude-code"), None, None), &fast]),
        None
    );
    // Another model of the same harness drops the tier below; restating the
    // same model keeps it, and explicit "standard" overrides it.
    assert_eq!(tier(&[&layer(None, None, Some("gpt-5.4")), &fast]), None);
    assert_eq!(
        tier(&[&layer(Some("codex"), None, Some("gpt-5.5")), &fast]).as_deref(),
        Some("fast")
    );
    let explicit_standard = ExecutionConfig {
        service_tier: Some("standard".into()),
        ..layer(Some("codex"), None, Some("gpt-5.5"))
    };
    assert_eq!(
        tier(&[&explicit_standard, &fast]).as_deref(),
        Some("standard")
    );
    // A layer's own tier still applies to the model below it.
    let flex = ExecutionConfig {
        service_tier: Some("flex".into()),
        ..ExecutionConfig::default()
    };
    assert_eq!(tier(&[&flex, &fast]).as_deref(), Some("flex"));
}

#[test]
fn a_launch_restating_the_flow_harness_keeps_the_flow_tier_and_a_model_override_drops_it() {
    use attractor_core::{ContextMap, FlowDefinition};
    use attractor_runtime::agent_settings::resolve_launch;
    use serde_json::json;
    use unified_llm_adapter::{RUNTIME_LAUNCH_MODEL_KEY, RUNTIME_LAUNCH_PROVIDER_KEY};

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
    let launch = |model: Option<&str>| {
        // The Run button forwards the flow's provider with any typed model;
        // Re-run forwards the prior run's resolved model even when untouched.
        let mut context = ContextMap::new();
        context.insert(RUNTIME_LAUNCH_PROVIDER_KEY.into(), json!("codex"));
        if let Some(model) = model {
            context.insert(RUNTIME_LAUNCH_MODEL_KEY.into(), json!(model));
        }
        let (run, nodes) =
            resolve_launch(&flow, &BTreeMap::new(), &BTreeMap::new(), &context).unwrap();
        (run.service_tier, nodes["task"].service_tier.clone())
    };
    assert_eq!(launch(None), (Some("fast".into()), Some("fast".into())));
    assert_eq!(
        launch(Some("gpt-5.5")),
        (Some("fast".into()), Some("fast".into()))
    );
    assert_eq!(launch(Some("gpt-5.4")), (None, None));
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
