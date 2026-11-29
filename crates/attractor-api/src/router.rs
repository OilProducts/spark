//! HTTP entry points and route dispatch onto [`AttractorApiService`].

use serde_json::json;
use spark_common::settings::SparkSettings;

use crate::preview::preview_with_config;
use crate::service::{AttractorApiService, RuntimeHandlerRunnerFactory};
use crate::types::{
    ContinuePipelineRequest, HumanAnswerRequest, PipelineMetadataUpdateRequest,
    PipelineStartRequest, PipelineSteerRequest, PreviewRequest, PreviewRouteResponse,
    PreviewServiceConfig, RuntimeRouteResponse, SaveFlowRequest,
};

pub fn handle_attractor_request(
    method: &str,
    path: &str,
    body: &str,
    settings: SparkSettings,
) -> RuntimeRouteResponse {
    AttractorApiService::new(settings).dispatch(method, path, body)
}

pub fn handle_attractor_request_with_runtime_handler_runner_factory(
    method: &str,
    path: &str,
    body: &str,
    settings: SparkSettings,
    runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
) -> RuntimeRouteResponse {
    AttractorApiService::new_with_runtime_handler_runner_factory(
        settings,
        runtime_handler_runner_factory,
    )
    .dispatch(method, path, body)
}

/// An HTTP request; `json_body` says whether it declared a JSON media type,
/// which the routes that parse a JSON body require.
pub fn handle_attractor_request_with_options(
    method: &str,
    path: &str,
    body: &str,
    json_body: bool,
    settings: SparkSettings,
    runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
    run_event_observer: Option<attractor_runtime::RunEventObserver>,
) -> RuntimeRouteResponse {
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings,
        runtime_handler_runner_factory,
    );
    let service = match run_event_observer {
        Some(observer) => service.with_run_event_observer(observer),
        None => service,
    };
    dispatch_attractor_route(&service, method, path, body, json_body)
}

pub fn handle_preview_request(
    method: &str,
    path: &str,
    body: &str,
    config: &PreviewServiceConfig,
) -> PreviewRouteResponse {
    if method != "POST" || normalize_attractor_path(path) != "/preview" {
        return PreviewRouteResponse::json(404, json!({"detail": "Not Found"}));
    }
    let req = match serde_json::from_str::<PreviewRequest>(body) {
        Ok(req) => req,
        Err(error) => {
            return PreviewRouteResponse::json(
                400,
                json!({"detail": format!("Invalid preview request JSON: {error}")}),
            );
        }
    };
    preview_with_config(req, config)
}

fn unsupported_media_type() -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(
        415,
        json!({"detail": "Expected Content-Type: application/json."}),
    )
}

pub(crate) fn dispatch_attractor_route(
    service: &AttractorApiService,
    method: &str,
    path: &str,
    body: &str,
    json_body: bool,
) -> RuntimeRouteResponse {
    let method = method.to_ascii_uppercase();
    let (path, query) = split_attractor_path_query(path);
    match (method.as_str(), path.as_str()) {
        ("POST", "/pipelines" | "/preview" | "/api/flows") if !json_body => {
            unsupported_media_type()
        }
        ("GET", "/status") => service.get_status(),
        ("GET", "/runs") => {
            service.list_runs_for_project(query_string(&query, "project_path").as_deref())
        }
        ("POST", "/pipelines") => match serde_json::from_str::<PipelineStartRequest>(body) {
            Ok(mut req) => {
                // Only the workspace sets a run's owner conversation, from the
                // conversation that launches it.
                if let Some(context) = req.launch_context.as_mut() {
                    context.remove("context.spark_owner");
                }
                service.start_pipeline(req)
            }
            Err(error) => RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("Invalid pipeline start request JSON: {error}")}),
            ),
        },
        ("POST", "/preview") => match serde_json::from_str::<PreviewRequest>(body) {
            Ok(req) => service.preview(req),
            Err(error) => RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("Invalid preview request JSON: {error}")}),
            ),
        },
        ("GET", "/api/flows") => {
            service.list_flows(query_string(&query, "project_path").as_deref())
        }
        ("POST", "/api/flows") => match serde_json::from_str::<SaveFlowRequest>(body) {
            Ok(req) => service.save_flow(req),
            Err(error) => RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("Invalid flow save request JSON: {error}")}),
            ),
        },
        ("GET", "/api/llm-profiles") => service.list_llm_profiles(),
        ("GET", "/api/execution-placement-settings") => service.get_execution_placement_settings(),
        ("GET" | "DELETE", path) if path.starts_with("/api/flows/") => {
            let encoded = path.trim_start_matches("/api/flows/");
            let Ok(flow_name) = percent_decode_path(encoded) else {
                return RuntimeRouteResponse::json(
                    400,
                    json!({"detail": format!("Invalid flow name in path: {encoded}")}),
                );
            };
            let project_path = query_string(&query, "project_path");
            if method == "GET" {
                service.get_flow(&flow_name, project_path.as_deref())
            } else {
                service.delete_flow(&flow_name, project_path.as_deref())
            }
        }
        _ if path.starts_with("/pipelines/") => {
            dispatch_pipeline_route(service, &method, &path, &query, body, json_body)
        }
        _ => RuntimeRouteResponse::json(404, json!({"detail": "Not Found"})),
    }
}

