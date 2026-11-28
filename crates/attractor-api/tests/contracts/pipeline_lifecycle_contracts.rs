use std::fs;
use std::path::Path;

use attractor_api::{handle_attractor_request, AttractorApiService, PipelineStartRequest};
use attractor_runtime::RunStore;
use serde_json::json;
use spark_common::settings::SparkSettings;

#[test]
fn start_pipeline_from_a_saved_flow_persists_run_and_returns_launch_metadata() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    let project_path = temp.path().join("Project Lifecycle");
    let service = AttractorApiService::new(settings.clone());

    let response = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-api-start".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        model: Some("compat-model".to_string()),
        llm_provider: Some("codex".to_string()),
        launch_context: Some(
            [("context.topic".to_string(), json!("api"))]
                .into_iter()
                .collect(),
        ),
        spec_id: Some("spec-1".to_string()),
        plan_id: Some("plan-1".to_string()),
        title: Some("  Docs pass for api  ".to_string()),
        ..PipelineStartRequest::default()
    });

    assert_eq!(response.status_code, 200);
    assert_eq!(response.body["status"], json!("started"));
    assert_eq!(response.body["pipeline_id"], json!("run-api-start"));
    assert_eq!(response.body["model"], json!("compat-model"));
    assert_eq!(response.body["llm_provider"], json!("codex"));
    assert_eq!(response.body["execution_mode"], json!("native"));
    assert_eq!(response.body["execution_profile_id"], json!("native"));
    assert_eq!(response.body["diagnostics"], json!([]));
    assert_eq!(response.body["errors"], json!([]));

    let bundle = RunStore::for_settings(&settings)
        .read_run_bundle("run-api-start")
        .expect("read run")
        .expect("run exists");
    let metadata_event = bundle
        .raw_events
        .iter()
        .find(|event| event.event_type == "run_meta")
        .expect("run metadata event");
    assert!(metadata_event.payload.get("flow_source_path").is_none());
    assert_eq!(
        metadata_event.payload["flow_definition_path"],
        json!(bundle
            .paths
            .artifacts_dir()
            .join("flow/flow-definition.json")
            .to_string_lossy()
            .to_string())
    );
    let metadata_journal_entry = bundle
        .journal
        .iter()
        .find(|entry| entry.raw_type == "run_meta")
        .expect("run metadata journal entry");
    assert_eq!(
        metadata_journal_entry.payload["flow_definition_path"],
        metadata_event.payload["flow_definition_path"]
    );
    let record = bundle.record.expect("record");
    // A name given at launch is the run's title, kept through the run's later record writes.
    assert_eq!(record.title.as_deref(), Some("Docs pass for api"));
    // The run names its flow as the flow titles itself, not by its file name.
    assert_eq!(record.flow_title.as_deref(), Some("API Lifecycle"));
    // The run's flow snapshot is the JSON definition, which the hash covers.
    let flow_dir = bundle.paths.artifacts_dir().join("flow");
    let mut snapshot = fs::read_dir(&flow_dir)
        .expect("flow artifacts")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("name")
        })
        .collect::<Vec<_>>();
    snapshot.sort();
    assert_eq!(snapshot, ["files.json", "flow-definition.json"]);
    let definition = fs::read(flow_dir.join("flow-definition.json")).expect("definition");
    assert_eq!(
        record.effective_flow_hash.as_deref(),
        Some(spark_common::project::sha256_hex(&definition).as_str())
    );
    let definition: attractor_core::FlowDefinition =
        serde_json::from_slice(&definition).expect("flow-definition.json");
    assert_eq!(definition.id, "api_lifecycle");
    assert_eq!(record.status, "completed");
    assert_eq!(record.spec_id.as_deref(), Some("spec-1"));
    assert_eq!(record.plan_id.as_deref(), Some("plan-1"));
    assert_eq!(record.execution_mode, "native");
    assert_eq!(
        record.launch_context,
        Some(
            [("context.topic".to_string(), json!("api"))]
                .into_iter()
                .collect()
        )
    );

    let checkpoint = bundle.checkpoint.expect("checkpoint");
    assert_eq!(checkpoint.context["context.topic"], json!("api"));
    assert_eq!(
        checkpoint.context["_attractor.runtime.launch_model"],
        json!("compat-model")
    );
    assert_eq!(
        checkpoint.context["_attractor.runtime.launch_provider"],
        json!("codex")
    );
    assert_eq!(
        checkpoint.context["internal.run_id"],
        json!("run-api-start")
    );
    assert_eq!(
        checkpoint.context["internal.root_run_id"],
        json!("run-api-start")
    );
    assert!(bundle.paths.run_json().is_file());
    assert!(bundle.paths.checkpoint_json().is_file());
    assert!(bundle.paths.events_jsonl().is_file());
    assert!(bundle
        .paths
        .artifacts_dir()
        .join("flow/flow-definition.json")
        .is_file());
    assert!(bundle.paths.result_json().is_file());
}

