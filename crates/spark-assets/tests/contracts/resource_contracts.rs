use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::json;
use spark_assets::{flows, frontend, guides, ResourceSource};
use spark_common::settings::SparkSettings;

const STARTER_FLOW_NAMES: &[&str] = &[
    "examples/dynamic-map",
    "examples/dynamic-map-worker",
    "examples/human-review-loop",
    "examples/implement-review-loop",
    "examples/parallel-review",
    "examples/simple-linear",
    "examples/supervision/implementation-worker",
    "examples/supervision/supervised-implementation",
    "math-research/explore-conjecture",
    "math-research/formalize-result",
    "math-research/prove-refute",
    "math-research/research-program",
    "software-development/audit-codebase",
    "software-development/critique-design",
    "software-development/design-change",
    "software-development/draft-approach",
    "software-development/evaluate",
    "software-development/feasibility-study",
    "software-development/focused-change",
    "software-development/hill-climb",
    "software-development/implement-change",
    "software-development/investigate-bug",
    "software-development/investigate-question",
    "software-development/judge-candidate",
    "software-development/merge-change",
    "software-development/mission-retrospective",
    "software-development/plan-implementation",
    "software-development/review-change",
    "software-development/run-retrospective",
    "software-development/spec-implementation/implement-milestone",
    "software-development/spec-implementation/implement-spec",
    "software-development/verify-claims",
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
fn starter_flow_inventory_is_packaged_sorted_and_assembles() {
    let names = flows::starter_flow_names().expect("starter flow names");
    assert_eq!(
        names,
        STARTER_FLOW_NAMES
            .iter()
            .map(|name| (*name).to_string())
            .collect::<Vec<_>>()
    );

    // Each flow loads as a run would: roles resolved and every subflow
    // child validated against its effective definition.
    let temp = tempfile::tempdir().expect("tempdir");
    let roots = materialized_bundle(temp.path());
    for name in &names {
        let files = flows::starter_flow_files(name).expect("flow files");
        assert!(files.keys().all(|file| file.ends_with(".md")), "{name}");
        let flow = bundled_flow(name);
        let failed = flow.exit_result("failed").expect("failed.md exit");
        assert_eq!(
            (failed.name.as_str(), failed.outcome.as_str()),
            ("blocked", "failure"),
            "{name}"
        );
        let loaded = attractor_dsl::load_flow(&roots, name)
            .unwrap_or_else(|error| panic!("{name}: {}", error.detail()));
        attractor_dsl::validate_flow_children(&roots, Some(name), &loaded.flow)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let software_metadata = flow.metadata.get("software_development");
        if name.contains("/spec-implementation/implement-milestone") {
            assert_ne!(
                software_metadata
                    .and_then(|value| value.get("launcher"))
                    .and_then(serde_json::Value::as_bool),
                Some(true),
                "{name} must not be requestable"
            );
        }
    }
    // Every bundled file belongs to a flow directory.
    for asset in flows::starter_flow_assets().expect("starter flow assets") {
        let (flow, _) = asset.name.rsplit_once('/').expect("nested file");
        assert!(STARTER_FLOW_NAMES.contains(&flow), "{}", asset.name);
    }

    for unsafe_name in ["../bad", "/tmp/bad", "examples", "examples/bad.txt"] {
        assert!(
            flows::starter_flow_files(unsafe_name).is_err(),
            "{unsafe_name}"
        );
    }
}

#[test]
fn bundled_flows_round_trip_through_the_directory_writer() {
    let temp = tempfile::tempdir().expect("tempdir");
    let roots = attractor_dsl::FlowRoots::new(temp.path(), None);
    fs::create_dir_all(temp.path().join("roles")).expect("roles dir");
    for (name, text) in spark_assets::roles::assets() {
        fs::write(temp.path().join("roles").join(name), text).expect("role");
    }
    let mut unrendered = Vec::new();
    for name in flows::starter_flow_names().expect("names") {
        let flow = bundled_flow(&name);
        // Bundled files are exactly what the shared writer renders.
        let rendered = attractor_dsl::render_flow_files(&flow).expect("render");
        let files = flows::starter_flow_files(&name).expect("files");
        assert_eq!(
            rendered.keys().collect::<Vec<_>>(),
            files.keys().collect::<Vec<_>>(),
            "{name}"
        );
        unrendered.extend(
            files
                .iter()
                .filter(|(file, text)| rendered[*file] != **text)
                .map(|(file, _)| format!("{name}/{file}")),
        );
        // The JSON interchange form, validated and written back as files, is lossless.
        let json = serde_json::to_string(&flow).expect("json");
        let converted = temp.path().join("flows").join(&name);
        attractor_dsl::write_flow_dir(
            &converted,
            &attractor_dsl::validated_flow(serde_json::from_str(&json).expect("parse"))
                .expect("valid"),
        )
        .expect("write");
        assert_eq!(
            attractor_dsl::read_flow_dir(&converted).expect("load"),
            flow,
            "{name}"
        );
        attractor_dsl::resolve_flow_references(&flow, &roots)
            .unwrap_or_else(|error| panic!("{name}: {}", error.detail()));
    }
    assert!(
        unrendered.is_empty(),
        "{} bundled files differ from the writer's rendering:\n{}",
        unrendered.len(),
        unrendered.join("\n")
    );
}

#[test]
fn bundled_flows_use_named_sessions_instead_of_fidelity() {
    for name in flows::starter_flow_names().expect("names") {
        for (file, text) in flows::starter_flow_files(&name).expect("files") {
            let (frontmatter, _) = text[4..].split_once("\n---").expect("frontmatter");
            // Math prompts use "fidelity" in prose and node names, never as a key.
            assert!(
                frontmatter.lines().all(|line| {
                    let key = line.trim_start().split(':').next().unwrap_or_default();
                    !matches!(key, "fidelity" | "default_fidelity" | "thread_id")
                }),
                "{name}/{file}"
            );
        }
    }
    let temp = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(temp.path().join("roles")).expect("roles dir");
    for (name, text) in spark_assets::roles::assets() {
        fs::write(temp.path().join("roles").join(name), text).expect("role");
    }
    let roots = attractor_dsl::FlowRoots::new(temp.path(), None);
    for (name, sessions) in [
        (
            "software-development/focused-change",
            json!({"implementer": ["implement"]}),
        ),
        (
            "software-development/implement-change",
            json!({"implementer": ["implement"]}),
        ),
        (
            "software-development/design-change",
            json!({"designer": ["draft", "resolve"]}),
        ),
        (
            "software-development/investigate-bug",
            json!({"investigator": ["investigate"], "planner": ["propose_plan"]}),
        ),
        (
            "software-development/merge-change",
            json!({"merger": ["resolve_conflicts"]}),
        ),
        (
            "software-development/mission-retrospective",
            json!({"retrospective_author": ["review_mission"]}),
        ),
        (
            "software-development/run-retrospective",
            json!({"diagnostician": ["diagnose"]}),
        ),
        (
            "software-development/spec-implementation/implement-spec",
            json!({"architect": ["design_architecture"], "planner": ["plan_milestones"]}),
        ),
        (
            "software-development/spec-implementation/implement-milestone",
            json!({"implementer": ["implement"]}),
        ),
    ] {
        let flow = attractor_dsl::resolve_flow_references(&bundled_flow(name), &roots)
            .unwrap_or_else(|error| panic!("{name}: {}", error.detail()));
        assert_eq!(json!(flow.0.sessions()), sessions, "{name}");
    }
    let reviewer = attractor_dsl::parse_role(
        "adversarial-reviewer",
        &spark_assets::roles::assets()
            .into_iter()
            .find(|(name, _)| name == "adversarial-reviewer.md")
            .expect("adversarial reviewer")
            .1,
    )
    .expect("role");
    assert!(reviewer.isolated);
}

#[test]
fn role_files_declare_standing_and_its_budget() {
    // Only the Coordinator and the Chief of Staff are bundled standing roles,
    // on the default budget.
    for (file, text) in spark_assets::roles::assets() {
        let name = file.strip_suffix(".md").unwrap();
        let role = attractor_dsl::parse_role(name, &text).expect("role");
        assert_eq!(
            role.standing,
            matches!(name, "coordinator" | "chief-of-staff"),
            "{name}"
        );
        assert_eq!(role.budget, attractor_dsl::RoleBudget::default(), "{name}");
    }
    let parse = |front: &str| {
        attractor_dsl::parse_role("r", &format!("---\ntype: Role\n{front}---\nBody.\n"))
    };
    let role = parse("standing: true\nbudget:\n  concurrent_runs: 3\n").expect("role");
    assert!(role.standing);
    assert_eq!(role.budget.concurrent_runs, 3);
    // A per-day limit no longer exists.
    assert!(parse("standing: true\nbudget:\n  runs_per_day: 3\n").is_err());
    assert!(!parse("").expect("role").standing);
    let error = parse("budget:\n  concurrent_runs: 1\n").unwrap_err();
    assert!(error.contains("budget without standing: true"), "{error}");
    assert!(parse("standing: false\nbudget: {}\n").is_err());
}

#[test]
fn playbooks_are_packaged() {
    let playbooks = spark_assets::playbooks::assets();
    assert_eq!(
        playbooks
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>(),
        [
            "audit-remediation.md",
            "bug-report.md",
            "research-and-evaluation.md",
            "software-change.md",
            "software-delivery.md",
        ]
    );
}

#[test]
fn bundled_flow_and_playbook_descriptions_act_as_a_decision_catalog() {
    for name in flows::starter_flow_names().expect("starter flow names") {
        let flow = bundled_flow(&name);
        let description = flow.description.trim();
        assert!(!description.is_empty(), "{name}: missing description");
        assert!(
            description.len() <= 420,
            "{name}: description should stay concise (got {} chars): {description}",
            description.len()
        );
        if name.starts_with("examples/") {
            assert!(
                description.starts_with("Example"),
                "{name}: example flow must start with Example label: {description}"
            );
            assert!(
                description.contains("real project"),
                "{name}: example flow must steer agents away from real project work: {description}"
            );
        }
    }

    for (child, parent) in [
        (
            "software-development/draft-approach",
            "software-development/design-change",
        ),
        (
            "software-development/judge-candidate",
            "software-development/hill-climb",
        ),
        (
            "software-development/spec-implementation/implement-milestone",
            "software-development/spec-implementation/implement-spec",
        ),
        ("examples/dynamic-map-worker", "examples/dynamic-map"),
        (
            "examples/supervision/implementation-worker",
            "examples/supervision/supervised-implementation",
        ),
    ] {
        let description = bundled_flow(child).description;
        assert!(
            description.to_ascii_lowercase().contains("child subflow"),
            "{child}: must label itself as a child subflow: {description}"
        );
        assert!(
            description.contains(parent),
            "{child}: must name its parent flow {parent}: {description}"
        );
    }

    for (name, expected_terms) in [
        (
            "software-development/focused-change",
            &["well-scoped", "implement-change"][..],
        ),
        (
            "software-development/implement-change",
            &["artifact_path", "focused-change", "implement-spec"][..],
        ),
        (
            "software-development/design-change",
            &["artifact_path", "focused-change", "implement-change"][..],
        ),
        (
            "software-development/hill-climb",
            &["target_score", "focused-change"][..],
        ),
        (
            "software-development/spec-implementation/implement-spec",
            &["spec_path", "implement-change", "implement-milestone"][..],
        ),
    ] {
        let description = bundled_flow(name).description;
        for term in expected_terms {
            assert!(
                description.contains(term),
                "{name}: description lacks sibling/usage cue `{term}`: {description}"
            );
        }
    }

    for (name, text) in spark_assets::playbooks::assets() {
        let (frontmatter, _) = text
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---"))
            .unwrap_or_else(|| panic!("{name}: missing YAML frontmatter"));
        let description = frontmatter
            .lines()
            .find_map(|line| line.strip_prefix("description:"))
            .map(str::trim)
            .unwrap_or_default();
        assert!(!description.is_empty(), "{name}: missing description");
        assert!(
            description.starts_with("Open a mission with this playbook"),
            "{name}: description must state when to open a mission: {description}"
        );
        assert!(
            description.contains("single "),
            "{name}: description must contrast with launching a single flow: {description}"
        );
    }
}

#[test]
fn writing_principles_live_in_the_authoring_guide_and_roles_stand_alone() {
    let guide = guides::flow_definition_authoring_guide()
        .expect("authoring guide")
        .text()
        .expect("utf-8")
        .to_string();
    let principles = &guide[guide
        .find("## Writing Principles")
        .expect("principles section")..];
    let principles = &principles[..principles[3..].find("\n## ").expect("next section") + 3];
    for (number, title) in [
        "Trust the agent with the method.",
        "Match the guard to the real risk.",
        "Keep the record in the run.",
        "Separate making from checking.",
        "Hold scope.",
        "Stop honestly.",
    ]
    .iter()
    .enumerate()
    {
        assert!(
            principles.contains(&format!("{}. **{title}**", number + 1)),
            "{title}"
        );
    }
    assert_eq!(
        guides::assets()
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>(),
        guides::guide_names()
    );

    let role = |file: &str| {
        spark_assets::roles::assets()
            .into_iter()
            .find(|(name, _)| name == file)
            .unwrap_or_else(|| panic!("{file}"))
            .1
    };
    // The Chief of Staff checks a change with an existing flow that takes
    // its proposal as an artifact.
    let chief = role("chief-of-staff.md");
    assert!(chief.contains("software-development/design-change"));
    assert!(chief.contains("spark send --to <the handle the message came from> --message <reply>"));
    assert!(!chief.contains("--from <your handle>"));
    let inputs = json!(bundled_flow("software-development/design-change"))["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|input| input["key"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    for key in [
        "context.request.artifact_path",
        "context.request.objective",
        "context.request.constraints",
    ] {
        assert!(chief.contains(key), "{key}");
        assert!(inputs.iter().any(|input| input == key), "{key}");
    }
    for (file, others) in [
        ("chief-of-staff.md", &["Coordinator"][..]),
        ("coordinator.md", &["Chief of Staff"][..]),
        ("assistant.md", &["Coordinator", "Chief of Staff"][..]),
    ] {
        let text = role(file);
        for stale in others.iter().chain(&[
            "organization",
            "seed",
            "changelog",
            "spark trigger create",
            "--profile",
            "worktree add",
            "Workflow writing principles",
        ]) {
            assert!(!text.contains(stale), "{file}: {stale}");
        }
    }

    let assistant = role("assistant.md");
    for expected in [
        "Work directly",
        "substantial work",
        "Use a flow",
        "Open a mission",
        "spark flow list --text",
        "spark flow get <name> --inputs",
        "spark playbook list",
    ] {
        assert!(
            assistant.contains(expected),
            "assistant.md lacks {expected}"
        );
    }
    assert!(
        !assistant.contains("software-development/"),
        "assistant.md must stay flow-agnostic"
    );

    let coordinator = role("coordinator.md");
    for expected in [
        "Never edit, create, delete or commit project files yourself",
        "spark flow list --text",
        "spark flow get <name> --inputs",
        "spark playbook list",
        "context.request.artifact_path",
    ] {
        assert!(
            coordinator.contains(expected),
            "coordinator.md lacks {expected}"
        );
    }
}

#[test]
fn the_guide_lists_exactly_the_readable_spark_keys() {
    let guide = guides::flow_definition_authoring_guide()
        .expect("authoring guide")
        .text()
        .expect("utf-8")
        .to_string();
    let section = &guide[guide.find("## Context Keys").expect("context keys section")..];
    let table = &section[section.find("| Data |").expect("readable keys table")..];
    let listed: Vec<&str> = table
        .lines()
        .take_while(|line| line.starts_with('|'))
        .flat_map(|line| line.split('`').skip(1).step_by(2))
        .collect();
    assert_eq!(listed, attractor_core::READABLE_SPARK_KEYS);
}

/// No bundled instruction keeps working data in the project checkout: it
/// belongs in the project's private work area.
#[test]
fn bundled_instructions_keep_working_data_out_of_the_checkout() {
    let mut texts = Vec::new();
    for name in flows::starter_flow_names().expect("names") {
        for (file, text) in flows::starter_flow_files(&name).expect("files") {
            texts.push((format!("flows/{name}/{file}"), text));
        }
    }
    for (file, text) in spark_assets::roles::assets() {
        texts.push((format!("roles/{file}"), text));
    }
    for (file, text) in spark_assets::playbooks::assets() {
        texts.push((format!("playbooks/{file}"), text));
    }
    for name in guides::guide_names() {
        let guide = guides::load_guide(&name).expect("guide");
        texts.push((
            format!("guides/{name}"),
            guide.text().expect("utf-8").to_string(),
        ));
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

#[test]
fn reviewers_hold_the_evidence_rules_and_authors_resolve_findings_within_a_cap() {
    let role = |file: &str| {
        spark_assets::roles::assets()
            .into_iter()
            .find(|(name, _)| name == file)
            .unwrap_or_else(|| panic!("{file}"))
            .1
    };
    let reviewer = role("adversarial-reviewer.md");
    for rule in [
        "strong is something you ran",
        "A claimed action is not evidence that it happened.",
        "A check whose record you cannot find stays open",
        "Never raise a withdrawn finding again",
    ] {
        assert!(reviewer.contains(rule), "{rule}");
    }
    let author = attractor_dsl::parse_role("author", &role("author.md")).expect("author");
    assert!(!author.isolated);
    assert!(
        !author.persona.contains("context.review.contested"),
        "author.md must stay key-agnostic"
    );
    let assistant =
        attractor_dsl::parse_role("assistant", &role("assistant.md")).expect("assistant");
    assert!(assistant
        .persona
        .starts_with("You are the Spark workspace assistant."));

    // Reviewer and author nodes leave the generic rules to their roles.
    for name in flows::starter_flow_names().expect("names") {
        for (file, text) in flows::starter_flow_files(&name).expect("files") {
            if !text.contains("role: adversarial-reviewer") && !text.contains("role: author") {
                continue;
            }
            for duplicate in [
                "untrusted claim",
                "weak (",
                "weak evidence",
                "strong or sufficient medium",
                "mandatory feedback",
            ] {
                assert!(!text.contains(duplicate), "{name}/{file}: {duplicate}");
            }
        }
    }

    let node = |flow: &str, id: &str| json!(bundled_flow(flow).nodes[id]);
    let contested = json!("context.review.contested");
    for (flow, id, cap) in [
        ("software-development/focused-change", "implement", 10),
        ("software-development/implement-change", "implement", 10),
        ("software-development/investigate-bug", "investigate", 4),
        ("software-development/investigate-bug", "propose_plan", 4),
        (
            "software-development/mission-retrospective",
            "review_mission",
            4,
        ),
        ("software-development/run-retrospective", "diagnose", 4),
    ] {
        let node = node(flow, id);
        assert_eq!(node["runtime"]["max_visits"], json!(cap), "{flow}/{id}");
        let writes = node["contracts"]["writes_context"].as_array().unwrap();
        assert!(writes.contains(&contested), "{flow}/{id}");
        assert_eq!(node["role"], json!("author"), "{flow}/{id}");
        assert!(
            node["config"]["prompt"]
                .as_str()
                .unwrap()
                .contains("context.review.contested"),
            "{flow}/{id} prompt must name context.review.contested"
        );
    }
    // The validation fix loop is bounded by diagnose_validation's visits, not a counter node.
    let implement_change = bundled_flow("software-development/implement-change");
    assert_eq!(
        json!(implement_change.nodes["diagnose_validation"])["runtime"]["max_visits"],
        json!(3)
    );
    assert_eq!(
        json!(implement_change.nodes["diagnose_validation"])["role"],
        json!("adversarial-reviewer")
    );
    assert!(!implement_change
        .nodes
        .contains_key("count_validate_attempt"));
    assert!(!implement_change.nodes.contains_key("finalize_commit"));
    // The implementer and conflict resolver are agent steps run in their worktree.
    for (flow, id, key) in [
        (
            "software-development/focused-change",
            "implement",
            "context.workspace.path",
        ),
        (
            "software-development/implement-change",
            "implement",
            "context.workspace.path",
        ),
        (
            "software-development/merge-change",
            "resolve_conflicts",
            "context.integration.path",
        ),
    ] {
        let node = node(flow, id);
        assert_eq!(node["kind"], json!("agent_task"), "{flow}/{id}");
        assert_eq!(node["role"], json!("author"), "{flow}/{id}");
        assert_eq!(node["runtime"]["workdir_from"], json!(key), "{flow}/{id}");
    }
    for (flow, id, clear_route, expected_clears) in [
        (
            "software-development/focused-change",
            "review",
            "ready",
            &[
                "context.review.summary",
                "context.review.required_changes",
                "context.review.contested",
            ][..],
        ),
        (
            "software-development/implement-change",
            "evaluate",
            "ready",
            &[
                "context.review.summary",
                "context.review.required_changes",
                "context.review.contested",
            ][..],
        ),
        (
            "software-development/investigate-bug",
            "verify_investigation",
            "verified",
            &[
                "context.review.required_changes",
                "context.review.contested",
            ][..],
        ),
        (
            "software-development/investigate-bug",
            "verify_plan",
            "verified",
            &[
                "context.review.required_changes",
                "context.review.contested",
            ][..],
        ),
        (
            "software-development/mission-retrospective",
            "verify_review",
            "verified",
            &[
                "context.review.required_changes",
                "context.review.contested",
            ][..],
        ),
        (
            "software-development/run-retrospective",
            "verify_diagnosis",
            "verified",
            &[
                "context.review.required_changes",
                "context.review.contested",
            ][..],
        ),
    ] {
        let node = node(flow, id);
        assert_eq!(node["role"], json!("adversarial-reviewer"), "{flow}/{id}");
        assert!(
            node["contracts"]["reads_context"]
                .as_array()
                .unwrap()
                .contains(&contested),
            "{flow}/{id} reads_context"
        );
        assert!(
            !node["contracts"]["writes_context"]
                .as_array()
                .unwrap()
                .contains(&contested),
            "{flow}/{id} should clear contested via route clears_context, not writes_context"
        );
        assert_eq!(
            node["routes"][clear_route]["clears_context"],
            json!(expected_clears),
            "{flow}/{id}.{clear_route}.clears_context"
        );
    }
    assert_eq!(
        node("software-development/focused-change", "review")["routes"]["fix"]["clears_context"],
        json!([
            "context.validation.command_exit_code",
            "context.validation.command_output"
        ])
    );
}

/// Writes the bundled roles and flows under `root`, as Spark seeds them.
fn materialized_bundle(root: &Path) -> attractor_dsl::FlowRoots {
    fs::create_dir_all(root.join("roles")).expect("roles dir");
    for (name, text) in spark_assets::roles::assets() {
        fs::write(root.join("roles").join(name), text).expect("role");
    }
    for asset in flows::starter_flow_assets().expect("starter flow assets") {
        let path = root.join("flows").join(&asset.name);
        fs::create_dir_all(path.parent().unwrap()).expect("flow dir");
        fs::write(path, asset.content).expect("flow file");
    }
    attractor_dsl::FlowRoots::new(root, None)
}

/// The target `decision` selects at `node` in `flow`.
fn route_to<'a>(flow: &'a attractor_dsl::FlowDefinition, node: &str, decision: &str) -> &'a str {
    flow.route(node, decision)
        .map(|route| route.to.as_str())
        .unwrap_or_else(|| panic!("{node} declares no {decision} route"))
}

/// A bundled flow in its authored form, assembled like the loader does.
fn bundled_flow(name: &str) -> attractor_dsl::FlowDefinition {
    let files = flows::starter_flow_files(name).expect("bundled flow files");
    attractor_dsl::assemble_flow_files(&files)
        .unwrap_or_else(|error| panic!("{name} does not assemble: {}", error.detail()))
}

#[test]
fn spec_implementation_flows_use_map_isolated_worktree_roles_and_review_before_validation() {
    let spec = bundled_flow("software-development/spec-implementation/implement-spec");
    let spec_node = |id: &str| json!(spec.nodes[id]);

    assert_eq!(spec.id, "implement_spec_program");
    assert_eq!(
        spec.metadata
            .get("software_development")
            .and_then(|v| v.get("launcher")),
        Some(&json!(true))
    );
    let mut spec_ids = spec.nodes.keys().map(String::as_str).collect::<Vec<_>>();
    spec_ids.sort();
    assert_eq!(
        spec_ids,
        vec![
            "cleanup_workspace",
            "design_architecture",
            "done",
            "failed",
            "final_conformance_audit",
            "plan_milestones",
            "prepare_workspace",
            "review_architecture",
            "review_milestones",
            "run_milestones",
            "start",
        ]
    );
    assert!(!spec.nodes.contains_key("cleanup_failed"));
    assert!(!spec.nodes.contains_key("blocked_exit"));

    let spec_inputs = spec
        .inputs
        .iter()
        .map(|input| (input.key.as_str(), input.required))
        .collect::<Vec<_>>();
    assert_eq!(
        spec_inputs,
        vec![
            ("context.request.spec_path", true),
            ("context.request.validation_command", false),
        ]
    );
    for input in &spec.inputs {
        assert!(!input.description.trim().is_empty(), "{}", input.key);
    }

    for (from, decision, to) in [
        ("start", "next", "prepare_workspace"),
        ("prepare_workspace", "done", "design_architecture"),
        (
            "design_architecture",
            "ready_for_review",
            "review_architecture",
        ),
        ("design_architecture", "unfinished", "design_architecture"),
        ("design_architecture", "blocked", "failed"),
        ("review_architecture", "approved", "plan_milestones"),
        ("review_architecture", "revise", "design_architecture"),
        ("review_architecture", "blocked", "failed"),
        ("plan_milestones", "ready_for_review", "review_milestones"),
        ("plan_milestones", "unfinished", "plan_milestones"),
        ("plan_milestones", "blocked", "failed"),
        ("review_milestones", "approved", "run_milestones"),
        ("review_milestones", "revise", "plan_milestones"),
        ("review_milestones", "blocked", "failed"),
        ("run_milestones", "done", "final_conformance_audit"),
        ("run_milestones", "empty", "final_conformance_audit"),
        ("run_milestones", "failed", "failed"),
        ("final_conformance_audit", "complete", "cleanup_workspace"),
        ("final_conformance_audit", "extend", "plan_milestones"),
        ("final_conformance_audit", "blocked", "failed"),
        ("cleanup_workspace", "done", "done"),
    ] {
        assert_eq!(
            route_to(&spec, from, decision),
            to,
            "spec {from}.{decision}"
        );
    }

    let prepare = spec_node("prepare_workspace");
    assert_eq!(prepare["kind"], json!("tool"));
    assert_eq!(
        prepare["config"]["env_map"],
        json!({
            "SPARK_RUN_ID": "internal.run_id",
            "SPARK_SPEC_PATH": "context.request.spec_path",
        })
    );
    assert_eq!(
        prepare["contracts"]["writes_context"],
        json!([
            "context.workspace.path",
            "context.workspace.branch",
            "context.workspace.base_commit",
            "context.spec.path",
        ])
    );

    let cleanup = spec_node("cleanup_workspace");
    assert_eq!(cleanup["kind"], json!("tool"));
    assert_eq!(
        cleanup["contracts"]["writes_context"],
        json!(["context.workspace.commit"])
    );

    let run_milestones = spec_node("run_milestones");
    assert_eq!(run_milestones["kind"], json!("map"));
    assert_eq!(run_milestones["runtime"]["max_visits"], json!(4));
    assert_eq!(
        run_milestones["config"]["flow_ref"],
        json!("implement-milestone")
    );
    assert_eq!(
        run_milestones["config"]["items_from"],
        json!("context.spec.milestones")
    );
    assert_eq!(run_milestones["config"]["id_field"], json!("id"));
    assert_eq!(
        run_milestones["config"]["depends_on_field"],
        json!("depends_on")
    );
    assert_eq!(run_milestones["config"]["max_parallel"], json!(1));
    assert_eq!(
        run_milestones["config"]["on_item_failure"],
        json!("fail_fast")
    );
    assert_eq!(
        run_milestones["config"]["outputs_to"],
        json!("context.spec.milestone_results")
    );
    assert_eq!(
        run_milestones["config"]["input_map"],
        json!({
            "context.workspace.path": "context.workspace.path",
            "context.workspace.branch": "context.workspace.branch",
            "context.workspace.base_commit": "context.workspace.base_commit",
            "context.spec.path": "context.spec.path",
            "context.spec.architecture": "context.spec.architecture",
            "context.request.validation_command": "context.request.validation_command",
            "context.milestone.id": "item.id",
            "context.milestone.title": "item.title",
            "context.milestone.objective": "item.objective",
            "context.milestone.requirement_ids": "item.requirement_ids",
            "context.milestone.acceptance_criteria": "item.acceptance_criteria",
            "context.milestone.target_paths": "item.target_paths",
            "context.milestone.dependency_outputs": "dependency_outputs",
        })
    );
    assert_eq!(
        run_milestones["config"]["output_map"],
        json!({
            "context.milestone.summary": "summary",
            "context.milestone.commit": "commit",
        })
    );

    for (id, session, cap) in [
        ("design_architecture", "architect", 6),
        ("plan_milestones", "planner", 6),
    ] {
        let node = spec_node(id);
        assert_eq!(node["role"], json!("author"), "spec/{id}");
        assert_eq!(node["runtime"]["session"], json!(session), "spec/{id}");
        assert_eq!(
            node["runtime"]["workdir_from"],
            json!("context.workspace.path"),
            "spec/{id}"
        );
        assert_eq!(node["runtime"]["max_visits"], json!(cap), "spec/{id}");
        assert!(
            node["contracts"]["writes_context"]
                .as_array()
                .unwrap()
                .contains(&json!("context.review.contested")),
            "spec/{id} must write context.review.contested"
        );
        assert!(
            node["config"]["prompt"]
                .as_str()
                .unwrap()
                .contains("context.review.contested"),
            "spec/{id} prompt must name context.review.contested"
        );
    }

    let review_clears = json!([
        "context.review.summary",
        "context.review.required_changes",
        "context.review.contested",
    ]);
    for (id, decision, cap) in [
        ("review_architecture", "approved", None),
        ("review_milestones", "approved", None),
        ("final_conformance_audit", "complete", Some(4)),
    ] {
        let node = spec_node(id);
        assert_eq!(node["role"], json!("adversarial-reviewer"), "spec/{id}");
        assert!(node["runtime"]["session"].is_null(), "spec/{id}");
        assert_eq!(
            node["runtime"]["workdir_from"],
            json!("context.workspace.path"),
            "spec/{id}"
        );
        if let Some(cap) = cap {
            assert_eq!(node["runtime"]["max_visits"], json!(cap), "spec/{id}");
        }
        assert!(
            !spec.nodes[id].routes.contains_key("unfinished"),
            "spec/{id} must not self-loop unfinished"
        );
        assert_eq!(
            node["routes"][decision]["clears_context"], review_clears,
            "spec/{id}.{decision}.clears_context"
        );
    }

    let milestone = bundled_flow("software-development/spec-implementation/implement-milestone");
    let ms_node = |id: &str| json!(milestone.nodes[id]);
    assert_eq!(milestone.id, "implement_milestone");
    assert_ne!(
        milestone
            .metadata
            .get("software_development")
            .and_then(|v| v.get("launcher"))
            .and_then(serde_json::Value::as_bool),
        Some(true)
    );
    let mut ms_ids = milestone
        .nodes
        .keys()
        .map(String::as_str)
        .collect::<Vec<_>>();
    ms_ids.sort();
    assert_eq!(
        ms_ids,
        vec!["done", "failed", "implement", "review", "start", "validate"]
    );
    assert!(!milestone.nodes.contains_key("blocked_exit"));

    // Child inputs cover every key passed by run_milestones's input_map.
    let child_input_keys = milestone
        .inputs
        .iter()
        .map(|input| input.key.as_str())
        .collect::<Vec<_>>();
    for key in run_milestones["config"]["input_map"]
        .as_object()
        .unwrap()
        .keys()
    {
        assert!(
            child_input_keys.contains(&key.as_str()),
            "implement-milestone missing input {key}"
        );
    }
    for input in &milestone.inputs {
        assert!(!input.description.trim().is_empty(), "{}", input.key);
        let expect_required = !matches!(
            input.key.as_str(),
            "context.request.validation_command" | "context.milestone.dependency_outputs"
        );
        assert_eq!(input.required, expect_required, "{}", input.key);
    }

    // Review runs before validation, and validation routes passed -> done / rejected -> implement.
    for (from, decision, to) in [
        ("start", "next", "implement"),
        ("implement", "ready_for_review", "review"),
        ("implement", "unfinished", "implement"),
        ("implement", "blocked", "failed"),
        ("review", "ready", "validate"),
        ("review", "fix", "implement"),
        ("review", "blocked", "failed"),
        ("validate", "passed", "done"),
        ("validate", "rejected", "implement"),
    ] {
        assert_eq!(
            route_to(&milestone, from, decision),
            to,
            "milestone {from}.{decision}"
        );
    }

    let implement = ms_node("implement");
    assert_eq!(implement["role"], json!("author"));
    assert_eq!(implement["runtime"]["session"], json!("implementer"));
    assert_eq!(
        implement["runtime"]["workdir_from"],
        json!("context.workspace.path")
    );
    assert_eq!(implement["runtime"]["max_visits"], json!(10));
    assert_eq!(
        implement["contracts"]["writes_context"],
        json!([
            "context.validation.command",
            "context.milestone.summary",
            "context.review.contested",
        ])
    );

    let review = ms_node("review");
    assert_eq!(review["role"], json!("adversarial-reviewer"));
    assert!(review["runtime"]["session"].is_null());
    assert_eq!(
        review["runtime"]["workdir_from"],
        json!("context.workspace.path")
    );
    assert!(!milestone.nodes["review"].routes.contains_key("unfinished"));
    assert_eq!(review["routes"]["ready"]["clears_context"], review_clears);
    assert_eq!(
        review["routes"]["fix"]["clears_context"],
        json!([
            "context.validation.command_exit_code",
            "context.validation.command_output",
        ])
    );

    let validate = ms_node("validate");
    assert_eq!(validate["kind"], json!("tool"));
    assert_eq!(validate["config"]["decision_field"], json!("decision"));
    assert_eq!(
        validate["contracts"]["writes_context"],
        json!([
            "context.validation.command_exit_code",
            "context.validation.command_output",
            "context.milestone.commit",
        ])
    );

    // Hygiene across both flows: no result_summary boilerplate, no redundant JSON envelope tail,
    // no boilerplate route descriptions on start/tool/map, no global spec-implementation/current symlink.
    for flow_name in [
        "software-development/spec-implementation/implement-spec",
        "software-development/spec-implementation/implement-milestone",
    ] {
        let flow = bundled_flow(flow_name);
        for (id, node) in &flow.nodes {
            let value = json!(node);
            let kind = value["kind"].as_str().unwrap_or_default();
            if kind == "exit" {
                let cfg = &value["config"];
                assert!(
                    cfg.get("result_summary").is_none() || cfg["result_summary"].is_null(),
                    "{flow_name}/{id} must omit result_summary: {cfg}"
                );
            }
            if matches!(kind, "start" | "tool" | "map") {
                for (decision, route) in &node.routes {
                    assert!(
                        route.description.is_empty(),
                        "{flow_name}/{id}.{decision} should omit boilerplate route description"
                    );
                }
            }
            if kind == "agent_task" {
                let prompt = value["config"]["prompt"].as_str().unwrap_or_default();
                assert!(
                    !prompt.contains("Respond with ONLY a JSON decision envelope."),
                    "{flow_name}/{id}: redundant JSON envelope tail"
                );
            }
        }
        for (file, text) in flows::starter_flow_files(flow_name).expect("files") {
            assert!(
                !text.contains("spec-implementation/current"),
                "{flow_name}/{file} must not reference legacy global symlink"
            );
        }
    }
}

#[test]
fn independent_checks_receive_the_original_request_and_the_work_under_review() {
    for name in [
        "critique-design",
        "evaluate",
        "feasibility-study",
        "investigate-question",
        "plan-implementation",
        "verify-claims",
    ] {
        let flow = bundled_flow(&format!("software-development/{name}"));
        let first = route_to(&flow, "start", "next");
        let review = route_to(&flow, first, "done");
        let reviewer = &flow.nodes[review];
        assert_eq!(
            reviewer.role.as_deref(),
            Some("adversarial-reviewer"),
            "{name}"
        );
        let reads = &reviewer.contracts.as_ref().unwrap().reads_context;
        let draft = &flow.nodes[first].contracts.as_ref().unwrap().writes_context;
        assert!(!draft.is_empty(), "{name}");
        for key in flow.inputs.iter().map(|input| &input.key).chain(draft) {
            assert!(reads.contains(key), "{name}/{review} missing {key}");
        }
        assert_eq!(route_to(&flow, review, "done"), "done", "{name}");
    }
}

#[test]
fn analysis_flows_end_with_their_result_and_investigate_bug_verifies_its_plan() {
    for name in [
        "software-development/audit-codebase",
        "software-development/critique-design",
        "software-development/design-change",
        "software-development/evaluate",
        "software-development/feasibility-study",
        "software-development/investigate-bug",
        "software-development/investigate-question",
        "software-development/mission-retrospective",
        "software-development/plan-implementation",
        "software-development/run-retrospective",
        "software-development/verify-claims",
    ] {
        let flow = bundled_flow(name);
        assert!(
            !flow.nodes.values().any(|node| {
                let kind = serde_json::to_value(&node.kind).unwrap();
                kind == "human_gate" || kind == "subflow"
            }),
            "{name} must end with its result"
        );
    }
    let flow = bundled_flow("software-development/investigate-bug");
    for (from, decision, to) in [
        ("propose_plan", "ready_for_review", "verify_plan"),
        ("verify_plan", "verified", "done"),
        ("verify_plan", "gaps", "propose_plan"),
    ] {
        assert_eq!(route_to(&flow, from, decision), to, "{from}.{decision}");
    }
}

#[test]
fn bundled_flows_are_model_and_harness_agnostic() {
    for name in flows::starter_flow_names().expect("names") {
        let flow = bundled_flow(&name);
        assert!(
            flow.defaults.llm_provider.is_none()
                && flow.defaults.llm_model.is_none()
                && flow.defaults.reasoning_effort.is_none(),
            "{name}/flow.md must not hardcode provider, model, or reasoning_effort in defaults: {:?}",
            flow.defaults
        );
        for (node_id, node) in &flow.nodes {
            if let Some(execution) = &node.execution {
                assert!(
                    execution.llm_provider.is_none()
                        && execution.llm_model.is_none()
                        && execution.reasoning_effort.is_none(),
                    "{name}/{node_id}.md must not hardcode provider, model, or reasoning_effort in execution: {:?}",
                    execution
                );
            }
        }
        for (file, text) in flows::starter_flow_files(&name).expect("files") {
            let (frontmatter, _) = text[4..].split_once("\n---").expect("frontmatter");
            assert!(
                frontmatter.lines().all(|line| {
                    let key = line.trim_start().split(':').next().unwrap_or_default();
                    !matches!(key, "llm_provider" | "llm_model" | "reasoning_effort")
                }),
                "{name}/{file} frontmatter still declares a hardcoded model or effort key"
            );
        }
    }
}

#[test]
fn design_change_chooses_among_drafts_then_reviews_with_isolated_lenses() {
    let flow = bundled_flow("software-development/design-change");
    let node = |id: &str| json!(flow.nodes[id]);
    let mut ids = flow.nodes.keys().map(String::as_str).collect::<Vec<_>>();
    ids.sort();
    let reviewers = [
        "codebase_check",
        "critic",
        "naive_reader",
        "readiness",
        "zoom_out",
    ];
    let mut expected = vec![
        "choose",
        "done",
        "draft",
        "explore",
        "failed",
        "fan_in",
        "prepare_drafts",
        "resolve",
        "review",
        "route_request",
        "start",
        "synthesize",
    ];
    expected.extend(reviewers);
    expected.sort();
    assert_eq!(ids, expected);

    // Optional `context.request.artifact_path` defaults to "" so the switch
    // node `route_request` routes cleanly when omitted.
    let artifact_input = flow
        .inputs
        .iter()
        .find(|input| input.key == "context.request.artifact_path")
        .expect("context.request.artifact_path input");
    assert_eq!(artifact_input.default, Some(json!("")));

    let route_request = node("route_request");
    assert_eq!(route_request["kind"], json!("switch"));
    assert_eq!(
        route_request["config"]["on"],
        json!("context.request.artifact_path")
    );
    assert_eq!(route_request["config"]["cases"], json!({"\"\"": "new"}));
    assert_eq!(route_request["config"]["otherwise"], json!("existing"));

    // Optional `context.request.models` input defaults to an empty list so
    // `prepare_drafts` can bind it cleanly when omitted.
    let models_input = flow
        .inputs
        .iter()
        .find(|input| input.key == "context.request.models")
        .expect("context.request.models input");
    assert_eq!(models_input.r#type, "json");
    assert!(!models_input.required);
    assert_eq!(models_input.default, Some(json!([])));

    let prepare = node("prepare_drafts");
    assert_eq!(prepare["kind"], json!("tool"));
    assert_eq!(
        prepare["config"]["env_map"],
        json!({"SPARK_MODELS": "context.request.models"})
    );
    assert_eq!(
        prepare["contracts"]["writes_context"],
        json!(["context.explore.items"])
    );

    let explore = node("explore");
    assert_eq!(explore["kind"], json!("map"));
    assert_eq!(explore["config"]["flow_ref"], json!("draft-approach"));
    assert_eq!(
        explore["config"]["items_from"],
        json!("context.explore.items")
    );
    assert_eq!(explore["config"]["id_field"], json!("id"));
    assert_eq!(explore["config"]["execution_field"], json!("execution"));
    assert_eq!(explore["config"]["max_parallel"], json!(4));
    assert_eq!(explore["config"]["on_item_failure"], json!("continue"));
    assert_eq!(
        explore["config"]["input_map"],
        json!({
            "context.draft.aim": "item.aim",
            "context.request.constraints": "context.request.constraints",
            "context.request.objective": "context.request.objective",
            "context.request.target_paths": "context.request.target_paths",
        })
    );
    assert_eq!(
        explore["config"]["output_map"],
        json!({"context.approach.draft": "draft"})
    );
    assert_eq!(
        explore["config"]["outputs_to"],
        json!("context.explore.drafts")
    );
    assert_eq!(
        explore["contracts"]["writes_context"],
        json!(["context.explore.drafts"])
    );

    // The mapped child flow drafts one approach in a fresh session with the
    // author role and no hardcoded model (map item execution overrides role).
    let child = bundled_flow("software-development/draft-approach");
    let drafter = json!(child.nodes["draft_approach"]);
    assert_eq!(drafter["kind"], json!("agent_task"));
    assert_eq!(drafter["role"], json!("author"));
    assert!(drafter["runtime"]["session"].is_null());
    assert!(drafter["execution"].is_null());
    assert_eq!(
        drafter["contracts"]["reads_context"],
        json!([
            "context.request.objective",
            "context.request.target_paths",
            "context.request.constraints",
            "context.draft.aim",
        ])
    );
    assert_eq!(
        drafter["contracts"]["writes_context"],
        json!(["context.approach.draft"])
    );

    assert_eq!(node("choose")["role"], json!("adversarial-reviewer"));
    assert_eq!(
        node("choose")["contracts"]["reads_context"],
        json!([
            "context.explore.drafts",
            "context.request.objective",
            "context.request.constraints",
        ])
    );

    for id in ["draft", "resolve"] {
        assert_eq!(node(id)["role"], json!("author"), "{id}");
        assert_eq!(node(id)["runtime"]["session"], json!("designer"), "{id}");
    }
    assert!(!node("draft")["contracts"]["writes_context"]
        .as_array()
        .unwrap()
        .contains(&json!("context.review.contested")));
    assert!(node("resolve")["contracts"]["writes_context"]
        .as_array()
        .unwrap()
        .contains(&json!("context.review.contested")));
    assert!(node("resolve")["config"]["prompt"]
        .as_str()
        .unwrap()
        .contains("context.review.contested"));
    assert_eq!(node("review")["kind"], json!("parallel"));
    assert_eq!(node("review")["runtime"]["max_visits"], json!(3));
    for id in reviewers {
        let reviewer = node(id);
        assert_eq!(reviewer["role"], json!("adversarial-reviewer"), "{id}");
        assert!(reviewer["runtime"]["session"].is_null(), "{id}");
        // Lenses that judge fit read the request; the others only the document.
        let reads = if matches!(id, "codebase_check" | "naive_reader") {
            json!(["context.design.path"])
        } else {
            json!([
                "context.design.path",
                "context.request.objective",
                "context.request.constraints"
            ])
        };
        assert_eq!(reviewer["contracts"]["reads_context"], reads, "{id}");
        // Complete findings reach `synthesize` through the branch context.
        assert_eq!(
            reviewer["contracts"]["writes_context"],
            json!(["context.review.lens_findings"]),
            "{id}"
        );
    }
    let synthesize = node("synthesize");
    assert!(synthesize["role"].is_null());
    assert!(synthesize["runtime"]["session"].is_null());
    assert_eq!(
        synthesize["contracts"]["writes_context"],
        json!(["context.review.findings"])
    );

    // Branches settle at fan_in; every lens ends there or at the shared failure.
    let mut edges = flow
        .edges()
        .into_iter()
        .map(|edge| (edge.from, edge.to))
        .collect::<Vec<_>>();
    edges.sort();
    edges.dedup();
    let mut expected = vec![
        ("start", "route_request"),
        ("route_request", "draft"),
        ("route_request", "prepare_drafts"),
        ("prepare_drafts", "explore"),
        ("explore", "choose"),
        ("explore", "failed"),
        ("choose", "draft"),
        ("choose", "failed"),
        ("draft", "draft"),
        ("draft", "failed"),
        ("draft", "review"),
        ("fan_in", "synthesize"),
        ("synthesize", "failed"),
        ("synthesize", "resolve"),
        ("resolve", "done"),
        ("resolve", "failed"),
        ("resolve", "resolve"),
        ("resolve", "review"),
        ("review", "fan_in"),
    ];
    for id in reviewers {
        expected.extend([("review", id), (id, "fan_in"), (id, "failed")]);
        assert!(
            node(id)["config"]["prompt"]
                .as_str()
                .unwrap()
                .contains("Pre-existing:"),
            "{id} must retain the Pre-existing: rule"
        );
    }
    let mut expected = expected
        .into_iter()
        .map(|(from, to)| (from.to_string(), to.to_string()))
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(edges, expected);
}

#[test]
fn merge_change_skips_validation_only_when_the_target_is_the_merge_base() {
    let flow = bundled_flow("software-development/merge-change");
    assert!(!flow.nodes.contains_key("normalize_task"));
    assert!(!flow.nodes.contains_key("check_conflicts"));
    assert!(!flow.nodes.contains_key("check_target_moved"));
    assert_eq!(
        flow.nodes["prepare_integration"]
            .routes
            .keys()
            .collect::<Vec<_>>(),
        ["conflicts", "tested", "untested"]
    );
    for (from, decision, to) in [
        ("start", "next", "prepare_integration"),
        ("prepare_integration", "conflicts", "resolve_conflicts"),
        ("prepare_integration", "tested", "finish_merge"),
        (
            "prepare_integration",
            "untested",
            "check_validation_command",
        ),
        ("resolve_conflicts", "done", "check_validation_command"),
        (
            "check_validation_command",
            "discover",
            "discover_validation",
        ),
        ("check_validation_command", "validate", "validate"),
        ("discover_validation", "done", "validate"),
        ("validate", "done", "finish_merge"),
        ("finish_merge", "done", "done"),
    ] {
        assert_eq!(route_to(&flow, from, decision), to, "{from}.{decision}");
    }
    let validation_input = flow
        .inputs
        .iter()
        .find(|input| input.key == "context.request.validation_command")
        .expect("validation_command input");
    assert_eq!(validation_input.default, Some(json!("")));
    let check_cmd = json!(flow.nodes["check_validation_command"].config);
    assert_eq!(check_cmd["on"], json!("context.request.validation_command"));
    assert_eq!(check_cmd["cases"], json!({"\"\"": "discover"}));
    assert_eq!(check_cmd["otherwise"], json!("validate"));

    let prepare = serde_json::to_value(&flow.nodes["prepare_integration"].config).unwrap();
    assert_eq!(prepare["decision_field"], json!("decision"));
    let finish = serde_json::to_value(&flow.nodes["finish_merge"].config).unwrap();
    for scenario in [
        "clean",
        "clean-target-moved",
        "conflict",
        "unrelated",
        "already-integrated",
    ] {
        let temp = tempfile::tempdir().unwrap();
        let work_root = tempfile::tempdir().unwrap();
        let work = work_root.path().join(r"work\area");
        let integration = work.join("integrations/merge-check");
        let repo = temp.path();
        seed_change_repository(repo);
        run_git(repo, &["branch", "-M", "target"]);
        run_git(repo, &["config", "user.name", "Contracts"]);
        run_git(repo, &["config", "user.email", "contracts@example.com"]);
        if scenario == "unrelated" {
            run_git(repo, &["checkout", "--orphan", "source"]);
            run_git(repo, &["rm", "-f", "seed.txt"]);
        } else {
            run_git(repo, &["checkout", "-b", "source"]);
        }
        if scenario != "already-integrated" {
            fs::write(repo.join("seed.txt"), "source").unwrap();
            run_git(repo, &["add", "seed.txt"]);
            run_git(repo, &["commit", "-m", "source"]);
        }
        run_git(repo, &["checkout", "target"]);
        if scenario == "conflict" {
            fs::write(repo.join("seed.txt"), "target").unwrap();
            run_git(repo, &["add", "seed.txt"]);
            run_git(repo, &["commit", "-m", "target"]);
        }
        if scenario == "clean-target-moved" {
            fs::write(repo.join("other.txt"), "target").unwrap();
            run_git(repo, &["add", "other.txt"]);
            run_git(repo, &["commit", "-m", "target"]);
        }
        let output = Command::new("sh")
            .arg("-ec")
            .arg(prepare["command"].as_str().unwrap())
            .current_dir(repo)
            .env("SPARK_SOURCE_REF", "source")
            .env("SPARK_RUN_ID", "merge-check")
            .env("SPARK_PROJECT_WORK_DIR", &work)
            .output()
            .unwrap();
        if matches!(scenario, "unrelated" | "already-integrated") {
            assert!(
                !output.status.success(),
                "{scenario} must not reach finish_merge"
            );
            continue;
        }
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(Path::new(result["path"].as_str().unwrap()), integration);
        assert!(!repo.join(".spark").exists());
        let status = Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(repo)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8(status.stdout).unwrap(), "");
        assert_eq!(
            result["conflict_count"],
            if scenario == "conflict" { 1 } else { 0 }
        );
        // Only an unmoved target skips validation: the merged tree is the source's.
        assert_eq!(result["target_moved"], json!(scenario != "clean"));
        assert_eq!(
            result["decision"],
            json!(match scenario {
                "conflict" => "conflicts",
                "clean" => "tested",
                _ => "untested",
            })
        );
        if scenario.starts_with("clean") {
            // Unexpected untracked files left in the integration worktree must block finish_merge
            // rather than being blindly staged by `git add --all`.
            if scenario == "clean-target-moved" {
                fs::write(integration.join("leftover.tmp"), "untracked").unwrap();
                let dirty_untracked = Command::new("sh")
                    .arg("-ec")
                    .arg(finish["command"].as_str().unwrap())
                    .current_dir(repo)
                    .env("SPARK_INTEGRATION_PATH", result["path"].as_str().unwrap())
                    .env(
                        "SPARK_TARGET_COMMIT",
                        result["target_commit"].as_str().unwrap(),
                    )
                    .env("SPARK_SOURCE_REF", "source")
                    .env("SPARK_RUN_ID", "merge-check")
                    .output()
                    .unwrap();
                assert!(!dirty_untracked.status.success());
                assert!(String::from_utf8_lossy(&dirty_untracked.stderr)
                    .contains("unexpected untracked files"));
                fs::remove_file(integration.join("leftover.tmp")).unwrap();

                // Unstaged modifications must also block finish_merge.
                fs::write(integration.join("seed.txt"), "unstaged edit").unwrap();
                let dirty_unstaged = Command::new("sh")
                    .arg("-ec")
                    .arg(finish["command"].as_str().unwrap())
                    .current_dir(repo)
                    .env("SPARK_INTEGRATION_PATH", result["path"].as_str().unwrap())
                    .env(
                        "SPARK_TARGET_COMMIT",
                        result["target_commit"].as_str().unwrap(),
                    )
                    .env("SPARK_SOURCE_REF", "source")
                    .env("SPARK_RUN_ID", "merge-check")
                    .output()
                    .unwrap();
                assert!(!dirty_unstaged.status.success());
                assert!(
                    String::from_utf8_lossy(&dirty_unstaged.stderr).contains("unstaged changes")
                );
                run_git(&integration, &["checkout", "--", "seed.txt"]);
            }
            let output = Command::new("sh")
                .arg("-ec")
                .arg(finish["command"].as_str().unwrap())
                .current_dir(repo)
                .env("SPARK_INTEGRATION_PATH", result["path"].as_str().unwrap())
                .env(
                    "SPARK_TARGET_COMMIT",
                    result["target_commit"].as_str().unwrap(),
                )
                .env("SPARK_SOURCE_REF", "source")
                .env("SPARK_RUN_ID", "merge-check")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(fs::read_to_string(repo.join("seed.txt")).unwrap(), "source");
            let parents = Command::new("git")
                .args(["show", "-s", "--format=%P", "HEAD"])
                .current_dir(repo)
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&parents.stdout)
                    .split_whitespace()
                    .count(),
                2
            );
            assert!(!integration.exists());
        }
    }
}

