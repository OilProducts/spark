//! The app a process serves: builders, startup recovery, and the route table
//! that composes every surface behind the trust and environment-ID layers.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};

use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use serde_json::json;
use spark_agent_adapter::{AgentTurnBackend, RustLlmAgentTurnBackend};
use spark_common::settings::SparkSettings;
use tower_http::compression::CompressionLayer;

use crate::attractor::attractor_dispatch;
use crate::background::log_trigger_issues;
use crate::environment_auth::PeerTokenStreams;
use crate::lan_share::{LanShareController, LanShareRuntime};
use crate::live_hub::WorkspaceLiveHub;
use crate::run_side_effects::{RunSideEffectBatch, RunSideEffectTask};
use crate::state::HttpAppState;
use crate::ui::{serve_asset, serve_favicon, serve_index};
use crate::{environment_auth, workspace, ListenerAddr};

/// The base URL that reaches a server listening on `addr`, at its actual
/// port. A wildcard bind is reached over loopback of its family.
pub fn listener_url(addr: std::net::SocketAddr) -> String {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    let ip = match addr.ip().to_canonical() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => addr.ip(),
    };
    format!("http://{}", SocketAddr::new(ip, addr.port()))
}

/// Serves `app` on `listener` until `shutdown` completes, attaching to each
/// request the listener's address and the connection's peer address, which
/// the trust rule reads.
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let addr = listener.local_addr()?;
    let app = app.layer(axum::Extension(ListenerAddr(addr)));
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown)
    .await
}

/// Builds the app a process serves on `listener`, and on `companion`, a
/// loopback listener beside a specific non-loopback one. With the home lock
/// held and before any startup work can launch an agent, it hands
/// `install_agent_api` the endpoints local agents use to reach this server.
/// The last return value is a single-use UI URL. Keep it out of settings.
pub fn build_served_app(
    settings: SparkSettings,
    listener: std::net::SocketAddr,
    companion: Option<std::net::SocketAddr>,
    require_native_lan_enable: bool,
    install_agent_api: impl FnOnce(spark_agent_adapter::AgentApi) -> Result<(), String>,
) -> Result<
    (
        Router,
        impl Fn(&str) + Send + Sync + 'static,
        LanShareRuntime,
        String,
    ),
    String,
> {
    let conversation_store =
        spark_storage::ConversationStore::open(&settings.data_dir).map_err(|e| e.to_string())?;
    let base_url = listener_url(listener);
    install_agent_api(spark_agent_adapter::AgentApi {
        base_url,
        loopback_url: companion.map(listener_url),
        tokens: Arc::downgrade(&conversation_store.agent_tokens),
    })?;
    let (app, publisher, lan_share, bootstrap) = build_app_on_store(
        settings,
        conversation_store,
        attractor_api::harness_runtime_handler_runner_factory(),
        Arc::new(RustLlmAgentTurnBackend::new()),
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        require_native_lan_enable,
    )
    .map_err(|error| error.to_string())?;
    Ok((
        app,
        move |revision: &str| {
            publisher.publish_settings_change(
                "workspace",
                "desktop",
                None,
                serde_json::json!(revision),
            );
        },
        lan_share,
        format!(
            "{}/auth/bootstrap?token={bootstrap}",
            listener_url(companion.unwrap_or(listener))
        ),
    ))
}

/// Names the environment that answered, on every response, so a linking
/// proxy can tell the environment it paired with from one now at its origin.
pub(crate) const ENVIRONMENT_ID_HEADER: header::HeaderName =
    header::HeaderName::from_static("x-spark-environment-id");

/// Builders open the Spark home's conversation store and hold its exclusive
/// home lock for the app's lifetime; a second app on the same home fails here
/// with [`spark_storage::StorageError::HomeLocked`]. A failed build releases
/// everything it opened.
pub fn build_app(settings: SparkSettings) -> Result<Router, spark_storage::StorageError> {
    let agent_turn_backend =
        spark_workspace::WorkspaceConversationService::default_agent_turn_backend(&settings);
    build_app_with_runtime_handler_runner_factory_and_agent_turn_backend(
        settings,
        attractor_api::default_runtime_handler_runner_factory(),
        agent_turn_backend,
    )
}

