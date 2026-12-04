//! Flow routes: list, read, save, delete and preview a project's flows.

use std::fs;
use std::path::{Path, PathBuf};

use attractor_core::FlowDefinition;
use attractor_dsl::{
    assemble_flow_files, flow_file_list, resolve_flow_roles, validated_flow, write_flow_dir,
    write_flow_files, FlowFileText, FlowRoots, FlowSourceError, BUNDLED_LAYER, FLOW_FILE,
    USER_LAYER,
};
use serde_json::json;

use super::AttractorApiService;
use crate::preview::preview_with_config;
use crate::types::{
    trimmed_option, PreviewRequest, PreviewServiceConfig, RuntimeRouteResponse, SaveFlowRequest,
};

impl AttractorApiService {
    pub fn preview(&self, req: PreviewRequest) -> RuntimeRouteResponse {
        let roots = self.flow_roots(req.project_path.as_deref());
        let response = preview_with_config(req, &PreviewServiceConfig { roots: Some(roots) });
        RuntimeRouteResponse {
            status_code: response.status_code,
            content_type: response.content_type,
            body: response.body,
            download: None,
        }
    }

    pub fn list_flows(&self, project_path: Option<&str>) -> RuntimeRouteResponse {
        match self.flow_roots(project_path).list_flow_names() {
            Ok(names) => RuntimeRouteResponse::json(200, json!(names)),
            Err(error) => flow_source_error_response(error),
        }
    }

    /// A flow's files with their exact text, the flow they assemble into
    /// (authored form: roles referenced, not merged), and its layer. Files
    /// that don't assemble answer 422 with their problems, as a refused save
    /// does.
    pub fn get_flow(&self, name: &str, project_path: Option<&str>) -> RuntimeRouteResponse {
        let loaded = self
            .flow_roots(project_path)
            .resolve_flow(name)
            .and_then(|resolved| {
                let texts = attractor_dsl::read_flow_dir_texts(&resolved.path)?;
                let flow = assemble_flow_files(&texts)?;
                Ok((resolved, texts, flow))
            });
        match loaded {
            Ok((resolved, texts, flow)) => {
                // JSON objects here sort their keys, so each step's routes also
                // come as a list in the order written, the order a gate offers them.
                let route_order = flow
                    .nodes
                    .iter()
                    .filter(|(_, node)| node.routes.len() > 1)
                    .map(|(node_id, node)| {
                        (
                            node_id.clone(),
                            json!(node.routes.keys().collect::<Vec<_>>()),
                        )
                    })
                    .collect::<serde_json::Map<_, _>>();
                RuntimeRouteResponse::json(
                    200,
                    json!({
                        "name": resolved.name,
                        "layer": resolved.layer,
                        "files": flow_file_list(texts),
                        "flow": flow,
                        "route_order": route_order,
                    }),
                )
            }
            Err(error) if error.status_code() == 422 => flow_definition_error_response(error),
            Err(error) => flow_source_error_response(error),
        }
    }