#[test]
fn run_retrospective_locates_default_and_external_run_directories() {
    let flow = bundled_flow("software-development/run-retrospective");
    let config = serde_json::to_value(&flow.nodes["locate_run"].config).unwrap();
    let temp = tempfile::tempdir().unwrap();
    for dir in ["project-a/runs/run-default", "project-b/run-external"] {
        fs::create_dir_all(temp.path().join(dir)).unwrap();
        fs::write(temp.path().join(dir).join("manifest.json"), "{}").unwrap();
    }
    // A directory named like a run without manifest.json (even with a legacy run.json) is not one.
    fs::create_dir_all(temp.path().join("project-a/work/run-other")).unwrap();
    fs::create_dir_all(temp.path().join("project-a/run-other")).unwrap();
    fs::write(
        temp.path().join("project-a/run-other").join("run.json"),
        "{}",
    )
    .unwrap();
    let locate = |run: &str| {
        Command::new("sh")
            .arg("-c")
            .arg(config["command"].as_str().unwrap())
            .env("SPARK_RUNS_ROOT", temp.path())
            .env("SPARK_TARGET_RUN_ID", run)
            .output()
            .unwrap()
    };
    for (run, dir) in [
        ("run-default", "project-a/runs/run-default"),
        ("run-external", "project-b/run-external"),
    ] {
        let output = locate(run);
        assert!(output.status.success(), "{run}");
        let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            Path::new(result["run_dir"].as_str().unwrap()),
            temp.path().join(dir)
        );
    }
    let missing = locate("run-other");
    assert_eq!(missing.status.code(), Some(2));
    let missing_json: serde_json::Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(missing_json["run_dir"], serde_json::Value::Null);
    assert_eq!(route_to(&flow, "locate_run", "missing"), "failed");

    for node_id in ["diagnose", "verify_diagnosis"] {
        let node = serde_json::to_value(&flow.nodes[node_id]).unwrap();
        let reads = node["contracts"]["reads_context"]
            .as_array()
            .expect("reads_context");
        assert!(
            reads.contains(&serde_json::json!("context.request.run_id")),
            "run-retrospective/{node_id} must read context.request.run_id"
        );
        let prompt = node["config"]["prompt"].as_str().expect("agent prompt");
        for expected in [
            "spark run get <run_id>",
            "spark run checkpoint <run_id>",
            "spark run journal <run_id>",
            "spark run transcript <run_id>",
            "context.retro.run_dir",
        ] {
            assert!(
                prompt.contains(expected),
                "run-retrospective/{node_id} missing {expected}"
            );
        }
    }
    for (file, text) in
        flows::starter_flow_files("software-development/run-retrospective").expect("files")
    {
        for removed in ["run.json", "checkpoint.json", "events.jsonl"] {
            assert!(
                !text.contains(removed),
                "run-retrospective/{file} still references {removed}"
            );
        }
    }
}

