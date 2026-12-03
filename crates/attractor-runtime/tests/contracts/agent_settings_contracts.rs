//! The highest-priority layer that selects an agent node's harness owns its
//! settings wholesale; harness-less layers above it tweak them.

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
fn the_layer_that_selects_the_harness_owns_the_selection() {
    // Nothing selected: no harness or model.
    assert_eq!(resolve(&[]), expect("", None));
    // A model-only layer tweaks the harness below it.
    assert_eq!(
        resolve(&[
            layer(None, None, Some("m")),
            layer(Some("claude_code"), None, None)
        ]),
        expect("claude-code", Some("m"))
    );
    // A switch drops the lower harness's model, and so does naming the same
    // harness again: the lower layer contributes nothing.
    let low = layer(Some("codex"), None, Some("gpt"));
    assert_eq!(
        resolve(&[layer(Some("claude-code"), None, None), low.clone()]),
        expect("claude-code", None)
    );
    assert_eq!(
        resolve(&[layer(Some("codex"), None, None), low.clone()]),
        expect("codex", None)
    );
    assert_eq!(
        resolve(&[
            layer(Some("codex"), None, None),
            layer(Some("claude-code"), None, Some("claude")),
            low.clone()
        ]),
        expect("codex", None)
    );
    // A blank selection selects nothing; aliases name one harness.
    assert_eq!(
        resolve(&[layer(Some("  "), None, None), low.clone()]),
        expect("codex", Some("gpt"))
    );
    assert_eq!(
        resolve(&[
            layer(Some("claude_code"), None, Some("claude")),
            layer(Some("codex"), None, Some("gpt"))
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
            layer(None, None, Some("local-model")),
            layer(None, Some("LOCAL"), None),
        ]),
        expect("openai_compatible", Some("local-model"))
    );
    // A provider alias whose normalized ID names a profile resolves to that
    // profile, and owns it: the profile layer below gives it no model.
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
    assert_eq!(alias_profile.model, None);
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
fn controls_follow_the_owning_layer_and_budget_follows_budget_thinking() {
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
        service_tier: Some("fast".into()),
        ..layer(Some("codex"), None, Some("gpt"))
    };
    let none = |_: &str| None;
    let on_acp = resolve_agent_settings(&[&acp, &codex], none).unwrap();
    assert_eq!(on_acp.reasoning_effort.as_deref(), Some("Deep"));
    assert_eq!(on_acp.session_config, acp.session_config);
    assert_eq!(on_acp.thinking, None);
    // A layer naming the same harness again owns it: none of the lower
    // layer's model, controls or tier reach it.
    let again =
        resolve_agent_settings(&[&layer(Some("acp:fake"), None, None), &acp], none).unwrap();
    assert_eq!(again.reasoning_effort, None);
    assert!(again.session_config.is_empty());
    let codex_again =
        resolve_agent_settings(&[&layer(Some("codex"), None, None), &codex], none).unwrap();
    assert_eq!(
        (
            codex_again.model,
            codex_again.reasoning_effort,
            codex_again.thinking,
            codex_again.thinking_budget_tokens,
            codex_again.service_tier
        ),
        (None, None, None, None, None)
    );
    // A budget alone on the owning layer sets no thinking mode, so it does
    // not apply, even over a lower layer of the same harness with budget
    // thinking.
    let budget_only = ExecutionConfig {
        thinking_budget_tokens: Some(2000),
        ..layer(Some("anthropic"), None, Some("claude"))
    };
    let budget_thinking = ExecutionConfig {
        thinking: Some("budget".into()),
        thinking_budget_tokens: Some(1000),
        ..layer(Some("anthropic"), None, Some("claude"))
    };
    let owned = resolve_agent_settings(&[&budget_only, &budget_thinking], none).unwrap();
    assert_eq!((owned.thinking, owned.thinking_budget_tokens), (None, None));
    // A harness-less budget above budget thinking applies.
    let tweak_budget = ExecutionConfig {
        thinking_budget_tokens: Some(2000),
        ..ExecutionConfig::default()
    };
    let tweaked_budget = resolve_agent_settings(&[&tweak_budget, &budget_thinking], none).unwrap();
    assert_eq!(tweaked_budget.thinking_budget_tokens, Some(2000));
    let on_codex = resolve_agent_settings(&[&codex, &acp], none).unwrap();
    assert_eq!(on_codex.reasoning_effort.as_deref(), Some("high"));
    assert!(on_codex.session_config.is_empty());
    assert_eq!(on_codex.thinking_budget_tokens, Some(1000));
    // Harness-less layers above the owner tweak its model and controls.
    let tweak = ExecutionConfig {
        reasoning_effort: Some("LOW".into()),
        ..layer(None, None, Some("gpt-mini"))
    };
    let tweaked = resolve_agent_settings(&[&tweak, &codex], none).unwrap();
    assert_eq!(
        (
            tweaked.provider.as_str(),
            tweaked.model.as_deref(),
            tweaked.reasoning_effort.as_deref(),
            tweaked.thinking_budget_tokens
        ),
        ("codex", Some("gpt-mini"), Some("low"), Some(1000))
    );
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
    // A harness-less layer naming no model keeps the model below and so its
    // tier; a layer selecting a harness, even the same one, takes none.
    assert_eq!(tier(&[&effort_only, &fast]).as_deref(), Some("fast"));
    assert_eq!(tier(&[&layer(Some("codex"), None, None), &fast]), None);
    assert_eq!(
        tier(&[&layer(Some("claude-code"), None, None), &fast]),
        None
    );
    // A harness-less layer naming a model (even the same one) takes no tier
    // from below; unset means Standard.
    assert_eq!(tier(&[&layer(None, None, Some("gpt-5.4")), &fast]), None);
    assert_eq!(tier(&[&layer(None, None, Some("gpt-5.5")), &fast]), None);
    // A harness-less layer's own tier applies to the model below it, and to
    // a model named by a harness-less layer below it.
    let flex = ExecutionConfig {
        service_tier: Some("flex".into()),
        ..ExecutionConfig::default()
    };
    assert_eq!(tier(&[&flex, &fast]).as_deref(), Some("flex"));
    assert_eq!(
        tier(&[&flex, &layer(None, None, Some("gpt-5.4")), &fast]).as_deref(),
        Some("flex")
    );
}

#[test]
fn flow_defaults_resolve_below_a_harness_less_launch_and_a_model_override_drops_their_tier() {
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