#[test]
fn start_pipeline_uses_launch_context_llm_selection_before_graph_defaults() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    fs::write(
        settings.config_dir.join("spark.toml"),
        r#"[llm_profiles.launch-profile]
provider = "openai_compatible"
base_url = "http://localhost:4000/v1"
models = ["launch-model"]
"#,
    )
    .unwrap();
    let project_path = temp.path().join("Project Launch Context");
    let service = AttractorApiService::new(settings.clone());

    let response = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-api-launch-context".to_string()),
        flow_name: Some(crate::install_flow(
            &settings,
            json!({
                "schema_version": "2",
                "id": "api_launch_context",
                "title": "API Launch Context",
                "defaults": {
                    "llm_model": "graph-model",
                    "llm_provider": "Anthropic",
                    "llm_profile": "graph-profile"
                },
                "nodes": {
                    "start": {
                        "kind": "start",
                        "config": {"kind": "start"},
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
                            "result": {"name": "completed", "outcome": "success"}
                        }
                    }
                }
            }),
        )),
        working_directory: project_path.to_string_lossy().to_string(),
        launch_context: Some(
            [
                (
                    unified_llm_adapter::RUNTIME_LAUNCH_MODEL_KEY.to_string(),
                    json!("launch-model"),
                ),
                (
                    unified_llm_adapter::RUNTIME_LAUNCH_PROVIDER_KEY.to_string(),
                    json!("OpenAI-Compatible"),
                ),
                (
                    unified_llm_adapter::RUNTIME_LAUNCH_PROFILE_KEY.to_string(),
                    json!("launch-profile"),
                ),
                (
                    unified_llm_adapter::RUNTIME_LAUNCH_REASONING_EFFORT_KEY.to_string(),
                    json!("HIGH"),
                ),
            ]
            .into_iter()
            .collect(),
        ),
        ..PipelineStartRequest::default()
    });

    assert_eq!(response.status_code, 200);
    assert_eq!(response.body["model"], json!("launch-model"));
    assert_eq!(response.body["llm_provider"], json!("openai_compatible"));
    assert_eq!(response.body["llm_profile"], json!("launch-profile"));
    // A launch's chosen effort is lowercased for every harness but ACP.
    assert_eq!(response.body["reasoning_effort"], json!("high"));

    let bundle = RunStore::for_settings(&settings)
        .read_run_bundle("run-api-launch-context")
        .expect("read run")
        .expect("run exists");
    let record = bundle.record.expect("record");
    assert_eq!(record.model, "launch-model");
    assert_eq!(record.llm_provider, "openai_compatible");
    assert_eq!(record.llm_profile.as_deref(), Some("launch-profile"));
    assert_eq!(record.reasoning_effort.as_deref(), Some("high"));
    let checkpoint = bundle.checkpoint.expect("checkpoint");
    assert_eq!(
        checkpoint.context[unified_llm_adapter::RUNTIME_LAUNCH_MODEL_KEY],
        json!("launch-model")
    );
    assert_eq!(
        checkpoint.context[unified_llm_adapter::RUNTIME_LAUNCH_PROVIDER_KEY],
        json!("OpenAI-Compatible")
    );
    assert_eq!(
        checkpoint.context[unified_llm_adapter::RUNTIME_LAUNCH_REASONING_EFFORT_KEY],
        json!("HIGH")
    );
}

#[test]
fn start_pipeline_reports_validation_errors_without_creating_duplicate_or_invalid_runs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("Project Validation");
    let service = AttractorApiService::new(settings.clone());

    let first = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-duplicate".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        llm_provider: Some("codex".to_string()),
        model: Some("test-model".to_string()),
        ..PipelineStartRequest::default()
    });
    assert_eq!(first.body["status"], json!("started"));

    let duplicate = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-duplicate".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    assert_eq!(
        duplicate.body,
        json!({"status": "validation_error", "error": "Run id already exists: run-duplicate"})
    );

    let missing_content = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    assert_eq!(
        missing_content.body,
        json!({"status": "validation_error", "error": "flow_name is required."})
    );

    // Broken files on disk fail the launch with the loader's error.
    let broken = settings
        .bundled_dir()
        .join("flows")
        .join("tests/unparseable");
    fs::create_dir_all(&broken).expect("broken flow dir");
    fs::write(broken.join("flow.md"), "---\nnodes: [\n---\n").expect("flow.md");
    let parse_error = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-parse-error".to_string()),
        flow_name: Some("tests/unparseable".to_string()),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    assert_eq!(parse_error.body["status"], json!("failed"));
    assert!(
        parse_error.body["error"]
            .as_str()
            .is_some_and(|error| error.starts_with("Flow directory ")
                && error.contains("tests/unparseable: flow.md:")),
        "{}",
        parse_error.body
    );

    let invalid = settings.bundled_dir().join("flows").join("tests/broken");
    attractor_dsl::write_flow_dir(
        &invalid,
        &serde_json::from_value::<attractor_core::FlowDefinition>(json!({
            "schema_version": "2",
            "id": "broken",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {
                        "next": {
                            "to": "missing",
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
            }
        }))
        .expect("flow definition JSON"),
    )
    .expect("write");
    let validation_error = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-validation-error".to_string()),
        flow_name: Some("tests/broken".to_string()),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    assert_eq!(validation_error.body["status"], json!("validation_error"));
    assert_eq!(
        validation_error.body["errors"][0]["rule_id"],
        json!("route_target")
    );
    assert_eq!(
        validation_error.body["errors"][0]["edge"],
        json!(["start", "missing"])
    );

    let launch_context_error = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-bad-context".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        launch_context: Some(
            [("internal.bad".to_string(), json!(true))]
                .into_iter()
                .collect(),
        ),
        ..PipelineStartRequest::default()
    });
    assert_eq!(
        launch_context_error.body["status"],
        json!("validation_error")
    );
    assert!(launch_context_error.body["error"]
        .as_str()
        .expect("error")
        .contains("launch_context key must use the context.* namespace"));
}