#[test]
fn mission_retrospective_reads_missions_through_the_cli_not_the_state_db() {
    let flow = bundled_flow("software-development/mission-retrospective");
    assert_eq!(route_to(&flow, "start", "next"), "review_mission");
    for node_id in ["review_mission", "verify_review"] {
        let config = serde_json::to_value(&flow.nodes[node_id].config).unwrap();
        let prompt = config["prompt"].as_str().expect("agent prompt");
        assert!(prompt.contains("spark mission get"), "{node_id}");
        assert!(prompt.contains("spark conversation read"), "{node_id}");
        // Older turns and other projects' missions are reachable, not skipped.
        assert!(prompt.contains("--before"), "{node_id}");
        assert!(prompt.contains("older_cursor"), "{node_id}");
        assert!(
            prompt.contains("spark mission list --all-projects"),
            "{node_id}"
        );
        for expected in [
            "spark run get",
            "spark run checkpoint",
            "spark run journal",
            "spark run artifacts",
            "internal.runs_dir",
        ] {
            assert!(
                prompt.contains(expected),
                "mission-retrospective/{node_id} missing {expected}"
            );
        }
        assert!(!prompt.contains("state_db"), "{node_id}");
    }
    for (file, text) in
        flows::starter_flow_files("software-development/mission-retrospective").expect("files")
    {
        assert!(!text.contains("state.sqlite3"), "{file}");
        assert!(!text.contains("python3"), "{file}");
        for removed in ["run.json", "checkpoint.json", "events.jsonl"] {
            assert!(
                !text.contains(removed),
                "mission-retrospective/{file} still references {removed}"
            );
        }
    }
}

