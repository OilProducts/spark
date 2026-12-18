use spark_agent_adapter::{config::validate_provider, provider_identity};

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
