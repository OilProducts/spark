use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use attractor_api::{preview_with_roots, AttractorApiService, PreviewRequest, SaveFlowRequest};
use attractor_core::{ExecutionConfig, NodeConfig};
use attractor_dsl::{
    flow_ref_name, load_flow, read_flow_dir, resolve_flow_references, validated_flow,
    write_flow_dir, FlowDefinition, FlowRoots, FlowSourceError,
};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;

fn flow_value() -> Value {
    json!({
    "schema_version": "2",
    "id": "review",
    "title": "Review",
    "goal": "Review the work.",
    "nodes": {
        "start": {
            "kind": "start",
            "label": "Start",
            "config": {"kind": "start"},
            "routes": {"next": {"to": "check", "description": "Enter the first workflow step."}}
        },
        "check": {
            "kind": "tool",
            "label": "Check",
            "config": {"kind": "tool", "command": "echo ``` && true", "exit_codes": {"0": "passed"}},
            "routes": {"passed": {"to": "review", "description": "The check passed."}}
        },
        "review": {
            "kind": "agent_task",
            "label": "Review",
            "role": "reviewer",
            "config": {"kind": "agent_task", "prompt": "Review the diff."},
            "contracts": {"response": "decision_envelope"},
            "execution": {"llm_model": "node-model"},
            "routes": {"done": {"to": "done", "description": "The review is complete."}}
        },
        "done": {
            "kind": "exit",
            "label": "Done",
            "config": {
                "kind": "exit",
                "result": {"name": "completed", "outcome": "success"},
                "result_summary": true,
                "result_summary_prompt": "Summarize."
            }
        }
    }
    })
}

const ROLE: &str = "---\ntype: Role\nexecution:\n  llm_model: role-model\n  reasoning_effort: high\n---\n\nYou are a careful reviewer.\n";

/// A JSON `FlowDefinition`, validated and normalized.
fn flow_json(value: Value) -> Result<FlowDefinition, FlowSourceError> {
    validated_flow(serde_json::from_value(value).expect("flow definition JSON"))
}

fn flow() -> FlowDefinition {
    flow_json(flow_value()).expect("valid flow")
}

/// A project directory.
fn project_with_org(root: &Path) -> std::path::PathBuf {
    let project = root.join("project");
    fs::create_dir_all(&project).expect("project");
    project
}

fn save_request(name: &str, flow: FlowDefinition, project: &Path) -> SaveFlowRequest {
    SaveFlowRequest {
        name: name.to_string(),
        flow: Some(flow),
        files: None,
        deleted_files: Vec::new(),
        project_path: Some(project.to_string_lossy().to_string()),
    }
}

fn files(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    fs::read_dir(dir)
        .expect("flow dir")
        .map(|entry| {
            let entry = entry.expect("entry");
            (
                entry.file_name().into_string().expect("name"),
                fs::read(entry.path()).expect("file"),
            )
        })
        .collect()
}

fn texts(dir: &Path) -> BTreeMap<String, String> {
    files(dir)
        .into_iter()
        .map(|(name, bytes)| (name, String::from_utf8(bytes).expect("utf-8")))
        .collect()
}

#[test]
fn node_bodies_follow_their_kind_and_routes_live_on_the_source_node() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("review");
    write_flow_dir(&dir, &flow()).expect("write");
    let texts = texts(&dir);

    assert_eq!(
        texts.keys().collect::<Vec<_>>(),
        ["check.md", "done.md", "flow.md", "review.md", "start.md"]
    );
    assert!(texts["flow.md"].starts_with("---\ntype: Flow\nid: review\n"));
    assert!(texts["flow.md"].ends_with("---\n\nReview the work.\n"));
    // The command holds a ``` run, so its fence is longer.
    assert!(texts["check.md"].ends_with("---\n\n````sh\necho ``` && true\n````\n"));
    assert!(texts["check.md"].contains("config:\n  exit_codes:\n    '0': passed\n"));
    assert!(texts["check.md"]
        .contains("routes:\n  passed:\n    to: review\n    description: The check passed.\n"));
    assert!(texts["review.md"].contains("role: reviewer\n"));
    assert!(texts["review.md"].ends_with("---\n\nReview the diff.\n"));
    assert!(texts["done.md"].ends_with("---\n\nSummarize.\n"));
    assert!(texts["start.md"].ends_with(
        "routes:\n  next:\n    to: check\n    description: Enter the first workflow step.\n---\n"
    ));

    assert_eq!(read_flow_dir(&dir).expect("load"), flow());
}

#[test]
fn loader_rejects_stray_body_text_unknown_files_and_bad_tool_bodies() {
    let temp = tempfile::tempdir().expect("tempdir");
    let dir = temp.path().join("review");
    write_flow_dir(&dir, &flow()).expect("write");
    let start = fs::read_to_string(dir.join("start.md")).expect("start");
    let check = fs::read_to_string(dir.join("check.md")).expect("check");

    // Only the OKF-reserved files are ignored.
    fs::write(dir.join("index.md"), "# Index\n").expect("index");
    fs::write(dir.join("log.md"), "# Log\n").expect("log");
    assert_eq!(read_flow_dir(&dir).expect("load"), flow());

    fs::write(dir.join("start.md"), format!("{start}\nignored prose\n")).expect("start");
    let error = read_flow_dir(&dir).expect_err("stray body");
    assert!(error.detail().contains("start.md"), "{}", error.detail());
    assert!(
        error.detail().contains("take no body"),
        "{}",
        error.detail()
    );
    fs::write(dir.join("start.md"), &start).expect("start");

    let body_start = check.find("````sh").expect("fence");
    for bad_body in [
        "",
        "echo hi\n",
        "```sh\necho a\n```\n\n```sh\necho b\n```\n",
        "```sh\necho a\n```\ntrailing\n",
    ] {
        fs::write(
            dir.join("check.md"),
            format!("{}{bad_body}", &check[..body_start]),
        )
        .expect("check");
        let error = read_flow_dir(&dir).expect_err("bad tool body");
        assert!(
            error.detail().contains("exactly one fenced code block"),
            "{bad_body:?}: {}",
            error.detail()
        );
    }
    fs::write(dir.join("check.md"), &check).expect("check");

    fs::write(dir.join(".start.md.swp"), "swap").expect("swap");
    fs::create_dir(dir.join(".git")).expect("hidden dir");
    fs::write(dir.join("notes.txt"), "notes").expect("notes");
    fs::write(dir.join("old.yaml"), "id: review\n").expect("yaml");
    let error = read_flow_dir(&dir).expect_err("unknown files");
    assert!(
        error
            .detail()
            .contains(".git, .start.md.swp, notes.txt, old.yaml"),
        "{}",
        error.detail()
    );
}

#[test]
fn role_files_reject_unknown_and_misplaced_fields() {
    assert!(attractor_dsl::parse_role("reviewer", ROLE).is_ok());
    for (frontmatter, field) in [
        ("type: Role\nexecuton: {}\n", "executon"),
        ("type: Role\nexecution: {llm_modle: fast}\n", "llm_modle"),
        ("type: Role\nretry_target: done\n", "retry_target"),
    ] {
        let error = attractor_dsl::parse_role("reviewer", &format!("---\n{frontmatter}---\n"))
            .expect_err(frontmatter);
        assert!(error.contains(field), "{frontmatter}: {error}");
    }
}