pub fn build_app_with_agent_turn_backend(
    settings: SparkSettings,
    agent_turn_backend: Arc<dyn AgentTurnBackend>,
) -> Result<Router, spark_storage::StorageError> {
    build_app_with_runtime_handler_runner_factory_and_agent_turn_backend(
        settings,
        attractor_api::default_runtime_handler_runner_factory(),
        agent_turn_backend,
    )
}

pub fn build_app_with_runtime_handler_runner_factory(
    settings: SparkSettings,
    runtime_handler_runner_factory: attractor_api::RuntimeHandlerRunnerFactory,
) -> Result<Router, spark_storage::StorageError> {
    let agent_turn_backend =
        spark_workspace::WorkspaceConversationService::default_agent_turn_backend(&settings);
    build_app_with_runtime_handler_runner_factory_and_agent_turn_backend(
        settings,
        runtime_handler_runner_factory,
        agent_turn_backend,
    )
}

pub fn build_app_with_runtime_handler_runner_factory_and_agent_turn_backend(
    settings: SparkSettings,
    runtime_handler_runner_factory: attractor_api::RuntimeHandlerRunnerFactory,
    agent_turn_backend: Arc<dyn AgentTurnBackend>,
) -> Result<Router, spark_storage::StorageError> {
    build_app_with_live_hub(settings, runtime_handler_runner_factory, agent_turn_backend)
        .map(|(app, _)| app)
}

/// Builds the app on a conversation store its caller already opened (and so
/// already holds the home lock), for callers that also use that store
/// directly, such as tests. The store must belong to the settings' Spark
/// home; a mismatch is refused before any startup or recovery work.
pub fn build_app_with_conversation_store(
    settings: SparkSettings,
    conversation_store: Arc<spark_storage::ConversationStore>,
    agent_turn_backend: Arc<dyn AgentTurnBackend>,
) -> Result<Router, spark_storage::StorageError> {
    build_app_with_lan_share(
        settings,
        conversation_store,
        agent_turn_backend,
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
    )
    .map(|(app, _)| app)
}

/// Builds the app on an existing conversation store with a custom LAN sharing
/// bind host (e.g. `127.0.0.1` in contract tests) and returns its
/// [`LanShareRuntime`] for startup/shutdown control.
pub fn build_app_with_lan_share(
    settings: SparkSettings,
    conversation_store: Arc<spark_storage::ConversationStore>,
    agent_turn_backend: Arc<dyn AgentTurnBackend>,
    lan_bind_host: IpAddr,
) -> Result<(Router, LanShareRuntime), spark_storage::StorageError> {
    let normalized = |path: &std::path::Path| {
        spark_common::paths::canonicalize_clean(path).unwrap_or_else(|_| path.to_path_buf())
    };
    if normalized(&settings.data_dir) != normalized(conversation_store.home_dir()) {
        return Err(spark_storage::StorageError::InvalidConversationState {
            path: settings.data_dir.clone(),
            reason: format!(
                "The conversation store belongs to Spark home {}, not {}.",
                conversation_store.home_dir().display(),
                settings.data_dir.display()
            ),
        });
    }
    let (app, _, lan_share, _) = build_app_on_store(
        settings,
        conversation_store,
        attractor_api::default_runtime_handler_runner_factory(),
        agent_turn_backend,
        lan_bind_host,
        false,
    )?;
    Ok((app, lan_share))
}

pub(crate) fn build_app_with_live_hub(
    settings: SparkSettings,
    runtime_handler_runner_factory: attractor_api::RuntimeHandlerRunnerFactory,
    agent_turn_backend: Arc<dyn AgentTurnBackend>,
) -> Result<(Router, Arc<WorkspaceLiveHub>), spark_storage::StorageError> {
    // Before any recovery or request: the home lock and its database.
    let conversation_store = spark_storage::ConversationStore::open(&settings.data_dir)?;
    let (app, live_hub, _, _) = build_app_on_store(
        settings,
        conversation_store,
        runtime_handler_runner_factory,
        agent_turn_backend,
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        false,
    )?;
    Ok((app, live_hub))
}