#[test]
fn an_invalid_project_copy_rejects_launch_with_its_path_instead_of_running_the_bundled_flow() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project = temp.path().join("project");
    let service = AttractorApiService::new(settings.clone());
    let write_flow = |dir: &Path, flow: serde_json::Value| {
        let flow = serde_json::from_value(flow).expect("flow definition JSON");
        attractor_dsl::write_flow_dir(dir, &flow).expect("write flow");
    };
    write_flow(&settings.bundled_dir().join("flows/shared"), simple_flow());
    let copy = spark_common::project::definitions_dir(&project).join("flows/shared");
    fs::create_dir_all(&copy).expect("copy dir");
    let project_path = project.to_string_lossy().to_string();
    let launch = |run_id: &str| {
        service.start_pipeline(PipelineStartRequest {
            wait: Some(true),
            run_id: Some(run_id.to_string()),
            flow_name: Some("shared".to_string()),
            working_directory: project_path.clone(),
            project_path: Some(project_path.clone()),
            llm_provider: Some("codex".to_string()),
            model: Some("test-model".to_string()),
            ..PipelineStartRequest::default()
        })
    };
    let copy_text = copy.display().to_string();
    let rejected = |response: &attractor_api::RuntimeRouteResponse, reason: &str| {
        let error = response.body["error"].as_str().expect("error");
        assert!(error.contains(&copy_text), "{}", response.body);
        assert!(error.contains(reason), "{}", response.body);
        assert!(response.body.get("run_id").is_none(), "{}", response.body);
    };
    let node = "---\ntype: start\nroutes:\n- to: done\n  condition: outcome=success\n---\n";

    // Schema 1: the version is the reason, not the node that fails to parse.
    fs::write(copy.join("start.md"), node).expect("start.md");
    fs::write(
        copy.join("flow.md"),
        "---\ntype: Flow\nid: old\nschema_version: '1'\n---\n",
    )
    .expect("flow.md");
    let old = launch("run-old-copy");
    assert_eq!(
        old.body["status"],
        json!("validation_error"),
        "{}",
        old.body
    );
    rejected(&old, "convert this flow's routes");
    assert_eq!(
        old.body["diagnostics"][0]["rule_id"],
        json!("schema_version")
    );
    // The editor reads the copy's own files, so its problems come listed, without the path.
    let read = service.get_flow("shared", Some(&project_path));
    assert_eq!(read.status_code, 422, "{}", read.body);
    assert_eq!(
        read.body["detail"]["diagnostics"][0]["rule_id"],
        json!("schema_version"),
        "{}",
        read.body
    );
    assert!(!read.body.to_string().contains(&copy_text), "{}", read.body);

    // A current-schema copy whose nodes do not load.
    fs::write(
        copy.join("flow.md"),
        "---\ntype: Flow\nid: new\nschema_version: '2'\n---\n",
    )
    .expect("flow.md");
    let broken = launch("run-broken-copy");
    assert_eq!(broken.body["status"], json!("failed"), "{}", broken.body);
    rejected(&broken, "start.md");

    // A role the copy references but nothing provides.
    fs::remove_file(copy.join("start.md")).expect("start.md");
    write_flow(&copy, {
        let mut flow = simple_flow();
        flow["nodes"]["task"]["role"] = json!("nobody");
        flow
    });
    let roleless = launch("run-roleless-copy");
    assert_eq!(
        roleless.body["status"],
        json!("validation_error"),
        "{}",
        roleless.body
    );
    rejected(&roleless, "unknown role 'nobody'");

    // A copy that lost its flow.md does not resolve past itself.
    fs::remove_file(copy.join("flow.md")).expect("flow.md");
    let headless = launch("run-headless-copy");
    assert_eq!(
        headless.body["status"],
        json!("failed"),
        "{}",
        headless.body
    );
    rejected(&headless, "no readable flow.md");

    // Without any files of its own, the project falls through to the bundled flow.
    fs::remove_dir_all(&copy).expect("remove copy");
    assert_eq!(launch("run-bundled").body["status"], json!("started"));
}

#[test]
fn mounted_start_route_accepts_current_json_payload() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("Project Route");
    let body = json!({
        "run_id": "run-mounted-start",
        "flow_name": crate::install_flow(&settings, simple_flow()),
        "working_directory": project_path,
        "llm_provider": "codex",
        "model": "compat-model",
        "launch_context": {
            "context.spark_owner": {"conversation_id": "someone-else"},
            "context.request.summary": "Kept"
        }
    })
    .to_string();

    let response =
        handle_attractor_request("POST", "/attractor/pipelines", &body, settings.clone());

    assert_eq!(response.status_code, 200);
    assert_eq!(response.body["status"], json!("started"));
    assert_eq!(response.body["pipeline_id"], json!("run-mounted-start"));
    // Only the workspace names a run's owner conversation.
    let store = attractor_runtime::RunStore::for_settings(&settings);
    let paths = store.find_run_root("run-mounted-start").unwrap().unwrap();
    let context = store
        .read_run_record(&paths)
        .unwrap()
        .unwrap()
        .launch_context
        .unwrap();
    assert!(!context.contains_key("context.spark_owner"));
    assert_eq!(context["context.request.summary"], json!("Kept"));
}

fn simple_flow() -> serde_json::Value {
    json!({
        "schema_version": "2",
        "id": "api_lifecycle",
        "title": "API Lifecycle",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {
                    "next": {"to": "task", "description": "Enter the first workflow step."}
                }
            },
            "task": {
                "kind": "agent_task",
                "label": "Task",
                "config": {"kind": "agent_task", "prompt": "Write a lifecycle note"},
                "contracts": {"response": "decision_envelope"},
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
    })
}

fn settings(root: &Path) -> SparkSettings {
    SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        providers: Default::default(),
        agents: Default::default(),
        project_root: root.join("project"),
        data_dir: root.join("spark-home"),
        config_dir: root.join("spark-home/config"),
        runtime_dir: root.join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::new(),
    }
}

