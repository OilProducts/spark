use axum::{http::header, Router};
use spark_common::settings::SparkSettings;
use spark_storage::StorageError;
use std::sync::Arc;

pub fn authenticated(app: Router, home: &std::path::Path) -> Router {
    let token = std::fs::read_to_string(home.join("runtime/owner.token")).unwrap();
    let bearer = header::HeaderValue::from_str(&format!("Bearer {token}")).unwrap();
    app.layer(axum::middleware::map_request(
        move |mut req: axum::extract::Request| {
            if !req.headers().contains_key(header::COOKIE) {
                req.headers_mut()
                    .entry(header::AUTHORIZATION)
                    .or_insert(bearer.clone());
            }
            async move { req }
        },
    ))
}

pub fn build_app_with_runtime_handler_runner_factory(
    settings: SparkSettings,
    factory: attractor_api::RuntimeHandlerRunnerFactory,
) -> Result<Router, StorageError> {
    spark_http::build_app_with_runtime_handler_runner_factory(settings.clone(), factory)
        .map(|app| authenticated(app, &settings.data_dir))
}

pub fn build_app_with_agent_turn_backend(
    settings: SparkSettings,
    backend: Arc<dyn spark_agent_adapter::AgentTurnBackend>,
) -> Result<Router, StorageError> {
    spark_http::build_app_with_agent_turn_backend(settings.clone(), backend)
        .map(|app| authenticated(app, &settings.data_dir))
}

pub fn build_app_with_conversation_store(
    settings: SparkSettings,
    store: Arc<spark_storage::ConversationStore>,
    backend: Arc<dyn spark_agent_adapter::AgentTurnBackend>,
) -> Result<Router, StorageError> {
    spark_http::build_app_with_conversation_store(settings.clone(), store, backend)
        .map(|app| authenticated(app, &settings.data_dir))
}