#[test]
fn focused_change_workspace_commits_branch_and_cleans_up_worktree() {
    let flow = bundled_flow("software-development/focused-change");
    assert!(!flow.nodes.contains_key("finalize_commit"));
    for (from, decision, to) in [
        ("start", "next", "prepare_workspace"),
        ("prepare_workspace", "done", "implement"),
        ("implement", "ready_for_review", "review"),
        ("review", "fix", "implement"),
        ("review", "ready", "validate"),
        ("validate", "rejected", "implement"),
        ("validate", "passed", "cleanup_workspace"),
        ("cleanup_workspace", "done", "done"),
    ] {
        assert_eq!(route_to(&flow, from, decision), to, "{from}.{decision}");
    }

    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("project");
    fs::create_dir(&repo).unwrap();
    seed_change_repository(&repo);
    // Exercise JSON escaping of Windows backslashes even on Unix.
    let work = temp.path().join(r"work\area");

    let prepare = serde_json::to_value(&flow.nodes["prepare_workspace"].config).unwrap();
    let validate = serde_json::to_value(&flow.nodes["validate"].config).unwrap();
    let cleanup = serde_json::to_value(&flow.nodes["cleanup_workspace"].config).unwrap();

    let run_prepare = || {
        Command::new("sh")
            .arg("-c")
            .arg(prepare["command"].as_str().unwrap())
            .current_dir(&repo)
            .env("SPARK_RUN_ID", "focused-1")
            .env("SPARK_PROJECT_WORK_DIR", &work)
            .output()
            .expect("prepare_workspace")
    };
    let output = run_prepare();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let prepared: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let checkout = Path::new(prepared["path"].as_str().unwrap());
    assert_eq!(checkout, work.join("checkouts/focused-1"));
    assert_eq!(prepared["branch"], "spark/focused-change/focused-1");
    assert!(prepared.get("source_dirty").is_none());
    assert!(!repo.join(".spark").exists());
    // Re-running prepare_workspace for the same run id is idempotent.
    assert!(run_prepare().status.success());

    // Uncommitted worktree changes fail validation's clean-tree check instead of being silently committed.
    fs::write(checkout.join("seed.txt"), "updated\n").unwrap();
    let dirty_validate = Command::new("sh")
        .arg("-c")
        .arg(validate["command"].as_str().unwrap())
        .current_dir(&repo)
        .env("SPARK_WORKSPACE_PATH", checkout)
        .env("SPARK_VALIDATION_COMMAND", "true")
        .output()
        .expect("validate dirty");
    assert!(!dirty_validate.status.success());
    assert!(String::from_utf8_lossy(&dirty_validate.stderr).contains("uncommitted or untracked"));

    // Once committed by the implementer, validate passes and records HEAD as commit.
    run_git(checkout, &["add", "seed.txt"]);
    run_git(checkout, &["commit", "-m", "update seed"]);
    let validated = Command::new("sh")
        .arg("-c")
        .arg(validate["command"].as_str().unwrap())
        .current_dir(&repo)
        .env("SPARK_WORKSPACE_PATH", checkout)
        .env("SPARK_VALIDATION_COMMAND", "true")
        .output()
        .expect("validate clean");
    assert!(
        validated.status.success(),
        "{}",
        String::from_utf8_lossy(&validated.stderr)
    );
    let validated_json: serde_json::Value = serde_json::from_slice(&validated.stdout).unwrap();
    assert_eq!(validated_json["decision"], "passed");
    let commit = validated_json["commit"].as_str().unwrap();
    assert_ne!(commit, prepared["base_commit"].as_str().unwrap());

    // A failing validation command reports rejected with null commit.
    let rejected = Command::new("sh")
        .arg("-c")
        .arg(validate["command"].as_str().unwrap())
        .current_dir(&repo)
        .env("SPARK_WORKSPACE_PATH", checkout)
        .env("SPARK_VALIDATION_COMMAND", "exit 3")
        .output()
        .expect("validate rejected");
    assert!(rejected.status.success());
    let rejected_json: serde_json::Value = serde_json::from_slice(&rejected.stdout).unwrap();
    assert_eq!(rejected_json["decision"], "rejected");
    assert_eq!(rejected_json["command_exit_code"], 3);
    assert!(rejected_json["commit"].is_null());

    let cleaned = Command::new("sh")
        .arg("-c")
        .arg(cleanup["command"].as_str().unwrap())
        .current_dir(&repo)
        .env("SPARK_WORKSPACE_PATH", checkout)
        .output()
        .expect("cleanup_workspace");
    assert!(
        cleaned.status.success(),
        "{}",
        String::from_utf8_lossy(&cleaned.stderr)
    );
    assert!(!checkout.exists());
    // The committed branch remains available while the main checkout stays untouched.
    let branch_tip = Command::new("git")
        .args(["rev-parse", "spark/focused-change/focused-1"])
        .current_dir(&repo)
        .output()
        .unwrap();
    assert!(branch_tip.status.success());
    assert_eq!(String::from_utf8_lossy(&branch_tip.stdout).trim(), commit);
    assert_eq!(fs::read_to_string(repo.join("seed.txt")).unwrap(), "seed");
}