fn wait_for_terminal_status(settings: &SparkSettings, run_id: &str) -> String {
    let store = RunStore::for_settings(settings);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let status = store
            .read_run_bundle(run_id)
            .ok()
            .flatten()
            .and_then(|bundle| bundle.record)
            .map(|record| record.status);
        if let Some(status) = status.as_deref() {
            if matches!(status, "completed" | "failed" | "canceled" | "paused") {
                return status.to_string();
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "run {run_id} never reached a terminal status (last: {status:?})",
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn detached_start_returns_immediately_with_a_running_record() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    let project_path = temp.path().join("Project Detached");
    let service = AttractorApiService::new(settings.clone());

    let response = service.start_pipeline(PipelineStartRequest {
        run_id: Some("run-detached".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        llm_provider: Some("codex".to_string()),
        model: Some("compat-model".to_string()),
        ..PipelineStartRequest::default()
    });

    assert_eq!(response.status_code, 200);
    assert_eq!(response.body["status"], json!("started"));
    assert_eq!(response.body["run_id"], json!("run-detached"));
    assert_eq!(response.body["terminal_status"], json!("running"));

    // The run record and initial journal exist the moment the response is
    // built, even if the background executor has not progressed yet.
    let bundle = RunStore::for_settings(&settings)
        .read_run_bundle("run-detached")
        .expect("read run")
        .expect("run exists");
    let record = bundle.record.expect("record");
    assert_eq!(record.flow_name, "tests/api-lifecycle");
    assert!(bundle
        .raw_events
        .iter()
        .any(|event| event.event_type == "lifecycle"));

    assert_eq!(
        wait_for_terminal_status(&settings, "run-detached"),
        "completed"
    );
}

#[test]
fn retry_route_executes_the_prepared_run() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    let project_path = temp.path().join("Project Retry Exec");
    let service = AttractorApiService::new(settings.clone());

    // Seed a failed run with a stored graph source and checkpoint.
    let store = RunStore::for_settings(&settings);
    let mut record = attractor_core::RunRecord::new(
        "run-retry-exec",
        project_path.to_string_lossy().to_string(),
    );
    record.execution_profile_id = Some("native".to_string());
    record.flow_name = "retry-exec".to_string();
    record.status = "failed".to_string();
    record.agent_settings = [("task".to_string(), Default::default())].into();
    let flow = attractor_dsl::validated_flow(
        serde_json::from_value(simple_flow()).expect("flow definition JSON"),
    )
    .expect("flow");
    let checkpoint = attractor_core::CheckpointState {
        timestamp: "2026-07-08T10:00:00Z".to_string(),
        current_node: "start".to_string(),
        completed_nodes: Vec::new(),
        context: Default::default(),
        retry_counts: Default::default(),
        visit_counts: Default::default(),
        logs: Vec::new(),
    };
    let paths = store
        .create_run(attractor_runtime::CreateRunRequest {
            record,
            checkpoint: Some(checkpoint),
            manifest: None,
            flow_definition_json: Some(flow.to_canonical_json_string()),
            flow_files: None,
        })
        .expect("seed failed run");

    store.write_node_artifacts(&paths, "start", 0, 0, &attractor_runtime::NodeArtifacts {
        response: Some("persisted failure".to_string()),
        status: Some(json!({"outcome": "fail", "preferred_label": "", "suggested_next_ids": [], "context_updates": {}, "notes": "", "failure_reason": "old failure", "retryable": false})),
        under_logs: true,
        ..Default::default()
    }).expect("old failure artifacts");

    let response = service.retry_pipeline_route("run-retry-exec");
    assert_eq!(response.status_code, 200);
    assert_eq!(response.body["status"], json!("started"));

    assert_eq!(
        wait_for_terminal_status(&settings, "run-retry-exec"),
        "completed",
        "retry must actually execute the prepared run",
    );
}

#[test]
fn launch_defaults_follow_precedence_and_capture_profiles_without_mutating_history() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).unwrap();
    let core = settings.config_dir.join("spark.toml");
    fs::write(&core, "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\nreasoning_effort = \"high\"\n").unwrap();
    let project = temp.path().join("project");
    let project = project.to_str().unwrap();
    let registry = spark_storage::ProjectRegistry::new(&settings.data_dir);
    registry.ensure_project_paths(project).unwrap();
    let revision = registry.project_settings(project).unwrap().revision;
    registry
        .update_project_model_settings(
            project,
            &revision,
            Some(&json!({"provider": "codex", "model": "project-model"})),
        )
        .unwrap();
    let service = AttractorApiService::new(settings.clone());
    let flow = json!({
        "schema_version": "2",
        "id": "defaults",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {
                    "next": {"to": "end", "description": "Enter the first workflow step."}
                }
            },
            "end": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {"name": "completed", "outcome": "success"}
                }
            }
        }
    });
    for (id, explicit, context, authored, expected) in [
        (
            "explicit",
            Some("explicit-model"),
            Some("context-model"),
            Some("flow-model"),
            "explicit-model",
        ),
        (
            "context",
            None,
            Some("context-model"),
            Some("flow-model"),
            "context-model",
        ),
        ("flow", None, None, Some("flow-model"), "flow-model"),
        ("project", None, None, None, "project-model"),
    ] {
        let response = service.start_pipeline(PipelineStartRequest {
            wait: Some(true),
            run_id: Some(id.into()),
            working_directory: project.into(),
            flow_name: Some(crate::install_flow(&settings, {
                let mut flow = flow.clone();
                if let Some(model) = authored {
                    flow["defaults"] = json!({"llm_model": model});
                }
                flow
            })),
            model: explicit.map(Into::into),
            launch_context: context.map(|model| {
                [(
                    unified_llm_adapter::RUNTIME_LAUNCH_MODEL_KEY.into(),
                    json!(model),
                )]
                .into()
            }),
            ..Default::default()
        });
        assert_eq!(response.body["status"], "started", "{response:?}");
        assert_eq!(response.body["model"], expected);
        let bundle = RunStore::for_settings(&settings)
            .read_run_bundle(id)
            .unwrap()
            .unwrap();
        let context = bundle.checkpoint.unwrap().context;
        assert_eq!(
            context["internal.model_defaults_snapshot"]["source"],
            "project"
        );
        assert_eq!(
            context["internal.execution_profile_snapshot"]["profile"]["id"],
            "native"
        );
    }
    let revision = registry.project_settings(project).unwrap().revision;
    registry
        .update_project_model_settings(project, &revision, None)
        .unwrap();
    let response = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("workspace".into()),
        flow_name: Some(crate::install_flow(&settings, flow.clone())),
        working_directory: project.into(),
        ..Default::default()
    });
    assert_eq!(response.body["model"], "workspace-model");
    assert_eq!(response.body["reasoning_effort"], "high");
    fs::write(&core, "[models]\nllm_profile = \"local\"\n[llm_profiles.local]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"local-model\"]\ndefault_model = \"local-model\"\n").unwrap();
    let profile_file = core;
    let response = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("profile".into()),
        flow_name: Some(crate::install_flow(&settings, flow.clone())),
        working_directory: project.into(),
        ..Default::default()
    });
    assert_eq!(response.body["status"], "started");
    assert_eq!(response.body["llm_profile"], "local");
    assert_eq!(response.body["llm_provider"], "openai_compatible");
    fs::write(profile_file, "invalid = [").unwrap();
    let bundle = RunStore::for_settings(&settings)
        .read_run_bundle("profile")
        .unwrap()
        .unwrap();
    assert_eq!(
        bundle.checkpoint.unwrap().context["internal.llm_profiles_snapshot"]["local"]["base_url"],
        "http://localhost:4000/v1"
    );
    let previous = RunStore::for_settings(&settings)
        .read_run_bundle("project")
        .unwrap()
        .unwrap();
    assert_eq!(previous.record.unwrap().model, "project-model");
    let invalid = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        flow_name: Some(crate::install_flow(&settings, flow.clone())),
        working_directory: project.into(),
        ..Default::default()
    });
    assert_eq!(invalid.body["status"], "validation_error");
}

