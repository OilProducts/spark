use std::fs;
use std::path::Path;

use spark_assets::{frontend, guides, skills, ResourceSource};
use spark_common::settings::SparkSettings;

const BUNDLED_SKILLS: &[&str] = &[
    "audit-remediation/SKILL.md",
    "bug-report/SKILL.md",
    "catch-up/SKILL.md",
    "coordinator/SKILL.md",
    "council/SKILL.md",
    "delegate/SKILL.md",
    "research-and-evaluation/SKILL.md",
    "software-change/SKILL.md",
    "software-delivery/SKILL.md",
    "takeover/SKILL.md",
    "triage/SKILL.md",
    "verify/SKILL.md",
];

#[test]
fn frontend_resource_order_prefers_explicit_ui_then_source_then_packaged() {
    let temp = tempfile::tempdir().expect("tempdir");
    let explicit_ui = temp.path().join("explicit-ui");
    let explicit_assets = explicit_ui.join("assets");
    fs::create_dir_all(&explicit_assets).expect("explicit assets");
    fs::write(explicit_ui.join("index.html"), "<main>explicit</main>").expect("explicit index");
    fs::write(explicit_assets.join("app.js"), "explicit();").expect("explicit js");

    let project_root = temp.path().join("source-root");
    let source_dist = project_root.join("frontend/dist");
    let source_assets = source_dist.join("assets");
    fs::create_dir_all(&source_assets).expect("source assets");
    fs::write(source_dist.join("index.html"), "<main>source</main>").expect("source index");
    fs::write(source_assets.join("app.js"), "source();").expect("source js");

    let mut settings = settings(temp.path());
    settings.project_root = project_root.clone();
    settings.ui_dir = Some(explicit_ui.clone());

    let explicit_index = frontend::load_index(&settings).expect("explicit index");
    assert_eq!(explicit_index.source(), ResourceSource::ExplicitUiDir);
    assert_eq!(
        explicit_index.filesystem_path().map(Path::to_path_buf),
        Some(explicit_ui.join("index.html"))
    );
    assert_eq!(
        explicit_index.text().expect("utf-8"),
        "<main>explicit</main>"
    );
    assert_eq!(
        frontend::load_asset(&settings, "assets/app.js")
            .expect("asset lookup")
            .expect("explicit asset")
            .text()
            .expect("utf-8"),
        "explicit();"
    );

    settings.ui_dir = None;
    let source_index = frontend::load_index(&settings).expect("source index");
    assert_eq!(source_index.source(), ResourceSource::SourceTree);
    assert_eq!(source_index.text().expect("utf-8"), "<main>source</main>");
    assert_eq!(
        frontend::load_asset(&settings, "assets/app.js")
            .expect("asset lookup")
            .expect("source asset")
            .text()
            .expect("utf-8"),
        "source();"
    );

    settings.project_root = temp.path().join("missing-source-root");
    let packaged_index = frontend::load_index(&settings).expect("packaged index");
    assert_eq!(packaged_index.source(), ResourceSource::Packaged);
    assert!(packaged_index
        .text()
        .expect("utf-8")
        .contains("<div id=\"root\"></div>"));
    assert_eq!(
        frontend::load_asset(&settings, "assets/spark-app-icon.png")
            .expect("asset lookup")
            .expect("packaged icon")
            .source(),
        ResourceSource::Packaged
    );
    assert!(frontend::packaged_asset_names()
        .iter()
        .any(|name| name == "index.html"));
}

#[test]
fn frontend_asset_lookup_rejects_unsafe_paths_and_symlink_escapes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let ui_root = temp.path().join("ui");
    let assets = ui_root.join("assets");
    fs::create_dir_all(&assets).expect("assets");
    fs::write(ui_root.join("index.html"), "<!doctype html>").expect("index");
    fs::write(temp.path().join("secret.txt"), "secret").expect("secret");
    #[cfg(unix)]
    std::os::unix::fs::symlink(temp.path().join("secret.txt"), assets.join("escape.txt"))
        .expect("symlink");

    let mut settings = settings(temp.path());
    settings.ui_dir = Some(ui_root);

    for unsafe_path in [
        "",
        "../Cargo.toml",
        "assets/../Cargo.toml",
        "/tmp/secret",
        ".",
    ] {
        assert!(
            frontend::load_asset(&settings, unsafe_path).is_err(),
            "{unsafe_path}"
        );
    }

    #[cfg(unix)]
    assert!(frontend::load_asset(&settings, "assets/escape.txt").is_err());
}

