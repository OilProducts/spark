use std::fs;
use std::path::Path;

use attractor_runtime::RunStore;
use serde_json::{json, Map, Value};
use spark_common::settings::SparkSettings;
use spark_triggers::{state, TriggerCreateRequest, TriggerService, WebhookHandleRequest};
use time::OffsetDateTime;

#[tokio::test]
async fn conversation_trigger_checks_the_project_at_activation_and_the_target_at_delivery() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let here = project(&settings, "here");
    let other = project(&settings, "other");
    let repo = spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir));
    repo.touch_conversation("elsewhere", &other).unwrap();
    repo.touch_conversation("local", &here).unwrap();
    let service = crate::triggers(settings.clone());
    let create = |id: &str| {
        service
            .create_trigger(
                serde_json::from_value(json!({
                    "project_path": here, "name": "Reminder", "source_type": "schedule",
                    "action": {"mode": "conversation", "conversation_id": id},
                    "source": {"kind":"once","run_at":"2026-06-24T09:00:00Z"}
                }))
                .unwrap(),
            )
            .unwrap()
    };
    for invalid in ["", "absent", "elsewhere"] {
        let trigger = create(invalid);
        assert!(!trigger.enabled, "{trigger:?}");
        assert!(trigger.state.activation_error.is_some());
    }
    let first = create("local");
    let second = create("local");
    assert!(first.enabled && second.enabled);
    repo.touch_conversation("deleted", &here).unwrap();
    let deleted = create("deleted");
    assert!(deleted.enabled);
    repo.delete_conversation("deleted", &here).unwrap();
    let now = at("2026-06-24T10:00:00Z");
    let outcomes = service.process_due_trigger_sources_at(now).await.unwrap();
    assert_eq!(outcomes.len(), 3);
    let failure = outcomes
        .iter()
        .find(|o| o.trigger_id == deleted.id)
        .unwrap();
    assert_eq!(failure.status, "failed");
    assert!(failure.message.contains("conversation"));
    assert!(repo.conversation_project_path("deleted").unwrap().is_none());
    assert!(
        !service
            .activate_trigger(&here, &deleted.id)
            .unwrap()
            .enabled
    );
    assert!(service
        .process_due_trigger_sources_at(now)
        .await
        .unwrap()
        .is_empty());
    let events = repo.pending_inbox_events("local").unwrap();
    assert_eq!(events.len(), 2);
    for trigger in [first, second] {
        assert!(events.iter().any(|e| e.id
            == format!("trigger:{}:2026-06-24T09:00:00Z", trigger.id)
            && e.payload["trigger_id"] == trigger.id
            && e.payload.get("message").is_none()));
    }
}