#[test]
fn worktree_launch_takes_private_defaults_from_the_owning_project() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).unwrap();
    fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider = 'codex'\nmodel = 'workspace-model'\n\
         [execution_profiles.owner]\nlabel = 'Owner'\nmode = 'native'\n\
         [execution_profiles.worktree]\nlabel = 'Worktree'\nmode = 'native'\n",
    )
    .unwrap();
    let owner = temp.path().join("owner");
    let worktree = temp.path().join("checkouts/run");
    let registry = spark_storage::ProjectRegistry::new(&settings.data_dir);
    for (path, name) in [(&owner, "owner"), (&worktree, "worktree")] {
        let path = path.to_str().unwrap();
        registry.ensure_project_paths(path).unwrap();
        let revision = registry.project_settings(path).unwrap().revision;
        registry
            .update_project_model_settings(
                path,
                &revision,
                Some(&json!({"provider": "codex", "model": format!("{name}-model")})),
            )
            .unwrap();
        let revision = registry.project_settings(path).unwrap().revision;
        registry
            .update_project_record(
                path,
                spark_storage::ProjectRecordUpdate {
                    expected_revision: Some(revision),
                    execution_profile_id: Some(Some(name.into())),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let service = AttractorApiService::new(settings.clone());
    let flow = crate::install_flow(
        &settings,
        json!({
            "schema_version": "2",
            "id": "owning_project",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {"next": {"to": "end", "description": "Enter the first workflow step."}}
                },
                "end": {
                    "kind": "exit",
                    "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
                }
            }
        }),
    );
    for (project_path, expected) in [(Some(&owner), "owner"), (None, "worktree")] {
        let response = service.start_pipeline(PipelineStartRequest {
            wait: Some(true),
            flow_name: Some(flow.clone()),
            working_directory: worktree.to_string_lossy().into_owned(),
            project_path: project_path.map(|path| path.to_string_lossy().into_owned()),
            ..Default::default()
        });
        assert_eq!(response.body["status"], "started", "{response:?}");
        assert_eq!(response.body["model"], format!("{expected}-model"));
        assert_eq!(response.body["execution_profile_id"], expected);
    }
}

/// A launch that starts while a default writer holds the profile-reference
/// lock observes that writer's whole result: never the old installation model
/// with the project's reset default.
#[test]
fn launch_reads_installation_and_project_defaults_as_one_state() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).unwrap();
    let core = settings.config_dir.join("spark.toml");
    fs::write(
        &core,
        "[models]\nprovider = 'codex'\nmodel = 'workspace-a'\n",
    )
    .unwrap();
    let project = temp.path().join("project");
    let project = project.to_str().unwrap();
    let registry = spark_storage::ProjectRegistry::new(&settings.data_dir);
    registry.ensure_project_paths(project).unwrap();
    let revision = registry.project_settings(project).unwrap().revision;
    registry
        .update_project_model_settings(
            project,
            &revision,
            Some(&json!({"provider": "codex", "model": "project-model"})),
        )
        .unwrap();
    let flow = crate::install_flow(
        &settings,
        json!({
            "schema_version": "2",
            "id": "coherent_defaults",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {"next": {"to": "end", "description": "Enter the first workflow step."}}
                },
                "end": {
                    "kind": "exit",
                    "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
                }
            }
        }),
    );
    let service = AttractorApiService::new(settings.clone());
    let writer = spark_storage::settings::lock_profile_references(&settings.config_dir).unwrap();
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let response = std::thread::scope(|scope| {
        let launch = scope.spawn(|| {
            started_tx.send(()).unwrap();
            service.start_pipeline(PipelineStartRequest {
                wait: Some(true),
                flow_name: Some(flow.clone()),
                working_directory: project.into(),
                project_path: Some(project.into()),
                ..Default::default()
            })
        });
        started_rx.recv().unwrap();
        // Give the launch time to reach its reads before the writer finishes.
        std::thread::sleep(std::time::Duration::from_millis(200));
        fs::write(
            &core,
            "[models]\nprovider = 'codex'\nmodel = 'workspace-b'\n",
        )
        .unwrap();
        let revision = registry.project_settings(project).unwrap().revision;
        registry
            .update_project_model_settings(project, &revision, None)
            .unwrap();
        drop(writer);
        launch.join().unwrap()
    });
    assert_eq!(response.body["status"], "started", "{response:?}");
    assert_eq!(response.body["model"], "workspace-b");
}

#[test]
fn workflow_executes_with_captured_profile_after_profile_file_changes() {
    workflow_executes_with_captured_connection(true);
}

#[test]
fn workflow_executes_with_captured_provider_after_core_file_changes() {
    workflow_executes_with_captured_connection(false);
}

fn workflow_executes_with_captured_connection(profile: bool) {
    use std::io::{BufRead, Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let profiles = settings.config_dir.join("spark.toml");
    if profile {
        fs::write(&profiles, format!("[models]\nllm_profile = 'captured'\n[llm_profiles.captured]\nprovider='openai_compatible'\nbase_url='http://{address}/v1'\nmodels=['captured-model']\ndefault_model='captured-model'\n")).unwrap();
    } else {
        fs::write(&profiles, format!("[models]\nprovider='openai_compatible'\nmodel='captured-model'\n[providers.openai_compatible]\nbase_url='http://{address}/v1'\n[agents]\nmax_turns=5\n")).unwrap();
    }
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        Arc::new(move || {
            // The factory runs after preparation, before executing the first node.
            fs::write(&profiles, "invalid = SECRET_DO_NOT_EXPOSE\n").unwrap();
            attractor_runtime::RuntimeHandlerRunner::new()
                .with_rust_llm_client(unified_llm_adapter::Client::new())
        }),
    );
    let server = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(stream) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) => panic!("No captured-profile request: {error}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse::<usize>().unwrap();
            }
        }
        let mut request = vec![0; length];
        reader.read_exact(&mut request).unwrap();
        let response = json!({"id":"captured", "object":"chat.completion", "model":"captured-model", "choices":[{"index":0,"message":{"role":"assistant","content":"{\"decision\":\"done\",\"notes\":\"captured workflow endpoint\"}"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":2,"total_tokens":3}}).to_string();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", response.len(), response).unwrap();
        serde_json::from_slice::<serde_json::Value>(&request).unwrap()
    });
    let response = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("captured-workflow".into()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: temp.path().join("project").to_string_lossy().into_owned(),
        ..Default::default()
    });
    assert_eq!(server.join().unwrap()["model"], "captured-model");
    assert_eq!(response.body["status"], "started", "{response:?}");
    let bundle = RunStore::for_settings(&settings)
        .read_run_bundle("captured-workflow")
        .unwrap()
        .unwrap();
    assert_eq!(bundle.record.unwrap().status, "completed");
}

