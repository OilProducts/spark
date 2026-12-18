//! Project flow and model profile definitions.
use crate::inbox::invalid;
use crate::{WorkspaceError, WorkspaceResult};
use attractor_dsl::FlowRoots;
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct DefinitionItem {
    pub kind: &'static str,
    pub name: String,
    /// `bundled`, `user`, `user_copy`, `project`, or `project_copy` (a copy
    /// shadowing a lower layer).
    pub layer: &'static str,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings: Option<spark_common::settings::ModelSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn list_definitions(roots: &FlowRoots) -> WorkspaceResult<Vec<DefinitionItem>> {
    let mut items = Vec::new();
    for name in roots
        .list_flow_names()
        .map_err(|e| crate::flows::flow_source_error(e, None))?
    {
        items.push(item(roots, "flow", name)?);
    }
    items.extend(model_profiles(roots)?);
    Ok(items)
}

fn valid_definition_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\']) && !name.starts_with('.')
}

pub fn model_profiles(roots: &FlowRoots) -> WorkspaceResult<Vec<DefinitionItem>> {
    roots
        .list_model_profile_names()
        .into_iter()
        .map(|name| model_profile(roots, name))
        .collect()
}

/// Keep a broken profile visible so users can find and fix the winning file.
pub fn model_profile(roots: &FlowRoots, name: String) -> WorkspaceResult<DefinitionItem> {
    if !valid_definition_name(&name) {
        return Err(invalid(format!("Invalid model profile name: {name}")));
    }
    let mut entry = item(roots, "model_profile", name)?;
    match roots
        .model_profile_text(&entry.name)
        .and_then(|(_, text)| attractor_dsl::parse_model_profile(&entry.name, &text))
    {
        Ok(profile) => {
            entry.title = profile.title;
            entry.description = profile.description;
            entry.settings = Some(profile.settings);
        }
        Err(error) => entry.error = Some(error),
    }
    Ok(entry)
}

fn item(roots: &FlowRoots, kind: &'static str, name: String) -> WorkspaceResult<DefinitionItem> {
    let path = if kind == "flow" {
        format!("flows/{name}")
    } else {
        format!("model-profiles/{name}.md")
    };
    let exists = |root: &std::path::Path| {
        let file = root.join(&path);
        if kind == "flow" {
            file.join(attractor_dsl::FLOW_FILE).is_file()
        } else {
            file.is_file()
        }
    };
    let in_org = roots.org.as_deref().is_some_and(exists);
    let in_user = roots.distinct_user().is_some_and(exists);
    let in_bundled = exists(&roots.bundled);
    let layer = match (in_org, in_user, in_bundled) {
        (true, true, _) | (true, false, true) => "project_copy",
        (true, false, false) => "project",
        (false, true, true) => "user_copy",
        (false, true, false) => "user",
        (false, false, true) => "bundled",
        (false, false, false) => {
            return Err(WorkspaceError::NotFound(format!("No {kind} named {name}")));
        }
    };
    Ok(DefinitionItem {
        kind,
        name,
        layer,
        path,
        title: None,
        description: None,
        settings: None,
        error: None,
    })
}