#[test]
fn roles_prepend_their_persona_and_keep_execution_as_their_own_layer() {
    let temp = tempfile::tempdir().expect("tempdir");
    let roles_dir = temp.path().join("roles");
    fs::create_dir_all(&roles_dir).expect("roles");
    fs::write(roles_dir.join("reviewer.md"), ROLE).expect("role");

    let (resolved, roles) =
        resolve_flow_references(&flow(), &FlowRoots::new(temp.path(), None)).expect("resolve");
    let review = &resolved.nodes["review"];
    assert_eq!(review.role, None);
    assert_eq!(
        review.config,
        Some(NodeConfig::AgentTask {
            prompt: "You are a careful reviewer.\n\nReview the diff.".to_string()
        })
    );
    // The role's execution stays its own layer, resolved at launch.
    assert_eq!(review.execution, flow().nodes["review"].execution);
    assert_eq!(
        roles,
        BTreeMap::from([(
            "review".to_string(),
            ExecutionConfig {
                llm_model: Some("role-model".to_string()),
                reasoning_effort: Some("high".to_string()),
                ..Default::default()
            }
        )])
    );

    let error =
        resolve_flow_references(&flow(), &FlowRoots::new(temp.path().join("missing"), None))
            .expect_err("unknown");
    assert!(
        error.detail().contains("unknown role 'reviewer'"),
        "{}",
        error.detail()
    );

    let mut misplaced = flow();
    misplaced.nodes.get_mut("check").expect("check").role = Some("reviewer".to_string());
    let error = attractor_dsl::validate_flow_definition(&misplaced).expect_err("role on tool");
    assert!(
        error.detail.contains("only allowed on agent_task"),
        "{}",
        error.detail
    );
}

#[test]
fn model_profiles_resolve_by_layer_without_changing_prompts_or_inline_overrides() {
    let temp = tempfile::tempdir().unwrap();
    let project = project_with_org(temp.path());
    let roots = FlowRoots::new(temp.path().join("bundled"), Some(&project))
        .with_user(temp.path().join("user"));
    let mut source = flow_value();
    let node = &mut source["nodes"]["review"];
    node.as_object_mut().unwrap().remove("role");
    node["runtime"] = json!({"isolated": true});
    node["model_profile"] = json!("review");
    let source = flow_json(source).unwrap();
    let dir = roots.bundled.join("flows/check");
    write_flow_dir(&dir, &source).unwrap();
    assert_eq!(read_flow_dir(&dir).unwrap(), source);
    let error = load_flow(&roots, "check").unwrap_err();
    assert!(error.detail().contains("unknown model profile 'review'"));
    let preview = preview_with_roots(
        PreviewRequest {
            flow: Some(source.clone()),
            ..Default::default()
        },
        &roots,
    );
    assert_eq!(preview.body["errors"][0]["rule_id"], "model_profile");
    for (layer, root) in [
        ("bundled", &roots.bundled),
        ("user", roots.user.as_ref().unwrap()),
        ("org", roots.org.as_ref().unwrap()),
    ] {
        let profiles = root.join("model-profiles");
        fs::create_dir_all(&profiles).unwrap();
        let text = format!("---\ntype: ModelProfile\nprovider: codex\nmodel: {layer}\nreasoning_effort: high\n---\n");
        fs::write(profiles.join("review.md"), &text).unwrap();
        let loaded = load_flow(&roots, "check").unwrap();
        assert_eq!(
            loaded.manifest.files[&format!("{layer}/model-profiles/review.md")],
            spark_common::project::sha256_hex(text.as_bytes())
        );
        assert_eq!(
            loaded.node_defaults["review"].llm_model.as_deref(),
            Some(layer)
        );
        let node = &loaded.flow.nodes["review"];
        assert_eq!(node.config, source.nodes["review"].config);
        assert_eq!(node.execution, source.nodes["review"].execution);
        assert!(node.runtime.as_ref().unwrap().isolated);
        assert!(loaded.manifest.sessions.is_empty());
    }
    fs::write(
        roots.org.as_ref().unwrap().join("model-profiles/review.md"),
        "---\ntype: Role\n---\n",
    )
    .unwrap();
    assert!(load_flow(&roots, "check")
        .unwrap_err()
        .detail()
        .contains("type: ModelProfile"));
}

#[test]
fn profiles_only_take_model_settings_and_isolation_is_a_node_constraint() {
    for invalid in [
        "isolated: true",
        "session: s",
        "standing: true",
        "persona: writer",
        "model: a\nmodel: b",
        "llm_model: oops",
        "service_tier: invalid",
        "reasoning_summary: invalid",
    ] {
        let text = format!("---\ntype: ModelProfile\n{invalid}\n---\n");
        assert!(
            attractor_dsl::parse_model_profile("review", &text).is_err(),
            "{invalid}"
        );
    }
    assert!(
        attractor_dsl::parse_model_profile("review", "---\ntype: ModelProfile\n---\nDo this.")
            .is_err()
    );
    for (id, fields, expected) in [
        ("check", json!({"model_profile":"review"}), "agent_task"),
        ("check", json!({"runtime":{"isolated":true}}), "agent_task"),
        (
            "review",
            json!({"model_profile":"../escape"}),
            "invalid model_profile",
        ),
        (
            "review",
            json!({"runtime":{"isolated":true,"session":"shared"}}),
            "runtime.session",
        ),
    ] {
        let mut value = flow_value();
        value["nodes"][id]
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        assert!(flow_json(value).unwrap_err().detail().contains(expected));
    }
}

#[test]
fn isolated_roles_reject_sessions_and_manifests_list_session_nodes() {
    let temp = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(temp.path().join("roles")).expect("roles");
    let roots = FlowRoots::new(temp.path(), None);
    let mut in_session = flow();
    in_session.nodes.get_mut("review").expect("review").runtime =
        Some(attractor_core::NodeRuntimeConfig {
            session: Some("reviewer".to_string()),
            ..Default::default()
        });
    write_flow_dir(&temp.path().join("flows/review"), &in_session).expect("flow");

    fs::write(temp.path().join("roles/reviewer.md"), ROLE).expect("role");
    let loaded = load_flow(&roots, "review").expect("shared role allows sessions");
    assert_eq!(
        serde_json::to_value(&loaded.manifest).expect("manifest")["sessions"],
        json!({"reviewer": ["review"]})
    );

    fs::write(
        temp.path().join("roles/reviewer.md"),
        ROLE.replacen("type: Role\n", "type: Role\nisolated: true\n", 1),
    )
    .expect("isolated role");
    let error = load_flow(&roots, "review").expect_err("isolated role with session");
    assert!(
        error
            .detail()
            .contains("role 'reviewer' is isolated, so the node may not set session"),
        "{}",
        error.detail()
    );
    // Without a session, an isolated role resolves as usual.
    write_flow_dir(&temp.path().join("flows/review"), &flow()).expect("flow");
    let manifest = serde_json::to_value(load_flow(&roots, "review").expect("load").manifest)
        .expect("manifest");
    assert!(manifest.get("sessions").is_none(), "{manifest}");
}

