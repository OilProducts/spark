use std::fs;

use serde_json::{json, Value};
use spark_common::settings::{resolve_settings_with_env, SettingsOverrides};
use spark_storage::settings::read_settings_document;
use spark_workspace::settings::{update_workspace_settings, workspace_settings};

#[test]
fn acp_harnesses_save_one_at_a_time_keep_hidden_values_and_a_misconfigured_one_stops_no_other() {
    use spark_common::agent_settings::HIDDEN_ENV_VALUE as HIDDEN;
    let temp = tempfile::tempdir().unwrap();
    let settings = resolve_settings_with_env(
        &SettingsOverrides {
            data_dir: Some(temp.path().join("home")),
            ..Default::default()
        },
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    let path = settings.config_dir.join("spark.toml");
    let store = super::shared_store(&settings.data_dir);
    let save = |section: &str, value: Value| {
        let revision = read_settings_document(&path).unwrap().revision;
        update_workspace_settings(
            &settings,
            &store,
            serde_json::from_value(
                json!({"section": section, "expected_revision": revision, "value": value}),
            )
            .unwrap(),
        )
    };
    let stored = |id: &str| -> Value {
        json!(read_settings_document(&path).unwrap().values["agents"]["acp_harnesses"][id])
    };
    let agent = json!({"name": "Agent", "executable": "/bin/agent", "args": ["--acp"],
    "env": {"AGENT_TOKEN": "token-sentinel"},
    "system_instructions": {"env": {
        "AGENT_PROMPT": {"text": "prompt-sentinel {{instructions}}"},
        "AGENT_JSON": {"json": {"secret": "json-sentinel", "instructions": ["{{instructions_file}}"]}}
    }}});
    save("acp_harness", json!({"id": "agent", "registration": agent})).unwrap();
    let view = workspace_settings(&settings).unwrap();
    assert!(!view.to_string().contains("token-sentinel"));
    assert!(!view.to_string().contains("prompt-sentinel"));
    assert!(!view.to_string().contains("json-sentinel"));
    assert!(view["agents"]["stored"].get("acp_harnesses").is_none());
    let shown = &view["agents"]["acp_harnesses"]["agent"];
    assert!(shown["error"].is_null());
    assert_eq!(shown["registration"]["env"]["AGENT_TOKEN"], HIDDEN);
    assert_eq!(
        shown["registration"]["system_instructions"]["env"]["AGENT_PROMPT"],
        json!({"text": HIDDEN})
    );
    assert_eq!(
        shown["registration"]["system_instructions"]["env"]["AGENT_JSON"],
        json!({"json": HIDDEN})
    );

    // Saved back as shown, edited or alongside other agents settings, the
    // hidden values survive unchanged.
    let mut edited = shown["registration"].clone();
    edited["name"] = json!("Renamed");
    save(
        "acp_harness",
        json!({"id": "agent", "registration": edited}),
    )
    .unwrap();
    let mut agent_settings = view["agents"]["stored"].clone();
    agent_settings["environment_inheritance"] = json!("inherit_all");
    save("agents", agent_settings).unwrap();
    let kept = stored("agent");
    assert_eq!(kept["name"], "Renamed");
    assert_eq!(kept["env"]["AGENT_TOKEN"], "token-sentinel");
    assert_eq!(
        kept["system_instructions"]["env"]["AGENT_PROMPT"],
        json!({"text": "prompt-sentinel {{instructions}}"})
    );
    assert_eq!(
        kept["system_instructions"]["env"]["AGENT_JSON"],
        json!({"json": {"secret": "json-sentinel", "instructions": ["{{instructions_file}}"]}})
    );
    let mut unknown = edited.clone();
    unknown["env"]["OTHER"] = json!(HIDDEN);
    assert!(save(
        "acp_harness",
        json!({"id": "agent", "registration": unknown})
    )
    .is_err());
    assert!(save("agents", json!({"acp_harnesses": {"other": agent}})).is_err());
    assert_eq!(stored("agent"), kept);

    // Hand-edited registrations Spark cannot use are set apart, with why,
    // and can be fixed or removed in place.
    let text = fs::read_to_string(&path).unwrap()
        + "\n[agents.acp_harnesses.reserved]\nname = 'Reserved'\nexecutable = 'agent'\n\
           [agents.acp_harnesses.reserved.env]\nSPARK_HOME = 'reserved-sentinel'\n\
           [agents.acp_harnesses.typo]\nname = 'Typo'\nexectuable = 'agent'\n\
           [agents.acp_harnesses.wrongtype]\nname = 'Wrong Type'\nexecutable = 'agent'\nargs = '--token args-sentinel'\n";
    fs::write(&path, text).unwrap();
    let configuration = spark_storage::settings::read_execution_configuration(
        &settings.config_dir,
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    assert!(configuration.agents.acp_harnesses.contains_key("agent"));
    let misconfigured = &configuration.misconfigured_acp_harnesses;
    assert!(misconfigured["reserved"].error.contains("SPARK_HOME"));
    assert!(misconfigured["typo"]
        .error
        .contains("unknown field `exectuable`"));
    assert_eq!(misconfigured["typo"].name, "Typo");
    assert_eq!(
        misconfigured["wrongtype"].error,
        "`args` has the wrong type: expected a sequence, found string."
    );
    let view = workspace_settings(&settings).unwrap();
    assert!(!view.to_string().contains("reserved-sentinel"));
    assert_eq!(view["agents"]["validation_errors"], json!([]));
    let harnesses = &view["agents"]["acp_harnesses"];
    assert!(harnesses["reserved"]["error"]
        .as_str()
        .unwrap()
        .contains("SPARK_HOME"));
    let mut fixed = harnesses["typo"]["registration"].clone();
    fixed.as_object_mut().unwrap().remove("exectuable");
    fixed["executable"] = json!("agent");
    save("acp_harness", json!({"id": "typo", "registration": fixed})).unwrap();
    save(
        "acp_harness",
        json!({"id": "reserved", "registration": null}),
    )
    .unwrap();
    let view = workspace_settings(&settings).unwrap();
    let harnesses = view["agents"]["acp_harnesses"].as_object().unwrap();
    assert_eq!(
        harnesses.keys().collect::<Vec<_>>(),
        ["agent", "typo", "wrongtype"],
        "{harnesses:?}"
    );
    assert!(harnesses["typo"]["error"].is_null());
    assert_eq!(stored("agent"), kept);

    // An agents section that can't be read still shows each registration's
    // problem, and its repair resets only what can't be read.
    let mut agent_settings = view["agents"]["stored"].clone();
    agent_settings["native"]["agent_trace"] = json!(true);
    save("agents", agent_settings).unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("environment_inheritance = \"inherit_all\""),
        "{text}"
    );
    fs::write(
        &path,
        text.replace(
            "environment_inheritance = \"inherit_all\"",
            "environment_inheritance = \"bogus\"",
        ),
    )
    .unwrap();
    let view = workspace_settings(&settings).unwrap();
    assert!(view["agents"]["validation_errors"][0]
        .as_str()
        .unwrap()
        .contains("bogus"));
    assert!(view["agents"]["acp_harnesses"]["wrongtype"]["error"]
        .as_str()
        .unwrap()
        .contains("`args`"));
    // With every registration valid, the repair still holds none of them,
    // so no environment value reaches the client and it saves as offered.
    let mut document: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    document["agents"]["acp_harnesses"]
        .as_table_mut()
        .unwrap()
        .remove("wrongtype");
    fs::write(&path, toml::to_string(&document).unwrap()).unwrap();
    let view = workspace_settings(&settings).unwrap();
    assert!(!view.to_string().contains("token-sentinel"), "{view}");
    let repair = view["agents"]["repair_defaults"].clone();
    assert!(repair.get("acp_harnesses").is_none(), "{repair}");
    assert_eq!(repair["environment_inheritance"], "inherit_core_only");
    assert_eq!(repair["native"]["agent_trace"], true);
    save("agents", repair).unwrap();
    assert_eq!(stored("agent"), kept);
    assert_eq!(
        workspace_settings(&settings).unwrap()["agents"]["validation_errors"],
        json!([])
    );
    assert!(workspace_settings(&settings).unwrap()["agents"]["detected_acp_harnesses"].is_array());

    // Existing spark.toml files that still carry retired native-loop keys load cleanly.
    let with_retired = fs::read_to_string(&path).unwrap().replace(
        "[agents]\n",
        "[agents]\nmax_turns = 20\nmax_tool_rounds_per_input = 10\n\
         default_command_timeout_ms = 10000\nmax_command_timeout_ms = 600000\n\
         enable_loop_detection = true\nloop_detection_window = 10\nmax_subagent_depth = 1\n",
    )
        + "\n[agents.tool_output_limits]\nshell = 20000\n[agents.line_limits]\nshell = 200\n";
    fs::write(&path, with_retired).unwrap();
    let loaded = workspace_settings(&settings).unwrap();
    assert_eq!(loaded["agents"]["validation_errors"], json!([]), "{loaded}");
    assert_eq!(
        loaded["agents"]["stored"]["environment_inheritance"],
        "inherit_core_only"
    );
    assert_eq!(loaded["agents"]["stored"]["native"]["agent_trace"], true);
    assert_eq!(stored("agent"), kept);
}

#[test]
fn workspace_model_settings_require_models_for_choice_offering_harnesses() {
    let temp = tempfile::tempdir().unwrap();
    let settings = resolve_settings_with_env(
        &SettingsOverrides {
            data_dir: Some(temp.path().join("home")),
            ..Default::default()
        },
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    let path = settings.config_dir.join("spark.toml");
    let store = super::shared_store(&settings.data_dir);
    let save_workspace = |section: &str, value: Value| {
        let revision = read_settings_document(&path).unwrap().revision;
        update_workspace_settings(
            &settings,
            &store,
            serde_json::from_value(
                json!({"section": section, "expected_revision": revision, "value": value}),
            )
            .unwrap(),
        )
    };

    let fake_acp = env!("CARGO_BIN_EXE_spark-workspace-fake-acp");
    save_workspace(
        "acp_harness",
        json!({
            "id": "plain",
            "registration": {
                "name": "Plain ACP",
                "executable": fake_acp,
                "env": {"SPARK_FAKE_ACP": json!({}).to_string()},
            }
        }),
    )
    .unwrap();
    save_workspace(
        "acp_harness",
        json!({
            "id": "choosy",
            "registration": {
                "name": "Choosy ACP",
                "executable": fake_acp,
                "env": {"SPARK_FAKE_ACP": json!({
                    "config_options": [{
                        "id": "model",
                        "name": "Model",
                        "category": "model",
                        "type": "select",
                        "currentValue": "m-default",
                        "options": [{"value": "m-default", "name": "Default"}]
                    }]
                }).to_string()},
            }
        }),
    )
    .unwrap();
    spark_agent_adapter::acp::clear_discovery_cache();

    for provider in ["codex", "claude-code", "openai", "acp:choosy"] {
        assert!(
            save_workspace("models", json!({"provider": provider})).is_err(),
            "workspace models should reject {provider} without a model"
        );
        assert!(
            save_workspace(
                "models",
                json!({
                    "provider": provider,
                    "model": spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL
                })
            )
            .is_err(),
            "workspace models should reject harness-default marker for {provider}"
        );
    }

    // Choice-offering harnesses succeed with an explicit model.
    save_workspace(
        "models",
        json!({"provider": "acp:choosy", "model": "m-default"}),
    )
    .unwrap();

    // An ACP harness that offers no model choice succeeds without a model.
    save_workspace("models", json!({"provider": "acp:plain"})).unwrap();
}

#[test]
fn model_only_conversation_turn_surfaces_inherited_settings_error_without_running() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use spark_agent_adapter::{
        AgentError, AgentRequestUserInputAnswerRequest, AgentTurnBackend, AgentTurnEventSink,
        AgentTurnOutput, AgentTurnRequest,
    };
    use spark_workspace::{ConversationSettingsUpdate, ConversationTurnRequest};

    struct CountingBackend(Arc<AtomicUsize>);

    impl AgentTurnBackend for CountingBackend {
        fn run_turn(&self, request: AgentTurnRequest) -> Result<AgentTurnOutput, AgentError> {
            self.run_turn_with_event_sink(request, None)
        }

        fn run_turn_with_event_sink(
            &self,
            _request: AgentTurnRequest,
            _event_sink: Option<AgentTurnEventSink>,
        ) -> Result<AgentTurnOutput, AgentError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(AgentTurnOutput {
                final_assistant_text: Some("unexpected".into()),
                ..Default::default()
            })
        }

        fn answer_request_user_input(
            &self,
            _request: AgentRequestUserInputAnswerRequest,
        ) -> Result<AgentTurnOutput, AgentError> {
            unreachable!("no user input expected")
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let settings = resolve_settings_with_env(
        &SettingsOverrides {
            data_dir: Some(temp.path().join("home")),
            ..Default::default()
        },
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    let project = temp.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let project_path = project.to_string_lossy().into_owned();
    spark_storage::ProjectRegistry::new(&settings.data_dir)
        .register_project(&project_path)
        .unwrap();
    let path = settings.config_dir.join("spark.toml");
    let store = super::shared_store(&settings.data_dir);
    let save_acp = |script: Value| {
        let revision = read_settings_document(&path).unwrap().revision;
        update_workspace_settings(
            &settings,
            &store,
            serde_json::from_value(json!({
                "section": "acp_harness",
                "expected_revision": revision,
                "value": {
                    "id": "locked",
                    "registration": {
                        "name": "Locked ACP",
                        "executable": env!("CARGO_BIN_EXE_spark-workspace-fake-acp"),
                        "env": {"SPARK_FAKE_ACP": script.to_string()},
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
    };

    // Start with a healthy ACP harness so the conversation saves it cleanly.
    save_acp(json!({}));
    spark_agent_adapter::acp::clear_discovery_cache();

    let calls = Arc::new(AtomicUsize::new(0));
    let service = super::conversations_with_backend(
        settings.clone(),
        Arc::new(CountingBackend(calls.clone())),
    );
    service
        .update_conversation_settings(
            "conv-acp-broken",
            ConversationSettingsUpdate {
                project_path: project_path.clone(),
                expected_revision: Some("0".into()),
                provider: Some("acp:locked".into()),
                ..Default::default()
            },
        )
        .unwrap();

    // Now the ACP harness probe fails.
    save_acp(json!({
        "new_error": {
            "code": -32000,
            "message": "Authentication required: run locked login"
        }
    }));
    spark_agent_adapter::acp::clear_discovery_cache();

    // A turn that names only a model must return the inherited settings error
    // instead of falling back to the default harness and running.
    let error = service
        .execute_turn(
            "conv-acp-broken",
            ConversationTurnRequest {
                project_path: project_path.clone(),
                message: "hello".into(),
                model: Some("gpt-5.4".into()),
                ..Default::default()
            },
        )
        .expect_err("model-only turn must surface inherited ACP probe error");
    let message = error.to_string();
    assert!(
        message.contains("acp:locked")
            && message.contains("unauthenticated")
            && message.contains("Authentication required"),
        "expected ACP probe error, got: {message}"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "backend must not run when inherited settings fail to load"
    );
    let snapshot = service
        .get_snapshot("conv-acp-broken", Some(&project_path))
        .unwrap();
    assert_eq!(snapshot["turns"].as_array().unwrap().len(), 0);
    assert_eq!(snapshot["provider"], "acp:locked");
}

#[test]
fn conversation_view_probes_an_inherited_workspace_acp_default_in_the_project_work_area() {
    let temp = tempfile::tempdir().unwrap();
    let settings = resolve_settings_with_env(
        &SettingsOverrides {
            data_dir: Some(temp.path().join("home")),
            ..Default::default()
        },
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    let project = temp.path().join("project");
    fs::create_dir_all(&project).unwrap();
    let project_path = project.to_string_lossy().into_owned();
    spark_storage::ProjectRegistry::new(&settings.data_dir)
        .register_project(&project_path)
        .unwrap();
    let path = settings.config_dir.join("spark.toml");
    let store = super::shared_store(&settings.data_dir);
    let save = |section: &str, value: Value| {
        let revision = read_settings_document(&path).unwrap().revision;
        update_workspace_settings(
            &settings,
            &store,
            serde_json::from_value(
                json!({"section": section, "expected_revision": revision, "value": value}),
            )
            .unwrap(),
        )
        .unwrap();
    };
    let log = temp.path().join("acp.log");
    save(
        "acp_harness",
        json!({
            "id": "plain",
            "registration": {
                "name": "Plain ACP",
                "executable": env!("CARGO_BIN_EXE_spark-workspace-fake-acp"),
                "env": {"SPARK_FAKE_ACP": json!({"log": log}).to_string()},
            }
        }),
    );
    save("models", json!({"provider": "acp:plain"}));
    let conversations = spark_workspace::WorkspaceConversationService::new(settings.clone(), store);
    let view = |path: &str| {
        conversations
            .conversation_settings_view("probe-chat", path)
            .unwrap()["models"]
            .clone()
    };
    let probed_in = || {
        fs::read_to_string(&log)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|entry| entry["cwd"].as_str().map(std::path::PathBuf::from))
            .collect::<Vec<_>>()
    };
    let project = project.canonicalize().unwrap();

    // The inherited default is probed where the project's turns run, for
    // every spelling of the project path the registry accepts.
    for spelling in [project_path.clone(), format!("{project_path} ")] {
        let models = view(&spelling);
        assert_eq!(models["source"], "workspace", "{models}");
        assert_eq!(models["effective"]["provider"], "acp:plain", "{models}");
    }
    let probed = probed_in();
    assert!(probed.contains(&project), "{probed:?}");
    let parent = temp.path().canonicalize().unwrap();
    assert!(!probed.contains(&parent), "{probed:?}");
}
