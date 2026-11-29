//! Conversation attachment routes: raw upload, download and draft deletion.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path as AxumPath, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::ConversationStore;
use spark_workspace::conversations::WorkspaceConversationService;
use spark_workspace::WorkspaceError;

use super::extract::{optional_query_payload, query_payload, ConversationQuery};
use super::ApiResult;
use crate::{HttpAppState, WorkspaceApiError};

pub(super) fn router() -> Router<HttpAppState> {
    Router::new()
        .route(
            "/conversations/{conversation_id}/attachments",
            post(upload_conversation_attachment).layer(DefaultBodyLimit::max(
                spark_workspace::attachments::MAX_ATTACHMENT_BYTES + 1,
            )),
        )
        .route(
            "/conversations/{conversation_id}/attachments/{attachment_id}",
            get(download_conversation_attachment).delete(delete_conversation_attachment),
        )
}

#[derive(Debug, Deserialize)]
struct AttachmentUploadQuery {
    #[serde(default)]
    project_path: String,
    #[serde(default)]
    filename: String,
}

/// Raw request body upload; the filename travels as display metadata only.
async fn upload_conversation_attachment(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath(conversation_id): AxumPath<String>,
    query: Result<Query<AttachmentUploadQuery>, QueryRejection>,
    body: Result<Bytes, BytesRejection>,
) -> ApiResult<Value> {
    let query = query_payload(query)?;
    let body = body.map_err(|_| {
        WorkspaceError::Validation("Attachments are limited to 20 MiB per file.".to_string())
    })?;
    tokio::task::spawn_blocking(move || {
        WorkspaceConversationService::new((*settings).clone(), store.clone()).upload_attachment(
            &conversation_id,
            &query.project_path,
            &query.filename,
            &body,
        )
    })
    .await
    .map_err(|error| WorkspaceError::Internal(format!("attachment upload task failed: {error}")))?
    .map(|attachment| Json(json!(attachment)))
    .map_err(Into::into)
}

/// Native images display inline; every other type downloads, so uploaded
/// HTML or SVG never renders in the app's origin.
async fn download_conversation_attachment(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath((conversation_id, attachment_id)): AxumPath<(String, String)>,
    payload: Result<Query<ConversationQuery>, QueryRejection>,
) -> Result<Response, WorkspaceApiError> {
    let query = optional_query_payload(payload)?;
    let (attachment, bytes) = WorkspaceConversationService::new((*settings).clone(), store.clone())
        .read_attachment(
            &conversation_id,
            query.project_path.as_deref().unwrap_or_default(),
            &attachment_id,
        )?;
    let inline = spark_agent_adapter::attachments::NATIVE_IMAGE_MEDIA_TYPES
        .contains(&attachment.media_type.as_str());
    let content_type = if inline {
        attachment.media_type.as_str()
    } else {
        "application/octet-stream"
    };
    let encoded_name = attachment
        .filename
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect::<String>();
    let disposition = format!(
        "{}; filename*=UTF-8''{encoded_name}",
        if inline { "inline" } else { "attachment" }
    );
    let mut response = (StatusCode::OK, bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

async fn delete_conversation_attachment(
    State(settings): State<Arc<SparkSettings>>,
    State(store): State<Arc<ConversationStore>>,
    AxumPath((conversation_id, attachment_id)): AxumPath<(String, String)>,
    payload: Result<Query<ConversationQuery>, QueryRejection>,
) -> ApiResult<Value> {
    let query = optional_query_payload(payload)?;
    WorkspaceConversationService::new((*settings).clone(), store.clone())
        .delete_draft_attachment(
            &conversation_id,
            query.project_path.as_deref().unwrap_or_default(),
            &attachment_id,
        )
        .map(Json)
        .map_err(Into::into)
}