#[test]
fn editor_sees_the_authored_form_and_launches_execute_the_resolved_form() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project = project_with_org(temp.path());
    let service = AttractorApiService::new(settings.clone());

    let unknown_role = service.save_flow(save_request("review", flow(), &project));
    assert_eq!(unknown_role.status_code, 422, "{}", unknown_role.body);
    assert!(unknown_role
        .body
        .to_string()
        .contains("unknown role 'reviewer'"));

    // Settings a role contributes are validated like the node's own.
    fs::create_dir_all(settings.bundled_dir().join("roles")).expect("roles");
    for (execution, expected) in [(
        "reasoning_summary: turbo",
        "reasoning_summary must be one of",
    )] {
        fs::write(
            settings.bundled_dir().join("roles").join("reviewer.md"),
            format!("---\ntype: Role\nexecution:\n  {execution}\n---\n\nPersona.\n"),
        )
        .expect("role");
        let rejected = service.save_flow(save_request("review", flow(), &project));
        assert_ne!(rejected.status_code, 200, "{}", rejected.body);
        assert!(
            rejected.body.to_string().contains(expected),
            "{}",
            rejected.body
        );
    }
    let org = spark_common::project::definitions_dir(&project);
    assert!(!org.join("flows/review").exists());

    fs::write(
        settings.bundled_dir().join("roles").join("reviewer.md"),
        ROLE,
    )
    .expect("role");
    let saved = service.save_flow(save_request("review", flow(), &project));
    assert_eq!(saved.status_code, 200, "{}", saved.body);

    let loaded = service.get_flow("review", project.to_str());
    let files = loaded.body["files"].as_array().expect("files");
    let review = files
        .iter()
        .find(|file| file["name"] == "review.md")
        .expect("review.md");
    assert!(review["content"]
        .as_str()
        .expect("content")
        .contains("role: reviewer"));
    assert!(!loaded.body.to_string().contains("careful reviewer"));
    assert_eq!(
        flow_json(loaded.body["flow"].clone()).expect("authored"),
        flow()
    );

    let roots = FlowRoots::new(settings.bundled_dir(), Some(&project));
    let resolved =
        serde_json::to_string(&load_flow(&roots, "review").expect("resolved").flow).expect("json");
    assert!(resolved.contains("You are a careful reviewer."));
    assert!(!resolved.contains("\"role\""));

    // A project role replaces the bundled role of the same name.
    fs::create_dir_all(org.join("roles")).expect("org roles");
    fs::write(
        org.join("roles/reviewer.md"),
        "---\ntype: Role\n---\n\nYou are the project's reviewer.\n",
    )
    .expect("org role");
    let resolved =
        serde_json::to_string(&load_flow(&roots, "review").expect("resolved").flow).expect("json");
    assert!(
        resolved.contains("You are the project's reviewer."),
        "{resolved}"
    );
    assert!(!resolved.contains("careful reviewer"));
}

#[test]
fn editor_gets_each_steps_routes_in_the_order_written() {
    let temp = tempfile::tempdir().expect("tempdir");
    let project = project_with_org(temp.path());
    let dir = spark_common::project::definitions_dir(&project).join("flows/release");
    fs::create_dir_all(&dir).expect("flow dir");
    for (name, text) in [
        ("flow.md", "---\ntype: Flow\nid: release\ntitle: Release\nschema_version: '2'\n---\n"),
        ("start.md", "---\ntype: start\ntitle: Start\nroutes:\n  next:\n    to: approve\n    description: Begin.\n---\n"),
        (
            "approve.md",
            "---\ntype: human_gate\ntitle: Approve\nroutes:\n  ship:\n    to: shipped\n    description: Ship it.\n  hold:\n    to: held\n    description: Hold it.\n---\n\nShip?\n",
        ),
        ("shipped.md", "---\ntype: exit\ntitle: Shipped\nconfig:\n  result:\n    name: completed\n    outcome: success\n---\n"),
        ("held.md", "---\ntype: exit\ntitle: Held\nconfig:\n  result:\n    name: held\n    outcome: failure\n---\n"),
    ] {
        fs::write(dir.join(name), text).expect("flow file");
    }
    let service = AttractorApiService::new(settings(temp.path()));

    let loaded = service.get_flow("release", project.to_str());
    assert_eq!(loaded.status_code, 200, "{}", loaded.body);
    // The flow's route maps sort their keys; the order written comes beside them.
    assert_eq!(
        loaded.body["route_order"],
        json!({"approve": ["ship", "hold"]})
    );
}

#[test]
fn editor_save_rewrites_only_changed_files_and_deletes_removed_nodes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    fs::create_dir_all(settings.bundled_dir().join("roles")).expect("roles");
    fs::write(
        settings.bundled_dir().join("roles").join("reviewer.md"),
        ROLE,
    )
    .expect("role");
    let project = project_with_org(temp.path());
    let service = AttractorApiService::new(settings.clone());
    let save = |flow: &FlowDefinition| {
        let response = service.save_flow(save_request("review", flow.clone(), &project));
        assert_eq!(response.status_code, 200, "{}", response.body);
    };
    save(&flow());
    let dir = spark_common::project::definitions_dir(&project).join("flows/review");

    // Hand formatting that keeps the meaning survives a save untouched.
    let start = fs::read_to_string(dir.join("start.md")).expect("start");
    let hand_formatted = start.replace("type: start\n", "type: start   # entry\n");
    fs::write(dir.join("start.md"), &hand_formatted).expect("start");
    let before = files(&dir);

    let mut edited = flow();
    edited.nodes.get_mut("review").expect("review").config = Some(NodeConfig::AgentTask {
        prompt: "Review the diff twice.".to_string(),
    });
    save(&edited);
    let after = files(&dir);
    for (name, bytes) in &before {
        if name == "review.md" {
            assert_ne!(&after[name], bytes);
        } else {
            assert_eq!(&after[name], bytes, "{name} must stay byte-identical");
        }
    }
    assert_eq!((read_flow_dir(&dir).expect("load")), edited);

    let mut removed = edited.clone();
    removed.nodes.remove("check");
    removed
        .nodes
        .get_mut("start")
        .expect("start")
        .routes
        .get_mut("next")
        .expect("next")
        .to = "review".to_string();
    save(&removed);
    assert!(!dir.join("check.md").exists());
    assert_eq!((read_flow_dir(&dir).expect("load")), removed.normalize());
    assert!(!files(&dir).keys().any(|name| name.starts_with('.')));
    // Temp files live beside the flow directory and are renamed away.
    assert!(fs::read_dir(dir.parent().expect("parent"))
        .expect("parent entries")
        .all(|entry| !entry
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
}

#[test]
fn flow_refs_resolve_against_the_directory_containing_the_parent_flow() {
    let temp = tempfile::tempdir().expect("tempdir");
    let flows_dir = temp.path().join("flows");
    let child = flow_json(json!({
        "schema_version": "2",
        "id": "child",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {
                    "kind": "start"
                },
                "routes": {
                    "next": {
                        "to": "done",
                        "description": "Enter the first workflow step."
                    }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {
                        "name": "completed",
                        "outcome": "success"
                    }
                }
            }
        }
    }))
    .expect("child");
    write_flow_dir(&flows_dir.join("team/workers/child"), &child).expect("child");
    let parent = flow_json(json!({
        "schema_version": "2",
        "id": "parent",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {
                    "kind": "start"
                },
                "routes": {
                    "next": {
                        "to": "run",
                        "description": "Enter the first workflow step."
                    }
                }
            },
            "run": {
                "kind": "subflow",
                "config": {
                    "kind": "subflow",
                    "flow_ref": "workers/child",
                    "results": {
                        "completed": "done"
                    }
                },
                "routes": {
                    "done": {
                        "to": "done",
                        "description": "The step is complete."
                    }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {
                        "name": "completed",
                        "outcome": "success"
                    }
                }
            }
        }
    }))
    .expect("parent");
    write_flow_dir(&flows_dir.join("team/parent"), &parent).expect("parent");

    // A ref names the flow beside the parent; the runtime and preview then
    // resolve that name through the roots.
    assert_eq!(
        flow_ref_name(Some("team/parent"), "workers/child"),
        Some("team/workers/child".to_string())
    );
    assert_eq!(
        flow_ref_name(None, "workers/child"),
        Some("workers/child".to_string())
    );
    let preview = preview_with_roots(
        PreviewRequest {
            flow: Some(parent.clone()),
            flow_name: Some("team/parent".to_string()),
            expand_children: true,
            project_path: None,
        },
        &FlowRoots::new(temp.path(), None),
    );
    assert_eq!(
        preview.body["graph"]["child_previews"]["run"]["flow_name"],
        json!("team/workers/child"),
        "{}",
        preview.body
    );

    assert!(attractor_dsl::validate_flow_definition(&{
        let mut stale = parent.clone();
        stale.nodes.get_mut("run").expect("run").config = Some(NodeConfig::Subflow {
            flow_ref: "workers/child.yaml".to_string(),
            output_map: BTreeMap::new(),
            input_map: BTreeMap::new(),
            results: BTreeMap::from([("completed".to_string(), "done".to_string())]),
        });
        stale
    })
    .is_err());
}

