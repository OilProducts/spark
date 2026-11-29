//! A launch resolves each agent node's harness, model and controls once, and
//! every backend request carries exactly what it resolved.

use std::fs;
use std::path::Path;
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
        &format!(
            "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n{}",
            fake_acp_toml()
        ),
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
            sent(
                "acp",
                "acp:fake",
                Some(spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL),
            ),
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
            sent(
                "acp",
                "acp:fake",
                Some(spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL),
            ),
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
    // so a Codex launch does not inherit it and refuses with no model.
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
    assert_eq!(body["status"], "validation_error", "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(
        error.contains("task") && error.contains("codex"),
        "expected task and codex in error: {error}"
    );
    assert!(h.backend.take().is_empty());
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

    fs::write(
        h.settings.config_dir.join("spark.toml"),
        format!(
            "[llm_profiles.local]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"local-a\", \"local-b\"]\ndefault_model = \"local-b\"\n{}",
            fake_acp_toml()
        ),
    )
    .unwrap();
    let continued = h.service.continue_pipeline_route(
        "run-recapture",
        ContinuePipelineRequest {
            start_node: "task".into(),
            flow_source_mode: "snapshot".into(),
            llm_profile: Some("local".into()),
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

/// Every layer that selects an LLM profile is held to the models it lists:
/// the launch request, a node's execution block, and a continuation.
#[test]
fn profile_models_are_checked_for_every_resolved_layer() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n[llm_profiles.local]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"local-a\"]\n",
    );
    let unlisted_request = h.start(
        "run-profile-request",
        flow("profile_request", json!({}), &[("task", json!({}))]),
        PipelineStartRequest {
            llm_profile: Some("local".into()),
            model: Some("unlisted".into()),
            ..Default::default()
        },
    );
    assert_eq!(unlisted_request["status"], "validation_error");
    let error = unlisted_request["error"].as_str().unwrap();
    assert!(
        error.contains("Select a model supported by the LLM profile")
            && error.contains("run settings (profile 'local', model 'unlisted')"),
        "{error}"
    );

    let unlisted_node = h.start(
        "run-profile-node",
        flow(
            "profile_node",
            json!({}),
            &[(
                "task",
                json!({"execution": {"llm_profile": "local", "llm_model": "unlisted"}}),
            )],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(unlisted_node["status"], "validation_error");
    let error = unlisted_node["error"].as_str().unwrap();
    assert!(
        error.contains("node 'task' (profile 'local', model 'unlisted')"),
        "{error}"
    );
    assert!(h.backend.take().is_empty());

    let body = h.start(
        "run-profile-listed",
        flow("profile_listed", json!({}), &[("task", json!({}))]),
        PipelineStartRequest {
            llm_profile: Some("local".into()),
            model: Some("local-a".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["status"], "started", "{body}");
    h.backend.take();
    let continued = h.service.continue_pipeline_route(
        "run-profile-listed",
        ContinuePipelineRequest {
            start_node: "task".into(),
            flow_source_mode: "snapshot".into(),
            model: Some("unlisted".into()),
            ..Default::default()
        },
    );
    let error = continued.body["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("Select a model supported by the LLM profile"),
        "{}",
        continued.body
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

/// Stored defaults are validated for what a launch takes from them: a request
/// naming their provider but no model inherits their invalid model and is
/// refused, while requests that take nothing from them launch.
#[test]
fn stored_defaults_are_validated_when_a_launch_inherits_from_them() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"openai\"\nmodel = \"claude-sonnet-4-5\"\n",
    );
    let task = || flow("invalid_default", json!({}), &[("task", json!({}))]);
    let launch = |run_id: &str, provider: &str, model: Option<&str>| {
        h.start(
            run_id,
            task(),
            PipelineStartRequest {
                llm_provider: Some(provider.into()),
                model: model.map(Into::into),
                ..Default::default()
            },
        )
    };
    let inherits_model = launch("run-inherits-model", "openai", None);
    assert_eq!(
        inherits_model["status"], "validation_error",
        "{inherits_model}"
    );
    assert!(
        inherits_model["error"]
            .as_str()
            .unwrap()
            .contains("different provider"),
        "{inherits_model}"
    );
    assert_eq!(h.status("run-inherits-model"), "");
    for (run_id, provider, model) in [
        ("run-same-provider-model", "openai", "gpt-explicit"),
        ("run-other-provider", "codex", "explicit-model"),
    ] {
        let body = launch(run_id, provider, Some(model));
        assert_eq!(body["status"], "started", "{run_id}: {body}");
    }
    assert_eq!(
        h.backend.take(),
        vec![
            sent("task", "openai", Some("gpt-explicit")),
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
            "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n[llm_profiles.openai_compatible]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"profile-model\"]\n{}",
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

/// A launch's chosen effort level is lowercased for a direct API provider,
/// and an ACP harness's or an unknown effort ID is kept exactly.
#[test]
fn launch_effort_is_normalized_for_every_harness_but_acp() {
    let temp = tempfile::tempdir().unwrap();
    let h = harness(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );
    for (run_id, provider, effort, expected) in [
        ("run-effort-openai", "openai", "HIGH", "high"),
        ("run-effort-acp", "acp:fake", "HIGH", "HIGH"),
        // Effort IDs that are not a known level are opaque and kept.
        (
            "run-effort-opaque",
            "openai",
            "FutureEffort",
            "FutureEffort",
        ),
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

struct ScopedEnv(Vec<(String, Option<String>)>);

impl ScopedEnv {
    fn set(vars: &[(&str, &str)]) -> Self {
        let saved = vars
            .iter()
            .map(|(k, v)| {
                let prev = std::env::var(k).ok();
                std::env::set_var(k, v);
                ((*k).to_string(), prev)
            })
            .collect();
        Self(saved)
    }
}

impl Drop for ScopedEnv {
    fn drop(&mut self) {
        for (k, prev) in self.0.drain(..).rev() {
            match prev {
                Some(value) => std::env::set_var(k, value),
                None => std::env::remove_var(k),
            }
        }
    }
}

struct RecordingDocker(Arc<Mutex<Vec<attractor_execution::CommandSpec>>>);

impl attractor_execution::ContainerCommandRunner for RecordingDocker {
    fn command_exists(&self, _: &str) -> bool {
        true
    }

    fn run(
        &mut self,
        spec: attractor_execution::CommandSpec,
    ) -> std::io::Result<attractor_execution::CommandResult> {
        let first = spec.args.first().map(String::as_str);
        let is_run = first == Some("run");
        let is_resolve_paths =
            first == Some("exec") && spec.args.get(2).map(String::as_str) == Some("sh");
        let is_exec = first == Some("exec");
        self.0.lock().unwrap().push(spec);
        let stdout = if is_run {
            "container-cred-test\n".into()
        } else if is_resolve_paths {
            "/usr/bin/codex\0/usr/bin/claude\0/rt\0/seed\0/claude\0".into()
        } else if is_exec {
            serde_json::to_string(&json!({
                "type": "result",
                "outcome": {
                    "status": "completed",
                    "decision": "done",
                    "context_updates": {},
                    "failure_reason": "",
                    "notes": "ok",
                    "retryable": false,
                    "raw_response_text": "## Result"
                },
                "context": {}
            }))
            .unwrap()
                + "\n"
        } else {
            String::new()
        };
        Ok(attractor_execution::CommandResult {
            exit_code: 0,
            stdout,
            stderr: String::new(),
        })
    }
}

/// Local-container startup forwards custom credentials for every profile or
/// provider selected in the stored agent settings (workspace, role, node
/// override, and opted-in result summary) and excludes unrelated custom ones.
#[test]
fn local_container_forwards_credentials_from_stored_agent_settings() {
    let _env = ScopedEnv::set(&[
        ("SPARK_TEST_CONTAINER_WS_KEY", "ws-secret"),
        ("SPARK_TEST_CONTAINER_ROLE_KEY", "role-secret"),
        ("SPARK_TEST_CONTAINER_OVERRIDE_KEY", "override-secret"),
        ("SPARK_TEST_CONTAINER_UNUSED_PROF_KEY", "unused-prof-secret"),
        ("SPARK_TEST_CONTAINER_UNRELATED_COMPAT_KEY", "compat-secret"),
        (
            "SPARK_TEST_CONTAINER_UNRELATED_ANTHROPIC_KEY",
            "anthropic-secret",
        ),
    ]);
    let temp = tempfile::tempdir().unwrap();
    let settings = SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        providers: Default::default(),
        agents: Default::default(),
        project_root: temp.path().join("project"),
        data_dir: temp.path().join("spark-home"),
        config_dir: temp.path().join("spark-home/config"),
        runtime_dir: temp.path().join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::new(),
    };
    fs::create_dir_all(&settings.config_dir).unwrap();
    fs::create_dir_all(&settings.project_root).unwrap();
    fs::write(
        settings.config_dir.join("spark.toml"),
        r#"[execution_profiles.container]
label = "Container"
mode = "local_container"
image = "spark-worker:test"

[models]
llm_profile = "ws_prof"

[providers.openai_compatible]
base_url = "http://localhost:4999/v1"
api_key_env = "SPARK_TEST_CONTAINER_UNRELATED_COMPAT_KEY"

[providers.anthropic]
base_url = "http://localhost:4998/v1"
api_key_env = "SPARK_TEST_CONTAINER_UNRELATED_ANTHROPIC_KEY"

[llm_profiles.ws_prof]
provider = "openai_compatible"
base_url = "http://localhost:4001/v1"
models = ["ws-model"]
default_model = "ws-model"
api_key_env = "SPARK_TEST_CONTAINER_WS_KEY"

[llm_profiles.role_prof]
provider = "openai_compatible"
base_url = "http://localhost:4002/v1"
models = ["role-model"]
default_model = "role-model"
api_key_env = "SPARK_TEST_CONTAINER_ROLE_KEY"

[llm_profiles.override_prof]
provider = "openai_compatible"
base_url = "http://localhost:4003/v1"
models = ["override-model"]
default_model = "override-model"
api_key_env = "SPARK_TEST_CONTAINER_OVERRIDE_KEY"

[llm_profiles.unused_prof]
provider = "openai_compatible"
base_url = "http://localhost:4004/v1"
models = ["unused-model"]
default_model = "unused-model"
api_key_env = "SPARK_TEST_CONTAINER_UNUSED_PROF_KEY"
"#,
    )
    .unwrap();
    let roles = settings.bundled_dir().join("roles");
    fs::create_dir_all(&roles).unwrap();
    fs::write(
        roles.join("role-prof.md"),
        "---\ntype: Role\nexecution:\n  llm_profile: role_prof\n---\n\nDo the step.\n",
    )
    .unwrap();

    let commands = Arc::new(Mutex::new(Vec::new()));
    let captured = commands.clone();
    let service = AttractorApiService::new(settings.clone()).with_container_command_runner_factory(
        Arc::new(move || Box::new(RecordingDocker(captured.clone()))),
    );
    let project = settings.project_root.to_string_lossy().into_owned();

    let has_docker_env = |spec: &attractor_execution::CommandSpec, key: &str| {
        spec.args
            .windows(2)
            .any(|pair| pair[0] == "-e" && pair[1] == key)
    };

    // Workspace profile + role profile + node override profile all forward;
    // unused profile and unrelated provider credentials do not cross.
    let multi = flow(
        "container_creds",
        json!({}),
        &[
            ("ws_node", json!({})),
            ("role_node", json!({"role": "role-prof"})),
            ("override_node", json!({})),
        ],
    );
    let body = service
        .start_pipeline(PipelineStartRequest {
            wait: Some(true),
            run_id: Some("run-container-creds".into()),
            flow_name: Some(crate::install_flow(&settings, multi)),
            working_directory: project.clone(),
            execution_profile_id: Some("container".into()),
            node_overrides: serde_json::from_value(json!({
                "override_node": {"llm_profile": "override_prof"}
            }))
            .unwrap(),
            ..Default::default()
        })
        .body;
    assert_eq!(body["status"], "started", "{body}");
    let run_cmd = commands
        .lock()
        .unwrap()
        .drain(..)
        .find(|spec| spec.args.first().map(String::as_str) == Some("run"))
        .expect("docker run command");
    for (key, value) in [
        ("SPARK_TEST_CONTAINER_WS_KEY", "ws-secret"),
        ("SPARK_TEST_CONTAINER_ROLE_KEY", "role-secret"),
        ("SPARK_TEST_CONTAINER_OVERRIDE_KEY", "override-secret"),
    ] {
        assert!(
            has_docker_env(&run_cmd, key),
            "missing -e {key}: {:?}",
            run_cmd.args
        );
        assert_eq!(run_cmd.env.get(key).map(String::as_str), Some(value));
    }
    for excluded in [
        "SPARK_TEST_CONTAINER_UNUSED_PROF_KEY",
        "SPARK_TEST_CONTAINER_UNRELATED_COMPAT_KEY",
        "SPARK_TEST_CONTAINER_UNRELATED_ANTHROPIC_KEY",
    ] {
        assert!(
            !has_docker_env(&run_cmd, excluded),
            "unrelated -e {excluded} crossed boundary: {:?}",
            run_cmd.args
        );
        assert!(!run_cmd.env.contains_key(excluded));
    }

    // When every agent node overrides away from the workspace profile (and the
    // exit has no result summary), the workspace profile key is not forwarded.
    let switched = flow(
        "container_switched",
        json!({}),
        &[(
            "codex_node",
            json!({"execution": {"llm_provider": "codex", "llm_model": "codex-model"}}),
        )],
    );
    let body = service
        .start_pipeline(PipelineStartRequest {
            wait: Some(true),
            run_id: Some("run-container-switched".into()),
            flow_name: Some(crate::install_flow(&settings, switched)),
            working_directory: project.clone(),
            execution_profile_id: Some("container".into()),
            ..Default::default()
        })
        .body;
    assert_eq!(body["status"], "started", "{body}");
    let run_cmd = commands
        .lock()
        .unwrap()
        .drain(..)
        .find(|spec| spec.args.first().map(String::as_str) == Some("run"))
        .expect("docker run command");
    assert!(!has_docker_env(&run_cmd, "SPARK_TEST_CONTAINER_WS_KEY"));
    assert!(!run_cmd.env.contains_key("SPARK_TEST_CONTAINER_WS_KEY"));

    // With result_summary opted in on the exit, the run-wide workspace profile
    // credential is forwarded even when the task node runs on Codex.
    let mut summarized = flow(
        "container_summarized",
        json!({}),
        &[(
            "codex_node",
            json!({"execution": {"llm_provider": "codex", "llm_model": "codex-model"}}),
        )],
    );
    summarized["nodes"]["done"]["config"]["result_summary"] = json!(true);
    let body = service
        .start_pipeline(PipelineStartRequest {
            wait: Some(true),
            run_id: Some("run-container-summarized".into()),
            flow_name: Some(crate::install_flow(&settings, summarized)),
            working_directory: project,
            execution_profile_id: Some("container".into()),
            ..Default::default()
        })
        .body;
    assert_eq!(body["status"], "started", "{body}");
    let run_cmd = commands
        .lock()
        .unwrap()
        .drain(..)
        .find(|spec| spec.args.first().map(String::as_str) == Some("run"))
        .expect("docker run command");
    assert!(has_docker_env(&run_cmd, "SPARK_TEST_CONTAINER_WS_KEY"));
    assert_eq!(
        run_cmd
            .env
            .get("SPARK_TEST_CONTAINER_WS_KEY")
            .map(String::as_str),
        Some("ws-secret")
    );
    assert!(!has_docker_env(
        &run_cmd,
        "SPARK_TEST_CONTAINER_UNUSED_PROF_KEY"
    ));
}

/// When a normalized provider alias (`google` -> `gemini`) is also a configured
/// LLM profile ID, launch resolves it to that profile so inherited models,
/// shared-session validation, and worker backend routing all agree.
#[test]
fn normalized_provider_alias_routes_to_profile_with_inherited_model() {
    use std::collections::BTreeMap;
    use std::io::{BufRead, Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let mut received = Vec::new();
        for _ in 0..3 {
            let deadline = Instant::now() + Duration::from_secs(15);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(stream) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("expected OpenAI-compatible profile request: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let parsed: Value = serde_json::from_slice(&body).unwrap();
            received.push(parsed);
            let reply = json!({
                "id": "chatcmpl-alias",
                "object": "chat.completion",
                "model": "inherited-model",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "{\"decision\":\"done\",\"notes\":\"routed through gemini profile\"}"
                    },
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 1, "completion_tokens": 2, "total_tokens": 3}
            })
            .to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.len(),
                reply
            )
            .unwrap();
        }
        received
    });

    let temp = tempfile::tempdir().unwrap();
    let settings = SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        providers: Default::default(),
        agents: Default::default(),
        project_root: temp.path().join("project"),
        data_dir: temp.path().join("spark-home"),
        config_dir: temp.path().join("spark-home/config"),
        runtime_dir: temp.path().join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::new(),
    };
    fs::create_dir_all(&settings.config_dir).unwrap();
    fs::create_dir_all(&settings.project_root).unwrap();
    fs::write(
        settings.config_dir.join("spark.toml"),
        format!(
            "[models]\nllm_profile = \"gemini\"\nmodel = \"inherited-model\"\n\
             [llm_profiles.gemini]\nprovider = \"openai_compatible\"\n\
             base_url = \"http://{address}/v1\"\n\
             models = [\"profile-default\", \"inherited-model\"]\n\
             default_model = \"profile-default\"\n"
        ),
    )
    .unwrap();
    let profiles = unified_llm_adapter::load_llm_profiles(&settings.config_dir).unwrap();
    // Build the client with an empty env map so there is no direct Gemini
    // adapter regardless of host environment variables.
    let make_runner = {
        let profiles = profiles.clone();
        move || {
            let client = unified_llm_adapter::Client::from_env_map_and_profile_definitions(
                &BTreeMap::new(),
                profiles.clone(),
                None,
            )
            .unwrap();
            attractor_runtime::RuntimeHandlerRunner::new().with_codergen_backend_factory(
                move || {
                    Box::new(spark_agent_adapter::RustLlmCodergenBackend::new(
                        client.clone(),
                    ))
                },
            )
        }
    };
    let service = AttractorApiService::new_with_runtime_handler_runner_factory(
        settings.clone(),
        Arc::new(make_runner.clone()),
    );

    // Two shared-session nodes: one selects `llm_provider: google`, the other
    // `llm_profile: gemini`. Neither sets a model; both must resolve to the
    // `gemini` profile and inherit `inherited-model`.
    let alias_flow = flow(
        "alias_profile_route",
        json!({}),
        &[
            (
                "alias_node",
                json!({
                    "runtime": {"session": "shared"},
                    "contracts": {"response": "decision_envelope", "runtime_mode": "text_only"},
                    "execution": {"llm_provider": "google"}
                }),
            ),
            (
                "profile_node",
                json!({
                    "runtime": {"session": "shared"},
                    "contracts": {"response": "decision_envelope", "runtime_mode": "text_only"},
                    "execution": {"llm_profile": "gemini"}
                }),
            ),
        ],
    );
    let body = service
        .start_pipeline(PipelineStartRequest {
            wait: Some(true),
            run_id: Some("run-alias-profile".into()),
            flow_name: Some(crate::install_flow(&settings, alias_flow.clone())),
            working_directory: settings.project_root.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .body;
    assert_eq!(body["status"], "started", "{body}");

    let bundle = RunStore::for_settings(&settings)
        .read_run_bundle("run-alias-profile")
        .unwrap()
        .expect("run bundle");
    let record = bundle.record.expect("run record");
    assert_eq!(record.status, "completed", "{record:?}");
    for node_id in ["alias_node", "profile_node"] {
        let resolved = &record.agent_settings[node_id];
        assert_eq!(resolved.provider, "openai_compatible", "{node_id}");
        assert_eq!(resolved.llm_profile.as_deref(), Some("gemini"), "{node_id}");
        assert_eq!(
            resolved.model.as_deref(),
            Some("inherited-model"),
            "{node_id}"
        );
    }

    // Exercise the worker boundary directly with the stored agent_settings to
    // verify the worker uses the canonical route resolved at launch.
    let parsed_flow =
        attractor_dsl::validated_flow(serde_json::from_value(alias_flow).unwrap()).unwrap();
    let worker_request = attractor_execution::WorkerNodeRequest {
        run_id: "run-alias-profile".into(),
        flow: parsed_flow,
        node_id: "alias_node".into(),
        stage_index: 0,
        attempt: 0,
        prompt: "Do the step.".into(),
        context: bundle.checkpoint.expect("checkpoint").context,
        context_logs: Vec::new(),
        logs_root: None,
        working_dir: settings.project_root.clone(),
        backend_name: Some("provider-router".into()),
        agent_settings: record.agent_settings.clone(),
        config_dir: Some(settings.config_dir.clone()),
        run_root: None,
    };
    #[derive(Clone, Default)]
    struct SharedOutput(Arc<Mutex<Vec<u8>>>);
    impl Write for SharedOutput {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let input = serde_json::to_vec(&worker_request).unwrap();
    let output = SharedOutput::default();
    let exit_code = attractor_execution::run_worker_node_from_reader_writer(
        input.as_slice(),
        output.clone(),
        make_runner(),
    );
    assert_eq!(exit_code, 0);
    let frames: Vec<attractor_execution::WorkerFrame> =
        String::from_utf8(output.0.lock().unwrap().clone())
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
    let result = frames
        .iter()
        .find_map(|frame| match frame {
            attractor_execution::WorkerFrame::Result(frame) => Some(frame),
            _ => None,
        })
        .expect("worker result frame");
    assert_eq!(result.outcome["status"], "completed", "{result:?}");
    assert_eq!(result.outcome["decision"], "done", "{result:?}");

    let received = server.join().unwrap();
    assert_eq!(received.len(), 3);
    for (idx, req) in received.iter().enumerate() {
        assert_eq!(req["model"], "inherited-model", "request {idx}: {req}");
    }
}
