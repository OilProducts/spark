//! A launch resolves each agent node's harness, model and controls once, and
//! every backend request carries exactly what it resolved.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use attractor_api::{AttractorApiService, ContinuePipelineRequest, PipelineStartRequest};
use attractor_runtime::RunStore;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;

/// What one backend request carried: its node, provider, model, ACP session
/// controls, LLM profile and reasoning effort.
type Sent = (
    String,
    String,
    Option<String>,
    Value,
    Option<String>,
    Option<String>,
);

#[derive(Clone, Default)]
struct RecordingBackend(Arc<Mutex<Vec<Sent>>>);

impl spark_agent_adapter::CodergenBackend for RecordingBackend {
    fn run(
        &mut self,
        request: spark_agent_adapter::CodergenBackendRequest,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        let controls = request.metadata["spark.execution.reasoning"]["session_config"].clone();
        let summary = request.node_id == "result_summary";
        self.0.lock().unwrap().push((
            request.node_id,
            request.provider,
            request.model,
            controls,
            request.llm_profile,
            request.reasoning_effort,
        ));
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
        self.0.lock().unwrap().drain(..).collect()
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
        providers: Default::default(),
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
    let roles = settings.bundled_dir().join("roles");
    fs::create_dir_all(&roles).unwrap();
    for (name, execution) in [
        (
            "claude",
            "  llm_provider: claude-code\n  llm_model: claude-role\n",
        ),
        ("model-only", "  llm_model: role-model\n"),
    ] {
        fs::write(
            roles.join(format!("{name}.md")),
            format!("---\ntype: Role\nexecution:\n{execution}---\n\nYou do the step.\n"),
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
            "result": {"name": "completed", "outcome": "success"}}}),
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

/// Each node's harness is the highest selection; its model and controls come
/// only from layers of that harness, through roles, overrides and aliases.
#[test]
fn nodes_run_with_settings_only_from_layers_of_their_harness() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    let nodes = [
        // Switching away from the launch's harness drops its model.
        ("switch", json!({"execution": {"llm_provider": "codex"}})),
        // A model alone keeps the inherited harness.
        (
            "model_only",
            json!({"execution": {"llm_model": "node-model"}}),
        ),
        // A model-only role under a node naming the launch harness.
        (
            "role_model",
            json!({"role": "model-only", "execution": {"llm_provider": "claude-code"}}),
        ),
        // A role's model stays with the role's harness.
        (
            "role_switched",
            json!({"role": "claude", "execution": {"llm_provider": "codex"}}),
        ),
        // A blank provider selects nothing: the role's harness and model hold.
        (
            "role_blank",
            json!({"role": "claude", "execution": {"llm_provider": "  "}}),
        ),
        // Overridden below: a blank provider under a selector of another
        // harness than the role's takes none of the role's settings.
        (
            "role_blank_over",
            json!({"role": "claude", "execution": {"llm_provider": "\t"}}),
        ),
        // Overridden below: provider-only over a model-only node.
        (
            "over_model",
            json!({"execution": {"llm_model": "node-model"}}),
        ),
        // Overridden below: back to the role's harness.
        (
            "over_back",
            json!({"role": "claude", "execution": {"llm_provider": "codex"}}),
        ),
        // An alias of the launch harness keeps its model.
        (
            "alias",
            json!({"execution": {"llm_provider": "claude_code"}}),
        ),
        // Overridden below with the same ACP harness.
        (
            "acp",
            json!({"execution": {"llm_provider": "acp:fake", "session_config": {"mode": "plan"}}}),
        ),
    ];
    let body = h.start(
        "run-harness",
        flow("harness_layers", json!({}), &nodes),
        PipelineStartRequest {
            llm_provider: Some("claude-code".into()),
            model: Some("launch-model".into()),
            node_overrides: serde_json::from_value(json!({
                "role_blank_over": {"llm_provider": "codex"},
                "over_model": {"llm_provider": "claude_code"},
                "over_back": {"llm_provider": "claude-code"},
                "acp": {"llm_provider": "acp:fake"},
            }))
            .unwrap(),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(h.status("run-harness"), "completed");
    let requests = h.backend.0.lock().unwrap().clone();
    assert_eq!(
        requests
            .last()
            .map(|(node, _, _, controls, ..)| (node.as_str(), controls)),
        Some(("acp", &json!({"mode": "plan"})))
    );
    assert_eq!(
        h.backend.take(),
        vec![
            sent("switch", "codex", Some("workspace-model")),
            sent("model_only", "claude-code", Some("node-model")),
            sent("role_model", "claude-code", Some("role-model")),
            sent("role_switched", "codex", Some("workspace-model")),
            sent("role_blank", "claude-code", Some("claude-role")),
            sent("role_blank_over", "codex", Some("workspace-model")),
            sent("over_model", "claude-code", Some("node-model")),
            sent("over_back", "claude-code", Some("claude-role")),
            sent("alias", "claude-code", Some("launch-model")),
            sent("acp", "acp:fake", None),
        ]
    );

    // A continuation is a new launch whose request is a layer over the
    // source's: a node switched away from the request's harness keeps the
    // source request's model for its own, and one that follows it gets none.
    let continued = h.service.continue_pipeline_route(
        "run-harness",
        ContinuePipelineRequest {
            start_node: "over_back".into(),
            flow_source_mode: "snapshot".into(),
            llm_provider: Some("codex".into()),
            ..Default::default()
        },
    );
    assert_eq!(continued.body["status"], "started", "{}", continued.body);
    wait_completed(&h, continued.body["run_id"].as_str().unwrap());
    assert_eq!(
        h.backend.take(),
        vec![
            sent("over_back", "claude-code", Some("claude-role")),
            sent("alias", "claude-code", Some("launch-model")),
            sent("acp", "acp:fake", None),
        ]
    );
}

/// The flow's defaults are a layer of their own harness, between the launch
/// request and the workspace's settings.
#[test]
fn flow_defaults_belong_to_the_harness_they_inherit() {
    // An explicit launch harness over a provider-only flow default keeps the
    // workspace's model for that harness.
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    let body = h.start(
        "run-default-provider",
        flow(
            "default_provider",
            json!({"llm_provider": "claude-code"}),
            &[("task", json!({}))],
        ),
        PipelineStartRequest {
            llm_provider: Some("codex".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(body["model"], "workspace-model");
    assert_eq!(
        h.backend.take(),
        vec![sent("task", "codex", Some("workspace-model"))]
    );

    // A model-only flow default over a workspace profile is that profile's,
    // so a Codex launch does not send it.
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nllm_profile = \"local\"\n[llm_profiles.local]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"local-model\", \"flow-model\"]\ndefault_model = \"local-model\"\n",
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
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(
        body["model"],
        unified_llm_adapter::DISPLAY_MODEL_PLACEHOLDER
    );
    assert_eq!(h.backend.take(), vec![sent("task", "codex", None)]);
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
        // Codex under a Claude launch: the launch's model is not Codex's.
        (
            "c",
            json!({"runtime": {"session": "s"}, "execution": {"llm_provider": "codex"}}),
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
        json!({"status": "validation_error", "error": "session 's' members must use the same provider, profile and model: b=codex/-/shared-model, c=codex/-/workspace-model; set the same values on every member through node_overrides"})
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
                    json!({"runtime": {"session": "s"}, "execution": {"llm_provider": "claude_code"}}),
                ),
                (
                    "c",
                    json!({"runtime": {"session": "s"}, "execution": {"llm_provider": "claude-code"}}),
                ),
            ],
        ),
        PipelineStartRequest {
            llm_provider: Some("claude-code".into()),
            model: Some("shared-model".into()),
            ..Default::default()
        },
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

/// A profile and a provider in one layer must name one harness, and aliases
/// dispatch routes alike are one harness at launch.
#[test]
fn selectors_name_the_harness_dispatch_runs() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n[llm_profiles.local]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"local-only\"]\ndefault_model = \"local-only\"\n",
    );
    let task = |execution: Value| {
        flow(
            "selectors",
            json!({}),
            &[("task", json!({"execution": execution}))],
        )
    };
    assert_eq!(
        h.start(
            "run-mismatch",
            task(json!({"llm_profile": "local", "llm_provider": "codex"})),
            PipelineStartRequest::default(),
        ),
        json!({"status": "validation_error", "error": "node 'task': LLM profile 'local' runs on provider 'openai_compatible', not 'codex'; select the profile or a provider, not both"})
    );
    assert!(h.backend.take().is_empty());

    let body = h.start(
        "run-match",
        task(json!({"llm_profile": "local", "llm_provider": "openai-compatible"})),
        PipelineStartRequest::default(),
    );
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(
        h.backend.take(),
        vec![sent("task", "openai_compatible", None)]
    );

    // `google` is Gemini, so a Gemini launch's model is its model.
    let body = h.start(
        "run-google",
        task(json!({"llm_provider": "google"})),
        PipelineStartRequest {
            llm_provider: Some("gemini".into()),
            model: Some("gemini-model".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(
        h.backend.take(),
        vec![sent("task", "gemini", Some("gemini-model"))]
    );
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

/// Profile selectors name one profile as the adapter routes them: a launch
/// provider naming a profile, and a node's profile ID in another case.
#[test]
fn profile_selectors_name_the_profile_the_adapter_runs() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n[llm_profiles.implementation]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"local-explicit\"]\n",
    );
    let body = h.start(
        "run-profile-selectors",
        flow(
            "profile_selectors",
            json!({}),
            &[
                ("inherits", json!({})),
                (
                    "names",
                    json!({"execution": {"llm_profile": "Implementation"}}),
                ),
            ],
        ),
        PipelineStartRequest {
            llm_provider: Some("implementation".into()),
            model: Some("local-explicit".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(body["llm_profile"], "implementation");
    let sent = h
        .backend
        .take_all()
        .into_iter()
        .map(|(node, provider, model, _, profile, _)| (node, provider, profile, model))
        .collect::<Vec<_>>();
    let profile = |node: &str| {
        (
            node.to_string(),
            "openai_compatible".to_string(),
            Some("implementation".to_string()),
            Some("local-explicit".to_string()),
        )
    };
    assert_eq!(sent, vec![profile("inherits"), profile("names")]);
}

/// A continuation into another project resolves from that project's model
/// settings, not the source project's.
#[test]
fn continuation_into_another_project_uses_its_model_settings() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    let other = temp.path().join("project-b");
    fs::create_dir_all(&other).unwrap();
    let other = other.to_string_lossy().into_owned();
    let registry = spark_storage::ProjectRegistry::new(&h.settings.data_dir);
    for (project, model) in [(&h.project, "model-a"), (&other, "model-b")] {
        registry.ensure_project_paths(project).unwrap();
        let revision = registry.project_settings(project).unwrap().revision;
        registry
            .update_project_model_settings(
                project,
                &revision,
                Some(&json!({"provider": "codex", "model": model})),
            )
            .unwrap();
    }
    let task = flow("project_settings", json!({}), &[("task", json!({}))]);
    let body = h.start(
        "run-project-a",
        task.clone(),
        PipelineStartRequest::default(),
    );
    assert_eq!(body["status"], "started", "{body}");
    assert_eq!(
        h.backend.take(),
        vec![sent("task", "codex", Some("model-a"))]
    );
    let continued = h.service.continue_pipeline_route(
        "run-project-a",
        ContinuePipelineRequest {
            start_node: "task".into(),
            flow_source_mode: "flow_name".into(),
            flow_name: Some(crate::install_flow(&h.settings, task)),
            project_path: Some(other),
            ..Default::default()
        },
    );
    assert_eq!(continued.body["status"], "started", "{}", continued.body);
    wait_completed(&h, continued.body["run_id"].as_str().unwrap());
    assert_eq!(
        h.backend.take(),
        vec![sent("task", "codex", Some("model-b"))]
    );
}

/// The result summary runs with the run-wide settings resolved at launch,
/// complete, on the first run and on a continuation.
#[test]
fn result_summary_runs_with_the_launch_resolved_run_settings() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n[llm_profiles.openai_compatible]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"profile-model\"]\n",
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

    // A profile whose ID is its provider keeps routing to it on a continuation.
    let body = h.start(
        "run-summary-profile",
        summarized("summary_profile", json!({})),
        PipelineStartRequest {
            llm_profile: Some("openai_compatible".into()),
            model: Some("profile-model".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "started", "{body}");
    let continued = h.service.continue_pipeline_route(
        "run-summary-profile",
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
        .0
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
        .map(|(_, provider, model, _, profile, _)| (provider, profile, model))
        .collect::<Vec<_>>();
    let routed = (
        "openai_compatible".to_string(),
        Some("openai_compatible".to_string()),
        Some("profile-model".to_string()),
    );
    assert_eq!(summaries, vec![routed.clone(), routed]);
}

/// A launch's chosen effort is lowercased for a direct API provider, and an
/// ACP harness's effort ID is kept exactly.
#[test]
fn launch_effort_is_normalized_for_every_harness_but_acp() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    for (run_id, provider, expected) in [
        ("run-effort-openai", "openai", "high"),
        ("run-effort-acp", "acp:fake", "HIGH"),
    ] {
        let body = h.start(
            run_id,
            flow("launch_effort", json!({}), &[("task", json!({}))]),
            PipelineStartRequest {
                llm_provider: Some(provider.into()),
                model: Some("m".into()),
                reasoning_effort: Some("HIGH".into()),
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
