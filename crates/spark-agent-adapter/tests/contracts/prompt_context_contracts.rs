use serde_json::json;
use spark_agent_adapter::{
    config::validate_provider, provider_identity, CodergenBackend, CodergenBackendOutput,
    CodergenBackendRequest, CodergenError, CodergenHandler, CodergenRequest,
};

#[test]
fn resolved_reasoning_controls_reach_codergen_requests() {
    struct Capture;
    impl CodergenBackend for Capture {
        fn run(
            &mut self,
            request: CodergenBackendRequest,
        ) -> Result<CodergenBackendOutput, CodergenError> {
            assert_eq!(request.reasoning_effort.as_deref(), Some("ultra"));
            assert_eq!(
                request.metadata["spark.execution.reasoning"]["reasoning_summary"],
                json!("detailed")
            );
            assert_eq!(
                request.metadata["spark.execution.reasoning"]["service_tier"],
                json!("fast")
            );
            Ok(CodergenBackendOutput::text("done"))
        }
    }
    let source = json!({"schema_version":"2", "id":"flow",
        "defaults":{"reasoning_summary":"detailed", "service_tier":"fast"},
        "nodes":{"start":{"kind":"start", "routes":{"next":{"to":"work", "description":"Begin."}}}, "work":{"kind":"agent_task", "config":{"kind":"agent_task", "prompt":"hello"}, "execution":{"reasoning_effort":"ultra"}, "contracts":{"response":"decision_envelope"}, "routes":{"done":{"to":"end", "description":"Done."}}}, "end":{"kind":"exit", "config":{"kind":"exit", "result":{"name":"completed", "outcome":"success"}}}}
    });
    let flow =
        attractor_dsl::validated_flow(serde_json::from_value(source.clone()).unwrap()).unwrap();
    let graph = flow.to_runtime_dot_graph();
    let diagnostics = attractor_dsl::validate_graph(&graph);
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.severity == attractor_dsl::DiagnosticSeverity::Error),
        "{diagnostics:?}"
    );
    let graph = attractor_dsl::apply_graph_transforms(&graph);
    // The flow's default tier reaches a node that does not set its own.
    assert!(graph.nodes["work"].attrs.contains_key("service_tier"));
    let mut request: CodergenRequest = serde_json::from_value(
        json!({"node_id":"work", "node": graph.nodes["work"], "graph":graph, "context":{}}),
    )
    .unwrap();
    // The node's settings as its launch resolves them over the flow defaults.
    request.settings = attractor_core::AgentSettings {
        reasoning_effort: Some("ultra".to_string()),
        reasoning_summary: Some("detailed".to_string()),
        service_tier: Some("fast".to_string()),
        ..Default::default()
    };
    CodergenHandler::with_backend(Capture)
        .execute(request)
        .unwrap();
    for (field, invalid) in [
        ("reasoning_summary", json!("none")),
        ("service_tier", json!("priority")),
    ] {
        let mut source = source.clone();
        source["defaults"][field] = invalid;
        let error = attractor_core::FlowDefinition::from_json_str(&source.to_string())
            .map_err(attractor_dsl::FlowSourceError::from)
            .and_then(attractor_dsl::validated_flow)
            .unwrap_err();
        assert!(error.to_string().contains(field), "{error}");
    }
}

#[test]
fn flow_parser_validates_declarations_and_resolved_reasoning_combinations() {
    let source = json!({"schema_version":"2", "id":"flow",
        "defaults":{"reasoning_summary":"concise", "service_tier":"fast"},
        "nodes":{"start":{"kind":"start", "routes":{"next":{"to":"work", "description":"Begin."}}}, "work":{"kind":"agent_task", "config":{"kind":"agent_task", "prompt":"hello"}, "execution":{"reasoning_summary":"detailed"}, "contracts":{"response":"decision_envelope"}, "routes":{"done":{"to":"end", "description":"Done."}}}, "end":{"kind":"exit", "config":{"kind":"exit", "result":{"name":"completed", "outcome":"success"}}}}
    });
    attractor_dsl::validated_flow(serde_json::from_value(source.clone()).unwrap()).unwrap();
    for (execution, defaults, field) in [
        (
            json!({"reasoning_summary":"none"}),
            json!({"reasoning_summary":"concise"}),
            "reasoning_summary",
        ),
        (
            json!({}),
            json!({"reasoning_summary":"none"}),
            "reasoning_summary",
        ),
        (
            json!({"service_tier":"priority"}),
            json!({"service_tier":"fast"}),
            "service_tier",
        ),
        (
            json!({}),
            json!({"service_tier":"priority"}),
            "service_tier",
        ),
    ] {
        let mut invalid = source.clone();
        invalid["nodes"]["work"]["execution"] = execution;
        invalid["defaults"] = defaults;
        let error = attractor_core::FlowDefinition::from_json_str(&invalid.to_string())
            .map_err(attractor_dsl::FlowSourceError::from)
            .and_then(attractor_dsl::validated_flow)
            .unwrap_err();
        assert!(error.to_string().contains(field), "{error}");
    }
}

#[test]
fn provider_validation_accepts_harnesses_and_rejects_direct_api_providers() {
    assert_eq!(validate_provider("codex"), Ok("codex".to_string()));
    assert_eq!(
        validate_provider("claude-code"),
        Ok("claude-code".to_string())
    );
    assert_eq!(
        validate_provider("claude_code"),
        Ok("claude-code".to_string())
    );
    assert_eq!(
        validate_provider("acp:gemini"),
        Ok("acp:gemini".to_string())
    );

    assert_eq!(provider_identity(""), Ok(None));
    assert_eq!(provider_identity("   "), Ok(None));
    assert_eq!(provider_identity("codex"), Ok(Some("codex".to_string())));
    assert_eq!(
        provider_identity("claude_code"),
        Ok(Some("claude-code".to_string()))
    );
    assert_eq!(
        provider_identity("ACP:my-agent"),
        Ok(Some("acp:my-agent".to_string()))
    );

    for removed in [
        "openai",
        "anthropic",
        "gemini",
        "openrouter",
        "litellm",
        "openai_compatible",
    ] {
        let config_err = validate_provider(removed).unwrap_err();
        assert!(
            config_err.contains("codex") && config_err.contains("claude-code"),
            "{removed}: {config_err}"
        );
        let identity_err = provider_identity(removed).unwrap_err();
        assert!(
            identity_err.contains(removed) && identity_err.contains("codex"),
            "{removed}: {identity_err}"
        );
    }
}
