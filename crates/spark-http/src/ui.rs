//! The bundled web UI: its index, favicon and hashed assets.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use spark_common::settings::SparkSettings;

use crate::json::json_detail;

pub(crate) async fn serve_index(State(settings): State<Arc<SparkSettings>>) -> Response {
    let resource =
        match crate::run_blocking(move || spark_assets::frontend::load_index(&settings)).await {
            Ok(Some(resource)) => resource,
            Ok(None) => return json_detail(StatusCode::NOT_FOUND, "UI index not found"),
            Err(error) => return error.into_response(),
        };
    // The index names the current build's hashed bundles, so check for a new one on every load.
    let mut response = serve_resource(resource, "text/html; charset=utf-8");
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

pub(crate) async fn serve_favicon(State(settings): State<Arc<SparkSettings>>) -> Response {
    let resource =
        match crate::run_blocking(move || spark_assets::frontend::load_favicon(&settings)).await {
            Ok(Some(resource)) => resource,
            Ok(None) => return json_detail(StatusCode::NOT_FOUND, "Asset not found"),
            Err(error) => return error.into_response(),
        };
    serve_resource(resource, "image/png")
}

pub(crate) async fn serve_asset(
    State(settings): State<Arc<SparkSettings>>,
    Path(asset_path): Path<String>,
) -> Response {
    let loaded = match crate::run_blocking(move || {
        spark_assets::frontend::load_asset(&settings, &format!("assets/{asset_path}"))
    })
    .await
    {
        Ok(loaded) => loaded,
        Err(error) => return error.into_response(),
    };
    match loaded {
        Ok(Some(resource)) => {
            let content_type = content_type_for_asset(resource.logical_path());
            // Vite puts a content hash in every bundle name, so a name never changes content.
            // The icon and optional GPUI files have fixed names. Without validators, browsers fetch them again.
            let cache = if resource.logical_path() == "assets/spark-app-icon.png"
                || resource.logical_path().starts_with("assets/spark-gpui/")
            {
                "no-cache"
            } else {
                "public, max-age=31536000, immutable"
            };
            let mut response = serve_resource(resource, content_type);
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
            response
        }
        Ok(None) | Err(_) => json_detail(StatusCode::NOT_FOUND, "Asset not found"),
    }
}

fn serve_resource(resource: spark_assets::ResourceFile, content_type: &'static str) -> Response {
    let mut response = (StatusCode::OK, Bytes::copy_from_slice(resource.bytes())).into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

fn content_type_for_asset(path: &str) -> &'static str {
    match std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
    {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("png") => "image/png",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("json") | Some("map") => "application/json",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}