#[tokio::test]
async fn retired_trigger_targets_stay_inactive_until_explicitly_rebound() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let project = project(&settings, "here");
    let repo = spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir));
    let triggers = spark_storage::TriggerRepositories::from_settings(&settings);
    let definitions = triggers.definitions(&project).unwrap();
    fs::create_dir_all(definitions.root_dir()).unwrap();
    let states = triggers.runtime_state(&project).unwrap();
    let service = crate::triggers(settings.clone());
    let now = at("2026-06-24T10:00:00Z");

    for mode in ["mission", "role"] {
        let chat = format!("{mode}-old");
        repo.touch_conversation(&chat, &project).unwrap();
        let path = definitions.definition_path(mode).unwrap();
        let text = format!(
            r#"name = "Old reminder"
source_type = "schedule"
[action]
mode = "{mode}"
role = "old"
[source]
kind = "once"
run_at = "2026-06-24T09:00:00Z"
"#
        );
        fs::write(&path, &text).unwrap();
        let definition = definitions.get(mode).unwrap().unwrap();
        // A shared definition alone, and an installation that armed it before upgrade.
        let imported = service.get_trigger(&project, mode).unwrap();
        assert!(!imported.enabled && imported.state.activation_error.is_some());
        states
            .update(mode, |state| {
                state.enabled = true;
                state.fingerprint = Some(spark_storage::definition_fingerprint(&definition));
                state.next_run_at = Some("2026-06-24T09:00:00Z".into());
                state.mission_id = (mode == "mission").then(|| chat.clone());
            })
            .unwrap();
        let old = service.get_trigger(&project, mode).unwrap();
        assert_eq!(old.action.mode, mode);
        assert!(old.action.conversation_id.is_none());
        if mode == "mission" {
            assert_eq!(old.action.mission_id.as_ref(), Some(&chat));
        }
        assert!(!old.enabled && !old.state.enabled && old.state.next_run_at.is_none());
        assert!(old
            .state
            .activation_error
            .unwrap()
            .contains("conversation or flow"));
        assert!(service
            .process_due_trigger_sources_at(now)
            .await
            .unwrap()
            .is_empty());
        let disarmed = states.load(mode).unwrap();
        assert!(!disarmed.enabled && disarmed.activation_error.unwrap().contains("retired"));
        assert!(!service.activate_trigger(&project, mode).unwrap().enabled);
        assert!(repo.inbox_events(&chat).unwrap().is_empty());
        let patch = |action: Value| {
            service.update_trigger(
                &project,
                mode,
                spark_triggers::TriggerUpdateRequest {
                    expected_revision: old.revision.clone(),
                    enabled: Some(true),
                    action: action.as_object().cloned(),
                    ..Default::default()
                },
            )
        };
        assert!(patch(json!({"conversation_id":chat})).is_err());
        assert!(patch(json!({"mode":null,"flow_name":"example"})).is_err());
        assert!(patch(json!({"mode":"conversation"})).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        let new = patch(json!({"mode":"conversation","conversation_id":chat})).unwrap();
        assert!(new.enabled && new.state.activation_error.is_none());
        assert!(new.action.mission_id.is_none() && new.action.role.is_none());
        assert!(new.state.mission_id.is_none());
        assert!(!fs::read_to_string(path).unwrap().contains(&chat));
        assert_eq!(
            service
                .process_due_trigger_sources_at(now)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(repo.inbox_events(&chat).unwrap().len(), 1);
    }
}

#[tokio::test]
async fn workspace_source_activation_records_missing_flow_failures_without_launching_runs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project = project(&settings, "project");
    let created = TriggerService::new(settings.clone())
        .create_trigger(TriggerCreateRequest {
            project_path: project.clone(),
            name: "Missing target".to_string(),
            enabled: true,
            source_type: "schedule".to_string(),
            action: Map::from_iter([
                ("flow_name".to_string(), json!("ops/missing")),
                ("static_context".to_string(), json!({"origin": "workspace"})),
            ]),
            source: Map::from_iter([
                ("kind".to_string(), json!("once")),
                ("run_at".to_string(), json!("2026-06-24T09:00:00Z")),
            ]),
        })
        .expect("create trigger");

    let outcomes = crate::triggers(settings.clone())
        .process_due_trigger_sources_at(at("2026-06-24T10:00:00Z"))
        .await
        .expect("process source");

    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].trigger_id, created.id);
    assert_eq!(outcomes[0].status, "failed");
    assert_eq!(outcomes[0].message, "Unknown flow: ops/missing");
    assert!(outcomes[0].run_id.is_none());
    let state = load_state(&settings, &project, &created.id);
    assert_eq!(state.last_result.as_deref(), Some("failed"));
    assert_eq!(
        state.last_error.as_deref(),
        Some("Unknown flow: ops/missing")
    );
    assert_eq!(state.recent_history.len(), 1);
}

