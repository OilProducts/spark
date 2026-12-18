//! Resolve chat instructions without interpreting legacy role settings.
use std::fs;
use std::path::Path;

use serde::Deserialize;
use spark_common::settings::SparkSettings;

pub(super) fn assistant_instructions(
    settings: &SparkSettings,
    project_path: &str,
) -> Result<String, String> {
    let project = project_path.trim();
    let project =
        (!project.is_empty()).then(|| spark_common::project::definitions_dir(Path::new(project)));
    for root in project.iter().chain([&settings.user_definitions_dir()]) {
        if let Some(text) = read_definition(root, "guides/assistant.md")? {
            return Ok(text);
        }
        if let Some(text) = read_definition(root, "roles/assistant.md")? {
            return legacy_assistant(&text);
        }
    }
    read_definition(&settings.bundled_dir(), "guides/assistant.md")?
        .ok_or_else(|| "Missing guides/assistant.md".into())
}

fn read_definition(root: &Path, file: &str) -> Result<Option<String>, String> {
    let path = root.join(file);
    let error = |e| format!("{file}: {e}");
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => {
            other.map_err(error)?;
        }
    }
    let real = path.canonicalize().map_err(error)?;
    if !real.starts_with(root.canonicalize().map_err(error)?) || !real.is_file() {
        return Err(format!("{file} must be a file inside its definitions root"));
    }
    fs::read_to_string(real).map(Some).map_err(error)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyAssistant {
    #[serde(rename = "type")]
    file_type: String,
    #[serde(default)]
    #[serde(rename = "title")]
    _title: Option<String>,
    #[serde(default, rename = "description")]
    _description: Option<String>,
    model_profile: Option<String>,
    #[serde(default)]
    execution: Option<LegacyExecution>,
    #[serde(default)]
    standing: bool,
    #[serde(default)]
    budget: Option<LegacyBudget>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyBudget {
    #[serde(rename = "concurrent_runs")]
    _concurrent_runs: Option<usize>,
    #[serde(rename = "total_runs")]
    _total_runs: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyExecution {
    #[serde(rename = "llm_provider")]
    _provider: Option<String>,
    #[serde(rename = "llm_model")]
    _model: Option<String>,
    #[serde(rename = "reasoning_effort")]
    _effort: Option<String>,
    #[serde(rename = "reasoning_summary")]
    _summary: Option<String>,
    #[serde(rename = "service_tier")]
    _tier: Option<String>,
    #[serde(default, rename = "session_config")]
    _session: std::collections::BTreeMap<String, String>,
}

/// Preserve the validated body of existing assistant customizations.
fn legacy_assistant(text: &str) -> Result<String, String> {
    let name = "assistant";
    let (frontmatter, body) =
        split_frontmatter(text).map_err(|error| format!("{name}.md: {error}"))?;
    let role: LegacyAssistant = serde_yaml::from_str(frontmatter)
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
    Ok(body.trim().to_string())
}

/// Splits `---` YAML frontmatter from the markdown body.
fn split_frontmatter(text: &str) -> Result<(&str, &str), String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assistant_guide_precedence_and_legacy_validation() {
        let home = tempfile::tempdir().unwrap();
        let settings = spark_common::settings::resolve_settings_with_env(
            &spark_common::settings::SettingsOverrides {
                data_dir: Some(home.path().to_owned()),
                ..Default::default()
            },
            &std::collections::BTreeMap::new(),
        )
        .unwrap();
        let project = home.path().join("example");
        let load = || assistant_instructions(&settings, project.to_str().unwrap());
        let save = |path: &Path, text: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        save(
            &settings.bundled_dir().join("guides/assistant.md"),
            "bundled",
        );
        assert_eq!(load().unwrap(), "bundled");
        save(
            &settings.user_definitions_dir().join("guides/assistant.md"),
            "user",
        );
        assert_eq!(load().unwrap(), "user");
        let root = spark_common::project::definitions_dir(&project);
        let old = root.join("roles/assistant.md");
        save(&old, "---\ntype: Wrong\n---\nno");
        assert!(load().is_err());
        save(&old, "---\r\ntype: Role\r\n---\r\nlegacy");
        assert_eq!(load().unwrap(), "legacy");
        let guide = root.join("guides/assistant.md");
        save(&guide, "project");
        assert_eq!(load().unwrap(), "project");
        #[cfg(unix)]
        {
            fs::remove_file(&guide).unwrap();
            std::os::unix::fs::symlink(settings.bundled_dir().join("guides/assistant.md"), guide)
                .unwrap();
            assert!(load().unwrap_err().contains("inside its definitions root"));
        }
    }
}