fn normalize_attractor_path(path: &str) -> String {
    let path = path.split('?').next().unwrap_or(path);
    let path = if path == "/attractor" {
        "/"
    } else if let Some(rest) = path.strip_prefix("/attractor/") {
        return format!("/{rest}");
    } else {
        path
    };
    path.to_string()
}

fn split_attractor_path_query(path: &str) -> (String, String) {
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    (normalize_attractor_path(path), query.to_string())
}

fn dispatch_pipeline_route(
    service: &AttractorApiService,
    method: &str,
    path: &str,
    query: &str,
    body: &str,
    json_body: bool,
) -> RuntimeRouteResponse {
    let remainder = path.trim_start_matches("/pipelines/");
    let (pipeline_id, subpath) = remainder.split_once('/').unwrap_or((remainder, ""));
    if pipeline_id.trim().is_empty() {
        return RuntimeRouteResponse::json(404, json!({"detail": "Not Found"}));
    }
    let answer = subpath.starts_with("questions/") && subpath.ends_with("/answer");
    match (method, subpath) {
        ("POST", "continue" | "steer") | ("PATCH", "metadata") if !json_body => {
            unsupported_media_type()
        }
        ("POST", _) if answer && !json_body => unsupported_media_type(),
        ("GET", "") => service.get_pipeline(pipeline_id),
        ("GET", "checkpoint") => service.get_pipeline_checkpoint(pipeline_id),
        ("GET", "context") => service.get_pipeline_context(pipeline_id),
        ("GET", "result") => service.get_pipeline_result(pipeline_id),
        ("GET", "artifacts") => service.list_pipeline_artifacts(pipeline_id),
        ("GET", subpath) if subpath.starts_with("artifacts/") => {
            match percent_decode_path(subpath.strip_prefix("artifacts/").unwrap_or(subpath)) {
                Ok(artifact_path) => match query_string(query, "download").as_deref() {
                    Some("1" | "true") => {
                        service.download_pipeline_artifact(pipeline_id, &artifact_path)
                    }
                    _ => service.get_pipeline_artifact_file(pipeline_id, &artifact_path),
                },
                Err(()) => {
                    RuntimeRouteResponse::json(400, json!({"detail": "Invalid artifact path"}))
                }
            }
        }
        ("GET", "journal") => service.get_pipeline_journal(
            pipeline_id,
            query_i64(query, "limit"),
            query_i64(query, "before_sequence"),
        ),
        ("GET", subpath) if subpath.starts_with("executions/") => {
            let parts = subpath.split('/').collect::<Vec<_>>();
            if parts.len() != 4 {
                RuntimeRouteResponse::json(404, json!({"detail": "Not Found"}))
            } else {
                let node_id = percent_decode_path(parts[1]).ok();
                let identity = parts[2].split_once('-').and_then(|(stage, attempt)| {
                    Some((stage.parse::<u64>().ok()?, attempt.parse::<u64>().ok()?))
                });
                match (node_id, identity, parts[3]) {
                    (Some(node_id), Some((stage_index, attempt)), "transcript") => service
                        .get_pipeline_execution_transcript(
                            pipeline_id,
                            &node_id,
                            stage_index,
                            attempt,
                        ),
                    (Some(node_id), Some((stage_index, attempt)), "events") => service
                        .get_pipeline_execution_events(pipeline_id, &node_id, stage_index, attempt),
                    _ => RuntimeRouteResponse::json(404, json!({"detail": "Not Found"})),
                }
            }
        }
        ("GET", "events") => match query_i64_strict(
            query,
            "after_sequence",
            "after_sequence must be zero or greater",
        ) {
            Ok(after_sequence) => service.get_pipeline_events(pipeline_id, after_sequence),
            Err(detail) => RuntimeRouteResponse::json(400, json!({"detail": detail})),
        },
        ("GET", "graph-preview") => service.get_pipeline_graph_preview(
            pipeline_id,
            query_bool(query, "expand_children").unwrap_or(false),
        ),
        ("GET", "questions") => service.list_pipeline_questions(pipeline_id),
        ("POST", "continue") => match serde_json::from_str::<ContinuePipelineRequest>(body) {
            Ok(req) => service.continue_pipeline_route(pipeline_id, req),
            Err(error) => RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("Invalid pipeline continue request JSON: {error}")}),
            ),
        },
        ("POST", "retry") => service.retry_pipeline_route(pipeline_id),
        ("POST", "cancel") => service.cancel_pipeline_route(pipeline_id),
        ("POST", "steer") => match serde_json::from_str::<PipelineSteerRequest>(body) {
            Ok(req) => service.steer_pipeline_route(pipeline_id, req),
            Err(error) => RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("Invalid pipeline steer request JSON: {error}")}),
            ),
        },
        ("PATCH", "metadata") => {
            match serde_json::from_str::<PipelineMetadataUpdateRequest>(body) {
                Ok(req) => service.patch_pipeline_metadata(pipeline_id, req),
                Err(error) => RuntimeRouteResponse::json(
                    400,
                    json!({"detail": format!("Invalid pipeline metadata request JSON: {error}")}),
                ),
            }
        }
        ("POST", subpath) if answer => {
            let question_id = subpath
                .trim_start_matches("questions/")
                .trim_end_matches("/answer");
            match serde_json::from_str::<HumanAnswerRequest>(body) {
                Ok(req) => service.answer_pipeline_question(pipeline_id, question_id, req),
                Err(error) => RuntimeRouteResponse::json(
                    400,
                    json!({"detail": format!("Invalid human answer request JSON: {error}")}),
                ),
            }
        }
        _ => RuntimeRouteResponse::json(404, json!({"detail": "Not Found"})),
    }
}

