use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use attractor_core::{
    normalize_flow_ref, FlowDefinition, FlowDefinitionError, FlowDiagnostic, NodeConfig,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use thiserror::Error;

use crate::flow_files::{has_flow_files, read_flow_dir, FLOW_FILE};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{detail}")]
pub struct FlowSourceError {
    status_code: u16,
    detail: String,
    diagnostics: Vec<FlowDiagnostic>,
    /// The flow file the error is in, when it is one file's.
    file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NamedFlowSource {
    pub name: String,
    pub path: PathBuf,
    pub flow: FlowDefinition,
}

impl FlowSourceError {
    pub fn new(status_code: u16, detail: impl Into<String>) -> Self {
        Self {
            status_code,
            detail: detail.into(),
            diagnostics: Vec::new(),
            file: None,
        }
    }

    /// The same error, located in the flow file `file`.
    pub fn in_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    pub fn file(&self) -> Option<&str> {
        self.file.as_deref()
    }

    pub fn status_code(&self) -> u16 {
        self.status_code
    }

    pub fn detail(&self) -> &str {
        &self.detail
    }

    pub fn diagnostics(&self) -> &[FlowDiagnostic] {
        &self.diagnostics
    }

    /// The same error with `detail` replaced.
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = detail.into();
        self
    }
}

pub fn normalize_flow_name(flow_name: &str) -> Result<String, FlowSourceError> {
    let raw_name = flow_name.trim().replace('\\', "/");
    if raw_name.is_empty() {
        return Err(FlowSourceError::new(400, "Flow name is required."));
    }
    if raw_name.ends_with('/') {
        return Err(FlowSourceError::new(
            400,
            "Flow name must not end with '/'.",
        ));
    }
    if raw_name.starts_with('/') {
        return Err(path_safety_error());
    }

    let mut parts = Vec::new();
    for part in raw_name.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." {
            return Err(path_safety_error());
        }
        parts.push(part.to_string());
    }
    if parts.is_empty() {
        return Err(path_safety_error());
    }

    let leaf_name = parts.last().map(String::as_str).unwrap_or_default();
    if leaf_name.ends_with(".yaml") || leaf_name.ends_with(".yml") || leaf_name.ends_with(".md") {
        return Err(FlowSourceError::new(
            400,
            "Flow names name a flow directory; drop the file extension.",
        ));
    }

    Ok(parts.join("/"))
}

/// The ordered roots flows, roles, model profiles and playbooks resolve through: the
/// project's definitions (`<project>/.spark/definitions`), then user-level
/// definitions (`$SPARK_HOME/definitions`), then the bundled library
/// (`$SPARK_HOME/bundled`). Each root holds `flows/`, `roles/`, `model-profiles/` and
/// `playbooks/`; a higher layer replaces a lower one of the same name. Reads
/// never create anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowRoots {
    pub org: Option<PathBuf>,
    pub user: Option<PathBuf>,
    pub bundled: PathBuf,
}

/// Where a resolved flow directory sits: `layer` is `org`, `user`, or `bundled`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFlowDir {
    pub layer: &'static str,
    pub name: String,
    pub path: PathBuf,
}

/// A run's `artifacts/flow/files.json`: the SHA-256 of every file the flow
/// used (`org/...`, `user/...`, or `bundled/...`), Spark's version, and the
/// flow's named sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowManifest {
    pub files: BTreeMap<String, String>,
    /// Node ids of each named session in the flow as launched.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sessions: BTreeMap<String, Vec<String>>,
    pub spark_version: String,
}

pub const ORG_LAYER: &str = "org";
pub const USER_LAYER: &str = "user";
pub const BUNDLED_LAYER: &str = "bundled";

impl FlowRoots {
    /// The roots for `project` (none: bundled only) over `bundled`.
    pub fn new(bundled: impl Into<PathBuf>, project: Option<&Path>) -> Self {
        Self {
            org: project.map(spark_common::project::definitions_dir),
            user: None,
            bundled: bundled.into(),
        }
    }

    /// Sets the user-level definitions layer (`$SPARK_HOME/definitions`),
    /// resolved after the project's definitions and before `bundled`.
    pub fn with_user(mut self, user: impl Into<PathBuf>) -> Self {
        self.user = Some(user.into());
        self
    }

