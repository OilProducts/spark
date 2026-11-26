use unified_llm_adapter::{
    resolve_high_level_provider_and_model, ActiveLlmProfile, HighLevelLlmResolutionInputs,
    ModelCapabilities, DISPLAY_MODEL_PLACEHOLDER,
};

#[test]
fn high_level_resolution_omits_display_model_placeholder_before_request_building() {
    let resolved = resolve_high_level_provider_and_model(&HighLevelLlmResolutionInputs {
        provider: Some("openai_compatible".to_string()),
        model: Some(DISPLAY_MODEL_PLACEHOLDER.to_string()),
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