fn query_i64(query: &str, key: &str) -> Option<i64> {
    query.split('&').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        (name == key).then(|| value.parse::<i64>().ok()).flatten()
    })
}

fn query_i64_strict(query: &str, key: &str, invalid_detail: &str) -> Result<Option<i64>, String> {
    for part in query.split('&') {
        if part.is_empty() {
            continue;
        }
        let Some((name, value)) = part.split_once('=') else {
            if part == key {
                return Err(invalid_detail.to_string());
            }
            continue;
        };
        if name != key {
            continue;
        }
        return value
            .parse::<i64>()
            .map(Some)
            .map_err(|_| invalid_detail.to_string());
    }
    Ok(None)
}

fn query_bool(query: &str, key: &str) -> Option<bool> {
    query.split('&').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        if name != key {
            return None;
        }
        Some(matches!(
            value.to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ))
    })
}

fn query_string(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        if name != key {
            return None;
        }
        percent_decode_path(value).ok()
    })
}

fn percent_decode_path(value: &str) -> Result<String, ()> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(());
            }
            let high = hex_value(bytes[index + 1]).ok_or(())?;
            let low = hex_value(bytes[index + 2]).ok_or(())?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| ())
}

fn hex_value(value: u8) -> Option<u8> {
    match value {
        b'0'..=b'9' => Some(value - b'0'),
        b'a'..=b'f' => Some(value - b'a' + 10),
        b'A'..=b'F' => Some(value - b'A' + 10),
        _ => None,
    }
}