#[test]
fn backslash_and_traversal_flow_refs_are_rejected_by_validation_preview_and_resolver() {
    let temp = tempfile::tempdir().expect("tempdir");
    let flows_dir = temp.path().join("flows");
    let child = flow_json(json!({
        "schema_version": "2",
        "id": "child",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {
                    "kind": "start"
                },
                "routes": {
                    "next": {
                        "to": "done",
                        "description": "Enter the first workflow step."
                    }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {
                        "name": "completed",
                        "outcome": "success"
                    }
                }
            }
        }
    }))
    .expect("child");
    write_flow_dir(&flows_dir.join("team/workers/child"), &child).expect("child");
    write_flow_dir(&flows_dir.join("outside"), &child).expect("outside");
    let parent_with = |flow_ref: &str| {
        let mut parent = flow_json(json!({
            "schema_version": "2",
            "id": "parent",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {
                        "kind": "start"
                    },
                    "routes": {
                        "next": {
                            "to": "run",
                            "description": "Enter the first workflow step."
                        }
                    }
                },
                "run": {
                    "kind": "subflow",
                    "config": {
                        "kind": "subflow",
                        "flow_ref": "workers/child",
                        "results": {
                            "completed": "done"
                        }
                    },
                    "routes": {
                        "done": {
                            "to": "done",
                            "description": "The step is complete."
                        }
                    }
                },
                "done": {
                    "kind": "exit",
                    "config": {
                        "kind": "exit",
                        "result": {
                            "name": "completed",
                            "outcome": "success"
                        }
                    }
                }
            }
        }))
        .expect("parent");
        parent.nodes.get_mut("run").expect("run").config = Some(NodeConfig::Subflow {
            flow_ref: flow_ref.to_string(),
            output_map: BTreeMap::new(),
            input_map: BTreeMap::new(),
            results: BTreeMap::from([("completed".to_string(), "done".to_string())]),
        });
        parent
    };
    let child_preview = |parent: &FlowDefinition| {
        preview_with_roots(
            PreviewRequest {
                flow: Some(parent.clone()),
                flow_name: Some("team/parent".to_string()),
                expand_children: true,
                project_path: None,
            },
            &FlowRoots::new(temp.path(), None),
        )
        .body["graph"]["child_previews"]["run"]["flow_name"]
            .clone()
    };

    // A backslash-separated relative ref is the same ref everywhere.
    let parent = parent_with("workers\\child");
    attractor_dsl::validate_flow_definition(&parent).expect("backslash ref is valid");
    assert_eq!(
        flow_ref_name(Some("team/parent"), "workers\\child"),
        Some("team/workers/child".to_string())
    );
    assert_eq!(child_preview(&parent), json!("team/workers/child"));

    for flow_ref in [
        "..\\outside",
        "\\absolute\\path",
        "../outside",
        "workers/../../outside",
    ] {
        let parent = parent_with(flow_ref);
        let error = attractor_dsl::validate_flow_definition(&parent).expect_err(flow_ref);
        assert!(
            error.diagnostics.iter().any(|d| d.rule_id == "subflow_ref"),
            "{flow_ref}: {error}"
        );
        assert_eq!(flow_ref_name(Some("team/parent"), flow_ref), None);
        assert_eq!(child_preview(&parent), Value::Null, "{flow_ref}");
    }
}

#[test]
fn authored_child_workdir_does_not_change_the_flow_ref_base() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let child = flow_json(json!({
        "schema_version": "2",
        "id": "child",
        "title": "Child",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {
                    "kind": "start"
                },
                "routes": {
                    "next": {
                        "to": "done",
                        "description": "Enter the first workflow step."
                    }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {
                        "name": "completed",
                        "outcome": "success"
                    }
                }
            }
        }
    }))
    .expect("child");
    write_flow_dir(
        &settings
            .bundled_dir()
            .join("flows")
            .join("team/workers/child"),
        &child,
    )
    .expect("child");
    let parent = flow_json(json!({
        "schema_version": "2",
        "id": "parent",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {
                    "kind": "start"
                },
                "routes": {
                    "next": {
                        "to": "run",
                        "description": "Enter the first workflow step."
                    }
                }
            },
            "run": {
                "kind": "subflow",
                "config": {
                    "kind": "subflow",
                    "flow_ref": "workers/child",
                    "results": {
                        "completed": "done"
                    }
                },
                "manager": {
                    "max_cycles": 1,
                    "child_autostart": true,
                    "child_workdir": "worktree"
                },
                "routes": {
                    "done": {
                        "to": "done",
                        "description": "The step is complete."
                    }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {
                        "name": "completed",
                        "outcome": "success"
                    }
                }
            }
        }
    }))
    .expect("parent");
    write_flow_dir(
        &settings.bundled_dir().join("flows").join("team/parent"),
        &parent,
    )
    .expect("parent");
    let project = temp.path().join("project");
    fs::create_dir_all(project.join("worktree")).expect("worktree");

    let preview = preview_with_roots(
        PreviewRequest {
            flow: Some(parent.clone()),
            flow_name: Some("team/parent".to_string()),
            expand_children: true,
            project_path: None,
        },
        &FlowRoots::new(settings.bundled_dir(), None),
    );
    assert_eq!(
        preview.body["graph"]["child_previews"]["run"]["flow_name"],
        json!("team/workers/child"),
        "{}",
        preview.body
    );

    let service = AttractorApiService::new(settings.clone());
    let started = service.start_pipeline(attractor_api::PipelineStartRequest {
        wait: Some(true),
        run_id: Some("parent-run".to_string()),
        flow_name: Some("team/parent".to_string()),
        working_directory: project.to_string_lossy().into_owned(),
        ..Default::default()
    });
    assert_eq!(started.body["status"], "started", "{}", started.body);
    let store = attractor_runtime::RunStore::for_settings(&settings);
    let parent_record = store
        .read_run_bundle("parent-run")
        .expect("read")
        .expect("run")
        .record
        .expect("record");
    assert_eq!(parent_record.status, "completed", "{parent_record:?}");
    let child_record = store
        .list_run_records()
        .expect("runs")
        .into_iter()
        .find(|record| record.parent_run_id.as_deref() == Some("parent-run"))
        .expect("child run");
    assert_eq!(child_record.flow_name, "Child");
    assert_eq!(
        child_record.working_directory,
        project.join("worktree").to_string_lossy()
    );
}

fn settings(root: &Path) -> SparkSettings {
    let settings = SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        agents: Default::default(),
        project_root: root.join("project"),
        data_dir: root.join("spark-home"),
        config_dir: root.join("spark-home/config"),
        runtime_dir: root.join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::new(),
    };
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )
    .expect("spark.toml");
    settings
}

