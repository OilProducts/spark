//! Per-node flow directories in the Open Knowledge Format (OKF) v0.2 layout.
//!
//! A flow is a directory holding `flow.md` (`type: Flow`, body = goal) and one
//! `<node_id>.md` per node (`type: <node kind>`, frontmatter = config and the
//! node's outgoing `routes`, body = prompt or command). Roles live in
//! `roles/<name>.md` (`type: Role`, body = persona) and are resolved for
//! `agent_task` nodes only by [`resolve_flow_references`].

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::RwLock;

use attractor_core::{
    ExecutionConfig, FlowDefaults, FlowDefinition, FlowDefinitionError, FlowDiagnostic,
    FlowExecutionLock, FlowInput, FlowMetadata, FlowNode, FlowRoute, IndexMap, ManagerLoopConfig,
    NodeConfig, NodeContracts, NodeKind, NodeRuntimeConfig, RetryConfig, UiConfig,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::flow_sources::{
    validate_flow_children, validate_flow_definition, FlowManifest, FlowRoots, FlowSourceError,
};

pub const FLOW_FILE: &str = "flow.md";
/// OKF-reserved names the loader ignores.
pub const RESERVED_FILES: [&str; 2] = ["index.md", "log.md"];

// ponytail: one process-wide lock keeps loads from seeing a half-applied save;
// per-directory locks if save throughput ever matters.
static FLOW_DIR_LOCK: RwLock<()> = RwLock::new(());

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowFile {
    #[serde(rename = "type")]
    file_type: String,
    id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution_lock: Option<FlowExecutionLock>,
    /// Required; a missing version reads as empty and fails validation.
    #[serde(default)]
    schema_version: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    inputs: Vec<FlowInput>,
    #[serde(default, skip_serializing_if = "FlowDefaults::is_empty")]
    defaults: FlowDefaults,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    metadata: FlowMetadata,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    extensions: BTreeMap<String, Value>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeFile {
    #[serde(rename = "type")]
    kind: NodeKind,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_profile: Option<String>,
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    config: serde_json::Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    runtime: Option<NodeRuntimeConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    contracts: Option<NodeContracts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manager: Option<ManagerLoopConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry: Option<RetryConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution: Option<ExecutionConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ui: Option<UiConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    extensions: BTreeMap<String, Value>,
    /// The node's decisions in authored order: `<decision>: {to, description?, label?, clears_context?}`.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    routes: IndexMap<String, FlowRoute>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoleFile {
    #[serde(rename = "type")]
    file_type: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    model_profile: Option<String>,
    #[serde(default)]
    execution: Option<ExecutionConfig>,
    #[serde(default)]
    isolated: bool,
    #[serde(default)]
    standing: bool,
    #[serde(default)]
    budget: Option<RoleBudget>,
}

/// A standing role's launch limits, from its role file's `budget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoleBudget {
    pub concurrent_runs: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_runs: Option<usize>,
}
impl Default for RoleBudget {
    fn default() -> Self {
        Self {
            concurrent_runs: 4,
            total_runs: None,
        }
    }
}

/// A parsed role file: its persona (the body) and execution defaults.
/// An `isolated` role always runs in a fresh session: its nodes may not set
/// `session`. A `standing` role may be started as a standing role, within
/// `budget` (defaults when the file sets none).
#[derive(Debug, Clone, PartialEq)]
pub struct Role {
    pub title: Option<String>,
    pub description: Option<String>,
    pub persona: String,
    pub model_profile: Option<String>,
    pub execution: Option<ExecutionConfig>,
    pub isolated: bool,
    pub standing: bool,
    pub budget: RoleBudget,
}

/// Loads a flow directory in its authored form (roles unresolved), validated
/// and normalized.
pub fn read_flow_dir(dir: &Path) -> Result<FlowDefinition, FlowSourceError> {
    assemble_flow_files(&read_flow_dir_texts(dir)?).map_err(|error| in_flow_dir(dir, error))
}

/// Names the flow directory an assembly error came from, so a rejected
/// project override says which copy to fix.
pub fn in_flow_dir(dir: &Path, error: FlowSourceError) -> FlowSourceError {
    if error.status_code() == 404 {
        return error;
    }
    let detail = format!("Flow directory {}: {}", dir.display(), error.detail());
    error.with_detail(detail)
}

/// The `flow.md` and node files of a flow directory (file name -> text), read
/// as one consistent snapshot: never a mix of files before and after a save.
pub fn read_flow_dir_texts(dir: &Path) -> Result<BTreeMap<String, String>, FlowSourceError> {
    let _guard = FLOW_DIR_LOCK
        .read()
        .unwrap_or_else(|error| error.into_inner());
    if !dir.join(FLOW_FILE).is_file() {
        if has_flow_files(dir) {
            return Err(FlowSourceError::new(
                422,
                format!(
                    "Flow directory {}: has node files but no readable {FLOW_FILE}; restore it, copy the current bundled flow, or delete this directory",
                    dir.display()
                ),
            ));
        }
        return Err(FlowSourceError::new(404, "Flow not found."));
    }
    let mut files = BTreeMap::new();
    let mut unknown = Vec::new();
    for entry in fs::read_dir(dir).map_err(|error| read_error(dir, error))? {
        let entry = entry.map_err(|error| read_error(dir, error))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if RESERVED_FILES.contains(&name.as_str()) {
            continue;
        }
        if !name.ends_with(".md") || entry.path().is_dir() {
            unknown.push(name);
            continue;
        }
        let text = fs::read_to_string(entry.path()).map_err(|error| read_error(dir, error))?;
        files.insert(name, text);
    }
    if !unknown.is_empty() {
        unknown.sort();
        return Err(FlowSourceError::new(
            422,
            format!(
                "Flow directory {} contains files that are not flow or node files: {}",
                dir.display(),
                unknown.join(", ")
            ),
        ));
    }
    Ok(files)
}

/// Whether `dir` holds any flow or node file, readable or not.
pub(crate) fn has_flow_files(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            name.ends_with(".md") && !RESERVED_FILES.contains(&name.as_str())
        })
    })
}

