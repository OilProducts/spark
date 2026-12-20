#[path = "../../test-fixtures/conversation_seed.rs"]
mod conversation_seed;
#[path = "contracts/isolated_home.rs"]
mod isolated_home;
#[path = "../../test-fixtures/isolated_spark_env.rs"]
mod isolated_spark_env;
#[path = "contracts/owner.rs"]
mod owner;
pub(crate) use isolated_home::isolate_home;
#[path = "contracts/deprecated_route_error_contracts.rs"]
mod deprecated_route_error_contracts;
#[path = "contracts/environment_auth_route_contracts.rs"]
mod environment_auth_route_contracts;
#[path = "contracts/product_shell_contracts.rs"]
mod product_shell_contracts;
#[path = "contracts/shared_board_contracts.rs"]
mod shared_board_contracts;
#[path = "contracts/workspace_conversation_attachment_route_contracts.rs"]
mod workspace_conversation_attachment_route_contracts;
#[path = "contracts/workspace_conversation_route_contracts.rs"]
mod workspace_conversation_route_contracts;
#[path = "contracts/workspace_conversation_turn_route_contracts.rs"]
mod workspace_conversation_turn_route_contracts;
#[path = "contracts/workspace_route_contracts.rs"]
mod workspace_route_contracts;
#[path = "contracts/workspace_trigger_route_contracts.rs"]
mod workspace_trigger_route_contracts;

/// The listener in-process requests arrive on, as a served app attaches it.
pub(crate) const LISTENER: &str = "127.0.0.1:8000";

/// `request` as a direct loopback client of the owner's machine sends it to
/// the `LISTENER`: with that listener, a loopback peer and, unless the
/// request names one, its `Host`.
pub(crate) fn local<B>(mut request: axum::http::Request<B>) -> axum::http::Request<B> {
    let listener: std::net::SocketAddr = LISTENER.parse().expect("listener");
    request
        .extensions_mut()
        .insert(spark_http::ListenerAddr(listener));
    request
        .extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            40000,
        ))));
    request
        .headers_mut()
        .entry(axum::http::header::HOST)
        .or_insert(axum::http::HeaderValue::from_static(LISTENER));
    request
}

fn write_conversation_snapshot(data_dir: &std::path::Path, snapshot: &serde_json::Value) {
    seed_conversation(data_dir, snapshot);
}

/// Percent-encodes a query value, so paths with spaces make valid URIs.
fn encode_query(value: impl AsRef<str>) -> String {
    value
        .as_ref()
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}
/// One conversation store per test home, shared by the app and any service
/// a test builds next to it, the way one app shares its store.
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

fn build_app(
    settings: spark_common::settings::SparkSettings,
) -> Result<axum::Router, spark_storage::StorageError> {
    spark_http::build_app(settings.clone()).map(|app| owner::authenticated(app, &settings.data_dir))
}

/// An app on the home's shared store.
#[allow(dead_code)]
fn store_app(
    settings: spark_common::settings::SparkSettings,
    backend: std::sync::Arc<dyn spark_agent_adapter::AgentTurnBackend>,
) -> axum::Router {
    let store = shared_store(&settings.data_dir);
    crate::owner::build_app_with_conversation_store(settings, store, backend)
        .expect("app on the home's store")
}

#[allow(dead_code)]
fn store_app_default(settings: spark_common::settings::SparkSettings) -> axum::Router {
    let backend =
        spark_workspace::WorkspaceConversationService::default_agent_turn_backend(&settings);
    store_app(settings, backend)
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

/// Seeds one conversation's rows in the home's shared store, exactly as given.
#[allow(dead_code)]
fn seed_conversation(data_dir: &std::path::Path, snapshot: &serde_json::Value) {
    conversation_seed::seed_conversation_snapshot(&shared_store(data_dir), snapshot);
}

/// Seeds a historical `run_node` conversation directly in SQLite (with an
/// optional pending `request_user_input` segment) so workspace routes can be
/// checked against legacy workflow-node rows without any workflow runtime.
#[allow(dead_code)]
fn seed_historical_run_node(
    data_dir: &std::path::Path,
    conversation_id: &str,
    project_path: &str,
    pending_question_id: Option<&str>,
) {
    use rusqlite::params;
    use serde_json::json;
    let store = shared_store(data_dir);
    let ts = "2026-01-01T00:00:00Z";
    conversation_seed::write_rows(&store, |tx, revision| {
        let meta = json!({
            "schema_version": 5,
            "settings_schema_version": 1,
            "conversation_id": conversation_id,
            "project_path": project_path,
            "scope": "run_node",
            "created_at": ts,
            "updated_at": ts,
            "revision": revision,
        });
        tx.execute(
            "INSERT INTO conversations (id, project_path, scope, handle, created_at, updated_at, \
             revision, title, preview, running, needs_attention, launched_run_ids, metadata) \
             VALUES (?1, ?2, 'run_node', NULL, ?3, ?3, ?4, 'Work prompt', '', 0, ?5, '[]', ?6)",
            params![
                conversation_id,
                project_path,
                ts,
                revision,
                pending_question_id.is_some(),
                meta.to_string(),
            ],
        )?;
        let prompt = json!({
            "id": "prompt",
            "role": "user",
            "content": "Work prompt",
            "timestamp": ts,
            "status": "complete",
            "kind": "message",
        });
        let response = json!({
            "id": "response",
            "role": "assistant",
            "content": "",
            "timestamp": ts,
            "status": if pending_question_id.is_some() { "streaming" } else { "complete" },
            "kind": "message",
        });
        for (position, turn_id, role, status, settled, payload) in [
            (0i64, "prompt", "user", "complete", true, prompt),
            (
                1i64,
                "response",
                "assistant",
                if pending_question_id.is_some() {
                    "streaming"
                } else {
                    "complete"
                },
                pending_question_id.is_none(),
                response,
            ),
        ] {
            tx.execute(
                "INSERT INTO turns (conversation_id, turn_id, role, kind, position, settled, \
                 status, updated_at, revision, payload) \
                 VALUES (?1, ?2, ?3, 'message', ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    conversation_id,
                    turn_id,
                    role,
                    position,
                    settled,
                    status,
                    ts,
                    revision,
                    payload.to_string(),
                ],
            )?;
        }
        if let Some(request_id) = pending_question_id {
            let segment = json!({
                "id": format!("segment-{request_id}"),
                "turn_id": "response",
                "order": 1,
                "kind": "request_user_input",
                "role": "assistant",
                "status": "pending",
                "timestamp": ts,
                "updated_at": ts,
                "content": "",
                "source": {"app_turn_id": "app-turn", "item_id": request_id},
                "request_user_input": {
                    "request_id": request_id,
                    "status": "pending",
                    "questions": [{
                        "id": "decision",
                        "header": "Approve",
                        "question": "Approve this change?",
                        "options": [
                            {"label": "Approve", "description": "Continue"},
                            {"label": "Reject", "description": "Stop"}
                        ]
                    }]
                }
            });
            tx.execute(
                "INSERT INTO segments (conversation_id, segment_id, turn_id, kind, sort_order, \
                 status, updated_at, revision, payload) \
                 VALUES (?1, ?2, 'response', 'request_user_input', 1, 'pending', ?3, ?4, ?5)",
                params![
                    conversation_id,
                    format!("segment-{request_id}"),
                    ts,
                    revision,
                    segment.to_string(),
                ],
            )?;
        }
        Ok(())
    });
}