#[test]
fn named_launches_execute_the_resolved_form() {
    use std::sync::Arc;

    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).expect("config");
    fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider='codex'\nmodel='config-model'\n[agents]\nmax_turns=5\n",
    )
    .expect("spark.toml");
    let requests: Arc<std::sync::Mutex<Vec<spark_agent_adapter::CodergenBackendRequest>>> =
        Arc::default();
    struct RecordingBackend(
        Arc<std::sync::Mutex<Vec<spark_agent_adapter::CodergenBackendRequest>>>,
    );
    impl spark_agent_adapter::CodergenBackend for RecordingBackend {
        fn run(
            &mut self,
            request: spark_agent_adapter::CodergenBackendRequest,
        ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
        {
            self.0.lock().unwrap().push(request);
            Ok(spark_agent_adapter::CodergenBackendOutput::text(
                r#"{"decision":"done"}"#,
            ))
        }
    }
    let captured_requests = Arc::clone(&requests);
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        Arc::new(move || {
            let captured = Arc::clone(&captured_requests);
            attractor_runtime::RuntimeHandlerRunner::new().with_codergen_backend_factory(
                move || Box::new(RecordingBackend(Arc::clone(&captured))),
            )
        }),
    );
    let flow = json!({
        "schema_version": "2",
        "id": "inline-review",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {
                    "kind": "start"
                },
                "routes": {
                    "next": {
                        "to": "first",
                        "description": "Enter the first workflow step."
                    }
                }
            },
            "first": {
                "kind": "agent_task",
                "role": "reviewer",
                "config": {
                    "kind": "agent_task",
                    "prompt": "Review the first part."
                },
                "contracts": {
                    "response": "decision_envelope"
                },
                "routes": {
                    "done": {
                        "to": "second",
                        "description": "The step is complete."
                    }
                }
            },
            "second": {
                "kind": "agent_task",
                "role": "reviewer",
                "config": {
                    "kind": "agent_task",
                    "prompt": "Review the second part."
                },
                "execution": {
                    "llm_model": "node-model"
                },
                "contracts": {
                    "response": "decision_envelope"
                },
                "routes": {
                    "done": {
                        "to": "done",
                        "description": "The step is complete."
                    }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {
                        "name": "completed",
                        "outcome": "success"
                    },
                    "result_summary": false
                }
            }
        }
    });
    // Runs launch the flow on disk by name.
    let name = crate::install_flow(&settings, flow);
    let launch = |run_id: &str| {
        service.start_pipeline(attractor_api::PipelineStartRequest {
            wait: Some(true),
            run_id: Some(run_id.to_string()),
            flow_name: Some(name.clone()),
            model: Some("launch-model".to_string()),
            llm_provider: Some("codex".to_string()),
            working_directory: temp.path().join("project").to_string_lossy().into_owned(),
            ..Default::default()
        })
    };

    let unknown = launch("unknown-role");
    assert_eq!(
        unknown.body["status"], "validation_error",
        "{}",
        unknown.body
    );
    assert!(unknown.body["error"]
        .as_str()
        .is_some_and(|error| error.contains("unknown role 'reviewer'")));

    fs::create_dir_all(settings.bundled_dir().join("roles")).expect("roles");
    fs::write(
        settings.bundled_dir().join("roles").join("reviewer.md"),
        "---\ntype: Role\nexecution:\n  llm_model: role-model\n---\n\nYou are a careful reviewer.\n",
    )
    .expect("role");

    let started = launch("inline-roles");
    assert_eq!(started.body["status"], "started", "{}", started.body);
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    // A role's model beats the launch override; the node's own beats the role's.
    assert_eq!(requests[0].model.as_deref(), Some("role-model"));
    assert_eq!(requests[1].model.as_deref(), Some("node-model"));
    for (request, part) in requests.iter().zip(["first", "second"]) {
        assert!(
            request.prompt.contains(&format!(
                "You are a careful reviewer.\n\nReview the {part} part."
            )),
            "{}",
            request.prompt
        );
    }

    let bundle = attractor_runtime::RunStore::for_settings(&settings)
        .read_run_bundle("inline-roles")
        .expect("read")
        .expect("run");
    assert_eq!(bundle.record.expect("record").status, "completed");
    let snapshot = fs::read_to_string(
        bundle
            .paths
            .artifacts_dir()
            .join("flow/flow-definition.json"),
    )
    .expect("snapshot");
    assert!(
        snapshot.contains("You are a careful reviewer."),
        "{snapshot}"
    );
    assert!(!snapshot.contains("\"role\""), "{snapshot}");
}

#[test]
fn launches_resolve_child_flows_by_name_to_the_project_copy() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let bundled = settings.bundled_dir().join("flows");
    let child = |title: &str| {
        flow_json(json!({
            "schema_version": "2",
            "id": "child",
            "title": title,
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {
                        "next": {"to": "done", "description": "Enter the first workflow step."}
                    }
                },
                "done": {
                    "kind": "exit",
                    "config": {
                        "kind": "exit",
                        "result": {"name": "completed", "outcome": "success"}
                    }
                }
            }
        }))
        .expect("child")
    };
    write_flow_dir(&bundled.join("team/workers/child"), &child("Bundled Child")).expect("child");
    let parent = flow_json(json!({
        "schema_version": "2",
        "id": "parent",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {
                    "kind": "start"
                },
                "routes": {
                    "next": {
                        "to": "run",
                        "description": "Enter the first workflow step."
                    }
                }
            },
            "run": {
                "kind": "subflow",
                "config": {
                    "kind": "subflow",
                    "flow_ref": "workers/child",
                    "results": {
                        "completed": "done"
                    }
                },
                "manager": {
                    "max_cycles": 1,
                    "child_autostart": true
                },
                "routes": {
                    "done": {
                        "to": "done",
                        "description": "The step is complete."
                    }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {
                        "name": "completed",
                        "outcome": "success"
                    }
                }
            }
        }
    }))
    .expect("parent");
    write_flow_dir(&bundled.join("team/parent"), &parent).expect("parent");
    let project = temp.path().join("project");
    write_flow_dir(
        &spark_common::project::definitions_dir(&project).join("flows/team/workers/child"),
        &child("Project Child"),
    )
    .expect("project child");
    let service = AttractorApiService::new(settings.clone());
    let launch = |run_id: &str, project_path: Option<&Path>| {
        let started = service.start_pipeline(attractor_api::PipelineStartRequest {
            wait: Some(true),
            run_id: Some(run_id.to_string()),
            flow_name: Some("team/parent".to_string()),
            working_directory: project.to_string_lossy().into_owned(),
            project_path: project_path.map(|path| path.to_string_lossy().into_owned()),
            ..Default::default()
        });
        assert_eq!(started.body["status"], "started", "{}", started.body);
        attractor_runtime::RunStore::for_settings(&settings)
            .list_run_records()
            .expect("runs")
            .into_iter()
            .find(|record| record.parent_run_id.as_deref() == Some(run_id))
            .expect("child run")
            .flow_name
    };

    // The parent is bundled; its child resolves by name, project copy first.
    assert_eq!(launch("with-project", Some(&project)), "Project Child");
    // A launch with no project uses bundled flows only.
    assert_eq!(launch("bundled-only", None), "Bundled Child");
}

#[test]
fn run_manifests_hash_each_file_by_layer_and_spark_version() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let bundled = settings.bundled_dir();
    write_flow_dir(&bundled.join("flows/review"), &flow()).expect("bundled flow");
    fs::create_dir_all(bundled.join("roles")).expect("roles");
    fs::write(bundled.join("roles/reviewer.md"), ROLE).expect("role");
    let hash = |bytes: &[u8]| spark_common::project::sha256_hex(bytes);

    // No project: bundled files only, and no org.
    let loaded = load_flow(&FlowRoots::new(&bundled, None), "review").expect("load");
    let manifest = serde_json::to_value(&loaded.manifest).expect("manifest");
    assert_eq!(manifest["org"], Value::Null);
    assert_eq!(manifest["spark_version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        manifest["files"]["bundled/roles/reviewer.md"],
        json!(hash(ROLE.as_bytes()))
    );
    assert_eq!(
        manifest["files"]["bundled/flows/review/flow.md"],
        json!(hash(
            &fs::read(bundled.join("flows/review/flow.md")).expect("flow.md")
        ))
    );
    assert_eq!(manifest["files"].as_object().expect("files").len(), 6);

    // A project copy is hashed under org/.
    let project = project_with_org(temp.path());
    let org = spark_common::project::definitions_dir(&project);
    let roots = FlowRoots::new(&bundled, Some(&project));
    write_flow_dir(&org.join("flows/review"), &flow()).expect("org flow");
    let manifest = serde_json::to_value(load_flow(&roots, "review").expect("load").manifest)
        .expect("manifest");
    assert_eq!(manifest["org"], Value::Null);
    let keys = manifest["files"]
        .as_object()
        .expect("files")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        keys.contains(&"org/flows/review/review.md".to_string()),
        "{keys:?}"
    );
    assert!(
        keys.contains(&"bundled/roles/reviewer.md".to_string()),
        "{keys:?}"
    );
    assert!(
        keys.iter().all(|key| !key.starts_with("bundled/flows/")),
        "{keys:?}"
    );

    // Launches record the manifest beside the flow snapshot.
    let started = AttractorApiService::new(settings.clone()).start_pipeline(
        attractor_api::PipelineStartRequest {
            run_id: Some("manifest-run".to_string()),
            flow_name: Some("review".to_string()),
            working_directory: project.to_string_lossy().into_owned(),
            project_path: Some(project.to_string_lossy().into_owned()),
            ..Default::default()
        },
    );
    assert_eq!(started.status_code, 200, "{}", started.body);
    let recorded: Value = serde_json::from_slice(
        &fs::read(
            started.body["flow_files_path"]
                .as_str()
                .or_else(|| started.body["graph_paths"]["flow_files_path"].as_str())
                .expect("files.json path"),
        )
        .expect("files.json"),
    )
    .expect("json");
    assert_eq!(recorded, manifest);
}