#[tokio::test]
async fn workspace_source_activation_accepts_existing_flow_and_preserves_action_payload() {
    let temp = tempfile::tempdir().expect("tempdir");
    // Canonicalize: dispatched run records hold canonical paths (macOS /var -> /private/var).
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    write_flow(&settings, "ops/run");
    let project = project(&settings, "project");
    let created = TriggerService::new(settings.clone())
        .create_trigger(TriggerCreateRequest {
            project_path: project.clone(),
            name: "Existing target".to_string(),
            enabled: true,
            source_type: "schedule".to_string(),
            action: Map::from_iter([
                ("flow_name".to_string(), json!("ops/run")),
                ("static_context".to_string(), json!({"origin": "workspace"})),
            ]),
            source: Map::from_iter([
                ("kind".to_string(), json!("once")),
                ("run_at".to_string(), json!("2026-06-24T09:00:00Z")),
            ]),
        })
        .expect("create trigger");

    let outcomes = crate::triggers(settings.clone())
        .process_due_trigger_sources_at(at("2026-06-24T10:00:00Z"))
        .await
        .expect("process source");

    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].status, "success");
    let run_id = outcomes[0].run_id.as_deref().expect("trigger run id");
    assert_eq!(outcomes[0].trigger.action.flow_name, "ops/run");
    assert_eq!(
        outcomes[0].trigger.action.static_context,
        Map::from_iter([("origin".to_string(), json!("workspace"))])
    );
    assert_eq!(
        load_state(&settings, &project, &created.id)
            .last_result
            .as_deref(),
        Some("success")
    );
    let run = RunStore::for_settings(&settings)
        .read_run_bundle(run_id)
        .expect("read trigger run")
        .expect("trigger run");
    let record = run.record.expect("run record");
    // A static trigger launches in its own project, and names its run after itself.
    assert_eq!(record.flow_name, "ops/run");
    assert_eq!(record.title.as_deref(), Some("Existing target"));
    assert_eq!(record.project_path, project);
    assert_eq!(record.working_directory, project);
    let context = run.checkpoint.expect("checkpoint").context;
    assert_eq!(
        context["context.trigger_static"],
        json!({"origin": "workspace"})
    );
    assert_eq!(
        context["context.trigger_payload"],
        json!({"scheduled_at": "2026-06-24T09:00:00Z"})
    );
    assert_eq!(
        context["context.spark_trigger"],
        json!({
            "trigger_id": created.id,
            "trigger_name": "Existing target",
            "source_type": "schedule"
        })
    );
}

#[test]
fn workspace_webhook_dispatch_records_success_and_duplicate_request_runs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/webhook");
    let project = project(&settings, "project");
    let service = crate::triggers(settings.clone());
    let created = service
        .create_trigger(TriggerCreateRequest {
            project_path: project.clone(),
            name: "Webhook launch".to_string(),
            enabled: true,
            source_type: "webhook".to_string(),
            action: Map::from_iter([
                ("flow_name".to_string(), json!("ops/webhook")),
                ("static_context".to_string(), json!({"origin": "webhook"})),
            ]),
            source: Map::new(),
        })
        .expect("create webhook trigger");
    let webhook_key = created.source["webhook_key"]
        .as_str()
        .expect("webhook key")
        .to_string();
    let webhook_secret = created.webhook_secret.expect("webhook secret");

    let first = service
        .dispatch_webhook(webhook_request(
            &webhook_key,
            &webhook_secret,
            Some("duplicate-request"),
            json!({"payload": "first"}),
        ))
        .expect("first webhook");
    let second = service
        .dispatch_webhook(webhook_request(
            &webhook_key,
            &webhook_secret,
            Some("duplicate-request"),
            json!({"payload": "second"}),
        ))
        .expect("second webhook");

    assert_eq!(first.response.trigger_id, created.id);
    assert_eq!(first.activation.status, "success");
    assert_eq!(second.activation.status, "success");
    let first_run_id = first.activation.run_id.as_deref().expect("first run id");
    let second_run_id = second.activation.run_id.as_deref().expect("second run id");
    assert_ne!(first_run_id, second_run_id);

    let state = load_state(&settings, &project, &created.id);
    assert_eq!(state.last_result.as_deref(), Some("success"));
    assert_eq!(state.recent_history.len(), 2);
    assert_eq!(
        state.recent_history[0].run_id.as_deref(),
        Some(second_run_id)
    );
    assert_eq!(
        state.recent_history[1].run_id.as_deref(),
        Some(first_run_id)
    );

    let first_run = RunStore::for_settings(&settings)
        .read_run_bundle(first_run_id)
        .expect("read first run")
        .expect("first run");
    let context = first_run.checkpoint.expect("first checkpoint").context;
    assert_eq!(
        context["context.trigger_static"],
        json!({"origin": "webhook"})
    );
    assert_eq!(
        context["context.trigger_payload"],
        json!({"payload": "first"})
    );
    assert_eq!(
        context["context.spark_trigger"],
        json!({
            "trigger_id": created.id,
            "trigger_name": "Webhook launch",
            "source_type": "webhook"
        })
    );
}

