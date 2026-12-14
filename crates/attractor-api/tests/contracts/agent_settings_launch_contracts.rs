//! A launch resolves each agent node's harness, model and controls once, and
//! every backend request carries exactly what it resolved.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use attractor_api::{AttractorApiService, ContinuePipelineRequest, PipelineStartRequest};
use attractor_runtime::RunStore;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;

const FAKE_ACP: &str = env!("CARGO_BIN_EXE_attractor-api-fake-acp");

fn fake_acp_toml() -> String {
    format!(
        "[agents.acp_harnesses.fake]\nname = \"Fake ACP\"\nexecutable = {}\n\
         [agents.acp_harnesses.fake.env]\nSPARK_FAKE_ACP = \"{{}}\"\n",
        json!(FAKE_ACP)
    )
}

/// What one backend request carried: its node, provider, model, ACP session
/// controls and reasoning effort.
type Sent = (String, String, Option<String>, Value, Option<String>);

#[derive(Clone, Default)]
struct RecordingBackend {
    sent: Arc<Mutex<Vec<Sent>>>,
    failing: Arc<AtomicBool>,
}

impl spark_agent_adapter::CodergenBackend for RecordingBackend {
    fn run(
        &mut self,
        request: spark_agent_adapter::CodergenBackendRequest,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        let controls = request.metadata["spark.execution.reasoning"]["session_config"].clone();
        let summary = request.node_id == "result_summary";
        self.sent.lock().unwrap().push((
            request.node_id,
            request.provider,
            request.model,
            controls,
            request.reasoning_effort,
        ));
        if self.failing.load(Ordering::Relaxed) {
            return Err(spark_agent_adapter::CodergenError::Backend(
                "test failure".into(),
            ));
        }
        Ok(spark_agent_adapter::CodergenBackendOutput::text(
            if summary {
                "## Result"
            } else {
                r#"{"decision": "done"}"#
            },
        ))
    }
}

impl RecordingBackend {
    /// Each node's (provider, model), dropping what earlier launches sent.
    fn take(&self) -> Vec<(String, String, Option<String>)> {
        self.take_all()
            .into_iter()
            .map(|(node, provider, model, ..)| (node, provider, model))
            .collect()
    }

    fn take_all(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().drain(..).collect()
    }
}

struct Harness {
    settings: SparkSettings,
    service: AttractorApiService,
    backend: RecordingBackend,
    project: String,
}

fn harness(root: &Path, spark_toml: &str) -> Harness {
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
    fs::create_dir_all(&settings.config_dir).unwrap();
    fs::write(settings.config_dir.join("spark.toml"), spark_toml).unwrap();
    let profiles = settings.bundled_dir().join("model-profiles");
    fs::create_dir_all(&profiles).unwrap();
    for (name, execution) in [
        ("claude", "provider: claude-code\nmodel: claude-profile\n"),
        ("model-only", "model: profile-model\n"),
    ] {
        fs::write(
            profiles.join(format!("{name}.md")),
            format!("---\ntype: ModelProfile\n{execution}---\n"),
        )
        .unwrap();
    }
    let backend = RecordingBackend::default();
    let factory = backend.clone();
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        Arc::new(move || {
            let backend = factory.clone();
            attractor_runtime::RuntimeHandlerRunner::new()
                .with_codergen_backend_factory(move || Box::new(backend.clone()))
        }),
    );
    Harness {
        settings,
        service,
        backend,
        project: root.join("project").to_string_lossy().into_owned(),
    }
}

/// A flow running `nodes` (id, node fields) in order.
fn flow(id: &str, defaults: Value, nodes: &[(&str, Value)]) -> Value {
    let mut all = serde_json::Map::new();
    let first = nodes.first().map_or("done", |(id, _)| *id);
    all.insert(
        "start".into(),
        json!({"kind": "start", "config": {"kind": "start"},
            "routes": {"next": {"to": first, "description": "Enter the first workflow step."}}}),
    );
    for (index, (node, fields)) in nodes.iter().enumerate() {
        let next = nodes.get(index + 1).map_or("done", |(id, _)| *id);
        let mut task = json!({
            "kind": "agent_task",
            "config": {"kind": "agent_task", "prompt": "Do the step."},
            "contracts": {"response": "decision_envelope"},
            "routes": {"done": {"to": next, "description": "The step is complete."}}
        });
        for (key, value) in fields.as_object().unwrap() {
            task[key] = value.clone();
        }
        all.insert(node.to_string(), task);
    }
    all.insert(
        "done".into(),
        json!({"kind": "exit", "config": {"kind": "exit",
            "result": {"name": "completed", "outcome": "success"},
            "result_summary": false}}),
    );
    json!({"schema_version": "2", "id": id, "defaults": defaults, "nodes": all})
}

