use unified_llm_adapter::{
    get_latest_model, resolve_high_level_provider_and_model, ActiveLlmProfile, AdapterErrorKind,
    HighLevelLlmResolutionInputs, ModelCapabilities,
};

#[test]
fn high_level_resolution_falls_back_to_active_profile_default_model_when_model_is_blank() {
    let resolved = resolve_high_level_provider_and_model(&HighLevelLlmResolutionInputs {
        provider: Some("openai_compatible".to_string()),
        model: Some("   ".to_string()),
        active_profile: Some(ActiveLlmProfile::new(
            "openai_compatible",
            Some("profile-default".to_string()),
        )),
        client_default_provider: None,
        required_capabilities: ModelCapabilities::default(),
    })
    .expect("resolved model");

    assert_eq!(resolved.provider, "openai_compatible");
    assert_eq!(resolved.model, "profile-default");
}

#[test]
fn high_level_resolution_handles_capabilities_and_profile_provider_mismatch() {
    let combined_capabilities =
        ModelCapabilities::reasoning().union(ModelCapabilities::structured_output());
    assert!(combined_capabilities.reasoning);
    assert!(combined_capabilities.structured_output);
    let resolved = resolve_high_level_provider_and_model(&HighLevelLlmResolutionInputs {
        provider: Some("openai".to_string()),
        required_capabilities: combined_capabilities,
        ..HighLevelLlmResolutionInputs::default()
    })
    .unwrap();
    assert_eq!(
        resolved.model,
        get_latest_model("openai", Some("reasoning")).unwrap().id
    );

    let explicit_provider_ignores_other_profile_default =
        resolve_high_level_provider_and_model(&HighLevelLlmResolutionInputs {
            provider: Some("openai".to_string()),
            active_profile: Some(ActiveLlmProfile::new(
                "openai_compatible",
                Some("local-large".to_string()),
            )),
            ..HighLevelLlmResolutionInputs::default()
        })
        .unwrap();
    assert_eq!(
        explicit_provider_ignores_other_profile_default.provider,
        "openai"
    );
    assert_eq!(
        explicit_provider_ignores_other_profile_default.model,
        get_latest_model("openai", None).unwrap().id
    );

    let compatible_with_other_profile_default =
        resolve_high_level_provider_and_model(&HighLevelLlmResolutionInputs {
            provider: Some("openrouter".to_string()),
            active_profile: Some(ActiveLlmProfile::new("openai", Some("gpt-5.2".to_string()))),
            ..HighLevelLlmResolutionInputs::default()
        })
        .unwrap_err();
    assert_eq!(
        compatible_with_other_profile_default.kind,
        AdapterErrorKind::Configuration
    );
    assert!(compatible_with_other_profile_default
        .message
        .contains("No model configured"));
}
