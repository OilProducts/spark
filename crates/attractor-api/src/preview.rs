//! Flow previews: a flow's graph payload, with its subflows expanded on request.

use attractor_core::{FlowDefinition, NodeConfig};
use attractor_dsl::{flow_ref_name, validated_flow, FlowRoots, FlowSourceError};
use serde_json::{json, Value};

use crate::types::{PreviewRequest, PreviewRouteResponse, PreviewServiceConfig};

pub fn preview(req: PreviewRequest) -> PreviewRouteResponse {
    preview_with_config(req, &PreviewServiceConfig::default())
}

pub fn preview_with_roots(req: PreviewRequest, roots: &FlowRoots) -> PreviewRouteResponse {
    preview_with_config(
        req,
        &PreviewServiceConfig {
            roots: Some(roots.clone()),
        },
    )
}

pub fn preview_with_config(
    req: PreviewRequest,
    config: &PreviewServiceConfig,
) -> PreviewRouteResponse {
    let flow = match (req.flow, req.flow_name.as_deref(), config.roots.as_ref()) {
        (Some(flow), _, _) => validated_flow(flow),
        (None, Some(name), Some(roots)) => {
            roots.read_named_flow_source(name).map(|source| source.flow)
        }
        (None, Some(_), None) => Err(FlowSourceError::new(
            400,
            "Previewing a saved flow needs flow roots.",
        )),
        (None, None, _) => {
            return PreviewRouteResponse::json(
                400,
                json!({"detail": "A preview takes flow, or flow_name to preview a saved flow."}),
            )
        }
    };
    // Check the same references as a save, keeping the authored form for the editor.
    let flow = match (flow, config.roots.as_ref()) {
        (Ok(flow), Some(roots)) => attractor_dsl::resolve_flow_references(&flow, roots)
            .and_then(|_| {
                attractor_dsl::validate_flow_children(roots, req.flow_name.as_deref(), &flow)
                    .map_err(FlowSourceError::from)
            })
            .map(|_| flow),
        (flow, _) => flow,
    };
    match flow {
        Ok(flow) => PreviewRouteResponse::json(
            200,
            attractor_dsl::flow_preview_payload(
                &flow,
                child_preview_map(
                    &flow,
                    req.flow_name.as_deref(),
                    req.expand_children,
                    config.roots.as_ref(),
                ),
            ),
        ),
        Err(error) => {
            PreviewRouteResponse::json(200, attractor_dsl::flow_validation_error_payload(&error))
        }
    }
}

/// A preview response reporting a flow that failed to load.
pub fn flow_source_error_preview(error: &FlowSourceError) -> PreviewRouteResponse {
    PreviewRouteResponse::json(200, attractor_dsl::flow_validation_error_payload(error))
}

pub(crate) fn child_preview_map(
    flow: &FlowDefinition,
    parent_flow_name: Option<&str>,
    expand_children: bool,
    roots: Option<&FlowRoots>,
) -> Value {
    if !expand_children {
        return json!({});
    }
    let Some(roots) = roots else {
        return json!({});
    };

    let mut previews = serde_json::Map::new();
    for (node_id, node) in &flow.nodes {
        let Some(NodeConfig::Subflow { flow_ref, .. } | NodeConfig::Map { flow_ref, .. }) =
            node.config.as_ref()
        else {
            continue;
        };
        let Some(child_name) = flow_ref_name(parent_flow_name, flow_ref) else {
            continue;
        };
        let Ok(source) = roots.read_named_flow_source(&child_name) else {
            continue;
        };
        previews.insert(
            node_id.clone(),
            json!({
                "flow_name": source.name,
                "flow_path": source.path,
                "flow_label": if source.flow.title.is_empty() { source.name.clone() } else { source.flow.title.clone() },
                "read_only": true,
                "provenance": "derived_child_preview",
                "graph": attractor_dsl::flow_preview_graph(&source.flow, json!({})),
            }),
        );
    }
    Value::Object(previews)
}