#[test]
fn workspace_webhook_launch_failures_are_state_only() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/invalid");
    let project = project(&settings, "project");
    let service = crate::triggers(settings.clone());
    let failing = service
        .create_trigger(TriggerCreateRequest {
            project_path: project.clone(),
            name: "Invalid flow".to_string(),
            enabled: true,
            source_type: "webhook".to_string(),
            action: Map::from_iter([("flow_name".to_string(), json!("ops/invalid"))]),
            source: Map::new(),
        })
        .expect("create invalid webhook");
    write_invalid_flow(&settings, "ops/invalid");
    let failing_key = failing.source["webhook_key"]
        .as_str()
        .expect("webhook key")
        .to_string();
    let failing_secret = failing.webhook_secret.expect("webhook secret");
    let failed = service
        .dispatch_webhook(webhook_request(
            &failing_key,
            &failing_secret,
            None,
            json!({"payload": "bad-flow"}),
        ))
        .expect("accepted failed dispatch");
    assert!(failed.response.ok);
    assert_eq!(failed.activation.status, "failed");
    assert!(failed.activation.run_id.is_none());
    let state = load_state(&settings, &project, &failing.id);
    assert_eq!(state.last_result.as_deref(), Some("failed"));
    assert_eq!(
        state.last_error.as_deref(),
        Some(failed.activation.message.as_str())
    );
    assert!(!state.last_error.as_deref().unwrap_or("").is_empty());
}

#[test]
fn triggers_are_created_only_in_registered_projects() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "ops/run");
    let unregistered = temp.path().join("unregistered");
    fs::create_dir_all(&unregistered).expect("project");
    let error = crate::triggers(settings)
        .create_trigger(TriggerCreateRequest {
            project_path: unregistered.to_string_lossy().into_owned(),
            name: "Nowhere".to_string(),
            enabled: true,
            source_type: "webhook".to_string(),
            action: Map::from_iter([("flow_name".to_string(), json!("ops/run"))]),
            source: Map::new(),
        })
        .expect_err("unregistered project");
    assert_eq!(
        error.detail(),
        "Triggers are created in a registered project."
    );
    assert!(!unregistered.join(".spark").exists());
}

#[test]
fn flow_event_trigger_keeps_static_context_nested() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    write_flow(&settings, "ops/run");
    let project_path = project(&settings, "project");
    let trigger = flow_event_definition(
        "flow-event",
        Map::from_iter([("context.request.problem".to_string(), json!("static P"))]),
    );
    spark_storage::TriggerRepositories::from_settings(&settings)
        .definitions(&project_path)
        .unwrap()
        .put(&trigger)
        .expect("put trigger");

    let service = crate::triggers(settings.clone());
    assert!(
        service
            .activate_trigger(&project_path, "flow-event")
            .unwrap()
            .enabled
    );
    let emit = || {
        service
            .emit_flow_event(Map::from_iter([
                ("run_id".to_string(), json!("run-1")),
                ("flow_name".to_string(), json!("ops/run")),
                ("project_path".to_string(), json!(project_path)),
                ("status".to_string(), json!("completed")),
            ]))
            .expect("emit event")
    };
    let outcomes = emit();
    // A republished terminal run launches no second flow.
    assert!(emit().is_empty());
    assert_eq!(
        RunStore::for_settings(&settings)
            .list_run_records()
            .expect("list runs")
            .len(),
        1
    );

    let run = RunStore::for_settings(&settings)
        .read_run_bundle(outcomes[0].run_id.as_deref().expect("run"))
        .expect("read run")
        .expect("run");
    let context = run.checkpoint.expect("checkpoint").context;
    assert_eq!(
        context["context.trigger_static"],
        json!({"context.request.problem": "static P"})
    );
    assert!(!context.contains_key("context.request.problem"));
    // Trigger launches belong to no conversation.
    assert!(!context.contains_key("context.spark_owner"));
}

