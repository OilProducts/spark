//! A launch refuses whenever any agent node or run-wide settings resolve to a
//! harness that offers a choice of model with no resolvable model, or when
//! probing an uncached ACP harness fails.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use attractor_api::{AttractorApiService, ContinuePipelineRequest, PipelineStartRequest};
use attractor_runtime::RunStore;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;

const FAKE_ACP: &str = env!("CARGO_BIN_EXE_attractor-api-fake-acp");

#[derive(Clone, Default)]
struct RecordingBackend(Arc<Mutex<Vec<(String, String, Option<String>)>>>);

impl spark_agent_adapter::CodergenBackend for RecordingBackend {
    fn run(
        &mut self,
        request: spark_agent_adapter::CodergenBackendRequest,
    ) -> Result<spark_agent_adapter::CodergenBackendOutput, spark_agent_adapter::CodergenError>
    {
        self.0
            .lock()
            .unwrap()
            .push((request.node_id, request.provider, request.model));
        Ok(spark_agent_adapter::CodergenBackendOutput::text(
            r#"{"decision": "done"}"#,
        ))
    }
}

struct Fixture {
    settings: SparkSettings,
    service: AttractorApiService,
    backend: RecordingBackend,
    project: String,
}

fn fixture(root: &Path, spark_toml: &str) -> Fixture {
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
    fs::create_dir_all(&settings.project_root).unwrap();
    if !spark_toml.is_empty() {
        fs::write(settings.config_dir.join("spark.toml"), spark_toml).unwrap();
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
    Fixture {
        project: settings.project_root.to_string_lossy().into_owned(),
        settings,
        service,
        backend,
    }
}

fn flow(id: &str, defaults: Value, nodes: &[(&str, Value)]) -> Value {
    let mut all = serde_json::Map::new();
    let first = nodes.first().map_or("done", |(id, _)| *id);
    all.insert(
        "start".into(),
        json!({"kind": "start", "config": {"kind": "start"},
            "routes": {"next": {"to": first, "description": "Enter the first step."}}}),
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

impl Fixture {
    fn start(&self, run_id: &str, definition: Value, request: PipelineStartRequest) -> Value {
        self.service
            .start_pipeline(PipelineStartRequest {
                wait: Some(true),
                run_id: Some(run_id.to_string()),
                flow_name: Some(crate::install_flow(&self.settings, definition)),
                working_directory: self.project.clone(),
                ..request
            })
            .body
    }

    fn take(&self) -> Vec<(String, String, Option<String>)> {
        self.backend.0.lock().unwrap().drain(..).collect()
    }
}

fn acp_harness_toml(id: &str, executable: &str, script: &Value) -> String {
    format!(
        "[agents.acp_harnesses.{id}]\nname = \"{id}\"\nexecutable = {}\n\
         [agents.acp_harnesses.{id}.env]\nSPARK_FAKE_ACP = {}\n",
        json!(executable),
        json!(script.to_string())
    )
}

#[test]
fn codex_and_claude_code_nodes_without_model_refuse_launch_and_name_each_node() {
    let temp = tempfile::tempdir().unwrap();
    let f = fixture(
        temp.path(),
        "[models]\nprovider = \"openai\"\nmodel = \"gpt-5.4\"\n",
    );
    let body = f.start(
        "run-missing-native",
        flow(
            "missing_native",
            json!({}),
            &[
                ("plan_step", json!({"execution": {"llm_provider": "codex"}})),
                (
                    "review_step",
                    json!({"execution": {"llm_provider": "claude-code"}}),
                ),
            ],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(body["status"], "validation_error", "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(
        error.contains("plan_step") && error.contains("codex"),
        "expected plan_step and codex: {error}"
    );
    assert!(
        error.contains("review_step") && error.contains("claude-code"),
        "expected review_step and claude-code: {error}"
    );
    assert!(f.take().is_empty());
}

#[test]
fn direct_provider_and_profile_without_model_refuse_while_profile_default_model_launches() {
    let temp = tempfile::tempdir().unwrap();
    let f = fixture(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n\
         [llm_profiles.no_default]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"m1\"]\n\
         [llm_profiles.with_default]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"m1\"]\ndefault_model = \"m1\"\n",
    );

    let direct = f.start(
        "run-direct-missing",
        flow(
            "direct_missing",
            json!({}),
            &[(
                "direct_node",
                json!({"execution": {"llm_provider": "anthropic"}}),
            )],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(direct["status"], "validation_error", "{direct}");
    let error = direct["error"].as_str().unwrap();
    assert!(
        error.contains("direct_node") && error.contains("anthropic"),
        "{error}"
    );

    let no_default = f.start(
        "run-profile-missing",
        flow(
            "profile_missing",
            json!({}),
            &[(
                "profile_node",
                json!({"execution": {"llm_profile": "no_default"}}),
            )],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(no_default["status"], "validation_error", "{no_default}");
    let error = no_default["error"].as_str().unwrap();
    assert!(
        error.contains("profile_node") && error.contains("no_default"),
        "{error}"
    );

    let with_default = f.start(
        "run-profile-default",
        flow(
            "profile_default",
            json!({}),
            &[(
                "profile_node",
                json!({"execution": {"llm_profile": "with_default"}}),
            )],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(with_default["status"], "started", "{with_default}");
    assert_eq!(
        f.take(),
        vec![("profile_node".into(), "openai_compatible".into(), None)]
    );

    // Run-wide profile with default_model also launches and records its default model.
    let run_wide = f.start(
        "run-wide-profile-default",
        flow("run_wide_default", json!({}), &[("task", json!({}))]),
        PipelineStartRequest {
            llm_profile: Some("with_default".into()),
            ..Default::default()
        },
    );
    assert_eq!(run_wide["status"], "started", "{run_wide}");
    assert_eq!(run_wide["model"], "m1");
    assert_eq!(
        f.take(),
        vec![("task".into(), "openai_compatible".into(), None)]
    );
}

#[test]
fn acp_harness_probes_on_cache_miss_and_enforces_model_selection_capability() {
    let temp = tempfile::tempdir().unwrap();
    let plain_log = temp.path().join("plain-probe.log");
    let plain_script = json!({
        "log": plain_log,
    });
    let choosy_script = json!({
        "config_options": [{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "m-default",
            "options": [
                {"value": "m-default", "name": "Default Model"},
                {"value": "m-alt", "name": "Alt Model"}
            ]
        }]
    });
    let f = fixture(
        temp.path(),
        &format!(
            "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n{}{}",
            acp_harness_toml("plain", FAKE_ACP, &plain_script),
            acp_harness_toml("choosy", FAKE_ACP, &choosy_script),
        ),
    );
    spark_agent_adapter::acp::clear_discovery_cache();

    // Uncached ACP harness with model_selection unsupported is probed at launch
    // and launches without a model.
    let plain_body = f.start(
        "run-acp-plain",
        flow(
            "acp_plain",
            json!({}),
            &[(
                "plain_node",
                json!({"execution": {"llm_provider": "acp:plain"}}),
            )],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(plain_body["status"], "started", "{plain_body}");
    assert_eq!(
        f.take(),
        vec![("plain_node".into(), "acp:plain".into(), None)]
    );
    // The probe actually ran on the cache miss.
    let probe_lines: Vec<Value> = fs::read_to_string(&plain_log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        probe_lines
            .iter()
            .any(|entry| entry["received"]["method"] == "session/new"),
        "expected ACP probe session/new: {probe_lines:?}"
    );
    let launches_after_first = probe_lines
        .iter()
        .filter(|entry| entry.get("pid").is_some())
        .count();
    assert_eq!(launches_after_first, 1);

    // A second launch reuses the cached discovery without probing again.
    let second = f.start(
        "run-acp-plain-cached",
        flow(
            "acp_plain_cached",
            json!({}),
            &[(
                "plain_node",
                json!({"execution": {"llm_provider": "acp:plain"}}),
            )],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(second["status"], "started", "{second}");
    let launches_after_second = fs::read_to_string(&plain_log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry.get("pid").is_some())
        .count();
    assert_eq!(launches_after_second, 1, "second launch must hit cache");

    // An ACP harness that offers model_selection refuses without a model.
    let choosy_refused = f.start(
        "run-acp-choosy-missing",
        flow(
            "acp_choosy_missing",
            json!({}),
            &[(
                "choosy_node",
                json!({"execution": {"llm_provider": "acp:choosy"}}),
            )],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(
        choosy_refused["status"], "validation_error",
        "{choosy_refused}"
    );
    let error = choosy_refused["error"].as_str().unwrap();
    assert!(
        error.contains("choosy_node") && error.contains("acp:choosy"),
        "{error}"
    );

    // Selecting a model on that ACP harness launches cleanly.
    let choosy_ok = f.start(
        "run-acp-choosy-ok",
        flow(
            "acp_choosy_ok",
            json!({}),
            &[(
                "choosy_node",
                json!({"execution": {"llm_provider": "acp:choosy", "llm_model": "m-alt"}}),
            )],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(choosy_ok["status"], "started", "{choosy_ok}");
}

#[test]
fn acp_harness_whose_probe_fails_refuses_launch_with_harness_and_reason() {
    let temp = tempfile::tempdir().unwrap();
    let locked_script = json!({
        "new_error": {
            "code": -32000,
            "message": "Authentication required: run locked login"
        }
    });
    let f = fixture(
        temp.path(),
        &format!(
            "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n{}{}",
            acp_harness_toml(
                "missing",
                "definitely-not-installed-acp-bin-xyz",
                &json!({})
            ),
            acp_harness_toml("locked", FAKE_ACP, &locked_script),
        ),
    );
    spark_agent_adapter::acp::clear_discovery_cache();

    let not_installed = f.start(
        "run-acp-not-installed",
        flow(
            "acp_not_installed",
            json!({}),
            &[(
                "task",
                json!({"execution": {"llm_provider": "acp:missing"}}),
            )],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(
        not_installed["status"], "validation_error",
        "{not_installed}"
    );
    let error = not_installed["error"].as_str().unwrap();
    assert!(
        error.contains("acp:missing") && error.contains("not_installed"),
        "{error}"
    );

    let unauth = f.start(
        "run-acp-unauth",
        flow(
            "acp_unauth",
            json!({}),
            &[("task", json!({"execution": {"llm_provider": "acp:locked"}}))],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(unauth["status"], "validation_error", "{unauth}");
    let error = unauth["error"].as_str().unwrap();
    assert!(
        error.contains("acp:locked")
            && error.contains("unauthenticated")
            && error.contains("Authentication required"),
        "{error}"
    );
    assert!(f.take().is_empty());
}

#[test]
fn child_flow_and_continuation_refuse_missing_model_through_the_same_launch_path() {
    let temp = tempfile::tempdir().unwrap();
    let f = fixture(
        temp.path(),
        "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n",
    );

    // Child flow with a node on claude-code and no model refuses at child launch.
    crate::install_flow(
        &f.settings,
        flow(
            "bad_child",
            json!({}),
            &[(
                "child_step",
                json!({"execution": {"llm_provider": "claude-code"}}),
            )],
        ),
    );
    let mut parent = flow("parent_with_bad_child", json!({}), &[("step", json!({}))]);
    parent["nodes"]["step"]["routes"]["done"]["to"] = json!("sub");
    parent["nodes"]["sub"] = json!({
        "kind": "subflow",
        "config": {"kind": "subflow", "flow_ref": "bad-child", "results": {"completed": "done"}},
        "routes": {"done": {"to": "done", "description": "Done."}}
    });
    let parent_body = f.start(
        "run-parent-bad-child",
        parent,
        PipelineStartRequest::default(),
    );
    assert_eq!(parent_body["status"], "started", "{parent_body}");
    let record = RunStore::for_settings(&f.settings)
        .read_run_bundle("run-parent-bad-child")
        .unwrap()
        .unwrap()
        .record
        .unwrap();
    assert_eq!(record.status, "failed", "{record:?}");
    assert!(
        record.last_error.contains("child_step") && record.last_error.contains("claude-code"),
        "expected child_step and claude-code in error: {}",
        record.last_error
    );

    // Continuation switching to claude-code with no model refuses at continuation launch.
    let ok = f.start(
        "run-continue-source",
        flow("continue_source", json!({}), &[("step", json!({}))]),
        PipelineStartRequest::default(),
    );
    assert_eq!(ok["status"], "started", "{ok}");
    let continued = f.service.continue_pipeline_route(
        "run-continue-source",
        ContinuePipelineRequest {
            start_node: "step".into(),
            flow_source_mode: "snapshot".into(),
            llm_provider: Some("claude-code".into()),
            ..Default::default()
        },
    );
    assert_eq!(
        continued.body["status"], "validation_error",
        "{}",
        continued.body
    );
    let error = continued.body["error"].as_str().unwrap();
    assert!(
        error.contains("step") && error.contains("claude-code"),
        "{error}"
    );
}