    /// The user root when it is distinct from `org` (for example, Home with
    /// default `~/.spark` shares one `.spark/definitions` directory).
    pub fn distinct_user(&self) -> Option<&Path> {
        self.user.as_deref().filter(|user| {
            !self
                .org
                .as_deref()
                .is_some_and(|org| same_root_dir(org, user))
        })
    }

    fn layers(&self) -> impl Iterator<Item = (&'static str, &Path)> {
        self.org
            .as_deref()
            .map(|org| (ORG_LAYER, org))
            .into_iter()
            .chain(self.distinct_user().map(|user| (USER_LAYER, user)))
            .chain(std::iter::once((BUNDLED_LAYER, self.bundled.as_path())))
    }

    /// `<org>/flows/<name>`, where saves write; None without a project.
    pub fn org_flow_path(&self, flow_name: &str) -> Result<Option<PathBuf>, FlowSourceError> {
        let name = normalize_flow_name(flow_name)?;
        Ok(self
            .org
            .as_deref()
            .map(|org| join_name(&org.join("flows"), &name)))
    }

    /// The first flow directory named `flow_name`, if any root has one. A
    /// project or user copy that lost its `flow.md` still counts: loading it
    /// reports the problem instead of resolving past it to a lower layer.
    pub fn find_flow(&self, flow_name: &str) -> Result<Option<ResolvedFlowDir>, FlowSourceError> {
        let name = normalize_flow_name(flow_name)?;
        Ok(self.layers().find_map(|(layer, root)| {
            let path = join_name(&root.join("flows"), &name);
            (path.join(FLOW_FILE).is_file() || (layer != BUNDLED_LAYER && has_flow_files(&path)))
                .then(|| ResolvedFlowDir {
                    layer,
                    name: name.clone(),
                    path,
                })
        }))
    }

    /// Like [`Self::find_flow`], but a missing flow is a 404.
    pub fn resolve_flow(&self, flow_name: &str) -> Result<ResolvedFlowDir, FlowSourceError> {
        self.find_flow(flow_name)?.ok_or_else(|| {
            FlowSourceError::new(404, format!("Flow not found: {}", flow_name.trim()))
        })
    }

    /// Names of every flow in any root, each once, sorted.
    pub fn list_flow_names(&self) -> Result<Vec<String>, FlowSourceError> {
        let mut names = BTreeSet::new();
        for (_, root) in self.layers() {
            names.extend(list_flow_names(&root.join("flows"))?);
        }
        Ok(names.into_iter().collect())
    }

    /// The named flow in its authored form (roles referenced, not merged).
    pub fn read_named_flow_source(
        &self,
        flow_name: &str,
    ) -> Result<NamedFlowSource, FlowSourceError> {
        let resolved = self.resolve_flow(flow_name)?;
        let flow = read_flow_dir(&resolved.path)?;
        Ok(NamedFlowSource {
            name: resolved.name,
            path: resolved.path,
            flow,
        })
    }

    /// The first role file named `name`: its manifest key and text. A role
    /// file that resolves outside its root (a symlink out) is not read.
    pub fn role_text(&self, name: &str) -> Result<(String, String), String> {
        self.markdown_text("roles", name).ok_or_else(|| {
            format!(
                "unknown role '{name}' (no roles/{name}.md in the project, user, or bundled definitions)"
            )
        })
    }

    /// Names of every role in any root, each once, sorted.
    pub fn list_role_names(&self) -> BTreeSet<String> {
        self.markdown_names("roles")
    }

    pub fn list_model_profile_names(&self) -> BTreeSet<String> {
        self.markdown_names("model-profiles")
    }

    pub fn model_profile_text(&self, name: &str) -> Result<(String, String), String> {
        if !attractor_core::flow_definition::valid_id(name) {
            return Err(format!("invalid model profile name '{name}'"));
        }
        // A broken project override cannot silently select a lower layer's model.
        let file = format!("model-profiles/{name}.md");
        for (layer, root) in self.layers() {
            let path = root.join(&file);
            let error = |e| format!("{layer}/{file}: {e}");
            match path.symlink_metadata() {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                other => {
                    other.map_err(error)?;
                }
            }
            let real = path.canonicalize().map_err(error)?;
            if !real.starts_with(root.canonicalize().map_err(error)?) || !real.is_file() {
                return Err(format!(
                    "{layer}/{file} must be a file inside its definitions root"
                ));
            }
            return Ok((
                format!("{layer}/{file}"),
                fs::read_to_string(real).map_err(error)?,
            ));
        }
        Err(format!("unknown model profile '{name}' (no {file} in the project, user, or bundled definitions)"))
    }

