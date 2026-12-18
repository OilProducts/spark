//! Chat-owned run reports, questions and recovery.
use super::*;
use spark_workspace::FlowRunRequestCreateByHandleRequest;

fn wait_terminal(settings: &SparkSettings, run_id: &str) -> String {
    let store = attractor_runtime::RunStore::for_settings(settings);
    let mut status = String::new();
    wait_for(&format!("run {run_id}"), || {
        let paths = store.find_run_root(run_id).unwrap();
        status = paths
            .as_ref()
            .and_then(|paths| store.read_run_record(paths).unwrap())
            .map(|record| attractor_runtime::normalize_run_status(&record.status))
            .unwrap_or_default();
        let pending = paths
            .and_then(|paths| store.read_result(&paths).unwrap())
            .is_none_or(|result| result.state == "pending");
        ["completed", "failed", "canceled", "validation_error"].contains(&status.as_str())
            && !pending
    });
    status
}

#[test]
fn a_chat_receives_its_own_run_result_once() {
    let harness = Harness::new();
    crate::install_named_flow(&harness.settings, "ops/review", simple_flow());
    seed_conversation(&harness.settings, &harness.project, "conversation-task");
    let response = crate::conversations(harness.settings.clone())
        .create_flow_run_request_by_handle(
            "amber-anchor",
            FlowRunRequestCreateByHandleRequest {
                flow_name: "ops/review".into(),
                summary: "Execute work".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let run_id = response["run_id"].as_str().unwrap();
    assert_eq!(response["conversation_id"], "conversation-task");
    crate::assert_owned(&harness.settings, run_id, "conversation-task");
    wait_terminal(&harness.settings, run_id);
    // A fast run can already have been reconciled during launch registration.
    crate::deliver_run_events(&harness.settings, run_id);
    harness.wait_prompt(
        "conversation-task",
        &format!("[event {run_id}:completed from {run_id}]"),
    );
    assert!(!crate::deliver_run_events(&harness.settings, run_id));
    assert_eq!(harness.requests().len(), 1);
    harness.agent.release(1);
}

#[test]
fn question_ids_are_scoped_to_owning_runs_across_descendants_and_roots() {
    let harness = Harness::new();
    let chat = "chat";
    harness.chat(chat, &harness.project);
    harness.agent.release(4);
    let store = attractor_runtime::RunStore::for_settings(&harness.settings);
    for root in ["root-a", "root-b"] {
        crate::owned_run(&harness.settings, &harness.project, chat, root, "running");
    }
    for (index, (id, root)) in [
        ("child-a", "root-a"),
        ("child-b", "root-a"),
        ("root-a", "root-a"),
        ("root-b", "root-b"),
    ]
    .into_iter()
    .enumerate()
    {
        if id != root {
            let mut record = attractor_core::RunRecord::new(id, &harness.project);
            record.parent_run_id = Some(root.into());
            record.root_run_id = Some(root.into());
            record.status = "waiting".into();
            store
                .create_run(attractor_runtime::CreateRunRequest {
                    record,
                    ..Default::default()
                })
                .unwrap();
        }
        let paths = store.find_run_root(id).unwrap().unwrap();
        store
            .append_event(
                &paths,
                attractor_runtime::human_gate_pending_event(
                    id,
                    "gate-0",
                    "gate",
                    "work",
                    "Proceed?",
                    None,
                    vec![],
                ),
            )
            .unwrap();
        crate::deliver_run_events(&harness.settings, id);
        let prompt = harness
            .wait_prompt(chat, &format!("[event question:{id}:gate-0 "))
            .prompt;
        assert!(prompt.contains(&format!("\"run_id\":\"{id}\"")), "{prompt}");
        assert!(prompt.contains("\"question_id\":\"gate-0\""), "{prompt}");
        assert!(!crate::deliver_run_events(&harness.settings, id));
        assert!(!crate::deliver_run_events(&harness.settings, root));
        assert_eq!(
            harness.repository().inbox_events(chat).unwrap().len(),
            index + 1
        );
    }
}

#[test]
fn terminal_roots_with_unanswered_descendant_gates_ignore_obsolete_questions() {
    for status in ["canceled", "failed", "validation_error", "completed"] {
        let harness = Harness::new();
        let chat = "chat";
        harness.chat(chat, &harness.project);
        harness.agent.release(2);
        crate::owned_run(&harness.settings, &harness.project, chat, "root", "running");
        let store = attractor_runtime::RunStore::for_settings(&harness.settings);
        let mut record = attractor_core::RunRecord::new("child", &harness.project);
        record.parent_run_id = Some("root".into());
        record.root_run_id = Some("root".into());
        record.status = "waiting".into();
        let child = store
            .create_run(attractor_runtime::CreateRunRequest {
                record,
                ..Default::default()
            })
            .unwrap();
        store
            .append_event(
                &child,
                attractor_runtime::human_gate_pending_event(
                    "child",
                    "gate-0",
                    "gate",
                    "work",
                    "Proceed?",
                    None,
                    vec![],
                ),
            )
            .unwrap();
        crate::deliver_run_events(&harness.settings, "child");
        assert_eq!(
            harness.repository().inbox_runs(chat).unwrap()[0].status,
            "waiting"
        );
        let root = store.find_run_root("root").unwrap().unwrap();
        let mut record = store.read_run_record(&root).unwrap().unwrap();
        record.status = status.into();
        store.write_run_record(&root, &record).unwrap();
        let mut result = attractor_core::RunResult::pending("root", status);
        result.state = "completed".into();
        store.write_result(&root, &result).unwrap();
        // A gate first observed after termination must not create another actionable question.
        store
            .append_event(
                &child,
                attractor_runtime::human_gate_pending_event(
                    "child",
                    "gate-1",
                    "gate",
                    "work",
                    "Obsolete question",
                    None,
                    vec![],
                ),
            )
            .unwrap();
        crate::deliver_run_events(&harness.settings, "child");
        assert_eq!(
            harness.repository().inbox_runs(chat).unwrap()[0].status,
            status
        );
        let events = harness.repository().inbox_events(chat).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].id, "question:child:gate-0");
        assert_eq!(events[1].id, format!("root:{status}"));
        assert!(!crate::deliver_run_events(&harness.settings, "root"));
    }
}