    pub fn save_flow(&self, req: SaveFlowRequest) -> RuntimeRouteResponse {
        let _references =
            match spark_storage::settings::lock_profile_references(&self.settings.config_dir) {
                Ok(lock) => lock,
                Err(error) => {
                    return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}))
                }
            };
        let Some(project_path) = trimmed_option(req.project_path.as_deref()) else {
            return RuntimeRouteResponse::json(
                400,
                json!({"detail": "project_path is required: saves write into a project's definitions."}),
            );
        };
        let roots = self.flow_roots(Some(&project_path));
        let deleted = req.deleted_files;
        let (flow, files) = match (req.flow, req.files) {
            (Some(flow), None) if deleted.is_empty() => match validated_flow(flow) {
                Ok(flow) => (flow, None),
                Err(error) => return flow_definition_error_response(error),
            },
            (None, Some(files)) => match overlay_flow_files(&roots, &req.name, &files, &deleted) {
                Ok(flow) => (flow, Some(files)),
                Err(error) if error.status_code() == 422 => {
                    return flow_definition_error_response(error)
                }
                Err(error) => return flow_source_error_response(error),
            },
            _ => {
                return RuntimeRouteResponse::json(
                    400,
                    json!({"detail": "A flow save takes exactly one of flow or files, and deleted_files only with files."}),
                )
            }
        };
        // Validate the resolved form, so role-provided profiles are checked too.
        let resolved = match resolve_flow_roles(&flow, &roots) {
            Ok(resolved) => resolved,
            Err(error) => return flow_definition_error_response(error),
        };
        if let Err(error) = attractor_dsl::validate_flow_children(&roots, Some(&req.name), &flow) {
            return flow_definition_error_response(error.into());
        }
        if let Err(error) = spark_storage::settings::validate_profile_references(
            &self.settings.config_dir,
            &json!({"flow": resolved.0, "roles": resolved.1}),
        ) {
            return RuntimeRouteResponse::json(400, json!({"detail": error.to_string()}));
        }
        save_flow_request(&roots, req.name, |dir| match &files {
            Some(files) => write_flow_files(dir, files, &deleted),
            None => write_flow_dir(dir, &flow).map(|_| ()),
        })
    }

    /// Deletes a project's copy of a flow, which reverts it to the user or
    /// bundled flow of the same name if there is one. User and bundled flows
    /// are not deleted from a project.
    pub fn delete_flow(&self, name: &str, project_path: Option<&str>) -> RuntimeRouteResponse {
        let roots = self.flow_roots(project_path);
        let resolved = match roots.resolve_flow(name) {
            Ok(resolved) => resolved,
            Err(error) => return flow_source_error_response(error),
        };
        if resolved.layer == BUNDLED_LAYER {
            return RuntimeRouteResponse::json(
                409,
                json!({"detail": format!("{} is a bundled flow; bundled flows cannot be deleted.", resolved.name)}),
            );
        }
        if resolved.layer == USER_LAYER {
            return RuntimeRouteResponse::json(
                409,
                json!({"detail": format!("{} is a user flow; user flows cannot be deleted from a project.", resolved.name)}),
            );
        }
        // Only a real directory inside `<definitions>/flows` is deleted: no
        // symlinked flow, and no symlinked namespace or flows root leading out.
        let definitions = roots.org.clone().unwrap_or_default();
        let contained = resolved.path.parent().is_some_and(|parent| {
            match (parent.canonicalize(), definitions.canonicalize()) {
                (Ok(parent), Ok(definitions)) => parent.starts_with(definitions.join("flows")),
                _ => false,
            }
        }) && fs::symlink_metadata(&resolved.path).is_ok_and(|meta| meta.is_dir());
        if !contained {
            return RuntimeRouteResponse::json(
                400,
                json!({"detail": format!("{} leads outside the project's flows.", resolved.name)}),
            );
        }
        // Moving the copy into a fresh directory beside it deletes it at
        // once; removing it from there may then fail without undoing that.
        let parent = resolved.path.parent().unwrap_or(Path::new("."));
        let staging = match stage_for_deletion(parent) {
            Ok(staging) => staging,
            Err(error) => return RuntimeRouteResponse::json(500, json!({"detail": error})),
        };
        if let Err(error) = fs::rename(&resolved.path, staging.join("flow")) {
            let _ = fs::remove_dir(&staging);
            return RuntimeRouteResponse::json(500, json!({"detail": error.to_string()}));
        }
        if let Err(error) = fs::remove_dir_all(&staging) {
            eprintln!(
                "Deleted flow {} is left at {}: {error}",
                resolved.name,
                staging.display()
            );
        }
        RuntimeRouteResponse::json(200, json!({"status": "deleted"}))
    }
}

/// Writes the changed files of a flow into the project's definitions.
/// Saving a bundled flow the project lacks first copies it there.
fn save_flow_request(
    roots: &FlowRoots,
    name: String,
    write: impl FnOnce(&Path) -> std::result::Result<(), FlowSourceError>,
) -> RuntimeRouteResponse {
    let name = match attractor_dsl::normalize_flow_name(&name) {
        Ok(name) => name,
        Err(error) => return flow_source_error_response(error),
    };
    let flows_dir = roots
        .org
        .as_ref()
        .expect("roots for a project have an org")
        .join("flows");
    let flow_path = match roots.org_flow_path(&name) {
        Ok(Some(path)) => path,
        Ok(None) => unreachable!("roots for a project have an org"),
        Err(error) => return flow_source_error_response(error),
    };
    // A flow directory holds only its own files: never turn a folder of
    // flows into a flow, or nest a flow inside another.
    let folder_of_flows = !flow_path.join(FLOW_FILE).is_file()
        && fs::read_dir(&flow_path).is_ok_and(|mut entries| entries.next().is_some());
    let inside_flow = flow_path
        .ancestors()
        .skip(1)
        .take_while(|dir| *dir != flows_dir)
        .any(|dir| dir.join(FLOW_FILE).is_file());
    if folder_of_flows || inside_flow {
        return RuntimeRouteResponse::json(
            409,
            json!({"detail": format!("{name} is not a flow directory: it holds other flows or sits inside one.")}),
        );
    }
    // The first save of a user or bundled flow edits a project copy of it.
    if !flow_path.join(FLOW_FILE).is_file() {
        let base = FlowRoots {
            org: None,
            user: roots.user.clone(),
            bundled: roots.bundled.clone(),
        }
        .find_flow(&name)
        .ok()
        .flatten();
        if let Some(base) = base {
            if let Err(error) = copy_flow_files(&base.path, &flow_path) {
                return RuntimeRouteResponse::json(500, json!({"detail": error}));
            }
        }
    }
    if let Err(error) = write(&flow_path) {
        return flow_source_error_response(error);
    }
    RuntimeRouteResponse::json(
        200,
        json!({
            "status": "saved",
            "name": name,
        }),
    )
}

