//! JSON wire conventions every route shares: the JSON media-type check and
//! JSON error bodies.

use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use spark_workspace::WorkspaceError;

/// Whether `headers` carry exactly one JSON media type: `application/json`
/// or `application/<name>+json`. Whitespace around unquoted `;` is dropped
/// for the MIME parser, which does not skip it; an unquoted comma, an
/// unclosed quote and an empty unquoted parameter value are refused.
pub(crate) fn is_json_content_type(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    let Ok(value) = value.to_str() else {
        return false;
    };
    let mut normalized = String::with_capacity(value.len());
    let (mut quoted, mut escaped, mut after_semicolon) = (false, false, false);
    for c in value.chars() {
        if quoted {
            normalized.push(c);
            (quoted, escaped) = match c {
                _ if escaped => (true, false),
                '\\' => (true, true),
                '"' => (false, false),
                _ => (true, false),
            };
            continue;
        }
        match c {
            ',' => return false,
            ';' => {
                normalized.truncate(normalized.trim_end_matches([' ', '\t']).len());
                after_semicolon = true;
                normalized.push(c);
            }
            ' ' | '\t' if after_semicolon => {}
            c => {
                after_semicolon = false;
                quoted = c == '"';
                normalized.push(c);
            }
        }
    }
    let Ok(mime) = normalized.parse::<mime::Mime>() else {
        return false;
    };
    let essence = mime.essence_str();
    !quoted
        && mime.params().all(|(_, value)| !value.as_str().is_empty())
        && (essence == "application/json"
            || essence
                .strip_prefix("application/")
                .and_then(|subtype| subtype.strip_suffix("+json"))
                .is_some_and(|stem| !stem.is_empty()))
}

/// The response to a JSON body sent without a JSON media type.
pub(crate) fn unsupported_media_type() -> Response {
    json_detail(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "Expected Content-Type: application/json.",
    )
}

pub struct WorkspaceApiError(pub WorkspaceError);

impl IntoResponse for WorkspaceApiError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.0.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let body = match self.0.code() {
            Some(code) => json!({ "code": code, "detail": self.0.detail() }),
            None => json!({ "detail": self.0.detail() }),
        };
        (status, Json(body)).into_response()
    }
}

impl From<WorkspaceError> for WorkspaceApiError {
    fn from(value: WorkspaceError) -> Self {
        Self(value)
    }
}

pub(crate) fn json_detail(status: StatusCode, detail: &'static str) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}