#[test]
fn descendant_questions_trigger_deduplicated_turns_and_recover_after_external_answers() {
    let harness = Harness::new();
    let chat = "chat";
    harness.chat(chat, &harness.project);
    harness.agent.release(2);
    crate::owned_run(&harness.settings, &harness.project, chat, "root", "running");
    let store = attractor_runtime::RunStore::for_settings(&harness.settings);
    for (id, parent) in [("child", "root"), ("grandchild", "child")] {
        let mut record = attractor_core::RunRecord::new(id, &harness.project);
        record.parent_run_id = Some(parent.into());
        record.root_run_id = Some("root".into());
        record.status = "running".into();
        store
            .create_run(attractor_runtime::CreateRunRequest {
                record,
                ..Default::default()
            })
            .unwrap();
    }
    let paths = store.find_run_root("grandchild").unwrap().unwrap();
    let options =
        vec![json!({"label":"Ship it", "value":"ship", "description":"Publish the result"})];
    store
        .append_event(
            &paths,
            attractor_runtime::human_gate_pending_event(
                "grandchild",
                "q-1",
                "approval",
                "work",
                "Ready to publish?",
                None,
                options.clone(),
            ),
        )
        .unwrap();
    crate::deliver_run_events(&harness.settings, "grandchild");
    let request = harness.wait_prompt(chat, "Ready to publish?");
    crate::deliver_run_events(&harness.settings, "grandchild");
    crate::deliver_run_events(&harness.settings, "root");
    assert_eq!(harness.repository().inbox_events(chat).unwrap().len(), 1);
    assert_eq!(
        harness.repository().inbox_runs(chat).unwrap()[0].status,
        "waiting"
    );
    let prompt = &request.prompt;
    for content in [
        "q-1",
        "grandchild",
        "root",
        "approval",
        "Ready to publish?",
        "Ship it",
        "ship",
        "Publish the result",
    ] {
        assert!(prompt.contains(content), "missing {content}: {prompt}");
    }
    let frame = request.metadata[AGENT_INSTRUCTIONS_METADATA_KEY].to_string();
    assert!(frame.contains("Never guess an answer"));
    assert!(frame.contains("relay their reply"));
    let response = attractor_api::AttractorApiService::new(harness.settings.clone())
        .answer_pipeline_question(
            "grandchild",
            "q-1",
            serde_json::from_value(json!({"selected_value":"ship"})).unwrap(),
        );
    assert_eq!(response.status_code, 200);
    crate::deliver_run_events(&harness.settings, "grandchild");
    assert_eq!(
        harness.repository().inbox_runs(chat).unwrap()[0].status,
        "running"
    );
    assert_eq!(harness.repository().inbox_events(chat).unwrap().len(), 1);
    let root = store.find_run_root("root").unwrap().unwrap();
    let mut record = store.read_run_record(&root).unwrap().unwrap();
    record.status = "completed".into();
    store.write_run_record(&root, &record).unwrap();
    let mut result = attractor_core::RunResult::pending("root", "completed");
    result.state = "completed".into();
    store.write_result(&root, &result).unwrap();
    crate::deliver_run_events(&harness.settings, "root");
    harness.wait_prompt(chat, "ended completed");
}