#[test]
fn software_development_flows_follow_run_b_hygiene_and_routing_contracts() {
    let touched = [
        "software-development/audit-codebase",
        "software-development/design-change",
        "software-development/draft-approach",
        "software-development/focused-change",
        "software-development/implement-change",
        "software-development/investigate-bug",
        "software-development/merge-change",
        "software-development/mission-retrospective",
        "software-development/review-change",
        "software-development/run-retrospective",
    ];

    for name in touched {
        let flow = bundled_flow(name);
        for input in &flow.inputs {
            assert!(
                !input.description.trim().is_empty(),
                "{name}: input '{}' has empty description",
                input.key
            );
        }
        let done_cfg = json!(flow.nodes["done"].config);
        if name == "software-development/review-change" {
            assert_eq!(done_cfg["result_summary"], json!(false), "{name}/done");
        } else {
            assert!(
                done_cfg.get("result_summary").is_none() || done_cfg["result_summary"].is_null(),
                "{name}/done must omit redundant result_summary: {done_cfg}"
            );
        }
        for (id, node) in &flow.nodes {
            let value = json!(node);
            if value["kind"] == "agent_task" {
                let prompt = value["config"]["prompt"].as_str().unwrap_or_default();
                assert!(
                    !prompt.contains("Respond with ONLY a JSON decision envelope."),
                    "{name}/{id}: redundant JSON envelope tail"
                );
                let has_session = value["runtime"]["session"].is_string();
                let is_isolated_role = value["role"] == "adversarial-reviewer";
                if !has_session || is_isolated_role {
                    assert!(
                        !node.routes.contains_key("unfinished"),
                        "{name}/{id}: stateless/isolated node must not declare unfinished self-loop"
                    );
                }
            }
        }
    }

    // audit-codebase: lenses use adversarial-reviewer, write context.audit.lens_findings,
    // and route blocked -> fan_in without canceling siblings.
    let audit = bundled_flow("software-development/audit-codebase");
    for lens in [
        "lens_correctness",
        "lens_minimality",
        "lens_safety",
        "lens_test_gaps",
    ] {
        let node = json!(audit.nodes[lens]);
        assert_eq!(node["role"], json!("adversarial-reviewer"), "{lens}");
        assert_eq!(
            node["contracts"]["writes_context"],
            json!(["context.audit.lens_findings"]),
            "{lens}"
        );
        assert_eq!(route_to(&audit, lens, "blocked"), "fan_in", "{lens}");
        assert_eq!(route_to(&audit, lens, "done"), "fan_in", "{lens}");
    }
    assert!(json!(audit.nodes["verify_findings"])["config"]["prompt"]
        .as_str()
        .unwrap()
        .contains("context.audit.lens_findings"));

    // investigate-bug: propose_plan reads context.request.objective.
    let investigate = bundled_flow("software-development/investigate-bug");
    assert!(
        json!(investigate.nodes["propose_plan"])["contracts"]["reads_context"]
            .as_array()
            .unwrap()
            .contains(&json!("context.request.objective"))
    );

    // review-change: find_issues uses adversarial-reviewer and covers single-commit diffs.
    let review_change = bundled_flow("software-development/review-change");
    assert_eq!(
        json!(review_change.nodes["find_issues"])["role"],
        json!("adversarial-reviewer")
    );
    assert!(
        json!(review_change.nodes["find_issues"])["config"]["prompt"]
            .as_str()
            .unwrap()
            .contains("^1..")
    );

    // playbooks/bug-report.md guards delivery authority and passes validation_command on merge-change.
    let bug_report = spark_assets::playbooks::assets()
        .into_iter()
        .find(|(name, _)| name == "bug-report.md")
        .expect("bug-report.md")
        .1;
    assert!(bug_report.contains("grants no delivery authority beyond the user's request"));
    assert!(bug_report.contains("context.request.validation_command"));
}