/// One file of a flow directory, with its exact text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowFileText {
    pub name: String,
    pub content: String,
}

/// A flow directory's files as people see them: `flow.md` first, then the
/// node files by name.
pub fn flow_file_list(texts: BTreeMap<String, String>) -> Vec<FlowFileText> {
    let mut files = texts
        .into_iter()
        .map(|(name, content)| FlowFileText { name, content })
        .collect::<Vec<_>>();
    files.sort_by_key(|file| file.name != FLOW_FILE);
    files
}

/// Assembles `flow.md` and node files (file name -> text) into a validated,
/// normalized flow.
pub fn assemble_flow_files(
    files: &BTreeMap<String, String>,
) -> Result<FlowDefinition, FlowSourceError> {
    let header = files
        .get(FLOW_FILE)
        .ok_or_else(|| FlowSourceError::new(404, "Flow not found."))?;
    check_schema_version(header)?;
    let mut flow = parse_flow_file(header)?;
    for (name, text) in files {
        if name == FLOW_FILE || RESERVED_FILES.contains(&name.as_str()) {
            continue;
        }
        let node_id = name.strip_suffix(".md").unwrap_or(name).to_string();
        let node = parse_node_file(&node_id, text)?;
        flow.nodes.insert(node_id, node);
    }
    let flow = flow.normalize();
    validate_flow_definition(&flow).map_err(FlowSourceError::from)?;
    Ok(flow)
}

/// Renders a flow as `flow.md` plus one file per node (file name -> text).
pub fn render_flow_files(
    flow: &FlowDefinition,
) -> Result<BTreeMap<String, String>, FlowSourceError> {
    let flow = flow.normalize();
    let mut files = BTreeMap::new();
    files.insert(FLOW_FILE.to_string(), render_flow_file(&flow)?);
    for (node_id, node) in &flow.nodes {
        let file_name = format!("{node_id}.md");
        if file_name.eq_ignore_ascii_case(FLOW_FILE)
            || RESERVED_FILES
                .iter()
                .any(|reserved| file_name.eq_ignore_ascii_case(reserved))
        {
            return Err(FlowSourceError::new(
                422,
                format!("Node id '{node_id}' is reserved in flow directories; rename the node."),
            ));
        }
        files.insert(file_name, render_node_file(node)?);
    }
    Ok(files)
}