#[test]
fn retry_retains_captured_execution_profile_after_configuration_changes() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).unwrap();
    let path = settings.config_dir.join("spark.toml");
    fs::write(&path, "[models]\nprovider='codex'\nmodel='test-model'\n[execution_defaults]\nexecution_profile_id='stable'\n[execution_profiles.stable]\nmode='native'\nlabel='Captured'\ncapabilities=['filesystem']\n[execution_profiles.stable.metadata]\nmarker='original'\n").unwrap();
    let service = AttractorApiService::new(settings.clone());
    let response = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("captured-execution".into()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: temp.path().join("project").to_string_lossy().into_owned(),
        ..Default::default()
    });
    assert_eq!(response.body["status"], "started");
    let store = RunStore::for_settings(&settings);
    store
        .update_run_record("captured-execution", |record| {
            record.status = "failed".into()
        })
        .unwrap();
    fs::write(&path, "invalid = [").unwrap();
    let response = service.retry_pipeline_route("captured-execution");
    assert_eq!(response.status_code, 200, "{response:?}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let bundle = store
            .read_run_bundle("captured-execution")
            .unwrap()
            .unwrap();
        let record = bundle.record.unwrap();
        if record.status == "completed" {
            assert_eq!(
                bundle.checkpoint.unwrap().context["internal.execution_profile_snapshot"]
                    ["profile"]["metadata"]["marker"],
                "original"
            );
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Retry did not complete: {record:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// `a` authors a model and effort, `b` and `c` share session `s`, and `r`
/// takes its model from a role.
fn node_override_flow() -> serde_json::Value {
    let task = |next: &str| {
        json!({
            "kind": "agent_task",
            "config": {"kind": "agent_task", "prompt": "Do the step."},
            "contracts": {"response": "decision_envelope"},
            "routes": {"done": {"to": next, "description": "The step is complete."}}
        })
    };
    let mut flow = json!({
        "schema_version": "2",
        "id": "node_overrides",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {"next": {"to": "a", "description": "Enter the first workflow step."}}
            },
            "a": task("b"),
            "b": task("c"),
            "c": task("r"),
            "r": task("done"),
            "done": {
                "kind": "exit",
                "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}
            }
        }
    });
    flow["nodes"]["a"]["execution"] = json!({"llm_model": "M0", "reasoning_effort": "low"});
    flow["nodes"]["b"]["runtime"] = json!({"session": "s"});
    flow["nodes"]["c"]["runtime"] = json!({"session": "s"});
    flow["nodes"]["r"]["role"] = json!("pinned");
    flow
}

#[test]
fn node_overrides_resolve_their_nodes_and_reject_invalid_targets_and_split_sessions() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"M0\"\n[llm_profiles.gw]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"M2\"]\ndefault_model = \"M2\"\n",
    )
    .expect("profiles");
    let roles = settings.bundled_dir().join("roles");
    fs::create_dir_all(&roles).expect("roles");
    fs::write(
        roles.join("pinned.md"),
        "---\ntype: Role\nexecution:\n  llm_model: role-model\n---\n\nYou do the step.\n",
    )
    .expect("role");
    let project_path = temp.path().join("Project Overrides");
    let service = AttractorApiService::new(settings.clone());
    let store = RunStore::for_settings(&settings);
    let flow_name = crate::install_flow(&settings, node_override_flow());
    let mut explicit = node_override_flow();
    explicit["id"] = json!("node_overrides_explicit");
    explicit["nodes"]["b"]["execution"] = json!({"llm_model": "M0"});
    explicit["nodes"]["c"]["execution"] = json!({"llm_model": "M0"});
    let explicit_name = crate::install_flow(&settings, explicit);
    let launch = |flow_name: &str, run_id: &str, model: Option<&str>, overrides| {
        service.start_pipeline(PipelineStartRequest {
            wait: Some(true),
            run_id: Some(run_id.to_string()),
            flow_name: Some(flow_name.to_string()),
            working_directory: project_path.to_string_lossy().to_string(),
            model: model.map(str::to_string),
            node_overrides: serde_json::from_value(overrides).expect("node overrides"),
            ..PipelineStartRequest::default()
        })
    };
    let snapshot = |run_id: &str| {
        let paths = store.find_run_root(run_id).unwrap().expect("run exists");
        let flow = store.read_graph_source(&paths).unwrap().expect("snapshot");
        let record = store.read_run_record(&paths).unwrap().expect("record");
        (flow, record)
    };

    let plain = launch(&flow_name, "run-plain", Some("M2"), json!(null));
    assert_eq!(plain.body["status"], "started", "{}", plain.body);
    let patched = launch(
        &flow_name,
        "run-patched",
        Some("M2"),
        json!({"a": {"llm_model": "M1"}, "r": {"llm_model": "M3"}}),
    );
    assert_eq!(patched.body["status"], "started", "{}", patched.body);
    let (plain_flow, plain) = snapshot("run-plain");
    let (flow, record) = snapshot("run-patched");
    let (plain, patched) = (plain.agent_settings, record.agent_settings.clone());
    // The override beats the node's own value and its role's; nothing else moves.
    assert_eq!(patched["a"].model.as_deref(), Some("M1"));
    assert_eq!(patched["a"].reasoning_effort.as_deref(), Some("low"));
    assert_eq!(plain["r"].model.as_deref(), Some("role-model"));
    assert_eq!(patched["r"].model.as_deref(), Some("M3"));
    for node in ["b", "c"] {
        assert_eq!(patched[node], plain[node], "{node}");
    }
    // The run keeps the authored flow and stores the overrides as their own layer.
    assert_eq!(flow, plain_flow);
    assert_eq!(record.node_overrides["a"].llm_model.as_deref(), Some("M1"));

    // A snapshot continuation keeps the override.
    let continued = service.continue_pipeline_route(
        "run-patched",
        attractor_api::ContinuePipelineRequest {
            start_node: "a".to_string(),
            flow_source_mode: "snapshot".to_string(),
            ..Default::default()
        },
    );
    assert_eq!(continued.body["status"], "started", "{}", continued.body);
    let continued = continued.body["run_id"]
        .as_str()
        .expect("run id")
        .to_string();
    wait_for_terminal_status(&settings, &continued);
    assert_eq!(
        snapshot(&continued).1.agent_settings["a"].model.as_deref(),
        Some("M1")
    );

    for (run_id, flow_name, model, overrides, error) in [
        (
            "run-unknown",
            &flow_name,
            Some("M2"),
            json!({"missing": {"llm_model": "M1"}}),
            "node_overrides names unknown node 'missing'".to_string(),
        ),
        (
            "run-start-target",
            &flow_name,
            Some("M2"),
            json!({"start": {"llm_model": "M1"}}),
            "node_overrides target 'start' is start; only agent_task nodes can be overridden"
                .to_string(),
        ),
        (
            "run-blank",
            &flow_name,
            Some("M2"),
            json!({"a": {"llm_model": "  "}}),
            "node_overrides.a.llm_model must not be blank".to_string(),
        ),
        (
            "run-split-launch-model",
            &flow_name,
            Some("M2"),
            json!({"b": {"llm_model": "M1"}}),
            "session 's' members must use the same provider, profile and model: b=codex/-/M1, c=codex/-/M2; set the same values on every member through node_overrides".to_string(),
        ),
        (
            "run-split-default-model",
            &flow_name,
            None,
            json!({"b": {"llm_model": "M1"}}),
            "session 's' members must use the same provider, profile and model: b=codex/-/M1, c=codex/-/M0; set the same values on every member through node_overrides".to_string(),
        ),
        (
            "run-split-profile",
            &flow_name,
            Some("M2"),
            json!({"b": {"llm_profile": "gw"}}),
            "session 's' members must use the same provider, profile and model: b=openai_compatible/gw/default, c=codex/-/M2; set the same values on every member through node_overrides".to_string(),
        ),
        (
            "run-split-explicit",
            &explicit_name,
            Some("M2"),
            json!({"b": {"llm_model": "M1"}}),
            "session 's' members must use the same provider, profile and model: b=codex/-/M1, c=codex/-/M0; set the same values on every member through node_overrides".to_string(),
        ),
    ] {
        let response = launch(flow_name, run_id, model, overrides);
        assert_eq!(
            response.body,
            json!({"status": "validation_error", "error": error}),
            "{run_id}"
        );
        assert!(store.find_run_root(run_id).unwrap().is_none(), "{run_id}");
    }

    for (run_id, overrides) in [
        (
            "run-session-together",
            json!({"b": {"llm_model": "M1"}, "c": {"llm_model": "M1"}}),
        ),
        (
            "run-session-effort",
            json!({"b": {"reasoning_effort": "high"}}),
        ),
    ] {
        let response = launch(&flow_name, run_id, Some("M2"), overrides);
        assert_eq!(
            response.body["status"], "started",
            "{run_id}: {}",
            response.body
        );
    }
}