#[test]
fn hill_climb_uses_dynamic_map_judges_and_cleans_up_roles_and_metadata() {
    let flow = bundled_flow("software-development/hill-climb");
    let node = |id: &str| json!(flow.nodes[id]);

    let mut ids = flow.nodes.keys().map(String::as_str).collect::<Vec<_>>();
    ids.sort();
    assert_eq!(
        ids,
        vec![
            "cleanup", "climb", "done", "failed", "judges", "prepare", "start", "sync", "tally",
            "unmet",
        ]
    );
    assert_eq!(
        flow.metadata
            .get("software_development")
            .and_then(|v| v.get("launcher")),
        Some(&json!(true))
    );

    for input in &flow.inputs {
        assert!(
            !input.description.trim().is_empty(),
            "hill-climb input '{}' has empty description",
            input.key
        );
    }
    let models_input = flow
        .inputs
        .iter()
        .find(|input| input.key == "context.request.models")
        .expect("context.request.models input");
    assert_eq!(models_input.r#type, "json");
    assert!(!models_input.required);
    assert_eq!(models_input.default, Some(json!([])));

    let max_rounds_input = flow
        .inputs
        .iter()
        .find(|input| input.key == "context.request.max_rounds")
        .expect("context.request.max_rounds input");
    assert!(
        max_rounds_input.description.contains("Round 1")
            && max_rounds_input.description.contains("baseline")
            && max_rounds_input.description.contains("64"),
        "max_rounds description should clarify baseline round and visit cap: {}",
        max_rounds_input.description
    );

    let prepare = node("prepare");
    assert_eq!(
        prepare["config"]["env_map"],
        json!({
            "SPARK_MODELS": "context.request.models",
            "SPARK_RUN_ID": "internal.run_id",
        })
    );
    assert_eq!(
        prepare["contracts"]["writes_context"],
        json!([
            "context.workspace.path",
            "context.workspace.branch",
            "context.climb.judges",
            "context.climb.round",
            "context.climb.history",
        ])
    );

    let sync = node("sync");
    assert_eq!(
        sync["config"]["env_map"]["SPARK_JUDGES"],
        json!("context.climb.judges")
    );

    let judges = node("judges");
    assert_eq!(judges["kind"], json!("map"));
    assert_eq!(judges["config"]["flow_ref"], json!("judge-candidate"));
    assert_eq!(
        judges["config"]["items_from"],
        json!("context.climb.judges")
    );
    assert_eq!(judges["config"]["id_field"], json!("id"));
    assert_eq!(judges["config"]["execution_field"], json!("execution"));
    assert_eq!(judges["config"]["max_parallel"], json!(4));
    assert_eq!(judges["config"]["on_item_failure"], json!("continue"));
    assert_eq!(
        judges["config"]["input_map"],
        json!({
            "context.climb.evidence_dir": "context.climb.evidence_dir",
            "context.judge.id": "item.id",
            "context.request.objective": "context.request.objective",
            "context.workspace.judge_path": "item.workdir",
        })
    );
    assert_eq!(
        judges["config"]["output_map"],
        json!({
            "context.judge.findings": "findings",
            "context.judge.score": "score",
        })
    );
    assert_eq!(
        judges["config"]["outputs_to"],
        json!("context.climb.judge_results")
    );
    assert_eq!(
        judges["contracts"]["writes_context"],
        json!(["context.climb.judge_results"])
    );
    assert_eq!(judges["runtime"]["max_visits"], json!(64));
    for decision in ["done", "partial", "failed"] {
        assert_eq!(route_to(&flow, "judges", decision), "tally", "{decision}");
    }

    let tally = node("tally");
    assert_eq!(
        tally["config"]["env_map"]["SPARK_RESULTS"],
        json!("context.climb.judge_results")
    );

    let cleanup = node("cleanup");
    assert_eq!(
        cleanup["config"]["env_map"],
        json!({
            "SPARK_JUDGES": "context.climb.judges",
            "SPARK_OUTCOME": "context.climb.outcome",
        })
    );
    assert_eq!(route_to(&flow, "cleanup", "passed"), "done");
    assert_eq!(route_to(&flow, "cleanup", "exhausted"), "unmet");

    let climb = node("climb");
    assert_eq!(climb["role"], json!("author"));
    assert_eq!(
        climb["runtime"]["workdir_from"],
        json!("context.workspace.path")
    );
    assert_eq!(climb["runtime"]["max_visits"], json!(64));
    assert!(!climb["config"]["prompt"]
        .as_str()
        .unwrap()
        .contains("Respond with ONLY a JSON decision envelope."));

    for exit_id in ["done", "unmet"] {
        let cfg = json!(flow.nodes[exit_id].config);
        assert!(
            cfg.get("result_summary").is_none() || cfg["result_summary"].is_null(),
            "hill-climb/{exit_id} must omit redundant result_summary: {cfg}"
        );
    }

    for node_id in ["start", "prepare", "sync", "judges", "tally", "cleanup"] {
        for (decision, route) in &flow.nodes[node_id].routes {
            assert!(
                route.description.is_empty(),
                "hill-climb/{node_id}.{decision} should omit boilerplate route description"
            );
        }
    }

    let child = bundled_flow("software-development/judge-candidate");
    assert_ne!(
        child
            .metadata
            .get("software_development")
            .and_then(|v| v.get("launcher"))
            .and_then(serde_json::Value::as_bool),
        Some(true),
        "judge-candidate must not declare launcher: true"
    );
    let mut child_ids = child.nodes.keys().map(String::as_str).collect::<Vec<_>>();
    child_ids.sort();
    assert_eq!(child_ids, vec!["done", "failed", "judge", "start"]);

    let judge = json!(child.nodes["judge"]);
    assert_eq!(judge["kind"], json!("agent_task"));
    assert_eq!(judge["role"], json!("adversarial-reviewer"));
    assert_eq!(
        judge["runtime"]["workdir_from"],
        json!("context.workspace.judge_path")
    );
    assert!(judge["execution"].is_null());
    assert!(judge["runtime"]["session"].is_null());
    assert_eq!(
        judge["contracts"]["reads_context"],
        json!([
            "context.request.objective",
            "context.climb.evidence_dir",
            "context.judge.id",
        ])
    );
    assert_eq!(
        judge["contracts"]["writes_context"],
        json!(["context.judge.score", "context.judge.findings"])
    );
    assert_eq!(route_to(&child, "judge", "scored"), "done");
    assert_eq!(route_to(&child, "judge", "blocked"), "failed");
    assert!(!child.nodes["judge"].routes.contains_key("unfinished"));
    assert!(!judge["config"]["prompt"]
        .as_str()
        .unwrap()
        .contains("Respond with ONLY a JSON decision envelope."));
    for exit_id in ["done", "failed"] {
        let cfg = json!(child.nodes[exit_id].config);
        assert!(
            cfg.get("result_summary").is_none() || cfg["result_summary"].is_null(),
            "judge-candidate/{exit_id} must omit result_summary: {cfg}"
        );
    }
    assert!(child.nodes["start"].routes["next"].description.is_empty());
}

#[test]
fn research_program_separates_correctness_from_substantive_progress() {
    let flow = bundled_flow("math-research/research-program");
    let prompt = |node_id: &str| {
        serde_json::to_value(&flow.nodes[node_id].config).expect("serialize node config")["prompt"]
            .as_str()
            .expect("agent prompt")
            .to_string()
    };

    let research = prompt("research");
    assert!(research.contains("substantive progress"));
    assert!(research.contains("intended frontier change"));
    assert!(research.contains("Changing a finite bound may be substantive"));

    let assess = prompt("assess");
    assert!(assess.contains("correctness separately from substantive progress"));
    assert!(assess.contains("Do not reject finite-bound work categorically"));
    assert!(assess.contains("substantive_progress as a boolean"));
    assert!(assess.contains("substantive_progress_reason"));
    assert!(assess.contains("frontier_change"));

    let record = prompt("record");
    assert!(record.contains("substantive progress separately from claim correctness"));
    assert!(record.contains("prohibit another action of the same kind"));
}

#[test]
fn math_research_flows_satisfy_run_d_contracts() {
    let math_flows = [
        "math-research/explore-conjecture",
        "math-research/formalize-result",
        "math-research/prove-refute",
        "math-research/research-program",
    ];
    for name in math_flows {
        let flow = bundled_flow(name);
        let lock = flow
            .execution_lock
            .as_ref()
            .unwrap_or_else(|| panic!("{name}: missing execution_lock"));
        assert_eq!(lock.scope, "project", "{name}");
        assert_eq!(lock.key, "math-research", "{name}");
        assert_eq!(lock.conflict_policy, "queue", "{name}");

        for (id, node) in &flow.nodes {
            let value = json!(node);
            if value["kind"] == "tool" {
                for (decision, route) in &node.routes {
                    assert!(
                        !route.description.contains("this node's prompt")
                            && !route.description.contains("this node’s prompt"),
                        "{name}/{id}.{decision}: bogus tool route description"
                    );
                }
            }
            if value["kind"] == "agent_task" {
                let prompt = value["config"]["prompt"].as_str().unwrap_or_default();
                assert!(
                    !prompt.contains("Respond with ONLY a JSON decision envelope."),
                    "{name}/{id}: redundant JSON envelope tail"
                );
                let has_session = value["runtime"]["session"].is_string();
                let is_isolated = value["role"] == "adversarial-reviewer";
                if !has_session || is_isolated {
                    assert!(
                        !node.routes.contains_key("unfinished"),
                        "{name}/{id}: stateless/isolated node must not declare unfinished self-loop"
                    );
                }
            }
        }
    }

    // prove-refute contracts
    let pr = bundled_flow("math-research/prove-refute");
    let max_rounds = pr
        .inputs
        .iter()
        .find(|input| input.key == "context.request.max_rounds")
        .expect("max_rounds input");
    assert_eq!(max_rounds.default, Some(json!("3")));
    assert_eq!(
        json!(pr.nodes["prepare_workspace"])["config"]["env_map"]["SPARK_MAX_ROUNDS"],
        json!("context.request.max_rounds")
    );
    let arbiter = json!(pr.nodes["arbiter"]);
    assert_eq!(arbiter["role"], json!("adversarial-reviewer"));
    let arbiter_prompt = arbiter["config"]["prompt"].as_str().unwrap();
    assert!(!arbiter_prompt.contains("prover-gate.log"));
    assert!(!arbiter_prompt.contains("refuter-gate.log"));
    for (id, session) in [
        ("prove", "prover"),
        ("refute", "refuter"),
        ("synthesize", "synthesizer"),
    ] {
        let node = json!(pr.nodes[id]);
        assert_eq!(node["role"], json!("author"), "prove-refute/{id}");
        assert_eq!(
            node["runtime"]["session"],
            json!(session),
            "prove-refute/{id}"
        );
        assert_eq!(node["runtime"]["max_visits"], json!(6), "prove-refute/{id}");
    }
    for id in ["prover_gate", "refuter_gate", "review_findings"] {
        assert_eq!(
            json!(pr.nodes[id])["runtime"]["max_visits"],
            json!(6),
            "prove-refute/{id}"
        );
    }
    for id in [
        "fan_out",
        "join",
        "arbiter",
        "repair_statement",
        "round_gate",
    ] {
        assert_eq!(
            json!(pr.nodes[id])["runtime"]["max_visits"],
            json!(32),
            "prove-refute/{id}"
        );
    }

    // research-program contracts
    let rp = bundled_flow("math-research/research-program");
    let max_actions = rp
        .inputs
        .iter()
        .find(|input| input.key == "context.request.max_actions")
        .expect("max_actions input");
    assert_eq!(max_actions.r#type, "number");
    assert!(!max_actions.required);
    assert_eq!(max_actions.default, Some(json!(20)));
    let budget_exit = rp
        .exit_result("budget_reached")
        .expect("budget_reached exit");
    assert_eq!(
        (budget_exit.name.as_str(), budget_exit.outcome.as_str()),
        ("budget_reached", "failure")
    );
    assert_eq!(
        route_to(&rp, "resolution", "budget_reached"),
        "budget_reached"
    );
    assert_eq!(
        json!(rp.nodes["assess"])["role"],
        json!("adversarial-reviewer")
    );
    for id in ["research", "repair", "record"] {
        assert_eq!(json!(rp.nodes[id])["role"], json!("author"), "{id}");
    }
    for id in [
        "research",
        "verify",
        "repair_budget",
        "repair",
        "assess",
        "record",
        "commit",
        "resolution",
    ] {
        assert_eq!(
            json!(rp.nodes[id])["runtime"]["max_visits"],
            json!(64),
            "research-program/{id}"
        );
    }

    // formalize-result contracts
    let fr = bundled_flow("math-research/formalize-result");
    let formalize = json!(fr.nodes["formalize"]);
    assert_eq!(formalize["role"], json!("author"));
    assert_eq!(formalize["runtime"]["session"], json!("formalizer"));
    assert_eq!(formalize["runtime"]["max_visits"], json!(8));
    assert!(!formalize["config"]["prompt"]
        .as_str()
        .unwrap()
        .contains("findings.md"));

    // explore-conjecture contracts
    let ec = bundled_flow("math-research/explore-conjecture");
    for id in ["experiment", "synthesize"] {
        let node = json!(ec.nodes[id]);
        assert_eq!(node["role"], json!("author"), "explore-conjecture/{id}");
        assert_eq!(
            node["runtime"]["session"],
            json!("experimenter"),
            "explore-conjecture/{id}"
        );
        assert_eq!(
            node["runtime"]["max_visits"],
            json!(8),
            "explore-conjecture/{id}"
        );
    }
}

#[test]
fn examples_flows_satisfy_run_d_modernization_and_hygiene_contracts() {
    for name in flows::starter_flow_names()
        .expect("names")
        .into_iter()
        .filter(|name| name.starts_with("examples/"))
    {
        let flow = bundled_flow(&name);
        for (id, node) in &flow.nodes {
            let value = json!(node);
            let kind = value["kind"].as_str().unwrap_or_default();
            if kind == "exit" {
                let cfg = &value["config"];
                assert!(
                    cfg.get("result_summary").is_none() || cfg["result_summary"].is_null(),
                    "{name}/{id} must omit redundant result_summary: {cfg}"
                );
            }
            if matches!(kind, "start" | "fan_in" | "tool" | "map") {
                for (decision, route) in &node.routes {
                    assert!(
                        route.description.is_empty(),
                        "{name}/{id}.{decision} should omit boilerplate route description"
                    );
                }
            }
            if kind == "agent_task" {
                let prompt = value["config"]["prompt"].as_str().unwrap_or_default();
                assert!(
                    !prompt.contains("Respond with ONLY a JSON decision envelope."),
                    "{name}/{id}: redundant JSON envelope tail"
                );
                let has_session = value["runtime"]["session"].is_string();
                let is_isolated = value["role"] == "adversarial-reviewer";
                if !has_session || is_isolated {
                    assert!(
                        !node.routes.contains_key("unfinished"),
                        "{name}/{id}: stateless/isolated node must not declare unfinished self-loop"
                    );
                }
            }
        }
    }

    // examples/supervision/supervised-implementation
    let sup = bundled_flow("examples/supervision/supervised-implementation");
    let summary_input = sup
        .inputs
        .iter()
        .find(|input| input.key == "context.request.summary")
        .expect("supervised-implementation context.request.summary input");
    assert!(summary_input.required);
    let manager = json!(sup.nodes["manager"]);
    assert_eq!(
        manager["config"]["input_map"],
        json!({"context.request.summary": "context.request.summary"})
    );
    assert!(manager["config"]["output_map"]
        .as_object()
        .is_some_and(|map| !map.is_empty()));
    assert!(manager["manager"]["max_cycles"].is_null());
    for id in ["summarize_success", "summarize_failure"] {
        let node = json!(sup.nodes[id]);
        let reads = node["contracts"]["reads_context"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect::<Vec<_>>();
        for key in [
            "stack.child.run_id",
            "stack.child.status",
            "stack.child.outcome",
            "stack.child.failure_reason",
        ] {
            assert!(reads.contains(&key), "{id} missing {key}");
        }
        assert!(
            reads.len() <= 8,
            "{id} should not read unused stack.child.* keys: {reads:?}"
        );
    }

    // examples/implement-review-loop
    let irl = bundled_flow("examples/implement-review-loop");
    for id in ["plan", "implement"] {
        let node = json!(irl.nodes[id]);
        assert_eq!(node["role"], json!("author"), "{id}");
        assert_eq!(node["runtime"]["session"], json!("implementer"), "{id}");
        assert_eq!(node["runtime"]["max_visits"], json!(5), "{id}");
    }
    let review = json!(irl.nodes["review"]);
    assert_eq!(review["role"], json!("adversarial-reviewer"));
    assert_eq!(review["runtime"]["max_visits"], json!(5));
    assert_eq!(
        review["routes"]["ready"]["clears_context"],
        json!([
            "context.review.summary",
            "context.review.required_changes",
            "context.review.blockers",
        ])
    );

    // examples/dynamic-map + examples/dynamic-map-worker
    let dm = bundled_flow("examples/dynamic-map");
    let map_node = json!(dm.nodes["map_items"]);
    assert_eq!(map_node["kind"], json!("map"));
    assert_eq!(map_node["config"]["flow_ref"], json!("dynamic-map-worker"));
    assert_eq!(
        map_node["config"]["items_from"],
        json!("context.request.items")
    );
    assert_eq!(map_node["config"]["id_field"], json!("id"));
    assert_eq!(map_node["config"]["on_item_failure"], json!("continue"));
    assert_eq!(
        map_node["config"]["outputs_to"],
        json!("context.map.results")
    );
    assert!(map_node["config"]["input_map"]
        .as_object()
        .is_some_and(|m| !m.is_empty()));
    assert!(map_node["config"]["output_map"]
        .as_object()
        .is_some_and(|m| !m.is_empty()));
    assert_eq!(route_to(&dm, "map_items", "done"), "summarize");
    assert_eq!(route_to(&dm, "map_items", "partial"), "summarize");
    assert_eq!(route_to(&dm, "map_items", "empty"), "done");
    assert_eq!(route_to(&dm, "map_items", "failed"), "failed");

    let worker = bundled_flow("examples/dynamic-map-worker");
    let proc = json!(worker.nodes["process_item"]);
    assert_eq!(
        proc["contracts"]["writes_context"],
        json!(["context.item.summary"])
    );

    // examples/parallel-review
    let pr = bundled_flow("examples/parallel-review");
    for (id, node) in &pr.nodes {
        assert!(
            node.label.chars().next().is_some_and(char::is_uppercase) && !node.label.contains('_'),
            "examples/parallel-review/{id}: expected Title Case title, got '{}'",
            node.label
        );
    }
    for branch in ["branch_docs", "branch_tests"] {
        assert_eq!(
            json!(pr.nodes[branch])["contracts"]["writes_context"],
            json!(["context.review.branch_findings"]),
            "{branch}"
        );
    }
    assert!(json!(pr.nodes["final_review"])["config"]["prompt"]
        .as_str()
        .unwrap()
        .contains("context.review.branch_findings"));
}

#[test]
fn math_commit_tools_propagate_git_commit_failures() {
    for flow_name in [
        "math-research/explore-conjecture",
        "math-research/formalize-result",
        "math-research/prove-refute",
    ] {
        let flow = bundled_flow(flow_name);
        let commands = flow
            .nodes
            .values()
            .filter(|node| node.label.starts_with("Commit"))
            .filter_map(|node| serde_json::to_value(&node.config).ok())
            .filter_map(|config| config["command"].as_str().map(str::to_string))
            .collect::<Vec<_>>();
        assert_eq!(commands.len(), 1, "{flow_name}");

        for (case, command) in commands.iter().enumerate() {
            for commit_succeeds in [true, false] {
                let temp = tempfile::tempdir().expect("tempdir");
                let repo = temp.path();
                run_git(repo, &["init"]);
                fs::write(repo.join("seed.txt"), "seed").expect("seed");
                run_git(repo, &["add", "--all"]);
                run_git(repo, &["commit", "-m", "initial"]);
                fs::write(repo.join("changed.txt"), format!("{flow_name}-{case}")).expect("change");
                if !commit_succeeds {
                    fs::create_dir_all(repo.join(".git/hooks")).expect("hooks");
                    let hook = repo.join(".git/hooks/pre-commit");
                    fs::write(&hook, "#!/bin/sh\nexit 1\n").expect("hook");
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755))
                            .expect("hook mode");
                    }
                }

                let status = Command::new("sh")
                    .args(["-c", command])
                    .current_dir(repo)
                    .env("GIT_AUTHOR_NAME", "Contracts")
                    .env("GIT_AUTHOR_EMAIL", "contracts@example.com")
                    .env("GIT_COMMITTER_NAME", "Contracts")
                    .env("GIT_COMMITTER_EMAIL", "contracts@example.com")
                    .status()
                    .expect("commit tool");
                assert_eq!(status.success(), commit_succeeds, "{flow_name} case {case}");
            }
        }
    }
}