#[tokio::test]
async fn trigger_data_supplies_the_flows_launch_inputs_and_a_missing_required_one_stops_the_launch()
{
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    crate::install_named_flow(
        &settings,
        "ops/release",
        json!({
            "schema_version": "2",
            "id": "release",
            "title": "Release Check",
            "inputs": [{"key": "context.request.version", "label": "Version", "type": "string", "required": true}],
            "nodes": {
                "start": {"kind": "start", "config": {"kind": "start"}, "routes": {"next": {"to": "done", "description": "Enter the first workflow step."}}},
                "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}}
            }
        }),
    );
    let project = project(&settings, "project");
    let create = |name: &str, static_context: Value| {
        TriggerService::new(settings.clone())
            .create_trigger(TriggerCreateRequest {
                project_path: project.clone(),
                name: name.to_string(),
                enabled: true,
                source_type: "schedule".to_string(),
                action: Map::from_iter([
                    ("flow_name".to_string(), json!("ops/release")),
                    ("static_context".to_string(), static_context),
                ]),
                source: Map::from_iter([
                    ("kind".to_string(), json!("once")),
                    ("run_at".to_string(), json!("2026-06-24T09:00:00Z")),
                ]),
            })
            .expect("create trigger")
    };
    let unset = create("Unset", json!({"branch": "main"}));
    let set = create(
        "Set",
        json!({"branch": "main", "context.request.version": "1.2.0"}),
    );

    let outcomes = crate::triggers(settings.clone())
        .process_due_trigger_sources_at(at("2026-06-24T10:00:00Z"))
        .await
        .expect("process sources");

    let outcome = |id: &str| {
        outcomes
            .iter()
            .find(|outcome| outcome.trigger_id == id)
            .expect("outcome")
    };
    let refused = outcome(&unset.id);
    assert_eq!(refused.status, "failed");
    assert_eq!(
        refused.message,
        "Release Check needs Version (context.request.version) to start. Set it on the trigger, under What each run needs."
    );
    assert!(refused.run_id.is_none());

    let launched = outcome(&set.id);
    assert_eq!(launched.status, "success");
    let run = RunStore::for_settings(&settings)
        .read_run_bundle(launched.run_id.as_deref().expect("run id"))
        .expect("read run")
        .expect("run");
    let context = run.checkpoint.expect("checkpoint").context;
    assert_eq!(context["context.request.version"], json!("1.2.0"));
    assert!(!context.contains_key("context.branch"));
    assert_eq!(
        context["context.trigger_static"],
        json!({"branch": "main", "context.request.version": "1.2.0"})
    );
}

#[test]
fn flow_event_triggers_ignore_other_projects_and_the_target_conversations_own_runs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    let other = project(&settings, "other");
    let project = project(&settings, "project");
    let service = crate::triggers(settings.clone());
    let emit = |run_id: &str, project: &str| {
        service
            .emit_flow_event(Map::from_iter([
                ("run_id".to_string(), json!(run_id)),
                ("flow_name".to_string(), json!("ops/run")),
                ("project_path".to_string(), json!(project)),
                ("status".to_string(), json!("failed")),
            ]))
            .expect("emit event")
            .into_iter()
            .map(|outcome| outcome.message)
            .collect::<Vec<_>>()
    };
    let repo = spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir));
    repo.touch_conversation("chat", &project).unwrap();
    let chat = service
        .create_trigger(
            serde_json::from_value(json!({
                "project_path": project, "name": "Outcomes", "source_type": "flow_event",
                "action": {"mode":"conversation","conversation_id":"chat"},
                "source": {"statuses":["failed"]}
            }))
            .unwrap(),
        )
        .unwrap();
    assert!(chat.enabled);
    assert!(emit("run-elsewhere", &other).is_empty());
    let mut record = attractor_core::RunRecord::new("chat-owned", &project);
    record.launch_context = Some(
        [(
            "context.spark_owner".to_string(),
            json!({"conversation_id":"chat"}),
        )]
        .into(),
    );
    RunStore::for_settings(&settings)
        .create_run(attractor_runtime::CreateRunRequest {
            record,
            ..Default::default()
        })
        .unwrap();
    assert!(emit("chat-owned", &project)
        .iter()
        .any(|m| m.contains("launched by this conversation")));
    assert!(repo.inbox_events("chat").unwrap().is_empty());
    assert_eq!(
        emit("chat-unowned", &project),
        vec!["Trigger delivered to conversation."]
    );
    assert!(emit("chat-unowned", &project).is_empty());
    assert_eq!(repo.inbox_events("chat").unwrap().len(), 1);
}