    fn markdown_names(&self, dir: &str) -> BTreeSet<String> {
        self.layers()
            .filter_map(|(_, root)| fs::read_dir(root.join(dir)).ok())
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().to_string();
                let stem = name.strip_suffix(".md")?.to_string();
                let valid =
                    !stem.is_empty() && !stem.contains(['/', '\\']) && !stem.starts_with('.');
                (entry.path().is_file() && valid).then_some(stem)
            })
            .collect()
    }

    /// The first playbook file named `name`, as [`Self::role_text`] reads roles.
    pub fn playbook_text(&self, name: &str) -> Option<(String, String)> {
        self.markdown_text("playbooks", name)
    }

    /// Names of every playbook in any root, each once, sorted.
    pub fn list_playbook_names(&self) -> BTreeSet<String> {
        self.layers()
            .filter_map(|(_, root)| fs::read_dir(root.join("playbooks")).ok())
            .flatten()
            .filter_map(|entry| {
                Some(
                    entry
                        .ok()?
                        .file_name()
                        .to_str()?
                        .strip_suffix(".md")?
                        .to_string(),
                )
            })
            .collect()
    }

    /// The first `<dir>/<name>.md` in any root: its manifest key and text.
    /// A file that resolves outside its root (a symlink out) is not read.
    fn markdown_text(&self, dir: &str, name: &str) -> Option<(String, String)> {
        if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
            return None;
        }
        let file = format!("{name}.md");
        self.layers().find_map(|(layer, root)| {
            let real = root.join(dir).join(&file).canonicalize().ok()?;
            if !real.starts_with(root.canonicalize().ok()?) {
                return None;
            }
            fs::read_to_string(real)
                .ok()
                .map(|text| (format!("{layer}/{dir}/{file}"), text))
        })
    }
}

/// The flow name a subflow's `flow_ref` names: relative to the directory
/// holding the parent flow (`parent_flow_name`). The name then resolves
/// through the roots, so a project copy of a bundled child wins. None for a
/// ref that is absolute or climbs out.
pub fn flow_ref_name(parent_flow_name: Option<&str>, flow_ref: &str) -> Option<String> {
    let flow_ref = normalize_flow_ref(flow_ref)?;
    let parent_dir = parent_flow_name
        .and_then(|name| normalize_flow_name(name).ok())
        .and_then(|name| name.rsplit_once('/').map(|(dir, _)| dir.to_string()));
    normalize_flow_name(&match parent_dir {
        Some(dir) => format!("{dir}/{flow_ref}"),
        None => flow_ref,
    })
    .ok()
}

fn same_root_dir(left: &Path, right: &Path) -> bool {
    left == right
        || matches!(
            (left.canonicalize(), right.canonicalize()),
            (Ok(left), Ok(right)) if left == right
        )
}

fn join_name(root: &Path, name: &str) -> PathBuf {
    name.split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

fn flow_name_from_path(flows_dir: &Path, flow_path: &Path) -> Option<String> {
    let parts = flow_path
        .strip_prefix(flows_dir)
        .ok()?
        .components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(part.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// Names of every flow directory (one containing `flow.md`) under
/// `flows_dir`; a missing directory has none. A symlinked directory counts
/// only if it resolves inside `flows_dir` and not to a directory being
/// listed, so listing never leaves the root or loops.
fn list_flow_names(flows_dir: &Path) -> Result<Vec<String>, FlowSourceError> {
    fn collect(
        root: &Path,
        dir: &Path,
        ancestors: &mut Vec<PathBuf>,
        paths: &mut Vec<PathBuf>,
    ) -> std::io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let hidden = path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('.'));
            if hidden || !path.is_dir() {
                continue;
            }
            let Ok(real) = path.canonicalize() else {
                continue;
            };
            if !real.starts_with(root) || ancestors.contains(&real) {
                continue;
            }
            if path.join(FLOW_FILE).is_file() {
                paths.push(path);
            } else {
                ancestors.push(real);
                collect(root, &path, ancestors, paths)?;
                ancestors.pop();
            }
        }
        Ok(())
    }
    if !flows_dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths = Vec::new();
    flows_dir
        .canonicalize()
        .and_then(|root| collect(&root, flows_dir, &mut vec![root.clone()], &mut paths))
        .map_err(|source| {
            FlowSourceError::new(
                500,
                format!(
                    "Unable to list flows directory {}: {source}",
                    flows_dir.display()
                ),
            )
        })?;
    Ok(paths
        .iter()
        .filter_map(|path| flow_name_from_path(flows_dir, path))
        .collect())
}