fn build_app_on_store(
    settings: SparkSettings,
    conversation_store: Arc<spark_storage::ConversationStore>,
    runtime_handler_runner_factory: attractor_api::RuntimeHandlerRunnerFactory,
    agent_turn_backend: Arc<dyn AgentTurnBackend>,
    lan_bind_host: IpAddr,
    require_native_lan_enable: bool,
) -> Result<(Router, Arc<WorkspaceLiveHub>, LanShareRuntime, String), spark_storage::StorageError> {
    let (owner, bootstrap) = environment_auth::OwnerCredentials::new(&settings.data_dir)?;
    let live_hub = Arc::new(WorkspaceLiveHub::new(&conversation_store));
    let settings = Arc::new(settings);
    let inner_factory = runtime_handler_runner_factory;
    let runner_store = Arc::downgrade(&conversation_store);
    let runner_hub = Arc::downgrade(&live_hub);
    let transient_publisher: attractor_api::TransientEventPublisher =
        Arc::new(move |conversation_id, project_path, payload| {
            if let Some(hub) = runner_hub.upgrade() {
                hub.publish(spark_workspace::live::conversation_event_envelope(
                    conversation_id,
                    project_path,
                    payload,
                ));
            }
        });
    let runtime_handler_runner_factory: attractor_api::RuntimeHandlerRunnerFactory =
        Arc::new(move || {
            let mut runner =
                inner_factory().with_transient_event_publisher(transient_publisher.clone());
            if let Some(store) = runner_store.upgrade() {
                runner = runner.with_conversation_store(store);
            }
            runner
        });

    // 1. Pre-recovery home setup: register Home project, reconcile triggers,
    // and settle orphaned conversation/run_node turns before resuming runs.
    if let Err(error) =
        spark_workspace::WorkspaceProjectService::new((*settings).clone()).ensure_home_project()
    {
        eprintln!("Unable to register the Home project: {error}");
    }
    match spark_workspace::WorkspaceTriggerService::new(
        (*settings).clone(),
        conversation_store.clone(),
    )
    .reconcile_triggers()
    {
        Ok(issues) => log_trigger_issues(&issues, &[]),
        Err(error) => eprintln!("Unable to reconcile triggers: {error}"),
    }
    let _ = spark_workspace::WorkspaceConversationService::new(
        (*settings).clone(),
        conversation_store.clone(),
    )
    .settle_orphaned_turns();

    // 2. Install inbox runtime and ACP continuation before wiring CommitListener
    // so no commit-triggered inbox side effect can fire before runtime install.
    {
        let inbox_hub = live_hub.clone();
        spark_workspace::inbox::install_runtime(
            &settings,
            spark_workspace::inbox::InboxRuntime {
                agent_turn_backend: agent_turn_backend.clone(),
                runtime_handler_runner_factory: runtime_handler_runner_factory.clone(),
                publish: Arc::new(move |envelope| inbox_hub.publish(envelope)),
            },
        );
        spark_workspace::inbox::install_acp_continuation(&settings, &conversation_store);
    }

    // 3. Spawn RunSideEffectTask and install CommitListener before starting
    // background loops and startup recovery so no terminal/inbox/conversation
    // commit during recovery is missed.
    let (side_effect_tx, run_side_effects) =
        match RunSideEffectTask::spawn(settings.clone(), live_hub.clone()) {
            Some((tx, task)) => (Some(tx), Some(task)),
            None => (None, None),
        };
    let notified_hub = Arc::downgrade(&live_hub);
    conversation_store.set_commit_listener(Arc::new(move |notice| {
        if let Some(hub) = notified_hub.upgrade() {
            hub.notify_commit(notice);
        }
        if let Some(tx) = &side_effect_tx {
            if !notice.terminal_run_ids.is_empty() || !notice.inbox_run_ids.is_empty() {
                let _ = tx.send(RunSideEffectBatch {
                    terminal_run_ids: notice.terminal_run_ids.clone(),
                    inbox_run_ids: notice.inbox_run_ids.clone(),
                });
            }
        }
    }));

    let lan_share = Arc::new(LanShareController::new(
        settings.data_dir.clone(),
        lan_bind_host,
        require_native_lan_enable,
    ));
    let state = HttpAppState {
        owner: Arc::new(owner),
        claude_connection: Arc::new(Mutex::new(Default::default())),
        codex_connection: Arc::new(Mutex::new(Default::default())),
        settings,
        conversation_store,
        live_hub: live_hub.clone(),
        runtime_handler_runner_factory,
        agent_turn_backend,
        trigger_source_loop: None,
        run_side_effects,
        lan_share: lan_share.clone(),
        peer_streams: Arc::new(PeerTokenStreams::default()),
    };

    // 4. Start background trigger/delegation loops and run startup recovery.
    let state = state.with_trigger_source_loop();
    {
        let service = attractor_api::AttractorApiService::new_with_runtime_handler_runner_factory(
            (*state.settings).clone(),
            state.runtime_handler_runner_factory.clone(),
        );
        let _ = service.recover_interrupted_runs();
        if let Err(error) =
            spark_workspace::inbox::recover(&state.settings, &state.conversation_store)
        {
            eprintln!("Unable to recover conversation inboxes: {error}");
        }
        if let Err(error) =
            spark_workspace::delegations::launch_accepted(&workspace::conversation_service(
                &state.settings,
                &state.conversation_store,
                &state.runtime_handler_runner_factory,
                &state.agent_turn_backend,
            ))
        {
            eprintln!("Unable to launch admitted delegations: {error}");
        }
    }
    let lan_router = router_from_state(state.clone());
    let app = router_from_state(state);
    Ok((
        app,
        live_hub,
        LanShareRuntime::new(lan_share, lan_router),
        bootstrap,
    ))
}