/// Writes a flow into `dir`, rewriting only files whose parsed content
/// changed (untouched files stay byte-identical), each atomically, and
/// deleting the files of removed nodes. Returns the names of the files it
/// wrote or deleted.
pub fn write_flow_dir(dir: &Path, flow: &FlowDefinition) -> Result<Vec<String>, FlowSourceError> {
    let mut flow = flow.normalize();
    let _guard = FLOW_DIR_LOCK
        .write()
        .unwrap_or_else(|error| error.into_inner());
    // ponytail: a flow saved as JSON keeps each node file's route order, new
    // decisions last: JSON from the API's sorted objects would otherwise
    // reorder (and rewrite) untouched files. Reorder routes through a files save.
    for (node_id, node) in flow.nodes.iter_mut() {
        if let Some(existing) = fs::read_to_string(dir.join(format!("{node_id}.md")))
            .ok()
            .and_then(|text| parse_node_file(node_id, &text).ok())
        {
            node.routes.sort_by_key(|decision, _| {
                existing.routes.get_index_of(decision).unwrap_or(usize::MAX)
            });
        }
    }
    let files = render_flow_files(&flow)?;
    let mut changed = files
        .iter()
        .filter(|(name, text)| {
            fs::read_to_string(dir.join(name))
                .ok()
                .and_then(|existing| rerender_file(name, &existing).ok())
                .is_none_or(|existing| existing != **text)
        })
        .map(|(name, _)| name.clone())
        .collect::<Vec<_>>();
    fs::create_dir_all(dir).map_err(|error| write_error(dir, error))?;
    for name in &changed {
        write_file_atomic(dir, name, &files[name])?;
    }
    for entry in fs::read_dir(dir).map_err(|error| read_error(dir, error))? {
        let entry = entry.map_err(|error| read_error(dir, error))?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".md")
            && !files.contains_key(&name)
            && !RESERVED_FILES.contains(&name.as_str())
            && entry.path().is_file()
        {
            fs::remove_file(entry.path()).map_err(|error| write_error(&entry.path(), error))?;
            changed.push(name);
        }
    }
    Ok(changed)
}

/// Writes `files` into the flow directory `dir` exactly as given, each
/// atomically; other files are untouched. Callers validate the result first.
pub fn write_flow_files(
    dir: &Path,
    files: &[FlowFileText],
    deleted: &[String],
) -> Result<(), FlowSourceError> {
    let _guard = FLOW_DIR_LOCK
        .write()
        .unwrap_or_else(|error| error.into_inner());
    // Deletions first: on a case-insensitive filesystem a file re-added under
    // another case is the same file.
    for name in deleted {
        let path = dir.join(name);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(write_error(&path, error))
            }
            _ => {}
        }
    }
    files
        .iter()
        .try_for_each(|file| write_file_atomic(dir, &file.name, &file.content))
}

fn write_file_atomic(dir: &Path, name: &str, text: &str) -> Result<(), FlowSourceError> {
    let path = dir.join(name);
    // The temp file sits beside the flow directory, never inside it, so
    // readers see no extra entries.
    let dir_name = dir
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let temp = dir
        .parent()
        .unwrap_or(dir)
        .join(format!(".{dir_name}.{name}.{}.tmp", std::process::id()));
    fs::write(&temp, text).map_err(|error| write_error(&temp, error))?;
    fs::rename(&temp, &path).map_err(|error| write_error(&path, error))
}

/// A flow ready to run, with per-node model defaults and its source manifest.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedFlow {
    pub name: String,
    pub flow: FlowDefinition,
    pub node_defaults: BTreeMap<String, ExecutionConfig>,
    pub manifest: FlowManifest,
}