/// A flow received as JSON (an editor save, a preview, a run snapshot),
/// validated and normalized.
pub fn validated_flow(flow: FlowDefinition) -> Result<FlowDefinition, FlowSourceError> {
    validate_flow_definition(&flow)?;
    Ok(flow.normalize())
}

pub fn validate_flow_definition(flow: &FlowDefinition) -> Result<(), FlowDefinitionError> {
    flow.validate()?;
    let diagnostics: Vec<_> = crate::validate_graph(&flow.to_runtime_dot_graph())
        .into_iter()
        .filter(|d| d.rule_id == "reasoning_controls")
        .map(|d| FlowDiagnostic {
            rule_id: d.rule_id,
            message: d.message,
            node_id: d.node_id,
            edge: None,
            decision: None,
            node_label: None,
        })
        .collect();
    if !diagnostics.is_empty() {
        return Err(FlowDefinitionError {
            count: diagnostics.len(),
            detail: diagnostics
                .iter()
                .map(|d| d.message.clone())
                .collect::<Vec<_>>()
                .join("; "),
            diagnostics,
        });
    }
    Ok(())
}

/// Checks every subflow and map node against its effective child, resolved
/// project first then bundled, recursively: the child must exist, be valid,
/// not recurse, and for subflows its terminal result names must equal
/// `config.results` keys.
pub fn validate_flow_children(
    roots: &FlowRoots,
    flow_name: Option<&str>,
    flow: &FlowDefinition,
) -> Result<(), FlowDefinitionError> {
    let mut stack = flow_name
        .and_then(|name| normalize_flow_name(name).ok())
        .into_iter()
        .collect::<Vec<_>>();
    let mut diagnostics = Vec::new();
    child_diagnostics(roots, flow_name, flow, &mut stack, &mut diagnostics);
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(FlowDefinitionError::from_diagnostics(diagnostics))
    }
}

fn child_diagnostics(
    roots: &FlowRoots,
    flow_name: Option<&str>,
    flow: &FlowDefinition,
    stack: &mut Vec<String>,
    diagnostics: &mut Vec<FlowDiagnostic>,
) {
    for (node_id, node) in &flow.nodes {
        let (flow_ref, results) = match node.config.as_ref() {
            Some(NodeConfig::Subflow {
                flow_ref, results, ..
            }) => (flow_ref.as_str(), Some(results)),
            Some(NodeConfig::Map { flow_ref, .. }) => (flow_ref.as_str(), None),
            _ => continue,
        };
        let Some(child_name) = flow_ref_name(flow_name, flow_ref) else {
            continue;
        };
        let kind = node.kind.as_str();
        let mut problem = |message: String| {
            diagnostics.push(FlowDiagnostic {
                rule_id: "subflow_child".to_string(),
                message: format!("{node_id}.md: {kind} '{child_name}': {message}"),
                node_id: Some(node_id.clone()),
                edge: None,
                decision: None,
                node_label: None,
            });
        };
        if stack.contains(&child_name) {
            problem(format!("recursive reference ({})", stack.join(" -> ")));
            continue;
        }
        let child = match roots
            .resolve_flow(&child_name)
            .and_then(|resolved| read_flow_dir(&resolved.path))
        {
            Ok(child) => child,
            Err(error) => {
                problem(error.detail().to_string());
                continue;
            }
        };
        if let Some(results) = results {
            let child_results = child.terminal_results();
            for name in child_results.keys() {
                if !results.contains_key(name) {
                    problem(format!("config.results does not map child result '{name}'"));
                }
            }
            for name in results.keys() {
                if !child_results.contains_key(name) {
                    problem(format!(
                        "config.results maps '{name}', which the child never returns"
                    ));
                }
            }
        }
        stack.push(child_name.clone());
        child_diagnostics(roots, Some(&child_name), &child, stack, diagnostics);
        stack.pop();
    }
}