#[test]
fn hand_written_definitions_fire_only_once_activated_and_stop_when_deleted() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    write_flow(&settings, "ops/run");
    let project = project(&settings, "project");
    let definitions = spark_storage::TriggerRepositories::from_settings(&settings)
        .definitions(&project)
        .unwrap();
    definitions
        .put(&flow_event_definition("flow-event", Map::new()))
        .expect("put trigger");
    let service = crate::triggers(settings.clone());
    let emit = || {
        service
            .emit_flow_event(Map::from_iter([
                ("run_id".to_string(), json!("run-1")),
                ("flow_name".to_string(), json!("ops/run")),
                ("project_path".to_string(), json!(project)),
                ("status".to_string(), json!("completed")),
            ]))
            .expect("emit event")
            .len()
    };
    // Written outside the API, it is inactive until activated.
    assert_eq!(emit(), 0);
    assert!(
        service
            .activate_trigger(&project, "flow-event")
            .unwrap()
            .enabled
    );
    assert_eq!(emit(), 1);
    let org = spark_common::project::definitions_dir(Path::new(&project));
    fs::remove_file(org.join("triggers/flow-event.toml")).expect("remove by hand");
    assert_eq!(emit(), 0);
    // Reconciliation removed its activation: a recreated file stays inactive.
    let states = spark_storage::TriggerRepositories::from_settings(&settings)
        .runtime_state(&project)
        .unwrap();
    assert_eq!(states.get("flow-event").unwrap(), None);
    definitions
        .put(&flow_event_definition("flow-event", Map::new()))
        .expect("recreate trigger");
    assert!(!service.get_trigger(&project, "flow-event").unwrap().enabled);
}

#[test]
fn unreadable_definitions_and_projects_are_reported_and_keep_their_activation() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    write_flow(&settings, "ops/run");
    let project = project(&settings, "project");
    spark_storage::TriggerRepositories::from_settings(&settings)
        .definitions(&project)
        .unwrap()
        .put(&flow_event_definition("flow-event", Map::new()))
        .expect("put trigger");
    let service = crate::triggers(settings.clone());
    assert!(
        service
            .activate_trigger(&project, "flow-event")
            .unwrap()
            .enabled
    );
    let states = spark_storage::TriggerRepositories::from_settings(&settings)
        .runtime_state(&project)
        .unwrap();
    let armed = states.get("flow-event").unwrap().expect("activation");
    let emit = |run_id: &str| {
        service
            .emit_flow_event(Map::from_iter([
                ("run_id".to_string(), json!(run_id)),
                ("flow_name".to_string(), json!("ops/run")),
                ("project_path".to_string(), json!(project)),
                ("status".to_string(), json!("completed")),
            ]))
            .expect("emit event")
            .len()
    };

    // An invalid file is reported and cannot fire, but is not a deletion.
    let file = spark_common::project::definitions_dir(Path::new(&project))
        .join("triggers/flow-event.toml");
    let original = fs::read(&file).unwrap();
    fs::write(&file, "source_type = [").unwrap();
    assert_eq!(emit("run-1"), 0);
    let issues = service.reconcile_triggers().unwrap();
    assert!(
        issues
            .iter()
            .any(|issue| issue.trigger_id.as_deref() == Some("flow-event")),
        "{issues:?}"
    );
    assert_eq!(states.get("flow-event").unwrap(), Some(armed.clone()));

    // An unavailable project is not proof its definitions were removed.
    let moved = root.join("project-away");
    fs::rename(&project, &moved).unwrap();
    let issues = service.reconcile_triggers().unwrap();
    assert!(
        issues
            .iter()
            .any(|issue| issue.project_path == project && issue.trigger_id.is_none()),
        "{issues:?}"
    );
    assert_eq!(states.get("flow-event").unwrap(), Some(armed));

    // Restored unchanged, the definition is the same activated trigger.
    fs::rename(&moved, &project).unwrap();
    fs::write(&file, original).unwrap();
    assert!(service.reconcile_triggers().unwrap().is_empty());
    assert_eq!(emit("run-1"), 1);
}