#[test]
fn mounted_start_route_rejects_unknown_node_override_properties() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let body = json!({
        "run_id": "run-mounted-override",
        "flow_name": crate::install_flow(&settings, simple_flow()),
        "working_directory": temp.path().join("Project Route"),
        "node_overrides": {"task": {"model": "x"}}
    })
    .to_string();

    let response =
        handle_attractor_request("POST", "/attractor/pipelines", &body, settings.clone());

    assert_eq!(response.status_code, 400);
    let detail = response.body["detail"].as_str().expect("detail");
    assert!(
        detail.starts_with("Invalid pipeline start request JSON") && detail.contains("model"),
        "{detail}"
    );
    assert!(RunStore::for_settings(&settings)
        .find_run_root("run-mounted-override")
        .unwrap()
        .is_none());
}

const FAKE_ACP: &str = env!("CARGO_BIN_EXE_attractor-api-fake-acp");

/// Files under `root`, other than `except`, whose bytes contain `needle`.
fn files_containing(root: &Path, needle: &str, except: &[&str]) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_containing(&path, needle, except));
        } else if !except.iter().any(|name| path.ends_with(name))
            && fs::read(&path)
                .unwrap()
                .windows(needle.len())
                .any(|window| window == needle.as_bytes())
        {
            found.push(path);
        }
    }
    found
}

/// A service whose agent nodes run for real, with `acp:fake` registered as
/// the fake ACP agent running `script` and logging to `acp.log` under
/// `root`; `more` follows its env table in spark.toml.
fn fake_acp_service(
    settings: &SparkSettings,
    root: &Path,
    mut script: serde_json::Value,
    more: &str,
) -> AttractorApiService {
    fs::create_dir_all(&settings.config_dir).unwrap();
    script["log"] = json!(root.join("acp.log"));
    // JSON string literals are TOML basic strings.
    let text = |value: &str| json!(value).to_string();
    fs::write(
        settings.config_dir.join("spark.toml"),
        format!(
            "[agents.acp_harnesses.fake]\nname = 'Fake ACP'\nexecutable = {}\n\
             [agents.acp_harnesses.fake.env]\nSPARK_FAKE_ACP = {}\n{more}",
            text(FAKE_ACP),
            text(&script.to_string()),
        ),
    )
    .unwrap();
    AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        std::sync::Arc::new(|| {
            attractor_runtime::RuntimeHandlerRunner::new()
                .with_rust_llm_client(unified_llm_adapter::Client::new())
        }),
    )
}

