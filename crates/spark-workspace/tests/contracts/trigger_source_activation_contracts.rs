use std::fs;
use std::path::Path;

use serde_json::{json, Map, Value};
use spark_common::settings::SparkSettings;
use spark_triggers::{state, TriggerCreateRequest};
use time::OffsetDateTime;

#[tokio::test]
async fn board_reply_triggers_follow_one_project_topic_and_skip_the_author() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let here = project(&settings, "here");
    let other = project(&settings, "other");
    let store = crate::shared_store(&settings.data_dir);
    let db = store.database();
    let repo = spark_storage::ConversationRepository::new(store.clone());
    let service = crate::triggers(settings);
    for chat in ["reader", "writer"] {
        repo.touch_conversation(chat, &here).unwrap();
    }
    let topic = db
        .create_board_topic(&here, "user", "Updates", "Opening body")
        .unwrap();
    let another = db
        .create_board_topic(&here, "user", "Other", "Other body")
        .unwrap();
    let foreign = db
        .create_board_topic(&other, "user", "Elsewhere", "Private")
        .unwrap();
    let follow = |chat: &str, id: i64, enabled: bool| {
        service.create_trigger(
            serde_json::from_value(json!({
                "project_path": here, "name": "Follow", "enabled": enabled,
                "source_type": "board_reply", "source": {"topic_id": id},
                "action": {"mode":"conversation","conversation_id":chat}
            }))
            .unwrap(),
        )
    };
    assert!(follow("reader", 0, false).is_err());
    for id in [foreign, 999] {
        let invalid = follow("reader", id, true).unwrap();
        assert!(!invalid.enabled);
        assert!(invalid.state.activation_error.unwrap().contains("topic"));
    }
    let reader = follow("reader", topic, true).unwrap();
    assert!(reader.enabled && reader.state.next_run_at.is_none());
    assert!(follow("writer", topic, true).unwrap().enabled);
    assert!(follow("reader", another, true).unwrap().enabled);
    assert!(!follow("reader", topic, false).unwrap().enabled);
    let reply = db
        .reply_to_board_topic(&here, topic, "blue-bird", "Reply body")
        .unwrap()
        .unwrap();
    let dispatch = |project: &str| {
        service
            .dispatch_board_reply(project, topic, reply, Some("writer"), "blue-bird")
            .unwrap()
    };
    assert!(dispatch(&other).is_empty());
    let outcomes = dispatch(&here);
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].trigger_id, reader.id);
    assert_eq!(outcomes[0].status, "success");
    dispatch(&here);
    assert!(service
        .process_due_trigger_sources()
        .await
        .unwrap()
        .0
        .is_empty());
    assert!(repo.inbox_events("writer").unwrap().is_empty());
    let events = repo.inbox_events("reader").unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].id,
        format!("trigger:{}:board_reply:{reply}", reader.id)
    );
    assert_eq!(events[0].kind, "trigger.fired");
    assert_eq!(
        events[0].payload,
        json!({
            "trigger_id": reader.id, "trigger_name": "Follow", "source_type": "board_reply",
            "source_payload": {"topic_id": topic, "reply_id": reply, "author": "blue-bird"}
        })
    );

    let next = db
        .reply_to_board_topic(&here, topic, "user", "Next reply")
        .unwrap()
        .unwrap();
    let outcomes = service
        .dispatch_board_reply(&here, topic, next, None, "user")
        .unwrap();
    assert_eq!(outcomes.len(), 2);
    assert_eq!(repo.inbox_events("reader").unwrap().len(), 2);
    assert_eq!(repo.inbox_events("writer").unwrap().len(), 1);
}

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

    for mode in ["mission", "role", "static"] {
        let chat = format!("{mode}-old");
        repo.touch_conversation(&chat, &project).unwrap();
        let path = definitions.definition_path(mode).unwrap();
        let text = format!(
            r#"name = "Old reminder"
source_type = "schedule"
[action]
mode = "{mode}"
role = "old"
flow_name = "old"
static_context_json = '{{"retired":true}}'
[source]
kind = "once"
run_at = "2026-06-24T09:00:00Z"
"#
        );
        // Historic flow actions omitted the default mode.
        let text = text.replace("mode = \"static\"\n", "");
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
        assert!(old.state.activation_error.unwrap().contains("conversation"));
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
        assert!(new.action.static_context.is_empty() && new.action.flow_name.is_empty());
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

#[test]
fn triggers_are_created_only_in_registered_projects() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let unregistered = temp.path().join("unregistered");
    fs::create_dir_all(&unregistered).expect("project");
    let error = crate::triggers(settings)
        .create_trigger(TriggerCreateRequest {
            project_path: unregistered.to_string_lossy().into_owned(),
            name: "Nowhere".to_string(),
            enabled: true,
            source_type: "webhook".to_string(),
            action: Map::from_iter([("mode".into(), json!("conversation"))]),
            source: Map::new(),
        })
        .expect_err("unregistered project");
    assert_eq!(
        error.detail(),
        "Triggers are created in a registered project."
    );
    assert!(!unregistered.join(".spark").exists());
}