/// Loads the named flow through `roots` for a run: assembles its directory,
/// resolves its roles and profiles, and hashes every file it used.
pub fn load_flow(roots: &FlowRoots, flow_name: &str) -> Result<LoadedFlow, FlowSourceError> {
    let resolved = roots.resolve_flow(flow_name)?;
    let texts = read_flow_dir_texts(&resolved.path)?;
    let authored =
        assemble_flow_files(&texts).map_err(|error| in_flow_dir(&resolved.path, error))?;
    validate_flow_children(roots, Some(&resolved.name), &authored)
        .map_err(|error| in_flow_dir(&resolved.path, error.into()))?;
    let mut files = texts
        .iter()
        .map(|(file, text)| {
            (
                format!("{}/flows/{}/{file}", resolved.layer, resolved.name),
                spark_common::project::sha256_hex(text.as_bytes()),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let (flow, node_defaults) = resolve_references(&authored, roots, &mut files)
        .map_err(|error| in_flow_dir(&resolved.path, error))?;
    Ok(LoadedFlow {
        name: resolved.name,
        flow,
        node_defaults,
        manifest: FlowManifest {
            sessions: authored.sessions(),
            files,
            spark_version: env!("CARGO_PKG_VERSION").to_string(),
        },
    })
}

/// Resolve references without changing the authored flow shown in the editor.
pub fn resolve_flow_references(
    flow: &FlowDefinition,
    roots: &FlowRoots,
) -> Result<(FlowDefinition, BTreeMap<String, ExecutionConfig>), FlowSourceError> {
    resolve_references(flow, roots, &mut BTreeMap::new())
}

fn resolve_references(
    flow: &FlowDefinition,
    roots: &FlowRoots,
    files: &mut BTreeMap<String, String>,
) -> Result<(FlowDefinition, BTreeMap<String, ExecutionConfig>), FlowSourceError> {
    let mut resolved = flow.clone();
    let mut node_defaults = BTreeMap::new();
    let mut profiles = BTreeMap::new();
    let mut errors = Vec::new();
    for (node_id, node) in resolved.nodes.iter_mut() {
        let mut report = |rule: &str, message: String| {
            errors.push(FlowDiagnostic {
                rule_id: rule.to_string(),
                message: format!("node '{node_id}': {message}"),
                node_id: Some(node_id.clone()),
                edge: None,
                decision: None,
                node_label: None,
            });
        };
        let mut profile = node.model_profile.take();
        if let Some(name) = node.role.take() {
            let role = match roots.role_text(&name).and_then(|(key, text)| {
                files.insert(key, spark_common::project::sha256_hex(text.as_bytes()));
                parse_role(&name, &text)
            }) {
                Ok(role) => role,
                Err(message) => {
                    report("role", message);
                    continue;
                }
            };
            if role.isolated && node.runtime.as_ref().is_some_and(|r| r.session.is_some()) {
                report(
                    "session",
                    format!("role '{name}' is isolated, so the node may not set session"),
                );
                continue;
            }
            if let Some(NodeConfig::AgentTask { prompt }) = node.config.as_mut() {
                *prompt = format!("{}\n\n{prompt}", role.persona);
            }
            // An explicit node profile replaces only the role's model defaults.
            profile = profile.or(role.model_profile);
            if let Some(execution) = role.execution.filter(|_| profile.is_none()) {
                if let Err(message) = spark_common::settings::validate_reasoning_controls(
                    execution.reasoning_summary.as_deref(),
                    execution.service_tier.as_deref(),
                ) {
                    report("reasoning_controls", format!("role '{name}': {message}"));
                }
                node_defaults.insert(node_id.clone(), execution);
            }
        }
        if let Some(name) = profile {
            // All nodes using one profile share a single snapshot and manifest hash.
            let result = profiles.entry(name.clone()).or_insert_with(|| {
                let (key, text) = roots.model_profile_text(&name)?;
                files.insert(key, spark_common::project::sha256_hex(text.as_bytes()));
                parse_model_profile(&name, &text).map(|p| ExecutionConfig::from(&p.settings))
            });
            match result {
                Ok(settings) => {
                    node_defaults.insert(node_id.clone(), settings.clone());
                }
                Err(message) => report("model_profile", message.clone()),
            }
        }
    }
    if !errors.is_empty() {
        return Err(FlowDefinitionError::from_diagnostics(errors).into());
    }
    Ok((resolved.normalize(), node_defaults))
}

/// Model profiles carry only inference settings and catalog metadata.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelProfile {
    #[serde(rename = "type")]
    file_type: String,
    pub title: Option<String>,
    pub description: Option<String>,
    #[serde(flatten)]
    pub settings: spark_common::settings::ModelSettings,
}

pub fn parse_model_profile(name: &str, text: &str) -> Result<ModelProfile, String> {
    let file = format!("model-profiles/{name}.md");
    let (frontmatter, body) = split_frontmatter(text).map_err(|e| format!("{file}: {e}"))?;
    let profile: ModelProfile =
        parse_frontmatter(frontmatter).map_err(|e| format!("{file}: {e}"))?;
    if profile.file_type != "ModelProfile" || !body.trim().is_empty() {
        return Err(format!(
            "{file} must declare type: ModelProfile and have an empty body"
        ));
    }
    spark_common::settings::validate_reasoning_controls(
        profile.settings.reasoning_summary.as_deref(),
        profile.settings.service_tier.as_deref(),
    )
    .map_err(|e| format!("{file}: {e}"))?;
    Ok(profile)
}

/// Parses a role file.
pub fn parse_role(name: &str, text: &str) -> Result<Role, String> {
    let (frontmatter, body) =
        split_frontmatter(text).map_err(|error| format!("{name}.md: {error}"))?;
    let role: RoleFile = serde_yaml::from_str(frontmatter)
        .map_err(|error| format!("role file {name}.md: {error}"))?;
    if role.file_type != "Role" {
        return Err(format!("role file {name}.md must declare type: Role"));
    }
    if role.budget.is_some() && !role.standing {
        return Err(format!(
            "role file {name}.md sets budget without standing: true"
        ));
    }
    if role.model_profile.is_some() && role.execution.is_some() {
        return Err(format!(
            "role file {name}.md must choose either model_profile or execution"
        ));
    }
    Ok(Role {
        model_profile: role.model_profile,
        title: role.title,
        description: role.description,
        persona: body.trim().to_string(),
        execution: role.execution,
        isolated: role.isolated,
        standing: role.standing,
        budget: role.budget.unwrap_or_default(),
    })
}

fn rerender_file(name: &str, text: &str) -> Result<String, FlowSourceError> {
    if name == FLOW_FILE {
        return render_flow_file(&parse_flow_file(text)?);
    }
    let node_id = name.strip_suffix(".md").unwrap_or(name);
    render_node_file(&parse_node_file(node_id, text)?)
}

/// Rejects another schema's flow before parsing it strictly: its files need
/// not parse as this schema, and the version is the reason worth reporting.
fn check_schema_version(header: &str) -> Result<(), FlowSourceError> {
    #[derive(Deserialize)]
    struct Header {
        #[serde(default)]
        schema_version: serde_yaml::Value,
    }
    let (frontmatter, _) =
        split_frontmatter(header).map_err(|error| file_error(FLOW_FILE, error))?;
    let header: Header =
        parse_frontmatter(frontmatter).map_err(|error| file_error(FLOW_FILE, error))?;
    let version = match header.schema_version {
        serde_yaml::Value::Null => String::new(),
        serde_yaml::Value::String(version) => version,
        other => serde_yaml::to_string(&other).unwrap_or_default(),
    };
    match attractor_core::schema_version_diagnostic(&version) {
        Some(diagnostic) => Err(FlowDefinitionError::from_diagnostics(vec![diagnostic]).into()),
        None => Ok(()),
    }
}

/// `flow.md` alone: the flow header, its inputs and goal, with no nodes.
pub fn parse_flow_file(text: &str) -> Result<FlowDefinition, FlowSourceError> {
    let (frontmatter, body) =
        split_frontmatter(text).map_err(|error| file_error(FLOW_FILE, error))?;
    let file: FlowFile =
        parse_frontmatter(frontmatter).map_err(|error| file_error(FLOW_FILE, error))?;
    if file.file_type != "Flow" {
        return Err(file_error(FLOW_FILE, "must declare type: Flow"));
    }
    Ok(FlowDefinition {
        schema_version: file.schema_version,
        id: file.id,
        title: file.title,
        description: file.description,
        goal: body.trim().to_string(),
        inputs: file.inputs,
        defaults: file.defaults,
        nodes: BTreeMap::new(),
        metadata: file.metadata,
        extensions: file.extensions,
        execution_lock: file.execution_lock,
    })
}

fn render_flow_file(flow: &FlowDefinition) -> Result<String, FlowSourceError> {
    let file = FlowFile {
        file_type: "Flow".to_string(),
        id: flow.id.clone(),
        title: flow.title.clone(),
        description: flow.description.clone(),
        execution_lock: flow.execution_lock.clone(),
        schema_version: flow.schema_version.clone(),
        inputs: flow.inputs.clone(),
        defaults: flow.defaults.clone(),
        metadata: flow.metadata.clone(),
        extensions: flow.extensions.clone(),
    };
    render_file(FLOW_FILE, &file, flow.goal.trim())
}

fn parse_node_file(node_id: &str, text: &str) -> Result<FlowNode, FlowSourceError> {
    let file_name = format!("{node_id}.md");
    let (frontmatter, body) =
        split_frontmatter(text).map_err(|error| file_error(&file_name, error))?;
    let file: NodeFile =
        parse_frontmatter(frontmatter).map_err(|error| file_error(&file_name, error))?;
    let body = body.trim();
    let mut config = file.config;
    let kind_value = serde_json::to_value(&file.kind).unwrap_or(Value::Null);
    if config.contains_key("kind") {
        return Err(file_error(
            &file_name,
            "config must not set kind; the node's type sets it",
        ));
    }
    if let Some(key) = body_key(&file.kind) {
        if config.contains_key(key) {
            return Err(file_error(
                &file_name,
                format!("config.{key} belongs in the file body"),
            ));
        }
        let value = match file.kind {
            NodeKind::Tool => Value::String(
                parse_command_block(body).map_err(|error| file_error(&file_name, error))?,
            ),
            NodeKind::Exit if body.is_empty() => Value::Null,
            _ => Value::String(body.to_string()),
        };
        if !value.is_null() {
            config.insert(key.to_string(), value);
        }
    } else if !body.is_empty() {
        return Err(file_error(
            &file_name,
            format!("{kind_value} nodes take no body; remove the text after the frontmatter"),
        ));
    }
    config.insert("kind".to_string(), kind_value);
    let config: NodeConfig = serde_json::from_value(Value::Object(config))
        .map_err(|error| file_error(&file_name, format!("invalid config: {error}")))?;
    Ok(FlowNode {
        kind: file.kind,
        label: file.title,
        description: file.description,
        role: file.role,
        model_profile: file.model_profile,
        config: Some(config),
        runtime: file.runtime,
        contracts: file.contracts,
        manager: file.manager,
        retry: file.retry,
        execution: file.execution,
        ui: file.ui,
        extensions: file.extensions,
        routes: file.routes,
    })
}

/// Parses YAML frontmatter, rejecting duplicate mapping keys (such as a
/// decision declared twice) before any map insertion can drop one.
fn parse_frontmatter<T: serde::de::DeserializeOwned>(frontmatter: &str) -> Result<T, String> {
    serde_yaml::from_str::<serde_yaml::Value>(frontmatter).map_err(|error| error.to_string())?;
    serde_yaml::from_str(frontmatter).map_err(|error| error.to_string())
}

fn render_node_file(node: &FlowNode) -> Result<String, FlowSourceError> {
    let mut config = match serde_json::to_value(&node.config) {
        Ok(Value::Object(config)) => config,
        _ => serde_json::Map::new(),
    };
    config.remove("kind");
    let body = body_key(&node.kind)
        .and_then(|key| config.remove(key))
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default();
    let body = match node.kind {
        NodeKind::Tool => render_command_block(&body),
        _ => body.trim().to_string(),
    };
    // Config renders with sorted keys, even though this build's JSON maps
    // keep insertion order (the ACP SDK enables serde_json's preserve_order).
    config.values_mut().for_each(Value::sort_all_objects);
    config.sort_keys();
    let file = NodeFile {
        kind: node.kind.clone(),
        title: node.label.clone(),
        description: node.description.clone(),
        role: node.role.clone(),
        model_profile: node.model_profile.clone(),
        config,
        runtime: node.runtime.clone(),
        contracts: node.contracts.clone(),
        manager: node.manager.clone(),
        retry: node.retry.clone(),
        execution: node.execution.clone(),
        ui: node.ui.clone(),
        extensions: node.extensions.clone(),
        routes: node.routes.clone(),
    };
    render_file("node", &file, &body)
}

/// The config field a node kind keeps in its markdown body.
fn body_key(kind: &NodeKind) -> Option<&'static str> {
    match kind {
        NodeKind::AgentTask | NodeKind::HumanGate => Some("prompt"),
        NodeKind::Exit => Some("result_summary_prompt"),
        NodeKind::Tool => Some("command"),
        _ => None,
    }
}

fn render_file(
    file_name: &str,
    frontmatter: &impl Serialize,
    body: &str,
) -> Result<String, FlowSourceError> {
    let yaml = serde_yaml::to_string(frontmatter).map_err(|error| file_error(file_name, error))?;
    let mut text = format!("---\n{yaml}---\n");
    if !body.is_empty() {
        text.push('\n');
        text.push_str(body);
        text.push('\n');
    }
    Ok(text)
}

/// Splits `---` YAML frontmatter from the markdown body.
pub(crate) fn split_frontmatter(text: &str) -> Result<(&str, &str), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
        .ok_or("must start with a --- YAML frontmatter block")?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Ok((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    Err("frontmatter is missing its closing ---".to_string())
}

/// A tool body is exactly one fenced code block; its contents are the command.
fn parse_command_block(body: &str) -> Result<String, String> {
    const MESSAGE: &str = "a tool body must be exactly one fenced code block holding the command";
    let lines = body
        .lines()
        .map(|line| line.trim_end_matches('\r'))
        .collect::<Vec<_>>();
    let opening = lines.first().copied().unwrap_or_default();
    let fence_char = opening.chars().next().filter(|ch| matches!(ch, '`' | '~'));
    let Some(fence_char) = fence_char else {
        return Err(MESSAGE.to_string());
    };
    let fence_len = opening.chars().take_while(|ch| *ch == fence_char).count();
    let is_fence = |line: &str| {
        let line = line.trim();
        line.len() >= fence_len && line.chars().all(|ch| ch == fence_char)
    };
    if fence_len < 3 || lines.len() < 2 || !is_fence(lines[lines.len() - 1]) {
        return Err(MESSAGE.to_string());
    }
    let inner = &lines[1..lines.len() - 1];
    if inner.iter().any(|line| is_fence(line)) {
        return Err(MESSAGE.to_string());
    }
    Ok(inner.iter().map(|line| format!("{line}\n")).collect())
}

fn render_command_block(command: &str) -> String {
    let longest_run = command
        .split(|ch| ch != '`')
        .map(str::len)
        .max()
        .unwrap_or(0);
    let fence = "`".repeat((longest_run + 1).max(3));
    format!("{fence}sh\n{command}{fence}")
}

fn file_error(file_name: &str, error: impl std::fmt::Display) -> FlowSourceError {
    FlowSourceError::new(422, format!("{file_name}: {error}")).in_file(file_name)
}

fn read_error(path: &Path, error: std::io::Error) -> FlowSourceError {
    FlowSourceError::new(500, format!("Unable to read {}: {error}", path.display()))
}

fn write_error(path: &Path, error: std::io::Error) -> FlowSourceError {
    FlowSourceError::new(500, format!("Unable to write {}: {error}", path.display()))
}