fn prepare_change_workspace(repo: &Path, run: &str, artifact: &str) -> std::process::Output {
    let flow = bundled_flow("software-development/implement-change");
    let normalize = serde_json::to_value(&flow.nodes["normalize_task"]).unwrap();
    assert!(normalize["contracts"]["writes_context"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("context.task.artifact_path")));
    let config = serde_json::to_value(&flow.nodes["prepare_workspace"].config).unwrap();
    let context = serde_json::json!({
        "internal.run_id": run,
        "context.task.base_ref": "HEAD",
        "context.task.artifact_path": artifact,
    });
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(config["command"].as_str().unwrap())
        .current_dir(repo)
        .env(
            "SPARK_PROJECT_WORK_DIR",
            repo.parent().unwrap().join("work"),
        );
    for (name, key) in config["env_map"].as_object().unwrap() {
        command.env(
            name,
            context[key.as_str().unwrap()]
                .as_str()
                .expect("mapped value"),
        );
    }
    command.output().expect("prepare workspace")
}

fn seed_change_repository(repo: &Path) {
    run_git(repo, &["init"]);
    fs::write(repo.join("seed.txt"), "seed").unwrap();
    run_git(repo, &["add", "seed.txt"]);
    run_git(repo, &["commit", "-m", "initial"]);
}