#[test]
fn runs_keep_their_project_apart_from_the_checkout_and_continue_through_it() {
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let parent = |child: &str| {
        flow_json(json!({
            "schema_version": "2",
            "id": "parent",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {
                        "next": {"to": "run", "description": "Enter the first workflow step."}
                    }
                },
                "run": {
                    "kind": "subflow",
                    "config": {
                        "kind": "subflow",
                        "flow_ref": child,
                        "results": {"completed": "done"}
                    },
                    "manager": {"max_cycles": 1, "child_autostart": true},
                    "routes": {"done": {"to": "done", "description": "The step is complete."}}
                },
                "done": {
                    "kind": "exit",
                    "config": {
                        "kind": "exit",
                        "result": {"name": "completed", "outcome": "success"}
                    }
                }
            }
        }))
        .expect("parent")
    };
    let child = |title: &str| {
        flow_json(json!({
            "schema_version": "2",
            "id": "child",
            "title": title,
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {
                        "next": {"to": "done", "description": "Enter the first workflow step."}
                    }
                },
                "done": {
                    "kind": "exit",
                    "config": {
                        "kind": "exit",
                        "result": {"name": "completed", "outcome": "success"}
                    }
                }
            }
        }))
        .expect("child")
    };
    // Org-only flows in two projects; runs execute in a separate checkout.
    let project_a = temp.path().join("a");
    let project_b = temp.path().join("b");
    let org_a = spark_common::project::definitions_dir(&project_a).join("flows");
    let org_b = spark_common::project::definitions_dir(&project_b).join("flows");
    write_flow_dir(&org_a.join("old/parent"), &parent("child")).expect("a parent");
    write_flow_dir(&org_a.join("old/child"), &child("A Child")).expect("a child");
    write_flow_dir(&org_b.join("new/parent"), &parent("child")).expect("b parent");
    write_flow_dir(&org_b.join("new/child"), &child("B Child")).expect("b child");
    let checkout = temp.path().join("checkout");
    let service = AttractorApiService::new(settings.clone());
    let store = attractor_runtime::RunStore::for_settings(&settings);
    let path = |path: &Path| path.to_string_lossy().into_owned();

    let started = service.start_pipeline(attractor_api::PipelineStartRequest {
        wait: Some(true),
        run_id: Some("source".to_string()),
        flow_name: Some("old/parent".to_string()),
        working_directory: path(&checkout),
        project_path: Some(path(&project_a)),
        ..Default::default()
    });
    assert_eq!(started.body["status"], "started", "{}", started.body);
    let listed = service.list_runs_for_project(Some(&path(&project_a)));
    let listed = listed.body["runs"].as_array().expect("runs");
    assert!(
        listed.iter().any(|run| run["run_id"] == "source"),
        "{listed:?}"
    );

    let finished_child = |run_id: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let child = store
                .list_run_records()
                .expect("runs")
                .into_iter()
                .find(|record| {
                    record.parent_run_id.as_deref() == Some(run_id) && record.status == "completed"
                });
            if let Some(child) = child {
                return child;
            }
            assert!(Instant::now() < deadline, "{run_id}: no completed child");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let continue_run = |flow_name: &str, project: Option<&Path>| {
        let response = service.continue_pipeline_route(
            "source",
            attractor_api::ContinuePipelineRequest {
                start_node: "run".to_string(),
                flow_source_mode: "flow_name".to_string(),
                flow_name: Some(flow_name.to_string()),
                project_path: project.map(path),
                ..Default::default()
            },
        );
        assert_eq!(response.body["status"], "started", "{}", response.body);
        response.body["run_id"]
            .as_str()
            .expect("run id")
            .to_string()
    };

    // With no project in the request, the continuation uses the run's own.
    let same = continue_run("old/parent", None);
    assert_eq!(finished_child(&same).flow_name, "A Child");

    // Another project's flow: the run and its children move to that project.
    let moved = continue_run("new/parent", Some(&project_b));
    let child_run = finished_child(&moved);
    assert_eq!(child_run.flow_name, "B Child");
    let record = store
        .read_run_meta(&moved)
        .expect("read")
        .and_then(|bundle| bundle.record)
        .expect("record");
    assert_eq!(record.project_path, path(&project_b));
    assert_eq!(record.working_directory, path(&checkout));
    let context = attractor_runtime::RuntimeControls::new(store.clone())
        .get_context(&moved)
        .expect("context");
    assert_eq!(context["internal.flow_name"], "new/parent");
    assert_eq!(
        context["internal.org_root"],
        json!(path(&spark_common::project::definitions_dir(&project_b)))
    );
    let child_bundle = store
        .read_run_bundle(&child_run.run_id)
        .expect("read")
        .expect("child bundle");
    let manifest: Value = serde_json::from_slice(
        &fs::read(child_bundle.paths.artifacts_dir().join("flow/files.json")).expect("files.json"),
    )
    .expect("manifest");
    assert!(
        manifest["files"]
            .as_object()
            .expect("files")
            .contains_key("org/flows/new/child/flow.md"),
        "{manifest}"
    );
}