#[test]
fn answering_a_live_child_gate_resumes_the_run_tree() {
    let harness = Harness::new();
    crate::install_named_flow(
        &harness.settings,
        "work/parent",
        json!({
            "schema_version":"2", "id":"parent",
            "nodes": {
                "start":{"kind":"start","config":{"kind":"start"},
                    "routes":{"next":{"to":"child","description":"Enter the first workflow step."}}},
                "child":{"kind":"subflow",
                    "config":{"kind":"subflow","flow_ref":"child","results":{"completed":"child_completed"}},
                    "routes":{"child_completed":{"to":"done","description":"The child flow completed."}}},
                "done":{"kind":"exit","config":{"kind":"exit","result":{"name":"completed","outcome":"success"}}}
            }
        }),
    );
    crate::install_named_flow(
        &harness.settings,
        "work/child",
        json!({
            "schema_version":"2", "id":"child",
            "nodes": {
                "start":{"kind":"start","config":{"kind":"start"},
                    "routes":{"next":{"to":"gate","description":"Enter the first workflow step."}}},
                "gate":{"kind":"human_gate","config":{"kind":"human_gate","prompt":"Proceed?"},
                    "routes":{"proceed":{"to":"done","label":"Proceed","description":"The human chose to proceed."}}},
                "done":{"kind":"exit","config":{"kind":"exit","result":{"name":"completed","outcome":"success"}}}
            }
        }),
    );
    let chat = "chat";
    seed_conversation(&harness.settings, &harness.project, chat);
    let handle = harness.handle(chat);
    harness.agent.release(2);
    let launched = crate::conversations_with_factory(
        harness.settings.clone(),
        Arc::new(|| attractor_runtime::RuntimeHandlerRunner::new().with_blocking_human_gates()),
    )
    .create_flow_run_request_by_handle(
        &handle,
        FlowRunRequestCreateByHandleRequest {
            flow_name: "work/parent".into(),
            summary: "Handle child gate".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let root = launched["run_id"].as_str().unwrap().to_string();
    let api = attractor_api::AttractorApiService::new(harness.settings.clone());
    let mut question = Value::Null;
    wait_for("child question", || {
        let bundle = attractor_runtime::RunStore::for_settings(&harness.settings)
            .read_run_bundle(&root)
            .unwrap()
            .unwrap();
        assert!(
            !bundle.record.as_ref().is_some_and(|r| r.status == "failed"),
            "{:?}",
            bundle.record
        );
        question = api.list_pipeline_questions(&root).body["questions"][0].clone();
        !question.is_null()
    });
    let child = question["run_id"].as_str().unwrap();
    assert_ne!(child, root);
    crate::deliver_run_events(&harness.settings, child);
    assert_eq!(
        harness.repository().inbox_runs(chat).unwrap()[0].status,
        "waiting"
    );
    harness.wait_prompt(chat, "Proceed?");
    let response = api.answer_pipeline_question(
        child,
        question["question_id"].as_str().unwrap(),
        serde_json::from_value(json!({"selected_value":"proceed"})).unwrap(),
    );
    assert_eq!(response.status_code, 200);
    wait_for("the child to leave waiting", || {
        crate::deliver_run_events(&harness.settings, child);
        harness.repository().inbox_runs(chat).unwrap()[0].status != "waiting"
    });
    assert_eq!(wait_terminal(&harness.settings, child), "completed");
    assert_eq!(wait_terminal(&harness.settings, &root), "completed");
    crate::deliver_run_events(&harness.settings, &root);
    harness.wait_prompt(chat, "ended completed");
}

#[test]
fn recovery_delivers_a_missing_terminal_report_once() {
    let harness = Harness::new();
    let conversation = "chat";
    harness.chat(conversation, &harness.project);
    harness.agent.release(1);
    let repository = harness.repository();
    crate::owned_run(
        &harness.settings,
        &harness.project,
        conversation,
        "run-lost",
        "failed",
    );
    // Recovery also handles a failed run whose result was still pending at shutdown.
    assert!(!crate::deliver_run_events(&harness.settings, "run-lost"));
    crate::recover(&harness.settings);
    let report = harness.wait_prompt(conversation, "run-lost");
    assert_eq!(
        crate::batch_events(&report.prompt),
        [seeded("run-lost", "ended failed")]
    );
    assert_eq!(
        repository.inbox_runs(conversation).unwrap()[0].status,
        "failed"
    );
    assert!(!crate::deliver_run_events(&harness.settings, "run-lost"));
    assert_eq!(repository.inbox_events(conversation).unwrap().len(), 1);
}

#[test]
fn restarts_keep_trimmed_runs_out_of_the_roster_and_restore_missing_ones_in_launch_order() {
    let harness = Harness::new();
    let conversation = "chat";
    harness.chat(conversation, &harness.project);
    harness.agent.release(100);
    let repository = harness.repository();
    let store = attractor_runtime::RunStore::for_settings(&harness.settings);
    let launch = |run_id: &str| {
        let mut record = attractor_core::RunRecord::new(run_id, &harness.project);
        record.flow_name = "work/seeded".into();
        record.status = "running".into();
        record.started_at = attractor_runtime::utc_timestamp();
        record.launch_context = Some(
            [(
                "context.spark_owner".to_string(),
                json!({ "conversation_id": conversation }),
            )]
            .into(),
        );
        store
            .create_run(attractor_runtime::CreateRunRequest {
                record,
                ..Default::default()
            })
            .unwrap()
    };
    // Simulate a previously trimmed roster, as found on upgrade.
    let mut lost_started_at = String::new();
    for index in 0..4 {
        if index == 3 {
            lost_started_at = attractor_runtime::utc_timestamp();
        }
        let run = format!("run-{index:02}");
        let paths = launch(&run);
        repository
            .register_inbox_run(conversation, &run, "work/seeded", "Seeded work")
            .unwrap();
        let mut record = store.read_run_record(&paths).unwrap().unwrap();
        record.status = "completed".into();
        store.write_run_record(&paths, &record).unwrap();
        store
            .write_result(
                &paths,
                &attractor_core::RunResult::unavailable(&run, "completed"),
            )
            .unwrap();
        assert!(crate::deliver_run_events(&harness.settings, &run));
    }
    wait_for("every report consumed", || {
        repository
            .pending_inbox_events(conversation)
            .unwrap()
            .is_empty()
            && crate::conversations(harness.settings.clone())
                .get_snapshot(conversation, Some(&harness.project))
                .unwrap()["turns"]
                .as_array()
                .unwrap()
                .iter()
                .all(|turn| turn["status"] == "complete")
    });
    let roster = |repository: &spark_storage::ConversationRepository| {
        repository
            .inbox_runs(conversation)
            .unwrap()
            .into_iter()
            .map(|run| run.run_id)
            .collect::<Vec<_>>()
    };
    repository.trim_inbox_runs(conversation, 2).unwrap();
    let kept: Vec<String> = (2..4).map(|index| format!("run-{index:02}")).collect();
    assert_eq!(roster(&repository), kept);
    // A run launched between run-02 and run-03 that a crash left out of the
    // roster, still running.
    let lost = launch("run-lost");
    let mut record = store.read_run_record(&lost).unwrap().unwrap();
    record.started_at = lost_started_at;
    store.write_run_record(&lost, &record).unwrap();
    let turns = harness.agent.requests.lock().unwrap().len();
    let mut expected = kept.clone();
    expected.insert(1, "run-lost".to_string());
    for _ in 0..2 {
        crate::recover(&harness.settings);
        assert_eq!(roster(&repository), expected);
        assert_eq!(repository.inbox_events(conversation).unwrap().len(), 4);
        assert_eq!(harness.agent.requests.lock().unwrap().len(), turns);
    }
    assert!(repository
        .inbox_runs(conversation)
        .unwrap()
        .iter()
        .any(|run| run.run_id == "run-lost" && run.in_flight()));
}