impl Harness {
    fn start(&self, run_id: &str, flow: Value, request: PipelineStartRequest) -> Value {
        let response = self.service.start_pipeline(PipelineStartRequest {
            wait: Some(true),
            run_id: Some(run_id.to_string()),
            flow_name: Some(crate::install_flow(&self.settings, flow)),
            working_directory: self.project.clone(),
            ..request
        });
        response.body
    }

    fn status(&self, run_id: &str) -> String {
        RunStore::for_settings(&self.settings)
            .read_run_bundle(run_id)
            .unwrap()
            .and_then(|bundle| bundle.record)
            .map(|record| record.status)
            .unwrap_or_default()
    }
}

fn sent(node: &str, provider: &str, model: Option<&str>) -> (String, String, Option<String>) {
    (node.into(), provider.into(), model.map(Into::into))
}

/// Each node's harness is the highest selection, and the layer that selects
/// it owns its model and controls wholesale: layers below it contribute
/// nothing, even when they name the same harness, and harness-less layers
/// above it tweak it.
#[test]
fn nodes_run_with_the_settings_of_the_layer_that_selects_their_harness() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        &format!(
            "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n{}",
            fake_acp_toml()
        ),
    );
    let nodes = [
        // Switching away from the launch's harness drops its model.
        (
            "switch",
            json!({"execution": {"llm_provider": "codex", "llm_model": "node-model"}}),
        ),
        // A profile's model stays with the profile's harness.
        (
            "profile_switched",
            json!({"model_profile": "claude", "execution": {"llm_provider": "codex", "llm_model": "node-model"}}),
        ),
        // A blank provider selects nothing: the profile's harness and model hold.
        (
            "profile_blank",
            json!({"model_profile": "claude", "execution": {"llm_provider": "  "}}),
        ),
        // Overridden below: a harness-less override tweaks the node's model.
        (
            "over_model",
            json!({"execution": {"llm_provider": "codex", "llm_model": "node-model"}}),
        ),
        // An alias names its harness.
        (
            "alias",
            json!({"execution": {"llm_provider": "claude_code", "llm_model": "node-model"}}),
        ),
        // An ACP node's own controls.
        (
            "acp",
            json!({"execution": {"llm_provider": "acp:fake", "session_config": {"mode": "plan"}}}),
        ),
        // Overridden below with the same ACP harness: the override owns the
        // selection, so the node's controls do not reach it.
        (
            "acp_over",
            json!({"execution": {"llm_provider": "acp:fake", "session_config": {"mode": "plan"}}}),
        ),
        // A model alone tweaks the launch's harness.
        (
            "model_only",
            json!({"execution": {"llm_model": "node-model"}}),
        ),
        // So does a model-only profile.
        ("profile_model", json!({"model_profile": "model-only"})),
    ];
    let body = h.start(
        "run-harness",
        flow("harness_layers", json!({}), &nodes),
        PipelineStartRequest {
            llm_provider: Some("claude-code".into()),
            model: Some("launch-model".into()),
            node_overrides: serde_json::from_value(json!({
                "over_model": {"llm_model": "override-model"},
                "acp_over": {"llm_provider": "acp:fake"},
            }))
            .unwrap(),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(h.status("run-harness"), "completed");
    let controls = h
        .backend
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|(node, ..)| node.starts_with("acp"))
        .map(|(node, _, _, controls, ..)| (node.clone(), controls.clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        controls,
        vec![
            ("acp".to_string(), json!({"mode": "plan"})),
            ("acp_over".to_string(), Value::Null),
        ]
    );
    let acp_default = Some(spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL);
    assert_eq!(
        h.backend.take(),
        vec![
            sent("switch", "codex", Some("node-model")),
            sent("profile_switched", "codex", Some("node-model")),
            sent("profile_blank", "claude-code", Some("claude-profile")),
            sent("over_model", "codex", Some("override-model")),
            sent("alias", "claude-code", Some("node-model")),
            sent("acp", "acp:fake", acp_default),
            sent("acp_over", "acp:fake", acp_default),
            sent("model_only", "claude-code", Some("node-model")),
            sent("profile_model", "claude-code", Some("profile-model")),
        ]
    );

    // A node naming the launch's harness owns it, so it takes neither the
    // launch's model nor the workspace's, and is refused with none.
    let body = h.start(
        "run-same-harness",
        flow(
            "same_harness",
            json!({}),
            &[(
                "task",
                json!({"execution": {"llm_provider": "claude_code"}}),
            )],
        ),
        PipelineStartRequest {
            llm_provider: Some("claude-code".into()),
            model: Some("launch-model".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "validation_error", "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("No model resolved for node 'task' (claude-code)"),
        "{body}"
    );
    assert!(h.backend.take().is_empty());

    // A continuation is a new launch whose request is a layer over the
    // source's: harness-less nodes follow the request's harness.
    let continued = h.service.continue_pipeline_route(
        "run-harness",
        ContinuePipelineRequest {
            start_node: "model_only".into(),
            flow_source_mode: "snapshot".into(),
            llm_provider: Some("codex".into()),
            model: Some("continued-model".into()),
            ..Default::default()
        },
    );
    assert_eq!(continued.body["status"], "started", "{}", continued.body);
    wait_completed(&h, continued.body["run_id"].as_str().unwrap());
    assert_eq!(
        h.backend.take(),
        vec![
            sent("model_only", "codex", Some("node-model")),
            sent("profile_model", "codex", Some("profile-model")),
        ]
    );
}

/// The flow's defaults are a layer between the launch request and the
/// workspace's settings, owning the harness they select.
#[test]
fn flow_defaults_are_a_layer_below_the_launch_request() {
    // A model-only launch tweaks the flow's harness.
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    let body = h.start(
        "run-default-provider",
        flow(
            "default_provider",
            json!({"llm_provider": "claude-code", "llm_model": "flow-model"}),
            &[("task", json!({}))],
        ),
        PipelineStartRequest {
            model: Some("launch-model".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(body["model"], "launch-model");
    assert_eq!(
        h.backend.take(),
        vec![sent("task", "claude-code", Some("launch-model"))]
    );

    // A flow naming the workspace's harness owns it, taking none of the
    // workspace's model, and is refused with none.
    let body = h.start(
        "run-default-same-harness",
        flow(
            "default_same_harness",
            json!({"llm_provider": "codex"}),
            &[("task", json!({}))],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(body["status"], "validation_error", "{body}");
    assert!(h.backend.take().is_empty());

    // A model-only flow default over a workspace provider is that provider's,
    // so a Codex launch does not inherit it and refuses with no model.
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"claude-code\"\nmodel = \"claude-workspace\"\n",
    );
    let body = h.start(
        "run-default-model",
        flow(
            "default_model",
            json!({"llm_model": "flow-model"}),
            &[("task", json!({}))],
        ),
        PipelineStartRequest {
            llm_provider: Some("codex".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "validation_error", "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(
        error.contains("task") && error.contains("codex"),
        "expected task and codex in error: {error}"
    );
    assert!(h.backend.take().is_empty());
}

#[test]
fn model_profile_defaults_survive_snapshot_continuation_and_yield_to_explicit_overrides() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace\"\n",
    );
    let profiles = h.settings.user_definitions_dir().join("model-profiles");
    fs::create_dir_all(&profiles).unwrap();
    let write_profile = |model| {
        fs::write(profiles.join("review.md"),
        format!("---\ntype: ModelProfile\nprovider: claude-code\nmodel: {model}\nreasoning_effort: high\n---\n")).unwrap()
    };
    write_profile("original");
    fs::write(
        profiles.join("authoring.md"),
        "---\ntype: ModelProfile\ntitle: Authoring\n---\n",
    )
    .unwrap();
    let source = flow(
        "profile_check",
        json!({}),
        &[
            ("plain", json!({"model_profile":"authoring"})),
            (
                "review",
                json!({"model_profile":"review","runtime":{"isolated":true}}),
            ),
            (
                "inline",
                json!({"model_profile":"review","execution":{"llm_model":"inline"}}),
            ),
            (
                "override",
                json!({"model_profile":"review","execution":{"llm_model":"inline"}}),
            ),
        ],
    );
    let start = |id| {
        h.start(
            id,
            source.clone(),
            PipelineStartRequest {
                model: Some("launch".into()),
                node_overrides: serde_json::from_value(
                    json!({"override":{"llm_provider":"codex","llm_model":"override"}}),
                )
                .unwrap(),
                ..Default::default()
            },
        )
    };
    let body = start("profile-source");
    assert_eq!(body["status"], "started", "{body}");
    let expected = vec![
        sent("plain", "codex", Some("launch")),
        sent("review", "claude-code", Some("original")),
        sent("inline", "claude-code", Some("inline")),
        sent("override", "codex", Some("override")),
    ];
    assert_eq!(h.backend.take(), expected);
    write_profile("changed");
    let continued = h.service.continue_pipeline_route(
        "profile-source",
        ContinuePipelineRequest {
            start_node: "plain".into(),
            flow_source_mode: "snapshot".into(),
            ..Default::default()
        },
    );
    assert_eq!(continued.body["status"], "started", "{}", continued.body);
    wait_completed(&h, continued.body["run_id"].as_str().unwrap());
    assert_eq!(h.backend.take(), expected);
    assert_eq!(start("profile-new")["status"], "started");
    assert_eq!(
        h.backend.take()[1],
        sent("review", "claude-code", Some("changed"))
    );
}

#[test]
fn retry_keeps_the_failed_runs_profile_even_if_the_file_is_gone() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace\"\n",
    );
    let profiles = h.settings.user_definitions_dir().join("model-profiles");
    fs::create_dir_all(&profiles).unwrap();
    let profile = profiles.join("review.md");
    fs::write(&profile, "---\ntype: ModelProfile\nmodel: pinned\n---\n").unwrap();
    h.backend.failing.store(true, Ordering::Relaxed);
    let source = flow(
        "retry_profile",
        json!({"max_retries":0}),
        &[("check", json!({"model_profile":"review"}))],
    );
    let body = h.start("retry-profile", source, PipelineStartRequest::default());
    assert_eq!(h.status("retry-profile"), "failed", "{body}");
    let failed = h.backend.take();
    let expected = sent("check", "codex", Some("pinned"));
    assert!(!failed.is_empty() && failed.iter().all(|request| request == &expected));
    fs::remove_file(profile).unwrap();
    h.backend.failing.store(false, Ordering::Relaxed);
    let retry = h.service.retry_pipeline_route("retry-profile");
    assert_eq!(retry.body["status"], "started", "{}", retry.body);
    wait_completed(&h, "retry-profile");
    assert_eq!(h.backend.take(), vec![expected]);
}

/// Shared-session validation compares the settings the nodes execute with.
#[test]
fn session_members_must_resolve_the_settings_they_run_with() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    let nodes = [
        (
            "b",
            json!({"runtime": {"session": "s"},
                "execution": {"llm_provider": "codex", "llm_model": "shared-model"}}),
        ),
        (
            "c",
            json!({"runtime": {"session": "s"},
                "execution": {"llm_provider": "codex", "llm_model": "c-model"}}),
        ),
    ];
    let launch = |run_id: &str, overrides: Value| {
        h.start(
            run_id,
            flow("sessions", json!({}), &nodes),
            PipelineStartRequest {
                llm_provider: Some("claude-code".into()),
                model: Some("shared-model".into()),
                node_overrides: serde_json::from_value(overrides).unwrap(),
                ..Default::default()
            },
        )
    };
    assert_eq!(
        launch("run-split", json!(null)),
        json!({"status": "validation_error", "error": "session 's' members must use the same provider and model: b=codex/shared-model, c=codex/c-model; set the same values on every member through node_overrides"})
    );
    let body = launch("run-together", json!({"c": {"llm_model": "shared-model"}}));
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(h.status("run-together"), "completed");
    assert_eq!(
        h.backend.take(),
        vec![
            sent("b", "codex", Some("shared-model")),
            sent("c", "codex", Some("shared-model")),
        ]
    );

    // Aliases of one harness are one session's harness.
    let body = h.start(
        "run-aliases",
        flow(
            "session_aliases",
            json!({}),
            &[
                (
                    "b",
                    json!({"runtime": {"session": "s"},
                        "execution": {"llm_provider": "claude_code", "llm_model": "shared-model"}}),
                ),
                (
                    "c",
                    json!({"runtime": {"session": "s"},
                        "execution": {"llm_provider": "claude-code", "llm_model": "shared-model"}}),
                ),
            ],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(h.status("run-aliases"), "completed");
    assert_eq!(
        h.backend.take(),
        vec![
            sent("b", "claude-code", Some("shared-model")),
            sent("c", "claude-code", Some("shared-model")),
        ]
    );
}

/// Provider aliases dispatch routes alike are one harness at launch.
#[test]
fn selectors_name_the_harness_dispatch_runs() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    let task = |execution: Value| {
        flow(
            "selectors",
            json!({}),
            &[("task", json!({"execution": execution}))],
        )
    };

    // `claude_code` is `claude-code`, and direct-API providers are rejected.
    let body = h.start(
        "run-claude-alias",
        task(json!({"llm_provider": "claude_code", "llm_model": "claude-model"})),
        PipelineStartRequest::default(),
    );
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(
        h.backend.take(),
        vec![sent("task", "claude-code", Some("claude-model"))]
    );
    let rejected = h.start(
        "run-google",
        task(json!({"llm_provider": "google", "llm_model": "gemini-model"})),
        PipelineStartRequest::default(),
    );
    assert_eq!(rejected["status"], "validation_error", "{rejected}");
}

/// A child flow and a continuation into another installed flow launch with
/// their own flow's defaults; the source's defaults are not a launch request.
#[test]
fn child_and_continued_flows_resolve_their_own_defaults() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    let source_defaults = json!({"llm_provider": "claude-code", "llm_model": "source-model"});
    let target_defaults = json!({"llm_model": "target-model"});
    crate::install_flow(
        &h.settings,
        flow(
            "defaults_child",
            target_defaults.clone(),
            &[("child_task", json!({}))],
        ),
    );
    let mut parent = flow(
        "defaults_parent",
        source_defaults.clone(),
        &[("task", json!({}))],
    );
    parent["nodes"]["task"]["routes"]["done"]["to"] = json!("child");
    parent["nodes"]["child"] = json!({
        "kind": "subflow",
        "config": {"kind": "subflow", "flow_ref": "defaults-child", "results": {"completed": "done"}},
        "routes": {"done": {"to": "done", "description": "The step is complete."}}
    });
    let body = h.start("run-parent", parent, PipelineStartRequest::default());
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(h.status("run-parent"), "completed");
    assert_eq!(
        h.backend.take(),
        vec![
            sent("task", "claude-code", Some("source-model")),
            sent("child_task", "codex", Some("target-model")),
        ]
    );

    let body = h.start(
        "run-source",
        flow("defaults_source", source_defaults, &[("task", json!({}))]),
        PipelineStartRequest::default(),
    );
    assert_eq!(body["status"], "started", "{body}");
    h.backend.take();
    let target = crate::install_flow(
        &h.settings,
        flow("defaults_target", target_defaults, &[("task", json!({}))]),
    );
    let continued = h.service.continue_pipeline_route(
        "run-source",
        ContinuePipelineRequest {
            start_node: "task".into(),
            flow_source_mode: "flow_name".into(),
            flow_name: Some(target),
            ..Default::default()
        },
    );
    assert_eq!(continued.body["status"], "started", "{}", continued.body);
    wait_completed(&h, continued.body["run_id"].as_str().unwrap());
    assert_eq!(
        h.backend.take(),
        vec![sent("task", "codex", Some("target-model"))]
    );
}

fn wait_completed(h: &Harness, run_id: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while h.status(run_id) != "completed" {
        assert!(std::time::Instant::now() < deadline, "{}", h.status(run_id));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn checkpoint_context(h: &Harness, run_id: &str) -> attractor_core::ContextMap {
    RunStore::for_settings(&h.settings)
        .read_run_bundle(run_id)
        .unwrap()
        .and_then(|bundle| bundle.checkpoint)
        .unwrap()
        .context
}

/// A continuation captures its project's settings now: cleared model defaults
/// leave none behind, a newly registered harness is in its execution
/// configuration, and it reports the model it resolved.
#[test]
fn continuation_recaptures_settings_and_reports_its_resolved_model() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    let task = flow("recapture", json!({}), &[("task", json!({}))]);
    let body = h.start("run-recapture", task, PipelineStartRequest::default());
    assert_eq!(body["status"], "started", "{body}");
    assert!(checkpoint_context(&h, "run-recapture")
        .contains_key(attractor_runtime::agent_settings::MODEL_DEFAULTS_SNAPSHOT_KEY));
    h.backend.take();

    fs::write(h.settings.config_dir.join("spark.toml"), fake_acp_toml()).unwrap();
    let continued = h.service.continue_pipeline_route(
        "run-recapture",
        ContinuePipelineRequest {
            start_node: "task".into(),
            flow_source_mode: "snapshot".into(),
            llm_provider: Some("codex".into()),
            model: Some("local-b".into()),
            ..Default::default()
        },
    );
    assert_eq!(continued.body["status"], "started", "{}", continued.body);
    assert_eq!(continued.body["model"], "local-b", "{}", continued.body);
    let run_id = continued.body["run_id"].as_str().unwrap();
    wait_completed(&h, run_id);
    let context = checkpoint_context(&h, run_id);
    assert!(!context.contains_key(attractor_runtime::agent_settings::MODEL_DEFAULTS_SNAPSHOT_KEY));
    assert!(
        context["internal.execution_configuration_snapshot"]["agents"]["acp_harnesses"]
            .get("fake")
            .is_some(),
        "{}",
        context["internal.execution_configuration_snapshot"]
    );
}

/// Stored defaults bind only launches that inherit them: an unreachable ACP
/// default refuses an inheriting launch and never an explicit one.
#[test]
fn unreachable_acp_default_does_not_block_an_explicit_launch() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"acp:offline\"\n[agents.acp_harnesses.offline]\nname = \"Offline\"\nexecutable = \"/nonexistent/acp-agent\"\n",
    );
    let task = || flow("offline_default", json!({}), &[("task", json!({}))]);
    let inherited = h.start(
        "run-offline-inherits",
        task(),
        PipelineStartRequest::default(),
    );
    assert_eq!(inherited["status"], "validation_error", "{inherited}");
    assert!(
        inherited["error"].as_str().unwrap().contains("acp:offline"),
        "{inherited}"
    );
    let explicit = h.start(
        "run-offline-explicit",
        task(),
        PipelineStartRequest {
            llm_provider: Some("codex".into()),
            model: Some("explicit-model".into()),
            ..Default::default()
        },
    );
    assert_eq!(explicit["status"], "started", "{explicit}");
    assert_eq!(
        h.backend.take(),
        vec![sent("task", "codex", Some("explicit-model"))]
    );
}

/// Stored defaults are validated when a launch takes from them: a request
/// naming no harness takes theirs, with their invalid model, and is refused,
/// while requests naming a harness, even theirs, take nothing from them.
#[test]
fn stored_defaults_are_validated_when_a_launch_inherits_from_them() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"openai\"\nmodel = \"gpt-5\"\n",
    );
    let task = || flow("invalid_default", json!({}), &[("task", json!({}))]);
    let launch = |run_id: &str, provider: Option<&str>, model: Option<&str>| {
        h.start(
            run_id,
            task(),
            PipelineStartRequest {
                llm_provider: provider.map(Into::into),
                model: model.map(Into::into),
                ..Default::default()
            },
        )
    };
    for (run_id, model) in [
        ("run-inherits-all", None),
        ("run-inherits-harness", Some("gpt-explicit")),
    ] {
        let body = launch(run_id, None, model);
        assert_eq!(body["status"], "validation_error", "{run_id}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains("codex"),
            "{run_id}: {body}"
        );
        assert_eq!(h.status(run_id), "");
    }
    for (run_id, provider, model) in [
        ("run-claude-code", "claude-code", "claude-explicit"),
        ("run-other-provider", "codex", "explicit-model"),
    ] {
        let body = launch(run_id, Some(provider), Some(model));
        assert_eq!(body["status"], "started", "{run_id}: {body}");
    }
    assert_eq!(
        h.backend.take(),
        vec![
            sent("task", "claude-code", Some("claude-explicit")),
            sent("task", "codex", Some("explicit-model")),
        ]
    );
}

/// The result summary runs with the run-wide settings resolved at launch,
/// complete, on the first run and on a continuation.
#[test]
fn result_summary_runs_with_the_launch_resolved_run_settings() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        &format!(
            "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n{}",
            fake_acp_toml()
        ),
    );
    let summarized = |id: &str, defaults: Value| {
        let mut flow = flow(id, defaults, &[("task", json!({}))]);
        flow["nodes"]["done"]["config"]["result_summary"] = json!(true);
        flow
    };
    // ACP session controls authored in the flow's defaults reach it.
    let body = h.start(
        "run-summary-acp",
        summarized(
            "summary_acp",
            json!({"llm_provider": "acp:fake", "session_config": {"mode": "plan"}}),
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(body["status"], "started", "{body}");
    let controls = h
        .backend
        .take_all()
        .into_iter()
        .map(|(node, provider, _, controls, ..)| (node, provider, controls))
        .collect::<Vec<_>>();
    assert_eq!(
        controls,
        vec![
            ("task".into(), "acp:fake".into(), json!({"mode": "plan"})),
            (
                "result_summary".into(),
                "acp:fake".into(),
                json!({"mode": "plan"})
            ),
        ]
    );

    // Run-wide provider and model keep routing to the summary on continuation.
    let body = h.start(
        "run-summary-codex",
        summarized("summary_codex", json!({})),
        PipelineStartRequest {
            llm_provider: Some("codex".into()),
            model: Some("summary-model".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "started", "{body}");
    let continued = h.service.continue_pipeline_route(
        "run-summary-codex",
        ContinuePipelineRequest {
            start_node: "task".into(),
            flow_source_mode: "snapshot".into(),
            ..Default::default()
        },
    );
    assert_eq!(continued.body["status"], "started", "{}", continued.body);
    // The summary runs after the run's status settles.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while h
        .backend
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|sent| sent.0 == "result_summary")
        .count()
        < 2
    {
        assert!(
            std::time::Instant::now() < deadline,
            "no continuation summary"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let summaries = h
        .backend
        .take_all()
        .into_iter()
        .filter(|(node, ..)| node == "result_summary")
        .map(|(_, provider, model, _, _)| (provider, model))
        .collect::<Vec<_>>();
    let routed = ("codex".to_string(), Some("summary-model".to_string()));
    assert_eq!(summaries, vec![routed.clone(), routed]);
}

/// A launch's chosen effort level is lowercased for native harnesses,
/// and an ACP harness's or an unknown effort ID is kept exactly.
#[test]
fn launch_effort_is_normalized_for_every_harness_but_acp() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    for (run_id, provider, effort, expected) in [
        ("run-effort-codex", "codex", "HIGH", "high"),
        ("run-effort-claude", "claude-code", "HIGH", "high"),
        ("run-effort-acp", "acp:fake", "HIGH", "HIGH"),
        // Effort IDs that are not a known level are opaque and kept.
        ("run-effort-opaque", "codex", "FutureEffort", "FutureEffort"),
    ] {
        let body = h.start(
            run_id,
            flow("launch_effort", json!({}), &[("task", json!({}))]),
            PipelineStartRequest {
                llm_provider: Some(provider.into()),
                model: Some("m".into()),
                reasoning_effort: Some(effort.into()),
                ..Default::default()
            },
        );
        assert_eq!(body["status"], "started", "{body}");
        assert_eq!(body["reasoning_effort"], expected, "{run_id}");
        let efforts = h
            .backend
            .take_all()
            .into_iter()
            .map(|(.., effort)| effort)
            .collect::<Vec<_>>();
        assert_eq!(efforts, vec![Some(expected.to_string())], "{run_id}");
    }
}

/// A profile customized in `$SPARK_HOME/definitions/model-profiles/` applies its execution
/// settings to root, subflow, and map child runs without any project copy, and
/// a project copy overrides it when present.
#[test]
fn user_layer_profile_model_override_applies_to_root_subflow_and_map_runs_without_project_copy() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    fs::create_dir_all(&h.project).unwrap();

    // Bundled profile sets no model; user layer overrides provider, model, and effort.
    let bundled_profiles = h.settings.bundled_dir().join("model-profiles");
    fs::create_dir_all(&bundled_profiles).unwrap();
    fs::write(
        bundled_profiles.join("author.md"),
        "---\ntype: ModelProfile\n---\n",
    )
    .unwrap();
    let user_profiles = h.settings.user_definitions_dir().join("model-profiles");
    fs::create_dir_all(&user_profiles).unwrap();
    fs::write(
        user_profiles.join("author.md"),
        "---\ntype: ModelProfile\nprovider: claude-code\nmodel: user-author-model\nreasoning_effort: high\n---\n",
    )
    .unwrap();

    // Bundled child flows (for subflow and map) and bundled parent flow using `author`.
    let write_bundled_flow = |name: &str, value: Value| {
        let def: attractor_core::FlowDefinition = serde_json::from_value(value).unwrap();
        let def = attractor_dsl::validated_flow(def).unwrap();
        attractor_dsl::write_flow_dir(&h.settings.bundled_dir().join("flows").join(name), &def)
            .unwrap();
    };
    write_bundled_flow(
        "suite/sub-worker",
        flow(
            "sub_worker",
            json!({}),
            &[("sub_step", json!({"model_profile": "author"}))],
        ),
    );
    write_bundled_flow(
        "suite/map-worker",
        flow(
            "map_worker",
            json!({}),
            &[("map_step", json!({"model_profile": "author"}))],
        ),
    );
    write_bundled_flow(
        "suite/parent",
        json!({
            "schema_version": "2",
            "id": "suite_parent",
            "inputs": [{"key": "context.items", "type": "json", "required": true}],
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {"next": {"to": "root_step", "description": "Start."}}
                },
                "root_step": {
                    "kind": "agent_task",
                    "model_profile": "author",
                    "config": {"kind": "agent_task", "prompt": "Root."},
                    "contracts": {"response": "decision_envelope"},
                    "routes": {"done": {"to": "call_sub", "description": "Next."}}
                },
                "call_sub": {
                    "kind": "subflow",
                    "config": {
                        "kind": "subflow",
                        "flow_ref": "sub-worker",
                        "results": {"completed": "done"}
                    },
                    "manager": {"max_cycles": 1, "child_autostart": true},
                    "routes": {"done": {"to": "call_map", "description": "Next."}}
                },
                "call_map": {
                    "kind": "map",
                    "config": {
                        "kind": "map",
                        "flow_ref": "map-worker",
                        "items_from": "context.items",
                        "outputs_to": "context.results",
                        "max_parallel": 1,
                        "on_item_failure": "fail_fast"
                    },
                    "contracts": {"writes_context": ["context.results"]},
                    "routes": {
                        "done": {"to": "done", "description": "Done."},
                        "failed": {"to": "done", "description": "Done."}
                    }
                },
                "done": {
                    "kind": "exit",
                    "config": {
                        "kind": "exit",
                        "result": {"name": "completed", "outcome": "success"},
                        "result_summary": false
                    }
                }
            }
        }),
    );

    let started = h.service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-user-profile-override".into()),
        flow_name: Some("suite/parent".into()),
        working_directory: h.project.clone(),
        project_path: Some(h.project.clone()),
        launch_context: Some(
            [("context.items".to_string(), json!([{"id": 1}]))]
                .into_iter()
                .collect(),
        ),
        ..Default::default()
    });
    assert_eq!(started.body["status"], "started", "{}", started.body);
    assert_eq!(h.status("run-user-profile-override"), "completed");

    let sent: Vec<(String, String, Option<String>, Option<String>)> = h
        .backend
        .take_all()
        .into_iter()
        .map(|(node, provider, model, _, effort)| (node, provider, model, effort))
        .collect();
    assert_eq!(
        sent,
        vec![
            (
                "root_step".into(),
                "claude-code".into(),
                Some("user-author-model".into()),
                Some("high".into()),
            ),
            (
                "sub_step".into(),
                "claude-code".into(),
                Some("user-author-model".into()),
                Some("high".into()),
            ),
            (
                "map_step".into(),
                "claude-code".into(),
                Some("user-author-model".into()),
                Some("high".into()),
            ),
        ]
    );

    // Adding a project copy of `author` overrides the user-layer profile for root and children.
    let org_profiles =
        spark_common::project::definitions_dir(Path::new(&h.project)).join("model-profiles");
    fs::create_dir_all(&org_profiles).unwrap();
    fs::write(
        org_profiles.join("author.md"),
        "---\ntype: ModelProfile\nprovider: codex\nmodel: project-author-model\nreasoning_effort: low\n---\n",
    )
    .unwrap();
    let started_org = h.service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-project-profile-override".into()),
        flow_name: Some("suite/parent".into()),
        working_directory: h.project.clone(),
        project_path: Some(h.project.clone()),
        launch_context: Some(
            [("context.items".to_string(), json!([{"id": 1}]))]
                .into_iter()
                .collect(),
        ),
        ..Default::default()
    });
    assert_eq!(
        started_org.body["status"], "started",
        "{}",
        started_org.body
    );
    assert_eq!(h.status("run-project-profile-override"), "completed");
    let sent_org: Vec<(String, String, Option<String>, Option<String>)> = h
        .backend
        .take_all()
        .into_iter()
        .map(|(node, provider, model, _, effort)| (node, provider, model, effort))
        .collect();
    assert_eq!(
        sent_org,
        vec![
            (
                "root_step".into(),
                "codex".into(),
                Some("project-author-model".into()),
                Some("low".into()),
            ),
            (
                "sub_step".into(),
                "codex".into(),
                Some("project-author-model".into()),
                Some("low".into()),
            ),
            (
                "map_step".into(),
                "codex".into(),
                Some("project-author-model".into()),
                Some("low".into()),
            ),
        ]
    );
}