/// The flow `files` make when laid over the current files of the flow
/// `name`, less its `deleted` node files. A file the flow lacks is a new
/// node file, named as a plain `<node>.md` in the flow's directory.
fn overlay_flow_files(
    roots: &FlowRoots,
    name: &str,
    files: &[FlowFileText],
    deleted: &[String],
) -> std::result::Result<FlowDefinition, FlowSourceError> {
    let mut texts = attractor_dsl::read_flow_dir_texts(&roots.resolve_flow(name)?.path)?;
    for file in deleted {
        if file == FLOW_FILE || texts.remove(file).is_none() {
            return Err(FlowSourceError::new(
                422,
                format!("{file} is not a node file of flow {name}, so it can't be deleted."),
            ));
        }
    }
    for file in files {
        if let Some(text) = texts.get_mut(&file.name) {
            text.clone_from(&file.content);
            continue;
        }
        let plain = file.name.len() > ".md".len()
            && file.name.ends_with(".md")
            && !file.name.starts_with('.')
            && !file.name.contains(['/', '\\'])
            && !attractor_dsl::RESERVED_FILES.contains(&file.name.as_str());
        if !plain {
            return Err(FlowSourceError::new(
                422,
                format!(
                    "{} can't be a file of flow {name}: name a node file <node>.md, such as review.md.",
                    file.name
                ),
            ));
        }
        // Case-insensitive filesystems would write it over its namesake.
        if texts
            .keys()
            .any(|existing| existing.eq_ignore_ascii_case(&file.name))
        {
            return Err(FlowSourceError::new(
                422,
                format!("Flow {name} already has a file named {}.", file.name),
            ));
        }
        texts.insert(file.name.clone(), file.content.clone());
    }
    assemble_flow_files(&texts)
}

/// A new, empty `.spark-deleting-*` directory in `parent`, on the deleted
/// flow's filesystem and skipped by flow enumeration, kept when its handle
/// drops.
fn stage_for_deletion(parent: &Path) -> std::result::Result<PathBuf, String> {
    tempfile::Builder::new()
        .prefix(".spark-deleting-")
        .tempdir_in(parent)
        .map(tempfile::TempDir::keep)
        .map_err(|error| format!("Unable to stage in {}: {error}", parent.display()))
}

/// Makes `target`'s flow files exactly `source`'s: copies each and removes
/// any other flow file.
fn copy_flow_files(source: &Path, target: &Path) -> std::result::Result<(), String> {
    let texts =
        attractor_dsl::read_flow_dir_texts(source).map_err(|error| error.detail().to_string())?;
    fs::create_dir_all(target).map_err(|error| error.to_string())?;
    for entry in fs::read_dir(target).map_err(|error| error.to_string())? {
        let path = entry.map_err(|error| error.to_string())?.path();
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        if file.ends_with(".md")
            && !texts.contains_key(file.as_ref())
            && !attractor_dsl::RESERVED_FILES.contains(&file.as_ref())
            && path.is_file()
        {
            fs::remove_file(&path).map_err(|error| error.to_string())?;
        }
    }
    texts.into_iter().try_for_each(|(file, text)| {
        fs::write(target.join(file), text).map_err(|error| error.to_string())
    })
}

fn flow_definition_error_response(error: FlowSourceError) -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(
        422,
        json!({
            "detail": attractor_dsl::flow_validation_error_payload(&error)
        }),
    )
}

fn flow_source_error_response(error: FlowSourceError) -> RuntimeRouteResponse {
    RuntimeRouteResponse::json(error.status_code(), json!({"detail": error.detail()}))
}
