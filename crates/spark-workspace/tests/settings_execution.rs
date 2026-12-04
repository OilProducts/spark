#[path = "../../test-fixtures/isolated_spark_env.rs"]
mod isolated_spark_env;
use std::fs;

use serde_json::{json, Value};
use spark_common::settings::{resolve_settings_with_env, SettingsOverrides, SparkSettings};
use spark_storage::settings::read_settings_document;
use spark_storage::ProjectRegistry;
use spark_workspace::conversations::{
    ConversationSettingsUpdate, ConversationTurnRequest, WorkspaceConversationService,
};
use spark_workspace::settings::update_workspace_settings;

fn fixture() -> (tempfile::TempDir, SparkSettings) {
    let temp = tempfile::tempdir().unwrap();
    let settings = resolve_settings_with_env(
        &SettingsOverrides {
            data_dir: Some(temp.path().join("home")),
            ..Default::default()
        },
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    (temp, settings)
}

fn group(provider: &str, model: Option<&str>) -> Value {
    json!({"provider": provider, "model": model})
}

fn save_workspace(settings: &SparkSettings, value: Value) {
    let revision = read_settings_document(&settings.config_dir.join("spark.toml"))
        .unwrap()
        .revision;
    update_workspace_settings(
        settings,
        &shared_store(&(settings).data_dir),
        serde_json::from_value(
            json!({"section": "models", "expected_revision": revision, "value": value}),
        )
        .unwrap(),
    )
    .unwrap();
}

fn start(
    service: &WorkspaceConversationService,
    id: &str,
) -> spark_workspace::conversations::PreparedConversationTurn {
    service
        .start_turn(
            id,
            ConversationTurnRequest {
                project_path: "/projects/inheritance".into(),
                message: "hello".into(),
                ..Default::default()
            },
        )
        .unwrap()
        .0
}

#[test]
fn workspace_and_conversation_groups_resolve_at_the_next_message_and_clearing_restores_inheritance()
{
    let (_temp, settings) = fixture();
    ProjectRegistry::new(&settings.data_dir)
        .register_project("/projects/inheritance")
        .unwrap();
    save_workspace(&settings, group("codex", Some("workspace-one")));
    let service = conversations(settings.clone());
    let first = start(&service, "chat");
    assert_eq!(first.model.as_deref(), Some("workspace-one"));
    save_workspace(
        &settings,
        json!({"provider": "codex", "model": "workspace-two", "reasoning_effort": "high"}),
    );
    assert_eq!(first.model.as_deref(), Some("workspace-one"));
    service
        .ingest_agent_turn_output(
            "chat",
            "/projects/inheritance",
            &first.assistant_turn_id,
            "chat",
            spark_agent_adapter::AgentTurnOutput {
                final_assistant_text: Some("done".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let second = start(&service, "chat");
    assert_eq!(second.model.as_deref(), Some("workspace-two"));
    assert_eq!(second.reasoning_effort.as_deref(), Some("high"));
    let stored = service
        .get_snapshot("chat", Some("/projects/inheritance"))
        .unwrap();
    assert!(stored["model_settings"].is_null());
    assert_eq!(
        stored["turns"]
            .as_array()
            .unwrap()
            .iter()
            .find(|turn| turn["id"] == first.assistant_turn_id)
            .unwrap()["execution_settings"]["model_settings"]["model"],
        "workspace-one"
    );

    let initial = service
        .get_snapshot("override-chat", Some("/projects/inheritance"))
        .unwrap();
    let view = |id: &str| {
        service
            .get_snapshot(id, Some("/projects/inheritance"))
            .unwrap()
    };
    let saved_ack = service.update_conversation_settings("override-chat", serde_json::from_value(json!({"project_path": "/projects/inheritance", "expected_revision": initial["settings"]["models"]["revision"], "model_settings": group("codex", Some("conversation"))})).unwrap()).unwrap();
    let saved = view("override-chat");
    assert_eq!(saved["settings"]["models"]["source"], "conversation");
    assert_eq!(saved["revision"], saved_ack.revision);
    let unchanged_ack = service
        .update_conversation_settings(
            "override-chat",
            ConversationSettingsUpdate {
                project_path: "/projects/inheritance".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let unchanged = view("override-chat");
    assert_eq!(unchanged["model_settings"], saved["model_settings"]);
    assert_eq!(
        unchanged["revision"], saved["revision"],
        "a no-op writes nothing"
    );
    assert_eq!(unchanged_ack.revision, saved_ack.revision);
    let cleared_ack = service.update_conversation_settings("override-chat", serde_json::from_value(json!({"project_path": "/projects/inheritance", "expected_revision": saved["settings"]["models"]["revision"], "model_settings": null})).unwrap()).unwrap();
    assert!(cleared_ack.revision > saved_ack.revision);
    assert_eq!(
        service
            .conversation_settings_view("override-chat", "/projects/inheritance")
            .unwrap()["models"]["source"],
        "workspace"
    );
    assert_eq!(
        service
            .get_snapshot("override-chat", Some("/projects/inheritance"))
            .unwrap()["settings"]["models"]["effective"]["model"],
        "workspace-two"
    );
}

#[test]
fn conversation_settings_reject_stale_or_missing_revisions_and_invalid_profiles() {
    let (_temp, settings) = fixture();
    let service = conversations(settings.clone());
    let update = |revision: Value, value: Value| {
        serde_json::from_value(json!({"project_path": "/projects/inheritance", "expected_revision": revision, "model_settings": value})).unwrap()
    };
    assert!(service
        .update_conversation_settings("chat", update(Value::Null, group("codex", None)))
        .is_err());
    service
        .update_conversation_settings("chat", update(json!("0"), group("codex", Some("one"))))
        .unwrap();
    assert!(matches!(
        service
            .update_conversation_settings("chat", update(json!("0"), group("codex", Some("two")))),
        Err(spark_workspace::WorkspaceError::Conflict(_))
    ));
    let revision = service
        .get_snapshot("chat", Some("/projects/inheritance"))
        .unwrap()["settings"]["models"]["revision"]
        .clone();
    assert!(service
        .update_conversation_settings(
            "chat",
            update(revision, json!({"provider": "not-a-provider"}))
        )
        .is_err());
    assert_eq!(
        service
            .get_snapshot("chat", Some("/projects/inheritance"))
            .unwrap()["model"],
        "one"
    );
}

#[test]
fn project_operational_updates_preserve_execution_profile() {
    let (_temp, settings) = fixture();
    let registry = ProjectRegistry::new(&settings.data_dir);
    registry
        .ensure_project_paths("/projects/inheritance")
        .unwrap();
    let revision = registry
        .project_settings("/projects/inheritance")
        .unwrap()
        .revision;
    registry
        .update_project_record(
            "/projects/inheritance",
            spark_storage::ProjectRecordUpdate {
                expected_revision: Some(revision),
                execution_profile_id: Some(Some("native".into())),
                ..Default::default()
            },
        )
        .unwrap();
    registry
        .update_project_record(
            "/projects/inheritance",
            spark_storage::ProjectRecordUpdate {
                is_favorite: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    registry.register_project("/projects/inheritance").unwrap();
    let stored = registry.project_settings("/projects/inheritance").unwrap();
    assert_eq!(stored.execution_profile_id.as_deref(), Some("native"));
}

#[test]
fn saved_and_file_edited_session_settings_apply_only_to_new_messages() {
    let (_temp, settings) = fixture();
    let path = settings.config_dir.join("spark.toml");
    let save = |section: &str, value: Value| {
        let revision = read_settings_document(&path).unwrap().revision;
        update_workspace_settings(
            &settings,
            &shared_store(&(&settings).data_dir),
            serde_json::from_value(
                json!({"section": section, "expected_revision": revision, "value": value}),
            )
            .unwrap(),
        )
        .unwrap()
    };
    save("agents", json!({"environment_inheritance": "inherit_all"}));
    save("models", group("codex", Some("gpt-5.4")));
    let service = conversations(settings.clone());
    let first = start(&service, "capture-first");
    let snapshot = first.execution_settings.clone();
    save("agents", json!({"environment_inheritance": "inherit_none"}));
    let second = start(&service, "capture-second");
    let next = &second.execution_settings;
    assert_eq!(
        snapshot["configuration"]["agents"]["environment_inheritance"],
        "inherit_all"
    );
    assert_eq!(
        next["configuration"]["agents"]["environment_inheritance"],
        "inherit_none"
    );
    assert_eq!(first.execution_settings, snapshot);
    let before = fs::read(&path).unwrap();
    let revision = read_settings_document(&path).unwrap().revision;
    assert!(update_workspace_settings(
        &settings,
        &shared_store(&(&settings).data_dir),
        serde_json::from_value(json!({
            "section": "agents",
            "expected_revision": revision,
            "value": {"native": {"claude_permission_mode": "invalid"}}
        }))
        .unwrap()
    )
    .is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
}

/// One conversation store per test home, shared by every service a test
/// builds, the way one app shares its store.
#[allow(dead_code)]
fn shared_store(
    data_dir: impl AsRef<std::path::Path>,
) -> std::sync::Arc<spark_storage::ConversationStore> {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    static STORES: OnceLock<Mutex<HashMap<PathBuf, Weak<spark_storage::ConversationStore>>>> =
        OnceLock::new();
    let data_dir = data_dir.as_ref();
    let mut stores = STORES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(store) = stores.get(data_dir).and_then(Weak::upgrade) {
        return store;
    }
    let store = spark_storage::ConversationStore::open(data_dir).expect("conversation store");
    stores.insert(data_dir.to_path_buf(), Arc::downgrade(&store));
    store
}

#[allow(dead_code)]
fn conversations(
    settings: spark_common::settings::SparkSettings,
) -> spark_workspace::WorkspaceConversationService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceConversationService::new(settings, store)
}

#[allow(dead_code)]
fn conversations_with_backend(
    settings: spark_common::settings::SparkSettings,
    backend: std::sync::Arc<dyn spark_agent_adapter::AgentTurnBackend>,
) -> spark_workspace::WorkspaceConversationService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceConversationService::new_with_agent_turn_backend(
        settings, store, backend,
    )
}

#[allow(dead_code)]
fn conversations_with_factory(
    settings: spark_common::settings::SparkSettings,
    factory: attractor_api::RuntimeHandlerRunnerFactory,
) -> spark_workspace::WorkspaceConversationService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceConversationService::new_with_runtime_handler_runner_factory(
        settings, store, factory,
    )
}

#[allow(dead_code)]
fn conversations_with_factory_and_backend(
    settings: spark_common::settings::SparkSettings,
    factory: attractor_api::RuntimeHandlerRunnerFactory,
    backend: std::sync::Arc<dyn spark_agent_adapter::AgentTurnBackend>,
) -> spark_workspace::WorkspaceConversationService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceConversationService::new_with_runtime_handler_runner_factory_and_agent_turn_backend(
        settings, store, factory, backend,
    )
}

#[allow(dead_code)]
fn missions(
    settings: spark_common::settings::SparkSettings,
) -> spark_workspace::missions::WorkspaceMissionService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::missions::WorkspaceMissionService::new(settings, store)
}

#[allow(dead_code)]
fn roles(
    settings: spark_common::settings::SparkSettings,
) -> spark_workspace::roles::WorkspaceRoleService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::roles::WorkspaceRoleService::new(settings, store)
}

#[allow(dead_code)]
fn triggers(
    settings: spark_common::settings::SparkSettings,
) -> spark_workspace::WorkspaceTriggerService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceTriggerService::new(settings, store)
}
