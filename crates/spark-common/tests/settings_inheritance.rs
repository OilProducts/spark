#[path = "../../test-fixtures/isolated_spark_env.rs"]
mod isolated_spark_env;
use spark_common::settings::{
    resolve_settings_with_persisted, ModelSettings, RuntimeSettings, SettingsOverrides,
};
use std::collections::BTreeMap;

fn selection(provider: &str, model: Option<&str>) -> ModelSettings {
    ModelSettings {
        provider: Some(provider.into()),
        llm_profile: None,
        model: model.map(Into::into),
        reasoning_effort: None,
        ..ModelSettings::default()
    }
}

#[test]
fn model_settings_validate_profile_and_model_fields() {
    assert!(selection("openai", Some("workspace-model"))
        .validate()
        .is_ok());
    let mut invalid = selection("anthropic", None);
    invalid.llm_profile = Some("profile".into());
    assert!(invalid.validate().is_err());
    invalid.provider = None;
    assert!(invalid.validate().is_ok());
    invalid.model = Some(" ".into());
    assert!(invalid.validate().is_err());
}

#[test]
fn runtime_choices_keep_cli_environment_persisted_default_precedence() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let overrides = SettingsOverrides {
        data_dir: Some(root.join("home")),
        ..Default::default()
    };
    let persisted = RuntimeSettings {
        runs_dir: Some(root.join("persisted-runs")),
        ..Default::default()
    };
    let env = BTreeMap::new();
    let settings = resolve_settings_with_persisted(&overrides, &env, &persisted).unwrap();
    assert_eq!(settings.runs_dir, persisted.runs_dir.clone());
    assert_eq!(settings.config_dir, root.join("home/config"));
    let overrides = SettingsOverrides {
        runs_dir: Some(root.join("cli-runs")),
        ..overrides
    };
    assert_eq!(
        resolve_settings_with_persisted(&overrides, &env, &persisted)
            .unwrap()
            .runs_dir,
        Some(root.join("cli-runs"))
    );
}

#[test]
fn invalid_persisted_runtime_paths_are_rejected_even_when_overridden() {
    let overrides = SettingsOverrides {
        runs_dir: Some("/override".into()),
        ..Default::default()
    };
    let env = BTreeMap::new();
    let empty = RuntimeSettings {
        runs_dir: Some("".into()),
        ..Default::default()
    };
    assert!(resolve_settings_with_persisted(&overrides, &env, &empty).is_err());
    let relative = RuntimeSettings {
        project_roots: vec!["relative/project".into()],
        ..Default::default()
    };
    assert!(resolve_settings_with_persisted(&overrides, &env, &relative).is_err());
}
