//! Request extraction shared by the workspace routes: JSON bodies and query
//! strings mapped onto the workspace's validation errors, and the project
//! path queries several domains take.

use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::Query;
use axum::Json;
use serde::Deserialize;
use spark_workspace::WorkspaceError;

use crate::WorkspaceApiError;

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
