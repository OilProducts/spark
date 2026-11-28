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

    // Uncached ACP harness with model_selection unsupported and no revealed
    // model is probed at launch and records the explicit harness-default marker.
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
        vec![(
            "plain_node".into(),
            "acp:plain".into(),
            Some(spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL.into()),
        )]
    );
    let plain_record = RunStore::for_settings(&f.settings)
        .read_run_bundle("run-acp-plain")
        .unwrap()
        .unwrap()
        .record
        .unwrap();
    assert_eq!(
        plain_record.agent_settings["plain_node"].model.as_deref(),
        Some(spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL),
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

#[test]
fn concurrent_acp_probes_across_discover_cached_and_start_keep_their_own_results() {
    use spark_common::agent_settings::{AcpHarness, EnvironmentInheritancePolicy};
    use std::time::{Duration, Instant};

    let temp = tempfile::tempdir().unwrap();
    let area_a = temp.path().join("area-a");
    let area_b = temp.path().join("area-b");
    fs::create_dir_all(&area_a).unwrap();
    fs::create_dir_all(&area_b).unwrap();

    let slow_log = temp.path().join("slow.log");
    let slow_gate = temp.path().join("slow.gate");
    let slow_harness = |model_id: &str| -> AcpHarness {
        serde_json::from_value(json!({
            "name": "Slow Choosy",
            "executable": FAKE_ACP,
            "env": {
                "SPARK_FAKE_ACP": json!({
                    "log": slow_log,
                    "new_gate": slow_gate,
                    "config_options": [{
                        "id": "model",
                        "name": "Model",
                        "category": "model",
                        "type": "select",
                        "currentValue": model_id,
                        "options": [{"value": model_id, "name": "Slow Model"}]
                    }]
                }).to_string()
            }
        }))
        .unwrap()
    };
    let fast_harness: AcpHarness = serde_json::from_value(json!({
        "name": "Fast Plain",
        "executable": FAKE_ACP,
        "env": {"SPARK_FAKE_ACP": json!({}).to_string()}
    }))
    .unwrap();
    let inheritance = EnvironmentInheritancePolicy::default();

    // Start the blocking launch probe first (holds its entry while waiting on slow_gate).
    let slow_a = slow_harness("m-slow-a");
    let area_a_thread = area_a.clone();
    let slow_handle = std::thread::spawn(move || {
        spark_agent_adapter::acp::discover_cached(
            "slow_choosy",
            &slow_a,
            inheritance,
            &area_a_thread,
        )
    });

    // Wait until slow_choosy's fake ACP process has started and reached session/new.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fs::read_to_string(&slow_log)
        .unwrap_or_default()
        .contains("\"method\":\"session/new\"")
    {
        assert!(
            Instant::now() < deadline,
            "slow_choosy probe did not reach session/new"
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    // While slow_choosy is in-flight, trigger concurrent probes via discover_cached_or_start:
    // a different harness in the same work area and another work area.
    let (fast_tx, fast_rx) = std::sync::mpsc::channel();
    assert!(spark_agent_adapter::acp::discover_cached_or_start(
        "fast_plain",
        &fast_harness,
        inheritance,
        &area_a,
        false,
        move || {
            let _ = fast_tx.send(());
        },
    )
    .is_none());
    let (area_b_tx, area_b_rx) = std::sync::mpsc::channel();
    assert!(spark_agent_adapter::acp::discover_cached_or_start(
        "fast_plain",
        &fast_harness,
        inheritance,
        &area_b,
        false,
        move || {
            let _ = area_b_tx.send(());
        },
    )
    .is_none());

    // Both fast probes complete while slow_choosy is still gated.
    fast_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("fast_plain in area_a completes");
    area_b_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("fast_plain in area_b completes");

    // Release slow_choosy and verify every entry kept its own discovery.
    fs::write(&slow_gate, "go").unwrap();
    let slow_result = slow_handle.join().expect("slow_choosy thread");
    assert_eq!(slow_result.setup_status, "ready");
    assert!(
        slow_result.offers_model_selection(),
        "slow_choosy must keep its own model_selection=supported result: {slow_result:?}"
    );
    assert_eq!(
        slow_result.config_options[0]["currentValue"],
        json!("m-slow-a")
    );

    let fast_a = spark_agent_adapter::acp::discover_cached_or_start(
        "fast_plain",
        &fast_harness,
        inheritance,
        &area_a,
        false,
        || {},
    )
    .expect("fast_plain in area_a cached");
    assert_eq!(fast_a.setup_status, "ready");
    assert!(
        !fast_a.offers_model_selection(),
        "fast_plain in area_a must keep its own model_selection=unsupported result: {fast_a:?}"
    );

    let fast_b = spark_agent_adapter::acp::discover_cached_or_start(
        "fast_plain",
        &fast_harness,
        inheritance,
        &area_b,
        false,
        || {},
    )
    .expect("fast_plain in area_b cached");
    assert_eq!(fast_b.setup_status, "ready");
    assert!(
        !fast_b.offers_model_selection(),
        "fast_plain in area_b must keep its own model_selection=unsupported result: {fast_b:?}"
    );

    // Re-reading slow_choosy from the cache also returns its own result, not fast_plain's.
    let slow_cached = spark_agent_adapter::acp::discover_cached_or_start(
        "slow_choosy",
        &slow_harness("m-slow-a"),
        inheritance,
        &area_a,
        false,
        || {},
    )
    .expect("slow_choosy cached");
    assert!(slow_cached.offers_model_selection());
    assert_eq!(
        slow_cached.config_options[0]["currentValue"],
        json!("m-slow-a")
    );
}

#[test]
fn non_choice_acp_harness_records_revealed_model_or_harness_default_and_marker_is_restricted() {
    use spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL;

    let temp = tempfile::tempdir().unwrap();
    let legacy_log = temp.path().join("legacy.log");
    let legacy_script = json!({
        "log": legacy_log,
        "models": {
            "currentModelId": "gemini-2.5-pro",
            "availableModels": [{"modelId": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"}]
        }
    });
    let opaque_script = json!({
        "modes": {
            "currentModeId": "default",
            "availableModes": [{"id": "default", "name": "Default"}]
        }
    });
    // Like acp:agy, emits both a select model configOption and legacy models.currentModelId.
    let choosy_with_legacy_script = json!({
        "models": {
            "currentModelId": "legacy-model-id",
            "availableModels": [{"modelId": "legacy-model-id", "name": "Legacy"}]
        },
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
            "[models]\nprovider = \"codex\"\nmodel = \"workspace-model\"\n\
             [llm_profiles.with_default]\nprovider = \"openai_compatible\"\nbase_url = \"http://localhost:4000/v1\"\nmodels = [\"m1\"]\ndefault_model = \"m1\"\n\
             {}{}{}",
            acp_harness_toml("legacy", FAKE_ACP, &legacy_script),
            acp_harness_toml("opaque", FAKE_ACP, &opaque_script),
            acp_harness_toml("choosy_both", FAKE_ACP, &choosy_with_legacy_script),
        ),
    );
    let read_record = |run_id: &str| {
        RunStore::for_settings(&f.settings)
            .read_run_bundle(run_id)
            .unwrap()
            .unwrap()
            .record
            .unwrap()
    };

    // 1. Legacy session/new `models.currentModelId` without a select model option
    //    stores the revealed model in resolved settings and reuses the discovery cache.
    let legacy_body = f.start(
        "run-acp-legacy",
        flow(
            "acp_legacy",
            json!({"llm_provider": "acp:legacy"}),
            &[("task", json!({}))],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(legacy_body["status"], "started", "{legacy_body}");
    assert_eq!(legacy_body["model"], "gemini-2.5-pro");
    let legacy_record = read_record("run-acp-legacy");
    assert_eq!(legacy_record.model, "gemini-2.5-pro");
    assert_eq!(
        legacy_record
            .run_settings
            .as_ref()
            .and_then(|s| s.model.as_deref()),
        Some("gemini-2.5-pro")
    );
    assert_eq!(
        legacy_record.agent_settings["task"].model.as_deref(),
        Some("gemini-2.5-pro")
    );
    assert_eq!(
        f.take(),
        vec![(
            "task".into(),
            "acp:legacy".into(),
            Some("gemini-2.5-pro".into())
        )]
    );

    // Second launch hits the shared discovery cache without re-probing.
    let legacy_cached = f.start(
        "run-acp-legacy-cached",
        flow(
            "acp_legacy_cached",
            json!({}),
            &[("task", json!({"execution": {"llm_provider": "acp:legacy"}}))],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(legacy_cached["status"], "started", "{legacy_cached}");
    assert_eq!(
        read_record("run-acp-legacy-cached").agent_settings["task"]
            .model
            .as_deref(),
        Some("gemini-2.5-pro")
    );
    let legacy_launches = fs::read_to_string(&legacy_log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry.get("pid").is_some())
        .count();
    assert_eq!(
        legacy_launches, 1,
        "second launch must hit shared discovery cache"
    );
    f.take();

    // 2. Opaque harness revealing no model stores explicit 'harness default' marker
    //    in both run-wide and node settings instead of leaving model empty.
    let opaque_body = f.start(
        "run-acp-opaque",
        flow(
            "acp_opaque",
            json!({"llm_provider": "acp:opaque"}),
            &[("task", json!({}))],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(opaque_body["status"], "started", "{opaque_body}");
    assert_eq!(opaque_body["model"], ACP_HARNESS_DEFAULT_MODEL);
    let opaque_record = read_record("run-acp-opaque");
    assert_eq!(opaque_record.model, ACP_HARNESS_DEFAULT_MODEL);
    assert_eq!(
        opaque_record
            .run_settings
            .as_ref()
            .and_then(|s| s.model.as_deref()),
        Some(ACP_HARNESS_DEFAULT_MODEL)
    );
    assert_eq!(
        opaque_record.agent_settings["task"].model.as_deref(),
        Some(ACP_HARNESS_DEFAULT_MODEL)
    );
    assert_eq!(
        f.take(),
        vec![(
            "task".into(),
            "acp:opaque".into(),
            Some(ACP_HARNESS_DEFAULT_MODEL.into()),
        )]
    );

    // 4. Choice-offering ACP harness that ALSO sends legacy models.currentModelId
    //    still refuses an empty model (unchanged behavior for choice-offering harnesses).
    let choosy_empty = f.start(
        "run-choosy-both-empty",
        flow(
            "choosy_both_empty",
            json!({}),
            &[(
                "task",
                json!({"execution": {"llm_provider": "acp:choosy_both"}}),
            )],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(choosy_empty["status"], "validation_error", "{choosy_empty}");
    assert!(choosy_empty["error"]
        .as_str()
        .unwrap()
        .contains("acp:choosy_both"));

    // 5. Explicit 'harness default' marker is refused for every harness that
    //    offers a choice: choice-offering ACP, native harnesses, direct API, and profiles.
    for (run_id, execution, expected_label) in [
        (
            "run-marker-choosy",
            json!({"llm_provider": "acp:choosy_both", "llm_model": ACP_HARNESS_DEFAULT_MODEL}),
            "acp:choosy_both",
        ),
        (
            "run-marker-codex",
            json!({"llm_provider": "codex", "llm_model": ACP_HARNESS_DEFAULT_MODEL}),
            "codex",
        ),
        (
            "run-marker-claude",
            json!({"llm_provider": "claude-code", "llm_model": ACP_HARNESS_DEFAULT_MODEL}),
            "claude-code",
        ),
        (
            "run-marker-anthropic",
            json!({"llm_provider": "anthropic", "llm_model": ACP_HARNESS_DEFAULT_MODEL}),
            "anthropic",
        ),
        (
            "run-marker-profile",
            json!({"llm_profile": "with_default", "llm_model": ACP_HARNESS_DEFAULT_MODEL}),
            "with_default",
        ),
    ] {
        let refused = f.start(
            run_id,
            flow(
                run_id,
                json!({}),
                &[("task", json!({"execution": execution}))],
            ),
            PipelineStartRequest::default(),
        );
        assert_eq!(
            refused["status"], "validation_error",
            "{run_id} must refuse harness-default marker: {refused}"
        );
        let error = refused["error"].as_str().unwrap();
        assert!(
            error.contains("task") && error.contains(expected_label),
            "{run_id}: expected task and {expected_label}: {error}"
        );
    }
    assert!(f.take().is_empty());
}

#[test]
fn launch_with_only_model_or_effort_without_harness_reports_no_harness_selected() {
    use spark_common::settings::{NO_HARNESS_SELECTED_ERROR, NO_MODEL_SELECTED_ERROR};

    let temp = tempfile::tempdir().unwrap();
    let f = fixture(temp.path(), "");

    let only_model = f.start(
        "run-only-model",
        flow("only_model", json!({}), &[("step", json!({}))]),
        PipelineStartRequest {
            model: Some("gpt-5.4".into()),
            ..Default::default()
        },
    );
    assert_eq!(only_model["status"], "validation_error", "{only_model}");
    let error = only_model["error"].as_str().unwrap();
    assert_eq!(error, NO_HARNESS_SELECTED_ERROR);
    assert!(!error.contains("No model is selected."));
    assert!(!error.contains("Select exactly one provider or LLM profile."));

    let only_effort = f.start(
        "run-only-effort",
        flow(
            "only_effort",
            json!({}),
            &[("step", json!({"execution": {"reasoning_effort": "high"}}))],
        ),
        PipelineStartRequest::default(),
    );
    assert_eq!(only_effort["status"], "validation_error", "{only_effort}");
    let error = only_effort["error"].as_str().unwrap();
    assert_eq!(error, NO_HARNESS_SELECTED_ERROR);
    assert!(!error.contains("No model is selected."));
    assert!(!error.contains("Select exactly one provider or LLM profile."));

    for (run_id, execution) in [
        ("run-only-thinking", json!({"thinking": "adaptive"})),
        (
            "run-only-reasoning-summary",
            json!({"reasoning_summary": "concise"}),
        ),
        (
            "run-only-thinking-budget",
            json!({"thinking": "budget", "thinking_budget_tokens": 2048}),
        ),
        ("run-only-reasoning-mode", json!({"reasoning_mode": "pro"})),
    ] {
        let refused = f.start(
            run_id,
            flow(
                run_id,
                json!({}),
                &[("step", json!({"execution": execution}))],
            ),
            PipelineStartRequest::default(),
        );
        assert_eq!(refused["status"], "validation_error", "{run_id}: {refused}");
        let error = refused["error"].as_str().unwrap();
        assert_eq!(error, NO_HARNESS_SELECTED_ERROR, "{run_id}: {error}");
    }

    let nothing = f.start(
        "run-nothing",
        flow("nothing", json!({}), &[("step", json!({}))]),
        PipelineStartRequest::default(),
    );
    assert_eq!(nothing["status"], "validation_error", "{nothing}");
    assert_eq!(nothing["error"], NO_MODEL_SELECTED_ERROR);
    assert!(f.take().is_empty());
}
