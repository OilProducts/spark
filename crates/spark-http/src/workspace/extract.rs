//! Request extraction shared by the workspace routes: JSON bodies and query
//! strings mapped onto the workspace's validation errors, and the project
//! path queries several domains take.

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::Query;
use axum::http::HeaderMap;
use axum::Json;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use spark_workspace::WorkspaceError;

use crate::WorkspaceApiError;

#[derive(Debug, Deserialize)]
pub(super) struct ProjectConversationsQuery {
    pub(super) project_path: String,
}

#[derive(Debug, Default, Deserialize)]
pub(super) struct ConversationQuery {
    pub(super) project_path: Option<String>,
}

pub(crate) fn json_payload<T>(
    payload: Result<Json<T>, JsonRejection>,
) -> Result<T, WorkspaceApiError> {
    json_body(payload, JsonRejection::to_string)
}

/// A JSON body, or 415 when it was sent without a JSON media type and 400
/// with `detail` for any other rejection.
pub(super) fn json_body<T>(
    payload: Result<Json<T>, JsonRejection>,
    detail: impl FnOnce(&JsonRejection) -> String,
) -> Result<T, WorkspaceApiError> {
    payload.map(|Json(value)| value).map_err(|rejection| {
        match rejection {
            JsonRejection::MissingJsonContentType(_) => WorkspaceError::UnsupportedMediaType(
                "Expected Content-Type: application/json.".into(),
            ),
            rejection => WorkspaceError::Validation(detail(&rejection)),
        }
        .into()
    })
}

/// A raw JSON body as `T`: 415 unless it carries exactly one JSON media type,
/// 400 unless it is a JSON object that deserializes.
pub(super) fn raw_json_payload<T: DeserializeOwned>(
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<T, WorkspaceApiError> {
    typed_json_object(raw_json_object(headers, body)?)
}

pub(super) fn raw_json_object(
    headers: &HeaderMap,
    body: &Bytes,
) -> Result<serde_json::Map<String, Value>, WorkspaceApiError> {
    if !crate::is_json_content_type(headers) {
        return Err(WorkspaceError::UnsupportedMediaType(
            "Expected Content-Type: application/json.".into(),
        )
        .into());
    }
    serde_json::from_slice(body).map_err(|error| {
        WorkspaceError::Validation(format!("Invalid request body: {error}")).into()
    })
}

// Serde accepts a JSON array for a struct; going through the object first
// keeps `[]` out.
pub(super) fn typed_json_object<T: DeserializeOwned>(
    object: serde_json::Map<String, Value>,
) -> Result<T, WorkspaceApiError> {
    serde_json::from_value(Value::Object(object)).map_err(|error| {
        WorkspaceError::Validation(format!("Invalid request body: {error}")).into()
    })
}

pub(super) fn query_payload<T>(
    payload: Result<Query<T>, QueryRejection>,
) -> Result<T, WorkspaceApiError> {
    payload
        .map(|Query(value)| value)
        .map_err(|rejection| WorkspaceError::Validation(rejection.to_string()).into())
}

pub(crate) fn optional_query_payload<T: Default>(
    payload: Result<Query<T>, QueryRejection>,
) -> Result<T, WorkspaceApiError> {
    match payload {
        Ok(Query(value)) => Ok(value),
        Err(rejection) if rejection.to_string().contains("missing field") => Ok(T::default()),
        Err(rejection) => Err(WorkspaceError::Validation(rejection.to_string()).into()),
    }
}