#[test]
fn bundled_only_runs_continue_bundled_only_when_the_project_has_overrides() {
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let parent = flow_json(json!({
        "schema_version": "2",
        "id": "parent",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {
                    "kind": "start"
                },
                "routes": {
                    "next": {
                        "to": "run",
                        "description": "Enter the first workflow step."
                    }
                }
            },
            "run": {
                "kind": "subflow",
                "config": {
                    "kind": "subflow",
                    "flow_ref": "child",
                    "results": {
                        "completed": "done"
                    }
                },
                "manager": {
                    "max_cycles": 1,
                    "child_autostart": true
                },
                "routes": {
                    "done": {
                        "to": "done",
                        "description": "The step is complete."
                    }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {
                        "name": "completed",
                        "outcome": "success"
                    }
                }
            }
        }
    }))
    .expect("parent");
    let child = |title: &str| {
        flow_json(json!({
            "schema_version": "2",
            "id": "child",
            "title": title,
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {
                        "next": {"to": "done", "description": "Enter the first workflow step."}
                    }
                },
                "done": {
                    "kind": "exit",
                    "config": {
                        "kind": "exit",
                        "result": {"name": "completed", "outcome": "success"}
                    }
                }
            }
        }))
        .expect("child")
    };
    // Differing bundled and project copies of the same names.
    let bundled = settings.bundled_dir().join("flows");
    let project = temp.path().join("project");
    let org = spark_common::project::definitions_dir(&project).join("flows");
    write_flow_dir(&bundled.join("parent"), &parent).expect("bundled parent");
    write_flow_dir(&bundled.join("child"), &child("Bundled Child")).expect("bundled child");
    write_flow_dir(&org.join("parent"), &parent).expect("org parent");
    write_flow_dir(&org.join("child"), &child("Org Child")).expect("org child");
    let service = AttractorApiService::new(settings.clone());
    let store = attractor_runtime::RunStore::for_settings(&settings);
    let path = project.to_string_lossy().into_owned();

    // The project is only the working directory: no org is selected.
    let started = service.start_pipeline(attractor_api::PipelineStartRequest {
        wait: Some(true),
        run_id: Some("source".to_string()),
        flow_name: Some("parent".to_string()),
        working_directory: path.clone(),
        ..Default::default()
    });
    assert_eq!(started.body["status"], "started", "{}", started.body);

    let finished_child = |run_id: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let child = store
                .list_run_records()
                .expect("runs")
                .into_iter()
                .find(|record| {
                    record.parent_run_id.as_deref() == Some(run_id) && record.status == "completed"
                });
            if let Some(child) = child {
                return child;
            }
            assert!(Instant::now() < deadline, "{run_id}: no completed child");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let manifest_keys = |run_id: &str| {
        let bundle = store
            .read_run_bundle(run_id)
            .expect("read")
            .expect("bundle");
        let manifest: Value = serde_json::from_slice(
            &fs::read(bundle.paths.artifacts_dir().join("flow/files.json")).expect("files.json"),
        )
        .expect("manifest");
        assert_eq!(manifest["org"], Value::Null, "{manifest}");
        manifest["files"]
            .as_object()
            .expect("files")
            .keys()
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(finished_child("source").flow_name, "Bundled Child");

    let response = service.continue_pipeline_route(
        "source",
        attractor_api::ContinuePipelineRequest {
            start_node: "run".to_string(),
            flow_source_mode: "flow_name".to_string(),
            flow_name: Some("parent".to_string()),
            ..Default::default()
        },
    );
    assert_eq!(response.body["status"], "started", "{}", response.body);
    let continued = response.body["run_id"].as_str().expect("run id");
    let keys = manifest_keys(continued);
    assert!(
        keys.iter().all(|key| key.starts_with("bundled/")),
        "{keys:?}"
    );
    let child_run = finished_child(continued);
    assert_eq!(child_run.flow_name, "Bundled Child");
    let keys = manifest_keys(&child_run.run_id);
    assert!(
        keys.contains(&"bundled/flows/child/flow.md".to_string()),
        "{keys:?}"
    );
    let context = attractor_runtime::RuntimeControls::new(store.clone())
        .get_context(continued)
        .expect("context");
    assert!(!context.contains_key("internal.org_root"), "{context:?}");
}

#[test]
fn map_node_okf_round_trip_child_validation_and_previews() {
    let temp = tempfile::tempdir().expect("tempdir");
    let bundled = temp.path().join("bundled");
    let project = temp.path().join("project");
    let child = flow_json(json!({
        "schema_version": "2",
        "id": "item-worker",
        "title": "Bundled Item Worker",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {"next": {"to": "done", "description": "Finish."}}
            },
            "done": {
                "kind": "exit",
                "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
            }
        }
    }))
    .expect("child");
    write_flow_dir(&bundled.join("flows/team/workers/item"), &child).expect("write child");

    let parent = flow_json(json!({
        "schema_version": "2",
        "id": "map-parent",
        "title": "Map Parent",
        "inputs": [
            {"key": "context.plan.items", "label": "Items"},
            {"key": "context.shared.note", "label": "Note"}
        ],
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {"next": {"to": "fan", "description": "Run items."}}
            },
            "fan": {
                "kind": "map",
                "label": "Run Each Item",
                "config": {
                    "kind": "map",
                    "flow_ref": "workers/item",
                    "items_from": "context.plan.items",
                    "max_parallel": 3,
                    "id_field": "id",
                    "depends_on_field": "depends_on",
                    "execution_field": "execution",
                    "on_item_failure": "continue",
                    "input_map": {
                        "context.item": "item",
                        "context.title": "item.title",
                        "context.index": "index",
                        "context.deps": "dependency_outputs",
                        "context.note": "context.shared.note"
                    },
                    "output_map": {
                        "context.result": "result"
                    },
                    "outputs_to": "context.map.results"
                },
                "contracts": {
                    "writes_context": ["context.map.results"]
                },
                "routes": {
                    "done": {"to": "done", "description": "All items succeeded."},
                    "empty": {"to": "done", "description": "No items to process."},
                    "partial": {"to": "done", "description": "Some items failed."},
                    "failed": {"to": "failed", "description": "All items failed."}
                }
            },
            "done": {
                "kind": "exit",
                "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
            },
            "failed": {
                "kind": "exit",
                "config": {"kind": "exit", "result": {"name": "blocked", "outcome": "failure"}}
            }
        }
    }))
    .expect("parent");

    // OKF directory round-trip preserves all NodeConfig::Map fields and rejects bodies.
    let parent_dir = bundled.join("flows/team/parent");
    write_flow_dir(&parent_dir, &parent).expect("write parent");
    let loaded = read_flow_dir(&parent_dir).expect("read parent");
    assert_eq!(loaded, parent.normalize());
    let rendered_fan = fs::read_to_string(parent_dir.join("fan.md")).expect("fan.md");
    assert!(rendered_fan.contains("type: map\n"), "{rendered_fan}");
    let mut files = attractor_dsl::render_flow_files(&parent).expect("render");
    files.insert(
        "fan.md".to_string(),
        format!("{rendered_fan}\nUnexpected body text.\n"),
    );
    let body_err = attractor_dsl::assemble_flow_files(&files).unwrap_err();
    assert!(body_err.detail().contains("take no body"), "{body_err}");

    // Child validation succeeds and preview expands map child previews (project wins over bundled).
    let bundled_roots = FlowRoots::new(&bundled, None);
    attractor_dsl::validate_flow_children(&bundled_roots, Some("team/parent"), &loaded)
        .expect("valid child");
    let preview = preview_with_roots(
        PreviewRequest {
            flow: Some(loaded.clone()),
            flow_name: Some("team/parent".to_string()),
            expand_children: true,
            project_path: None,
        },
        &bundled_roots,
    );
    assert_eq!(preview.body["status"], json!("ok"), "{}", preview.body);
    assert_eq!(
        preview.body["graph"]["child_previews"]["fan"]["flow_name"],
        json!("team/workers/item")
    );
    assert_eq!(
        preview.body["graph"]["child_previews"]["fan"]["flow_label"],
        json!("Bundled Item Worker")
    );

    let mut project_child = child.clone();
    project_child.title = "Project Item Worker".to_string();
    write_flow_dir(
        &spark_common::project::definitions_dir(&project).join("flows/team/workers/item"),
        &project_child,
    )
    .expect("project child");
    let project_preview = preview_with_roots(
        PreviewRequest {
            flow: Some(loaded.clone()),
            flow_name: Some("team/parent".to_string()),
            expand_children: true,
            project_path: None,
        },
        &FlowRoots::new(&bundled, Some(&project)),
    );
    assert_eq!(
        project_preview.body["graph"]["child_previews"]["fan"]["flow_label"],
        json!("Project Item Worker")
    );

    // Missing child flow fails validate_flow_children.
    let mut missing = loaded.clone();
    if let Some(NodeConfig::Map { flow_ref, .. }) =
        missing.nodes.get_mut("fan").unwrap().config.as_mut()
    {
        *flow_ref = "workers/missing".to_string();
    }
    let err = attractor_dsl::validate_flow_children(&bundled_roots, Some("team/parent"), &missing)
        .unwrap_err();
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.rule_id == "subflow_child" && d.message.contains("Flow not found")),
        "{err:?}"
    );

    // Direct self-recursion and mutual recursion are rejected.
    let mut self_cycle = loaded.clone();
    if let Some(NodeConfig::Map { flow_ref, .. }) =
        self_cycle.nodes.get_mut("fan").unwrap().config.as_mut()
    {
        *flow_ref = "parent".to_string();
    }
    let err =
        attractor_dsl::validate_flow_children(&bundled_roots, Some("team/parent"), &self_cycle)
            .unwrap_err();
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.rule_id == "subflow_child" && d.message.contains("recursive reference")),
        "{err:?}"
    );

    let mut mutual_child = loaded.clone();
    mutual_child.id = "mutual-child".to_string();
    if let Some(NodeConfig::Map { flow_ref, .. }) =
        mutual_child.nodes.get_mut("fan").unwrap().config.as_mut()
    {
        *flow_ref = "parent".to_string();
    }
    write_flow_dir(&bundled.join("flows/team/mutual"), &mutual_child).expect("write mutual");
    let mut mutual_parent = loaded.clone();
    if let Some(NodeConfig::Map { flow_ref, .. }) =
        mutual_parent.nodes.get_mut("fan").unwrap().config.as_mut()
    {
        *flow_ref = "mutual".to_string();
    }
    let err =
        attractor_dsl::validate_flow_children(&bundled_roots, Some("team/parent"), &mutual_parent)
            .unwrap_err();
    assert!(
        err.diagnostics
            .iter()
            .any(|d| d.rule_id == "subflow_child" && d.message.contains("recursive reference")),
        "{err:?}"
    );
}