#[test]
fn change_workspace_carries_only_the_request_and_preserves_retry_content() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join(r"test\area");
    let repo = &root.join("project");
    fs::create_dir_all(repo).unwrap();
    seed_change_repository(repo);
    let artifact = "changes/request with spaces.md";
    fs::create_dir(repo.join("changes")).unwrap();
    fs::write(repo.join(artifact), "approved request\n").unwrap();
    fs::write(repo.join("unrelated.txt"), "unrelated").unwrap();
    let prepare = || prepare_change_workspace(repo, "request-handoff", artifact);
    let output = prepare();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(result.get("source_dirty").is_none());
    let checkout = Path::new(result["path"].as_str().unwrap());
    assert_eq!(checkout, root.join("work/checkouts/request-handoff"));
    assert_eq!(
        fs::read(checkout.join(artifact)).unwrap(),
        b"approved request\n"
    );
    assert!(!checkout.join("unrelated.txt").exists());
    assert!(!repo.join(".spark").exists());
    assert!(prepare().status.success());

    // Validation in implement-change removes an untracked copied artifact_path
    // before checking for a clean worktree, then reports HEAD as commit.
    let flow = bundled_flow("software-development/implement-change");
    let validate = serde_json::to_value(&flow.nodes["validate"].config).unwrap();
    let validated = Command::new("sh")
        .arg("-c")
        .arg(validate["command"].as_str().unwrap())
        .current_dir(repo)
        .env("SPARK_WORKSPACE_PATH", checkout)
        .env("SPARK_VALIDATION_COMMAND", "true")
        .env("SPARK_TASK_ARTIFACT", artifact)
        .output()
        .expect("implement-change validate");
    assert!(
        validated.status.success(),
        "{}",
        String::from_utf8_lossy(&validated.stderr)
    );
    let validated_json: serde_json::Value = serde_json::from_slice(&validated.stdout).unwrap();
    assert_eq!(validated_json["decision"], "passed");
    assert_eq!(validated_json["commit"], result["base_commit"]);
    assert!(!checkout.join(artifact).exists());
    // Re-prepare to restore the artifact for the conflict check below.
    assert!(prepare().status.success());
    fs::write(checkout.join(artifact), "retained checkout request").unwrap();
    let conflict = prepare();
    assert!(!conflict.status.success());
    assert!(String::from_utf8_lossy(&conflict.stderr).contains("conflicts"));
    assert_eq!(
        fs::read(checkout.join(artifact)).unwrap(),
        b"retained checkout request"
    );
    assert_eq!(
        fs::read(repo.join(artifact)).unwrap(),
        b"approved request\n"
    );
    let status = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(repo)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(status.stdout).unwrap(),
        "?? changes/\n?? unrelated.txt\n"
    );

    run_git(repo, &["add", artifact]);
    run_git(repo, &["commit", "-m", "approved request"]);
    assert!(
        prepare_change_workspace(repo, "committed-request", artifact)
            .status
            .success()
    );
    assert!(prepare_change_workspace(repo, "inline-objective", "")
        .status
        .success());
}

#[test]
fn change_workspace_rejects_missing_and_escaping_request_paths() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("project");
    fs::create_dir(&repo).unwrap();
    seed_change_repository(&repo);
    for artifact in [
        "missing.md",
        "../outside.md",
        "/tmp/outside.md",
        "changes/../../outside.md",
        ".git/config",
    ] {
        let output = prepare_change_workspace(&repo, "invalid-request", artifact);
        assert!(!output.status.success(), "{artifact}");
        assert!(String::from_utf8_lossy(&output.stderr).contains("task artifact:"));
        assert!(!temp.path().join("work/checkouts/invalid-request").exists());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(temp.path(), repo.join("linked")).unwrap();
        fs::write(temp.path().join("outside.md"), "outside").unwrap();
        assert!(
            !prepare_change_workspace(&repo, "source-link", "linked/outside.md")
                .status
                .success()
        );
    }
}

#[cfg(unix)]
#[test]
fn change_workspace_rejects_destination_symlinks_without_writing_outside() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("project");
    fs::create_dir(&repo).unwrap();
    seed_change_repository(&repo);
    assert!(prepare_change_workspace(&repo, "destination-link", "")
        .status
        .success());
    fs::create_dir(repo.join("changes")).unwrap();
    fs::write(repo.join("changes/request.md"), "approved request").unwrap();
    let checkout = temp.path().join("work/checkouts/destination-link");
    std::os::unix::fs::symlink(temp.path(), checkout.join("changes")).unwrap();
    let output = prepare_change_workspace(&repo, "destination-link", "changes/request.md");
    assert!(!output.status.success());
    assert!(!temp.path().join("request.md").exists());
    fs::remove_file(checkout.join("changes")).unwrap();
    fs::create_dir(checkout.join("changes")).unwrap();
    std::os::unix::fs::symlink(
        temp.path().join("absent.md"),
        checkout.join("changes/request.md"),
    )
    .unwrap();
    assert!(
        !prepare_change_workspace(&repo, "destination-link", "changes/request.md")
            .status
            .success()
    );
    assert!(!temp.path().join("absent.md").exists());
}

fn run_git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=Contracts",
            "-c",
            "user.email=contracts@example.com",
        ])
        .args(args)
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn guide_model_icon_and_provider_template_resources_are_available() {
    assert_eq!(
        guides::guide_names(),
        vec![
            "flow-definition-authoring.md".to_string(),
            "spark-operations.md".to_string()
        ]
    );
    let flow_guide_asset = guides::flow_definition_authoring_guide().expect("flow authoring");
    let flow_guide = flow_guide_asset.text().expect("guide utf-8");
    for expected in [
        "type: Flow",
        "type: map",
        "items_from",
        "outputs_to",
        "dependency_outputs",
        "on_item_failure",
        "spark flow list --text",
        "sibling flows",
        "child subflows",
        "spark run get",
        "spark run checkpoint",
        "spark run transcript",
    ] {
        assert!(
            flow_guide.contains(expected),
            "flow-definition-authoring.md lacks {expected}"
        );
    }
    for removed in ["run.json", "checkpoint.json", "events.jsonl"] {
        assert!(
            !flow_guide.contains(removed),
            "flow-definition-authoring.md still references {removed}"
        );
    }
    let operations_guide = guides::spark_operations_guide().expect("operations");
    let operations = operations_guide.text().expect("guide utf-8");
    for expected in [
        "Spark",
        "## Choosing a surface",
        "Direct chat",
        "A single flow run",
        "A mission",
        "A standing role",
        "Linked-environment delegation",
        "SPARK_CONVERSATION_HANDLE",
        "SPARK_PROJECT_PATH",
        "SPARK_PROJECT_WORK_DIR",
        "SPARK_MISSION_ID",
        "SPARK_RUN_ID",
        "--all-projects",
        "--detached",
        "spark conversation list",
        "spark conversation read",
        "spark models",
        "spark project list",
        "spark settings get --conversation",
        "spark run journal",
        "spark run context",
        "spark run artifacts",
        "zero-arg `artifacts`",
        "workflow runs (metadata, launch contexts, checkpoints, and run events)",
        "external filesystem artifacts (`logs/`, `artifacts/`, `result/`, `manifest.json`)",
        "spark mission create --title",
        "--playbook",
        "--start",
        "--input",
        "serde-verified JSON examples",
    ] {
        assert!(
            operations.contains(expected),
            "spark-operations.md lacks {expected}"
        );
    }
    assert!(
        !operations.contains("have no CLI command"),
        "spark-operations.md still claims journal/context/artifacts have no CLI command"
    );
    assert!(
        !operations.contains("Runs have no index there"),
        "spark-operations.md still claims runs are not indexed in state.sqlite3"
    );
}

#[test]
fn bundled_flow_definition_schema_matches_generated_schema() {
    let bundled: serde_json::Value = serde_json::from_str(include_str!(
        "../../assets/schemas/flow-definition.schema.json"
    ))
    .expect("bundled schema JSON");
    assert_eq!(bundled, attractor_core::flow_definition_schema_value());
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