fn path_safety_error() -> FlowSourceError {
    FlowSourceError::new(
        400,
        "Flow name must be a relative path inside the flows directory.",
    )
}

impl From<FlowDefinitionError> for FlowSourceError {
    fn from(error: FlowDefinitionError) -> Self {
        Self {
            status_code: 422,
            detail: error.to_string(),
            diagnostics: error.diagnostics,
            file: None,
        }
    }
}

/// The preview of a flow that loaded: its canonical form, graph view and
/// diagnostics, as the API and CLI report it.
pub fn flow_preview_payload(flow: &FlowDefinition, child_previews: Value) -> Value {
    let diagnostics = flow_diagnostics_payload(&flow.diagnostics());
    let graph = flow_preview_graph(flow, child_previews.clone());
    json!({
        "status": if diagnostics.is_empty() { "ok" } else { "validation_error" },
        "flow": flow.to_canonical_json_value(),
        "nodes": graph["nodes"],
        "edges": graph["edges"],
        "graph": graph,
        "diagnostics": diagnostics,
        "errors": diagnostics,
        "child_previews": child_previews,
    })
}

/// A flow's graph view: its nodes, derived edges and metadata.
pub fn flow_preview_graph(flow: &FlowDefinition, child_previews: Value) -> Value {
    let nodes = flow
        .nodes
        .iter()
        .map(|(node_id, node)| {
            json!({
                "id": node_id,
                "label": node.label,
                "kind": node.kind,
                "description": node.description,
                "config": node.config,
                "runtime": node.runtime,
                "contracts": node.contracts,
                "manager": node.manager,
                "retry": node.retry,
                "execution": node.execution,
                "ui": node.ui,
                "extensions": node.extensions,
            })
        })
        .collect::<Vec<_>>();
    let edges = flow
        .edges()
        .into_iter()
        .map(|edge| {
            json!({
                "source": edge.from,
                "target": edge.to,
                "from": edge.from,
                "to": edge.to,
                "kind": edge.kind,
                "decision": edge.decision,
                "description": edge.description,
                "label": edge.label,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "id": flow.id,
        "title": flow.title,
        "description": flow.description,
        "goal": flow.goal,
        "nodes": nodes,
        "edges": edges,
        "metadata": flow.metadata,
        "child_previews": child_previews,
    })
}

/// The report of a flow that failed to load or validate. An error without
/// diagnostics reports its detail as the one diagnostic.
pub fn flow_validation_error_payload(error: &FlowSourceError) -> Value {
    let diagnostics = if error.diagnostics().is_empty() {
        vec![json!({
            "rule": "flow_definition",
            "rule_id": "flow_definition",
            "severity": "error",
            "message": error.detail(),
            "line": 0,
            "node": null,
            "node_id": null,
            "file": error.file(),
        })]
    } else {
        flow_diagnostics_payload(error.diagnostics())
    };
    json!({
        "status": "validation_error",
        "error": error.detail(),
        "diagnostics": diagnostics,
        "errors": diagnostics,
    })
}

pub fn flow_diagnostics_payload(diagnostics: &[FlowDiagnostic]) -> Vec<Value> {
    diagnostics
        .iter()
        .map(|diagnostic| {
            json!({
                "rule": diagnostic.rule_id,
                "rule_id": diagnostic.rule_id,
                "severity": "error",
                "message": diagnostic.message,
                "line": 0,
                "node": diagnostic.node_id,
                "node_id": diagnostic.node_id,
                "node_label": diagnostic.node_label,
                "edge": diagnostic.edge,
                "decision": diagnostic.decision,
                // A node's problems are in its file.
                "file": diagnostic.node_id.as_ref().map(|node_id| format!("{node_id}.md")),
            })
        })
        .collect()
}