/// The conversation's committed turn and segment rows as upsert payloads,
/// read through the store's revision catch-up from the beginning.
#[allow(dead_code)]
fn stored_upserts(
    settings: &spark_common::settings::SparkSettings,
    conversation_id: &str,
) -> Vec<serde_json::Value> {
    use spark_storage::conversation::{CatchUp, ChangeScope, EntityKind};
    let store = shared_store(&settings.data_dir);
    let generation = store.database().generation().to_string();
    let CatchUp::Batch(mut batch) = store
        .database()
        .read(|read| read.changes(ChangeScope::Conversation(conversation_id), &generation, 0))
        .expect("catch-up")
    else {
        panic!("catch-up reset");
    };
    batch.rows.sort_by_key(|row| row.revision);
    batch
        .rows
        .into_iter()
        .filter(|row| !row.deleted)
        .filter_map(|row| match row.kind {
            EntityKind::Turn => Some(serde_json::json!({
                "type": "turn_upsert", "revision": row.revision, "turn": row.payload,
            })),
            EntityKind::Segment => Some(serde_json::json!({
                "type": "segment_upsert", "revision": row.revision, "segment": row.payload,
            })),
            _ => None,
        })
        .collect()
}

/// The payloads of one row kind in a Page's `rows`, or a Batch's (an ack's
/// `changes`), in row order; tombstones are left out.
#[allow(dead_code)]
fn row_payloads<'a>(rows_owner: &'a serde_json::Value, kind: &str) -> Vec<&'a serde_json::Value> {
    rows_owner["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["kind"] == kind && row["deleted"] == false)
        .map(|row| &row["payload"])
        .collect()
}

/// The conversation row's payload (metadata and summary) in `rows_owner`.
#[allow(dead_code)]
fn conversation_payload(rows_owner: &serde_json::Value) -> serde_json::Value {
    row_payloads(rows_owner, "conversation")
        .first()
        .map(|payload| (*payload).clone())
        .unwrap_or(serde_json::Value::Null)
}

/// The conversation row's revision, as the decimal string the wire carries.
#[allow(dead_code)]
fn conversation_revision(rows_owner: &serde_json::Value) -> String {
    rows_owner["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["kind"] == "conversation")
        .and_then(|row| row["revision"].as_str())
        .expect("conversation row revision")
        .to_string()
}

/// One conversation's full committed state, read from the home's shared
/// store: the explicit history projection, for assertions only.
#[allow(dead_code)]
fn stored_snapshot(data_dir: &std::path::Path, conversation_id: &str) -> serde_json::Value {
    spark_storage::ConversationRepository::new(shared_store(data_dir))
        .read_snapshot(conversation_id, None)
        .expect("read snapshot")
        .expect("stored conversation")
}

/// A SummarySnapshot's live, listed conversation rows as thread-list entries.
#[allow(dead_code)]
fn summary_entries(snapshot: &serde_json::Value) -> Vec<serde_json::Value> {
    snapshot["rows"]
        .as_array()
        .expect("summary rows")
        .iter()
        .filter(|row| row["deleted"] == false)
        .map(|row| {
            let mut entry = row["payload"].clone();
            entry["conversation_id"] = row["id"].clone();
            entry["revision"] = row["revision"].clone();
            entry
        })
        .collect()
}
