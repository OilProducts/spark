use unified_llm_adapter::{
    resolve_high_level_provider_and_model, ActiveLlmProfile, HighLevelLlmResolutionInputs,
    ModelCapabilities,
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