fn at(value: &str) -> OffsetDateTime {
    std::time::SystemTime::from(state::parse_iso_datetime(Some(value)).expect("timestamp")).into()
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

#[test]
fn board_follow_activation_and_paged_delivery_recheck_private_state() {
    use spark_storage::{BoardBinding, TriggerRepositories};
    use spark_triggers::TriggerService;
    use spark_workspace::{triggers::BoardPoll, WorkspaceError};

    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let here = project(&settings, "here");
    let store = crate::shared_store(&settings.data_dir);
    let db = store.database();
    let chats = spark_storage::ConversationRepository::new(store.clone());
    chats.touch_conversation("reader", &here).unwrap();
    let handle = chats.find_conversation_handle("reader").unwrap().unwrap();
    let me = format!("{handle}@{}", store.environment_id());
    let topic = db
        .create_board_topic(&here, "user", "Topic", "Opening")
        .unwrap();
    let service = crate::triggers(settings.clone());
    let states = TriggerRepositories::from_settings(&settings)
        .runtime_state(&here)
        .unwrap();
    let follow = || {
        let request = json!({
            "project_path": here, "name": "Updates", "source_type": "board_reply",
            "source": {"topic_id": topic}, "action": {"mode":"conversation","conversation_id":"reader"}
        });
        service
            .create_trigger(serde_json::from_value(request).unwrap())
            .unwrap()
            .id
    };
    let first = follow();
    let second = follow();
    // A pre-join release only stored a fingerprint and a chat binding.
    states
        .update(&first, |s| s.board_generation = None)
        .unwrap();
    let host = BoardBinding {
        environment_id: "linked".into(),
        project_path: "/host".into(),
    };
    let join = || assert!(db.set_board_binding(&here, None, Some(&host)).unwrap());
    let leave = || assert!(db.set_board_binding(&here, Some(&host), None).unwrap());
    join();
    for id in [&first, &second] {
        let trigger = service.get_trigger(&here, id).unwrap();
        assert!(!trigger.enabled && trigger.state.activation_error.unwrap().contains("board"));
    }
    let triggers = TriggerService::new(settings.clone());
    let stale = triggers
        .activate_trigger_with(&here, &first, |_| {
            leave();
            join();
            Ok(Some((host.clone(), 5)))
        })
        .unwrap();
    assert!(!stale.enabled);
    let arm = |id: &str, cursor| {
        let trigger = triggers
            .activate_trigger_with(&here, id, |_| Ok(Some((host.clone(), cursor))))
            .unwrap();
        assert!(trigger.enabled);
        assert!(!serde_json::to_string(&trigger)
            .unwrap()
            .contains("board_cursor"));
    };
    arm(&first, 5);
    arm(&second, 7);
    // Re-saving an active follow must not discard replies still awaiting delivery.
    arm(&first, 10);
    assert!(service
        .dispatch_board_reply(&here, topic, 6, None, "user")
        .unwrap()
        .is_empty());
    let poll = || {
        let mut pending = BoardPoll::pending(&settings).unwrap();
        assert_eq!(pending.len(), 1);
        pending.pop().unwrap()
    };
    let cursor = |id: &str| states.load(id).unwrap().board_cursor.unwrap();
    let failed = service
        .finish_board_poll(
            poll(),
            Err(WorkspaceError::ServiceUnavailable("offline".into())),
        )
        .unwrap();
    assert_eq!(failed.len(), 2);
    assert_eq!((cursor(&first), cursor(&second)), (5, 7));
    let page = json!({"topic":{"id":topic,"last_id":10},"has_more":true,
        "replies":[{"id":6,"author":"user"},{"id":7,"author":me},{"id":8,"author":me}]});
    let retry = poll();
    service.finish_board_poll(poll(), Ok(page.clone())).unwrap();
    assert_eq!((cursor(&first), cursor(&second)), (8, 8));
    let events = chats.inbox_events("reader").unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["source_payload"]["reply_id"], 6);
    assert_eq!(events[0].source, first);
    let next = json!({"topic":{"id":topic,"last_id":10},"has_more":false,
        "replies":[{"id":9,"author":"user"},{"id":10,"author":"user"}]});
    let restarted = crate::triggers(settings.clone());
    restarted.finish_board_poll(poll(), Ok(next)).unwrap();
    restarted.finish_board_poll(retry, Ok(page)).unwrap();
    assert_eq!((cursor(&first), cursor(&second)), (10, 10));
    assert_eq!(chats.inbox_events("reader").unwrap().len(), 2);

    // Fail the insert after the transaction has tentatively advanced the cursor.
    db.write_connection(|conn| {
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_wake BEFORE INSERT ON inbox_events
                             BEGIN SELECT RAISE(ABORT,'inbox unavailable'); END;",
        )?;
        Ok(())
    })
    .unwrap();
    let page = json!({"topic":{"id":topic,"last_id":11},"has_more":false,
        "replies":[{"id":11,"author":"user"}]});
    let failed = service.finish_board_poll(poll(), Ok(page.clone())).unwrap();
    assert_eq!(failed.len(), 2);
    assert!(failed
        .iter()
        .all(|o| o.status == "failed" && o.trigger.state.last_error.is_some()));
    assert_eq!((cursor(&first), cursor(&second)), (10, 10));
    db.write_connection(|conn| {
        conn.execute_batch("DROP TRIGGER fail_wake")?;
        Ok(())
    })
    .unwrap();

    let stale = poll();
    leave();
    join();
    arm(&first, 10);
    assert!(service
        .finish_board_poll(stale, Ok(page.clone()))
        .unwrap()
        .is_empty());
    assert_eq!(cursor(&first), 10);
    assert_eq!(chats.inbox_events("reader").unwrap().len(), 2);
    service.finish_board_poll(poll(), Ok(page)).unwrap();
    assert_eq!(cursor(&first), 11);
    assert_eq!(chats.inbox_events("reader").unwrap().len(), 3);
}