/// The fake's log under `root`: its launches, then what it received.
fn acp_log(root: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(root.join("acp.log"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn acp_registration_secrets_reach_flow_nodes_but_not_run_history() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let service = fake_acp_service(
        &settings,
        temp.path(),
        json!({"log_env": ["AGENT_TOKEN"], "system_prompt": true,
            "answers": [r#"{"decision": "done"}"#]}),
        "AGENT_TOKEN = 'flow-secret-sentinel'\n\
         [agents.acp_harnesses.fake.system_instructions.env]\n\
         FAKE_CHANNEL = { json = { api_key = 'flow-channel-secret-sentinel', system = '{{instructions}}' } }\n\
         [agents.acp_harnesses.other]\nname = 'Other'\nexecutable = 'other-agent'\n\
         env = { OTHER_TOKEN = 'other-secret-sentinel' }\n\
         system_instructions = { env = { OTHER_PROMPT = { text = 'other-channel-secret-sentinel {{instructions}}' } } }\n",
    );

    let response = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-acp-secrets".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: temp.path().join("project").to_string_lossy().to_string(),
        llm_provider: Some("acp:fake".to_string()),
        ..PipelineStartRequest::default()
    });
    assert_eq!(response.status_code, 200, "{}", response.body);
    let bundle = RunStore::for_settings(&settings)
        .read_run_bundle("run-acp-secrets")
        .unwrap()
        .unwrap();
    let record = bundle.record.unwrap();
    assert_eq!(record.status, "completed", "{record:?}");
    assert_eq!(
        acp_log(temp.path())[0]["env"]["AGENT_TOKEN"],
        "flow-secret-sentinel"
    );
    // The checkpoint keeps the registrations, but not their values.
    let captured = &bundle.checkpoint.unwrap().context["internal.execution_configuration_snapshot"]
        ["agents"]["acp_harnesses"];
    assert!(
        captured["fake"]["env"]["AGENT_TOKEN"].is_string()
            && captured["fake"]["system_instructions"]["env"]["FAKE_CHANNEL"].is_object()
            && captured["other"]["system_instructions"]["env"]["OTHER_PROMPT"].is_object(),
        "{captured}"
    );
    assert!(!response.body.to_string().contains("secret-sentinel"));
    assert_eq!(
        files_containing(temp.path(), "secret-sentinel", &["spark.toml", "acp.log"]),
        Vec::<std::path::PathBuf>::new()
    );
}

/// An ACP harness's opaque effort ID reaches it exactly, whether the launch
/// request, the flow's defaults or the workspace defaults choose it.
#[test]
fn acp_effort_ids_reach_flow_nodes_exactly() {
    let cases = [
        (Some("acp:fake"), Some("High"), json!({}), ""),
        (
            None,
            None,
            json!({"llm_provider": "acp:fake", "reasoning_effort": "High"}),
            "",
        ),
        (
            None,
            None,
            json!({}),
            "[models]\nprovider = 'acp:fake'\nreasoning_effort = 'High'\n",
        ),
    ];
    for (provider, requested, defaults, more) in cases {
        let temp = tempfile::tempdir().expect("tempdir");
        let settings = settings(temp.path());
        let service = fake_acp_service(
            &settings,
            temp.path(),
            json!({"answers": [r#"{"decision": "done"}"#], "config_options": [{
                "id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
                "currentValue": "Low",
                "options": [{"value": "Low", "name": "Low"}, {"value": "High", "name": "High"}],
            }]}),
            more,
        );
        let mut flow = simple_flow();
        flow["defaults"] = defaults;
        let response = service.start_pipeline(PipelineStartRequest {
            wait: Some(true),
            run_id: Some("run-acp-effort".to_string()),
            flow_name: Some(crate::install_flow(&settings, flow)),
            working_directory: temp.path().join("project").to_string_lossy().to_string(),
            llm_provider: provider.map(str::to_string),
            reasoning_effort: requested.map(str::to_string),
            ..PipelineStartRequest::default()
        });
        assert_eq!(response.status_code, 200, "{}", response.body);
        let record = RunStore::for_settings(&settings)
            .read_run_bundle("run-acp-effort")
            .unwrap()
            .unwrap()
            .record
            .unwrap();
        assert_eq!(record.status, "completed", "{more}: {record:?}");
        assert_eq!(record.reasoning_effort.as_deref(), Some("High"));
        let set = acp_log(temp.path())
            .into_iter()
            .find(|entry| entry["received"]["method"] == "session/set_config_option")
            .expect("the effort is selected");
        assert_eq!(
            (
                set["received"]["params"]["configId"].clone(),
                set["received"]["params"]["value"].clone()
            ),
            (json!("effort"), json!("High"))
        );
    }
}

#[test]
fn start_pipeline_validates_required_flow_inputs_and_respects_defaults() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let service = AttractorApiService::new(settings.clone());

    let mut flow = simple_flow();
    flow["inputs"] = json!([
        {
            "key": "context.request.objective",
            "label": "Objective",
            "type": "string",
            "description": "What change to implement.",
            "required": true
        },
        {
            "key": "context.request.target_score",
            "label": "Target Score",
            "type": "number",
            "description": "Minimum passing score.",
            "required": true
        },
        {
            "key": "context.request.mode",
            "label": "Mode",
            "type": "string",
            "description": "Execution mode with default.",
            "required": true,
            "default": "standard"
        },
        {
            "key": "context.request.notes",
            "label": "Notes",
            "type": "string",
            "description": "Optional notes.",
            "required": false
        }
    ]);
    let flow_name = crate::install_flow(&settings, flow);

    // Missing all required inputs without defaults -> validation_error naming key, type, description, and hint.
    let missing = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-missing-inputs".to_string()),
        flow_name: Some(flow_name.clone()),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    assert_eq!(missing.body["status"], json!("validation_error"));
    let error = missing.body["error"].as_str().expect("error string");
    assert!(error.contains("context.request.objective"), "{error}");
    assert!(error.contains("string"), "{error}");
    assert!(error.contains("What change to implement."), "{error}");
    assert!(error.contains("context.request.target_score"), "{error}");
    assert!(error.contains("number"), "{error}");
    assert!(error.contains("Minimum passing score."), "{error}");
    assert!(!error.contains("context.request.mode"), "{error}");
    assert!(!error.contains("context.request.notes"), "{error}");
    assert!(error.contains("--input <key>=<value>"), "{error}");
    assert!(error.contains("--context"), "{error}");
    assert!(
        RunStore::for_settings(&settings)
            .read_run_bundle("run-missing-inputs")
            .unwrap()
            .is_none(),
        "rejected launch must not create a run record"
    );

    // Blank string and null values are rejected as missing.
    let blank_and_null = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-blank-inputs".to_string()),
        flow_name: Some(flow_name.clone()),
        working_directory: project_path.to_string_lossy().to_string(),
        launch_context: Some(
            [
                ("context.request.objective".to_string(), json!("   ")),
                ("context.request.target_score".to_string(), json!(null)),
            ]
            .into_iter()
            .collect(),
        ),
        ..PipelineStartRequest::default()
    });
    assert_eq!(blank_and_null.body["status"], json!("validation_error"));
    let error = blank_and_null.body["error"].as_str().expect("error string");
    assert!(error.contains("context.request.objective"), "{error}");
    assert!(error.contains("context.request.target_score"), "{error}");

    // Supplying all required inputs without defaults (including 0) succeeds,
    // without needing to pass the defaulted or optional inputs.
    let started = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-valid-inputs".to_string()),
        flow_name: Some(flow_name),
        working_directory: project_path.to_string_lossy().to_string(),
        llm_provider: Some("codex".to_string()),
        model: Some("test-model".to_string()),
        launch_context: Some(
            [
                (
                    "context.request.objective".to_string(),
                    json!("Ship the change"),
                ),
                ("context.request.target_score".to_string(), json!(0)),
            ]
            .into_iter()
            .collect(),
        ),
        ..PipelineStartRequest::default()
    });
    assert_eq!(started.status_code, 200, "{}", started.body);
    assert_eq!(started.body["status"], json!("started"), "{}", started.body);
    assert_eq!(
        started.body["pipeline_id"],
        json!("run-valid-inputs"),
        "{}",
        started.body
    );
}