#[test]
fn user_layer_resolves_between_project_and_bundled_for_flows_roles_and_children() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let bundled = settings.bundled_dir();
    let user = settings.user_definitions_dir();
    let project = temp.path().join("project");
    let org = spark_common::project::definitions_dir(&project);

    let titled_flow = |id: &str, title: &str, role: Option<&str>| {
        let mut nodes = json!({
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {
                    "next": {
                        "to": if role.is_some() { "work" } else { "done" },
                        "description": "Enter the first workflow step."
                    }
                }
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {"name": "completed", "outcome": "success"}
                }
            }
        });
        if let Some(role) = role {
            nodes["work"] = json!({
                "kind": "agent_task",
                "role": role,
                "config": {"kind": "agent_task", "prompt": "Work."},
                "contracts": {"response": "decision_envelope"},
                "routes": {"done": {"to": "done", "description": "Done."}}
            });
        }
        flow_json(json!({
            "schema_version": "2",
            "id": id,
            "title": title,
            "nodes": nodes
        }))
        .expect("flow")
    };

    // Flows across all three layers.
    write_flow_dir(
        &bundled.join("flows/shared"),
        &titled_flow("shared", "Bundled Shared", Some("author")),
    )
    .expect("bundled shared");
    write_flow_dir(
        &bundled.join("flows/bundled-only"),
        &titled_flow("bundled-only", "Bundled Only", None),
    )
    .expect("bundled only");
    write_flow_dir(
        &user.join("flows/shared"),
        &titled_flow("shared", "User Shared", Some("author")),
    )
    .expect("user shared");
    write_flow_dir(
        &user.join("flows/user-only"),
        &titled_flow("user-only", "User Only", None),
    )
    .expect("user only");

    // Roles across bundled and user layers.
    fs::create_dir_all(bundled.join("roles")).expect("bundled roles");
    fs::create_dir_all(user.join("roles")).expect("user roles");
    fs::write(
        bundled.join("roles/author.md"),
        "---\ntype: Role\n---\n\nBundled author.\n",
    )
    .expect("bundled author");
    fs::write(
        user.join("roles/author.md"),
        "---\ntype: Role\n---\n\nUser author.\n",
    )
    .expect("user author");
    fs::write(
        user.join("roles/user-role.md"),
        "---\ntype: Role\n---\n\nUser-only role.\n",
    )
    .expect("user role");

    // Without a project override, user wins over bundled and records user/... manifest keys.
    let roots = attractor_api::flow_roots(&settings, Some(&project.to_string_lossy()));
    assert_eq!(
        roots.list_flow_names().expect("list"),
        vec!["bundled-only", "shared", "user-only"]
    );
    assert_eq!(
        roots.list_role_names().into_iter().collect::<Vec<_>>(),
        vec!["author", "user-role"]
    );
    let resolved = roots.resolve_flow("shared").expect("resolve user shared");
    assert_eq!(resolved.layer, attractor_dsl::USER_LAYER);
    let loaded = load_flow(&roots, "shared").expect("load user shared");
    assert_eq!(loaded.flow.title, "User Shared");
    assert!(loaded
        .manifest
        .files
        .contains_key("user/flows/shared/flow.md"));
    assert!(loaded.manifest.files.contains_key("user/roles/author.md"));

    // A broken user flow directory missing flow.md is reported instead of falling back to bundled.
    write_flow_dir(
        &bundled.join("flows/broken-user"),
        &titled_flow("broken-user", "Bundled Fallback", None),
    )
    .expect("bundled fallback");
    fs::create_dir_all(user.join("flows/broken-user")).expect("broken dir");
    fs::write(
        user.join("flows/broken-user/step.md"),
        "---\ntype: Node\n---\nOrphan step.\n",
    )
    .expect("orphan step");
    let broken_resolved = roots
        .resolve_flow("broken-user")
        .expect("detect broken user");
    assert_eq!(broken_resolved.layer, attractor_dsl::USER_LAYER);
    assert!(
        load_flow(&roots, "broken-user").is_err(),
        "broken user flow must not fall through to bundled"
    );
    fs::remove_dir_all(user.join("flows/broken-user")).expect("cleanup broken");

    // Project overrides win over user.
    write_flow_dir(
        &org.join("flows/shared"),
        &titled_flow("shared", "Project Shared", Some("author")),
    )
    .expect("project shared");
    fs::create_dir_all(org.join("roles")).expect("org roles");
    fs::write(
        org.join("roles/author.md"),
        "---\ntype: Role\n---\n\nProject author.\n",
    )
    .expect("org author");
    let loaded_org = load_flow(&roots, "shared").expect("load org shared");
    assert_eq!(loaded_org.flow.title, "Project Shared");
    assert!(loaded_org
        .manifest
        .files
        .contains_key("org/flows/shared/flow.md"));
    assert!(loaded_org
        .manifest
        .files
        .contains_key("org/roles/author.md"));

    // Flow editor saves write to project definitions without modifying user definitions;
    // deleting a project copy reverts to user, and deleting a user flow is refused (409).
    let service = AttractorApiService::new(settings.clone());
    let project_str = project.to_string_lossy().into_owned();
    let delete_user_only = service.delete_flow("user-only", Some(&project_str));
    assert_eq!(
        delete_user_only.status_code, 409,
        "{}",
        delete_user_only.body
    );
    assert!(user.join("flows/user-only/flow.md").is_file());

    let edited = titled_flow("user-only", "Project Copy of User Flow", None);
    let saved = service.save_flow(attractor_api::SaveFlowRequest {
        name: "user-only".to_string(),
        flow: Some(edited),
        files: None,
        deleted_files: Vec::new(),
        project_path: Some(project_str.clone()),
    });
    assert_eq!(saved.status_code, 200, "{}", saved.body);
    assert_eq!(
        read_flow_dir(&org.join("flows/user-only"))
            .expect("project copy")
            .title,
        "Project Copy of User Flow"
    );
    assert_eq!(
        read_flow_dir(&user.join("flows/user-only"))
            .expect("user untouched")
            .title,
        "User Only"
    );
    let reverted = service.delete_flow("user-only", Some(&project_str));
    assert_eq!(reverted.status_code, 200, "{}", reverted.body);
    assert_eq!(
        roots.resolve_flow("user-only").expect("reverted").layer,
        attractor_dsl::USER_LAYER
    );
}