#[test]
fn concurrent_deliveries_of_one_event_launch_once() {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    let settings = settings(&root);
    write_flow(&settings, "ops/run");
    let project = project(&settings, "project");
    spark_storage::TriggerRepositories::from_settings(&settings)
        .definitions(&project)
        .unwrap()
        .put(&flow_event_definition("flow-event", Map::new()))
        .expect("put trigger");
    let service = crate::triggers(settings.clone());
    assert!(
        service
            .activate_trigger(&project, "flow-event")
            .unwrap()
            .enabled
    );
    let event = Map::from_iter([
        ("run_id".to_string(), json!("run-1")),
        ("flow_name".to_string(), json!("ops/run")),
        ("project_path".to_string(), json!(project)),
        ("status".to_string(), json!("completed")),
    ]);
    let launched: usize = std::thread::scope(|scope| {
        let deliveries = (0..4)
            .map(|_| scope.spawn(|| service.emit_flow_event(event.clone()).unwrap().len()))
            .collect::<Vec<_>>();
        deliveries.into_iter().map(|d| d.join().unwrap()).sum()
    });
    assert_eq!(launched, 1);
    assert_eq!(
        RunStore::for_settings(&settings)
            .list_run_records()
            .unwrap()
            .len(),
        1
    );
}

fn write_flow(settings: &SparkSettings, name: &str) {
    crate::install_named_flow(
        settings,
        name,
        json!({
            "schema_version": "2",
            "id": "workspace-trigger",
            "nodes": {
                "start": {"kind": "start", "config": {"kind": "start"}, "routes": {"next": {"to": "done", "description": "Enter the first workflow step."}}},
                "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}}
            }
        }),
    );
}

fn flow_event_definition(
    id: &str,
    static_context: Map<String, Value>,
) -> spark_storage::TriggerDefinition {
    spark_storage::TriggerDefinition {
        revision: String::new(),
        project_path: String::new(),
        id: id.to_string(),
        name: id.to_string(),
        protected: false,
        source_type: "flow_event".to_string(),
        action: spark_storage::TriggerAction {
            mission_id: None,
            conversation_id: None,
            message: None,
            role: None,
            mode: "static".to_string(),
            flow_name: "ops/run".to_string(),
            static_context,
        },
        source: Map::from_iter([
            ("flow_name".to_string(), json!("ops/run")),
            ("statuses".to_string(), json!(["completed"])),
        ]),
        created_at: "2026-06-24T08:00:00Z".to_string(),
        updated_at: "2026-06-24T08:00:00Z".to_string(),
    }
}

fn write_invalid_flow(settings: &SparkSettings, name: &str) {
    let path = settings.bundled_dir().join("flows").join(name);
    fs::create_dir_all(&path).expect("flow dir");
    fs::write(
        path.join("flow.md"),
        "---\ntype: Flow\nid: broken\nnodes: [\n---\n",
    )
    .expect("invalid flow");
}

fn webhook_request(
    key: &str,
    secret: &str,
    request_id: Option<&str>,
    payload: Value,
) -> WebhookHandleRequest {
    WebhookHandleRequest {
        webhook_key: key.to_string(),
        webhook_secret: secret.to_string(),
        request_id: request_id.map(str::to_string),
        payload: payload.as_object().cloned().unwrap_or_default(),
    }
}

fn at(value: &str) -> OffsetDateTime {
    std::time::SystemTime::from(state::parse_iso_datetime(Some(value)).expect("timestamp")).into()
}

fn load_state(settings: &SparkSettings, project: &str, id: &str) -> spark_storage::TriggerState {
    spark_storage::TriggerRepositories::from_settings(settings)
        .runtime_state(project)
        .unwrap()
        .load(id)
        .expect("load trigger state")
}

/// A registered project.
fn project(settings: &SparkSettings, name: &str) -> String {
    let project = settings.data_dir.parent().unwrap().join(name);
    fs::create_dir_all(&project).expect("project dir");
    spark_storage::ProjectRegistry::new(settings.data_dir.clone())
        .ensure_project_paths(&project.to_string_lossy())
        .expect("register project")
        .project_path
}

fn settings(root: &Path) -> SparkSettings {
    let settings = SparkSettings {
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
    };
    let config_path = settings.config_dir.join("spark.toml");
    if !config_path.exists() {
        fs::create_dir_all(&settings.config_dir).expect("config dir");
        fs::write(
            &config_path,
            "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
        )
        .expect("write default models");
    }
    settings
}
