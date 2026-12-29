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
            // Vite hashes its bundles. The optional GPUI directory also contains
            // an index and wasm-bindgen snippets with stable names.
            let path = resource.logical_path();
            let cache = if path == "assets/spark-app-icon.png"
                || path
                    .strip_prefix("assets/spark-gpui/")
                    .is_some_and(|name| !hashed_gpui_asset(name))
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

fn hashed_gpui_asset(name: &str) -> bool {
    let Some((stem, "js" | "wasm" | "ttf")) = name.rsplit_once('.') else {
        return false;
    };
    let Some((_, hash)) = stem.rsplit_once('-') else {
        return false;
    };
    let hash = hash.strip_suffix("_bg").unwrap_or(hash);
    !name.contains('/') && hash.len() == 12 && hash.bytes().all(|b| b.is_ascii_hexdigit())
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
        Some("ttf") => "font/ttf",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}