pub(crate) fn router_from_state(state: HttpAppState) -> Router {
    let trust =
        axum::middleware::from_fn_with_state(state.clone(), environment_auth::require_trust);
    let environment_id = HeaderValue::from_str(state.conversation_store.environment_id())
        .expect("the environment ID is a UUID");
    Router::new()
        .route("/", get(serve_index).layer(CompressionLayer::new()))
        .route(
            "/environment",
            get(environment_auth::environment_descriptor),
        )
        .route("/auth/bootstrap", get(environment_auth::bootstrap))
        .route("/auth/session", post(environment_auth::session))
        .route("/environment/pair", post(environment_auth::pair))
        .route(
            "/environment/sharing",
            get(environment_auth::get_sharing).put(environment_auth::put_sharing),
        )
        .route(
            "/environment/invites",
            post(environment_auth::create_invite),
        )
        .route("/favicon.ico", get(serve_favicon))
        .route(
            "/assets/{*asset_path}",
            get(serve_asset).layer(CompressionLayer::new()),
        )
        .nest(
            "/workspace/api",
            workspace::router().fallback(workspace_api_fallback),
        )
        // The runtime's journal SSE is not part of Spark's surface; clients
        // follow a run through /workspace/api/live/events.
        .route(
            "/attractor/pipelines/{pipeline_id}/events",
            any(product_fallback),
        )
        .route(
            "/attractor/pipelines/{pipeline_id}/executions/{node_id}/{identity}/transcript",
            get(crate::attractor::get_pipeline_execution_transcript),
        )
        .route("/attractor/{*path}", any(attractor_dispatch))
        .fallback(product_fallback)
        .with_state(state)
        .layer(trust)
        .layer(axum::middleware::map_response(
            move |mut response: Response| {
                let environment_id = environment_id.clone();
                async move {
                    response
                        .headers_mut()
                        .insert(ENVIRONMENT_ID_HEADER, environment_id);
                    response
                }
            },
        ))
}

async fn workspace_api_fallback() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "detail": "Not Found" })),
    )
}

pub(crate) async fn product_fallback() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "detail": "Not Found" })),
    )
}
