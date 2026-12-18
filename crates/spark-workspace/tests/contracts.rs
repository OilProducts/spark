#[path = "contracts/acp_harness_settings_contracts.rs"]
mod acp_harness_settings_contracts;
#[path = "contracts/conversation_repository_contracts.rs"]
mod conversation_repository_contracts;
#[path = "../../test-fixtures/conversation_seed.rs"]
mod conversation_seed;
#[path = "contracts/environment_contracts.rs"]
mod environment_contracts;
#[path = "contracts/history_index_contracts.rs"]
mod history_index_contracts;
#[path = "contracts/inbox_contracts.rs"]
mod inbox_contracts;
#[path = "../../test-fixtures/isolated_spark_env.rs"]
mod isolated_spark_env;
#[path = "contracts/project_registry_contracts.rs"]
mod project_registry_contracts;
#[path = "contracts/review_artifact_contracts.rs"]
mod review_artifact_contracts;
#[path = "contracts/trigger_source_activation_contracts.rs"]
mod trigger_source_activation_contracts;

/// Seeds one conversation's rows in the home's shared store, exactly as given.
fn write_conversation_snapshot(data_dir: &std::path::Path, snapshot: &serde_json::Value) {
    conversation_seed::seed_conversation_snapshot(&shared_store(data_dir), snapshot);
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
fn triggers(
    settings: spark_common::settings::SparkSettings,
) -> spark_workspace::WorkspaceTriggerService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceTriggerService::new(settings, store)
}

/// Server startup: settle orphaned turns, then recover every inbox.
#[allow(dead_code)]
fn recover(settings: &spark_common::settings::SparkSettings) {
    conversations(settings.clone())
        .settle_orphaned_turns()
        .unwrap();
    spark_workspace::inbox::recover(settings, &shared_store(&settings.data_dir)).unwrap();
}