#[test]
fn guides_are_packaged_and_workflow_free() {
    assert_eq!(
        guides::guide_names(),
        vec![
            "assistant.md".to_string(),
            "spark-operations.md".to_string()
        ]
    );
    assert_eq!(
        guides::assets()
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>(),
        guides::guide_names()
    );
    assert!(guides::load_guide("flow-definition-authoring.md").is_none());

    let assistant_asset = guides::assistant_guide().expect("assistant guide");
    let assistant = assistant_asset.text().expect("utf-8");
    assert!(assistant.starts_with("You are a member of a community of agents"));
    for expected in [
        "Conversations, project materials and shared discussions",
        "a consequential trade-off requires their judgment",
        "When the user challenges a conclusion",
        "Usage alone",
        "Work directly",
        "Work with another conversation",
        "substantial work",
        "Continue in a conversation",
        "Separate making from checking",
    ] {
        assert!(
            assistant.contains(expected),
            "assistant.md lacks `{expected}`"
        );
    }
    for retired in [
        "Use a flow",
        "spark flow",
        "spark run",
        "software-development/",
        "Open a mission",
        "spark playbook",
        "Coordinator",
        "Chief of Staff",
    ] {
        assert!(
            !assistant.contains(retired),
            "assistant.md still references `{retired}`"
        );
    }

    let operations_asset = guides::spark_operations_guide().expect("operations guide");
    let operations = operations_asset.text().expect("utf-8");
    for expected in [
        "Spark",
        "## Choosing a surface",
        "Direct chat",
        "Peer conversations and skills",
        "Linked environments",
        "SPARK_CONVERSATION_HANDLE",
        "SPARK_PROJECT_PATH",
        "SPARK_PROJECT_WORK_DIR",
        "--all-projects",
        "--detached",
        "spark conversation list",
        "spark conversation read",
        "spark conversation instructions",
        "spark request create",
        "spark models",
        "spark project list",
        "spark settings get --conversation",
        "guides/assistant.md",
        "serde-verified JSON examples",
    ] {
        assert!(
            operations.contains(expected),
            "spark-operations.md lacks `{expected}`"
        );
    }
    for retired in [
        "/attractor/",
        "spark flow",
        "spark run",
        "spark model-profile",
        "spark mission",
        "spark role",
        "spark playbook",
        "SPARK_RUN_ID",
        "SPARK_MISSION_ID",
        "flow-definition-authoring",
        "chief-of-staff",
        "human.gate.note",
    ] {
        assert!(
            !operations.contains(retired),
            "spark-operations.md still references `{retired}`"
        );
    }
}

#[test]
fn skills_are_packaged_portable_and_workflow_free() {
    let packaged = skills::assets();
    assert_eq!(
        packaged
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        BUNDLED_SKILLS
    );

    for (path, text) in &packaged {
        let dir = path
            .strip_suffix("/SKILL.md")
            .unwrap_or_else(|| panic!("{path}: expected <name>/SKILL.md"));
        let normalized = text.replace("\r\n", "\n");
        let (frontmatter, body) = normalized
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .unwrap_or_else(|| panic!("{path}: missing YAML frontmatter"));
        assert!(
            frontmatter.starts_with(&format!("name: {dir}\ndescription: ")),
            "{path}: frontmatter must declare matching name and description: {frontmatter}"
        );
        let description = frontmatter
            .lines()
            .find_map(|line| line.strip_prefix("description:"))
            .map(str::trim)
            .unwrap_or_default();
        assert!(!description.is_empty(), "{path}: missing description");
        assert!(!body.trim().is_empty(), "{path}: empty skill body");

        let lower = normalized.to_ascii_lowercase();
        for word in lower.split(|c: char| !c.is_ascii_alphabetic()) {
            assert!(
                !matches!(word, "mission" | "missions" | "playbook" | "playbooks"),
                "{path}: obsolete concept {word}"
            );
        }
        for retired in [
            "spark flow",
            "spark run",
            "software-development/",
            "model-profile",
            "model_profile",
            "flow-definition-authoring",
        ] {
            assert!(
                !lower.contains(retired),
                "{path}: skill must not reference retired workflow/mission concept `{retired}`"
            );
        }
    }

    for path in [
        "audit-remediation/SKILL.md",
        "bug-report/SKILL.md",
        "software-change/SKILL.md",
        "software-delivery/SKILL.md",
    ] {
        let text = packaged
            .iter()
            .find(|(name, _)| name == path)
            .unwrap_or_else(|| panic!("{path}"))
            .1
            .as_str();
        assert!(
            text.contains("grants no delivery authority beyond the user's request"),
            "{path} must guard delivery authority"
        );
    }
}

/// No bundled instruction keeps working data in the project checkout: it
/// belongs in the project's private work area.
#[test]
fn bundled_instructions_keep_working_data_out_of_the_checkout() {
    let mut texts = Vec::new();
    for (file, text) in guides::assets() {
        texts.push((format!("guides/{file}"), text));
    }
    for (file, text) in skills::assets() {
        texts.push((format!("skills/{file}"), text));
    }
    for (path, text) in &texts {
        for stale in [
            ".spark/.gitignore",
            ".spark/state",
            ".spark/checkouts",
            ".spark/integrations",
            ".spark/spec-implementation",
        ] {
            assert!(!text.contains(stale), "{path}: {stale}");
        }
    }
}

fn settings(root: &Path) -> SparkSettings {
    SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        agents: Default::default(),
        project_root: root.join("source"),
        data_dir: root.join("spark-home"),
        config_dir: root.join("spark-home/config"),
        runtime_dir: root.join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::new(),
    }
}
