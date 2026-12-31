use std::path::{Path, PathBuf};

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::ProjectRegistry;
use tower::ServiceExt;

#[tokio::test]
async fn chat_mutations_require_an_existing_chat_and_reject_agents() {
    use super::environment_auth_route_contracts::agent_request;
    use spark_agent_adapter::AgentSession;
    use spark_workspace::live::conversations_changes_envelope;

    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    crate::shared_store(&settings.data_dir)
        .ensure_project_paths("/project")
        .unwrap();
    let app = crate::store_app_default(settings.clone());
    let store = crate::shared_store(&settings.data_dir);
    let repo = spark_storage::ConversationRepository::new(store.clone());
    repo.touch_conversation("chat", "/project").unwrap();
    let path = "/workspace/api/conversations/chat/inbox";
    let pause = json!({"paused": true});
    let pin = json!({"instructions":"Keep a daily log."});
    let (_, peer) = super::environment_auth_route_contracts::pair_token(&app, "peer").await;
    let mutations = [
        ("PUT", "inbox", pause.clone()),
        ("PUT", "instructions", pin),
        (
            "PUT",
            "title",
            json!({"project_path":"/project","title":"Mine"}),
        ),
        ("POST", "fork", json!({"project_path":"/project"})),
    ];
    let agent = store
        .agent_tokens
        .token(AgentSession::Conversation("chat".into()))
        .unwrap();
    for (method, field, body) in &mutations {
        agent_request(
            &app,
            &agent,
            method,
            &format!("/workspace/api/conversations/chat/{field}"),
            body.clone(),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    for invalid in [
        json!({}),
        json!({"paused":"yes"}),
        json!({"paused":true,"extra":0}),
    ] {
        assert_eq!(
            request_json(app.clone(), "PUT", path, Some(invalid))
                .await
                .0,
            StatusCode::BAD_REQUEST
        );
    }
    let service = crate::conversations(settings.clone());
    let generation = store.database().generation();
    for paused in [true, false] {
        let before = service.watermark().unwrap();
        let body = json!({"paused": paused});
        let (status, result, _) = request_json(app.clone(), "PUT", path, Some(body.clone())).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result, body);
        let (live, _) = conversations_changes_envelope(&service, None, generation, before).unwrap();
        assert_eq!(
            live.payload["rows"][0]["payload"]["metadata"]["inbox_paused"],
            paused
        );
        for url in [
            "/workspace/api/projects/conversations",
            "/workspace/api/conversations/chat?project_path=/project",
        ] {
            let (status, page, _) = request_json(app.clone(), "GET", url, None).await;
            assert_eq!(status, StatusCode::OK, "{page}");
            assert_eq!(
                page["rows"][0]["payload"]["metadata"]["inbox_paused"],
                paused
            );
        }
    }
    for (method, field, body) in &mutations {
        agent_request(
            &app,
            &peer,
            method,
            &format!("/workspace/api/conversations/chat/{field}"),
            body.clone(),
            StatusCode::OK,
        )
        .await;
    }
    agent_request(
        &app,
        &peer,
        "PUT",
        path,
        json!({"paused":false}),
        StatusCode::OK,
    )
    .await;
    crate::seed_historical_run_node(&settings.data_dir, "node", "/project", None);
    repo.delete_conversation("chat", "/project").unwrap();
    for (id, expected) in [
        ("chat", StatusCode::NOT_FOUND),
        ("unknown", StatusCode::NOT_FOUND),
        ("node", StatusCode::CONFLICT),
    ] {
        for (method, field, body) in &mutations {
            let url = format!("/workspace/api/conversations/{id}/{field}");
            assert_eq!(
                request_json(app.clone(), method, &url, Some(body.clone()))
                    .await
                    .0,
                expected
            );
        }
    }
}

#[tokio::test]
async fn explicit_title_survives_late_generation_even_for_derived_and_default_titles() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let app = crate::store_app_default(settings.clone());
    seed_history(
        &settings,
        "/project",
        "chat",
        vec![
            history_turn("user", "complete", "First message"),
            json!({"id":"answer","role":"assistant","content":"Done","status":"complete"}),
        ],
    );
    let repo = spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir));
    let rename = |title: &str| {
        request_json(
            app.clone(),
            "PUT",
            "/workspace/api/conversations/chat/title",
            Some(json!({"project_path":"/project","title":title})),
        )
    };
    for invalid in ["   ", "a\nb", "a\rb", "a\u{2028}b", &"é".repeat(161)] {
        assert_eq!(rename(invalid).await.0, StatusCode::BAD_REQUEST);
    }
    for title in ["First message", "New thread", &"é".repeat(160)] {
        let (status, ack, _) = rename(&format!("  {title}  ")).await;
        assert_eq!(status, StatusCode::OK, "{ack}");
        assert!(ack["revision"].is_string());
        assert_eq!(ack["changes"]["rows"][0]["payload"]["title"], title);
        assert!(!repo
            .set_generated_title("chat", "/project", "Too late")
            .unwrap());
        assert_eq!(rename(title).await.1["revision"], ack["revision"]);
    }
}

#[tokio::test]
async fn fork_rejects_unfinished_or_wrong_project_sources_without_creating_a_chat() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let app = crate::store_app_default(settings.clone());
    seed_history(
        &settings,
        "/project",
        "busy",
        vec![json!({"id":"a","role":"assistant","status":"streaming"})],
    );
    seed_history(
        &settings,
        "/project",
        "queued",
        vec![history_turn("q", "queued", "Later")],
    );
    crate::write_conversation_snapshot(
        &settings.data_dir,
        &json!({
            "schema_version":5, "revision":1, "conversation_id":"delivering", "project_path":"/project",
            "turns":[{"id":"a","role":"assistant","status":"complete","content":"Done"}],
            "segments":[{"id":"m","turn_id":"a","kind":"user_message","status":"delivery_pending","content":"Late"}]
        }),
    );
    let service = crate::conversations(settings);
    let before = service.watermark().unwrap();
    for (id, path, status) in [
        ("busy", "/project", StatusCode::CONFLICT),
        ("queued", "/project", StatusCode::CONFLICT),
        ("delivering", "/project", StatusCode::CONFLICT),
        ("busy", "/wrong", StatusCode::NOT_FOUND),
    ] {
        let (actual, body, _) = request_json(
            app.clone(),
            "POST",
            &format!("/workspace/api/conversations/{id}/fork"),
            Some(json!({"project_path":path})),
        )
        .await;
        assert_eq!(actual, status, "{body}");
    }
    assert_eq!(service.watermark().unwrap(), before);
}

#[tokio::test]
async fn fork_copies_only_completed_messages_and_settings_into_an_independent_usable_chat() {
    check_independent_fork(false).await;
}

#[tokio::test]
async fn fork_keeps_visible_messages_but_replays_only_from_the_latest_checkpoint() {
    check_independent_fork(true).await;
}

async fn check_independent_fork(compacted: bool) {
    use super::workspace_conversation_turn_route_contracts::{
        wait_for_conversation_snapshot, ScriptedAgentTurnBackend,
    };
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    std::fs::create_dir_all(&settings.project_root).unwrap();
    let project = settings.project_root.to_str().unwrap();
    let backend = ScriptedAgentTurnBackend::new(vec![spark_agent_adapter::AgentTurnOutput {
        final_assistant_text: Some("Continued".into()),
        ..Default::default()
    }]);
    let requests = backend.requests();
    let app = crate::store_app(settings.clone(), std::sync::Arc::new(backend));
    let mut source = json!({
        "schema_version":5,"revision":1,"conversation_id":"source","conversation_handle":"amber-anchor",
        "project_path":project,"chat_mode":"plan","title":"Draft","instructions":"Prefer silver.",
        "model_settings":{"provider":"codex","model":"gpt-route-agent"},
        "inbox_paused":true,"created_by_conversation_id":"ancestor",
        "turns":[
            {"id":"u","role":"user","status":"complete","content":"","attachments":[{"id":"att","filename":"photo.jpg"}]},
            {"id":"a","role":"assistant","status":"complete","content":"Done","app_thread_id":"old","token_usage":{"total":42}}
        ],
        "segments":[
            {"id":"tool","turn_id":"a","kind":"tool_call","status":"complete","content":"private"},
            {"id":"m","turn_id":"a","kind":"user_message","status":"complete","content":"Use blue","order":2},
            {"id":"answer","turn_id":"a","kind":"assistant_message","status":"complete","content":"Done","order":3}
        ]
    });
    let source_turns = source["turns"].as_array_mut().unwrap();
    if compacted {
        source_turns.extend([
            history_turn("c1", "complete", "/compact"),
            json!({"id":"s1","role":"assistant","status":"complete","content":"First summary","execution_settings":{"compact":true},"checkpoint":true}),
            history_turn("u2", "complete", "Use navy"),
            json!({"id":"a2","role":"assistant","status":"complete","content":"Updated"}),
            history_turn("c2", "complete", "/compact"),
            json!({"id":"s2","role":"assistant","status":"complete","content":"Latest summary","execution_settings":{"compact":true},"checkpoint":true}),
            history_turn("u3", "complete", "Add silver"),
            json!({"id":"a3","role":"assistant","status":"complete","content":"Added"}),
        ]);
    }
    source_turns
        .push(json!({"id":"oops","role":"assistant","status":"failed","content":"Failure"}));
    crate::write_conversation_snapshot(&settings.data_dir, &source);
    let repo = spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir));
    let original = repo.read_snapshot("source", None).unwrap();
    let (status, created, _) = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/source/fork",
        Some(json!({"project_path":project})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["conversation_id"].as_str().unwrap();
    assert_ne!(id, "source");
    let handle = created["conversation_handle"].as_str().unwrap();
    assert!(!handle.is_empty() && handle != "amber-anchor");
    assert_eq!(created["chat_mode"], "plan");
    assert_eq!(created["effective"]["model"], "gpt-route-agent");
    let copy = repo.read_snapshot(id, None).unwrap().unwrap();
    assert_eq!(copy["title"], "Fork of Draft");
    assert_eq!(copy["instructions"], "Prefer silver.");
    assert_eq!(copy["inbox_paused"], false);
    assert!(copy["created_by_conversation_id"].is_null());
    assert_eq!(copy["segments"], json!([]));
    let turns = copy["turns"].as_array().unwrap();
    assert_eq!(turns.len(), if compacted { 11 } else { 3 });
    assert_eq!(
        turns[0]["content"],
        "[Attachment omitted from fork: photo.jpg]"
    );
    assert_eq!(turns[1]["content"], "Use blue");
    assert_eq!(turns[2]["content"], "Done");
    if compacted {
        assert_eq!(turns[4]["content"], "First summary");
        assert_eq!(turns[8]["content"], "Latest summary");
        assert_eq!(turns[9]["content"], "Add silver");
        assert_eq!(turns[10]["content"], "Added");
    }
    for (i, turn) in turns.iter().enumerate() {
        assert_eq!(turn["forked"], true);
        assert_eq!(turn["checkpoint"] == true, matches!(i, 4 | 8));
        for key in [
            "app_thread_id",
            "token_usage",
            "execution_settings",
            "attachments",
        ] {
            assert!(turn.get(key).is_none(), "{turn}");
        }
    }
    assert_eq!(repo.read_snapshot("source", None).unwrap(), original);
    repo.delete_conversation("source", project).unwrap();
    let (status, result, _) = request_json(
        app,
        "POST",
        &format!("/workspace/api/conversations/{id}/turns"),
        Some(json!({"project_path":project,"message":"Continue"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    wait_for_conversation_snapshot(&settings, id, project, |s| {
        s["turns"][turns.len() + 1]["content"] == "Continued"
    })
    .await;
    let captured = requests.lock().unwrap();
    assert_eq!(captured.len(), 1);
    use spark_agent_adapter::HistoryTurn;
    let expected = if compacted {
        assert!(
            matches!(captured[0].history.first(), Some(HistoryTurn::Assistant(turn)) if turn.replay)
        );
        &turns[8..]
    } else {
        assert!(
            matches!(captured[0].history.first(), Some(HistoryTurn::User(turn)) if turn.replay)
        );
        &turns[..]
    };
    let history = json!(captured[0].history);
    assert_eq!(history.as_array().unwrap().len(), expected.len());
    for (i, turn) in expected.iter().enumerate() {
        assert_eq!(history[i]["content"], turn["content"]);
        assert_eq!(history[i]["role"], turn["role"]);
    }
}

#[tokio::test]
async fn pinned_instructions_trim_limit_and_clear_in_conversation_detail() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    crate::shared_store(&settings.data_dir)
        .ensure_project_paths("/project")
        .unwrap();
    let app = crate::store_app_default(settings.clone());
    let repo = spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir));
    repo.touch_conversation("chat", "/project").unwrap();
    let put = |body| {
        request_json(
            app.clone(),
            "PUT",
            "/workspace/api/conversations/chat/instructions",
            Some(body),
        )
    };
    let detail = || {
        request_json(
            app.clone(),
            "GET",
            "/workspace/api/conversations/chat?project_path=/project",
            None,
        )
    };
    let text = "é".repeat(16 * 1024);
    let (status, result, _) = put(json!({"instructions":format!("  {text}\n")})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result, json!({"ok":true}));
    for invalid in [
        json!({}),
        json!({"instructions":null}),
        json!({"instructions":format!("{text}x")}),
    ] {
        assert_eq!(put(invalid).await.0, StatusCode::BAD_REQUEST);
    }
    let page = detail().await.1;
    assert_eq!(page["rows"][0]["payload"]["metadata"]["instructions"], text);
    let graph = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversation-peer-links?include_chats=true",
        None,
    )
    .await
    .1;
    assert_eq!(graph["rows"][0]["id"], "chat");
    assert!(graph["rows"][0]["payload"]["metadata"]
        .get("instructions")
        .is_none());
    assert_eq!(put(json!({"instructions":" \n "})).await.0, StatusCode::OK);
    let cleared = detail().await.1;
    assert!(cleared["rows"][0]["payload"]["metadata"]
        .get("instructions")
        .is_none());
    assert_ne!(page["watermark"], cleared["watermark"]);
}

#[tokio::test]
async fn pinned_instructions_reach_the_provider_and_clear_on_the_next_turn() {
    use super::workspace_conversation_turn_route_contracts::{
        wait_for_conversation_snapshot, ScriptedAgentTurnBackend,
    };
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    std::fs::create_dir_all(&settings.project_root).unwrap();
    let project = settings.project_root.to_str().unwrap();
    crate::shared_store(&settings.data_dir)
        .ensure_project_paths(project)
        .unwrap();
    let backend = ScriptedAgentTurnBackend::new(vec![
        spark_agent_adapter::AgentTurnOutput {
            final_assistant_text: Some("Ready".into()),
            ..Default::default()
        };
        2
    ]);
    let requests = backend.requests();
    let app = crate::store_app(settings.clone(), std::sync::Arc::new(backend));
    spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir))
        .touch_conversation("chat", project)
        .unwrap();
    let pin = "Prefer silver apples.";
    for (index, text) in [pin, ""].into_iter().enumerate() {
        let (status, body, _) = request_json(
            app.clone(),
            "PUT",
            "/workspace/api/conversations/chat/instructions",
            Some(json!({"instructions":text})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status,body,_) = request_json(app.clone(),"POST","/workspace/api/conversations/chat/turns",
            Some(json!({"project_path":project,"message":"Hello","provider":"codex","model":"gpt-route-agent"}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        wait_for_conversation_snapshot(&settings, "chat", project, |snapshot| {
            snapshot["turns"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|turn| turn["role"] == "assistant" && turn["status"] == "complete")
                .count()
                == index + 1
        })
        .await;
        let captured = requests.lock().unwrap();
        let instructions = captured[index].metadata
            [spark_agent_adapter::AGENT_INSTRUCTIONS_METADATA_KEY]
            .as_str()
            .unwrap();
        assert_eq!(instructions.contains(pin), index == 0);
    }
}

#[tokio::test]
async fn conversation_routes_return_snapshot_tool_output_settings_and_delete_contracts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = "/projects/http-app";
    let project = ProjectRegistry::new(&settings.data_dir)
        .ensure_project_paths(project_path)
        .expect("project");
    write_state(
        &project.conversations_dir,
        "conversation-http",
        json!({
            "schema_version": 5,
            "settings_schema_version": 1,
            "revision": 1,
            "conversation_id": "conversation-http",
            "conversation_handle": "amber-anchor",
            "project_path": project_path,
            "chat_mode": "chat",
            "provider": "codex",
            "model": null,
            "reasoning_effort": null,
            "title": "HTTP thread",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:01Z",
            "turns": [
                {"id": "turn-a", "role": "assistant", "content": "", "timestamp": "2026-01-01T00:00:01Z", "status": "complete", "kind": "message"}
            ],
            "flow_run_requests": [
                {"id": "request-http", "created_at": "2026-01-01T00:00:01Z", "updated_at": "2026-01-01T00:00:01Z", "flow_name": "flow.dot", "summary": "Run", "project_path": project_path, "conversation_id": "conversation-http", "source_turn_id": "turn-a"}
            ],
            "segments": [
                {
                    "id": "segment-tool",
                    "turn_id": "turn-a",
                    "order": 1,
                    "kind": "tool_call",
                    "role": "assistant",
                    "status": "complete",
                    "timestamp": "2026-01-01T00:00:01Z",
                    "updated_at": "2026-01-01T00:00:01Z",
                    "content": "",
                    "source": {},
                    "tool_call": {
                        "id": "tool-a",
                        "kind": "command_execution",
                        "status": "completed",
                        "title": "Command",
                        "output": "full output",
                        "file_paths": []
                    }
                },
                {
                    "id": "segment-present", "turn_id": "turn-a", "order": 2,
                    "kind": "tool_call", "role": "assistant", "status": "complete",
                    "content": "", "source": {},
                    "tool_call": {"id": "tool-b", "output": "PREVIEW", "output_truncated": true,
                        "output_size": 14}
                },
                {
                    "id": "segment-missing", "turn_id": "turn-a", "order": 3,
                    "kind": "tool_call", "role": "assistant", "status": "complete",
                    "content": "", "source": {},
                    "tool_call": {"id": "tool-c", "output": "ONLY PREVIEW", "output_truncated": true,
                        "output_size": 100000}
                }
            ]
        }),
    );
    crate::conversation_seed::write_rows(&crate::shared_store(&settings.data_dir), |tx, _| {
        crate::conversation_seed::put_tool_output(
            tx,
            "conversation-http",
            "segment-present",
            "present output",
        )
    });
    let app = crate::store_app_default(settings.clone());

    let snapshot = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversations/conversation-http?project_path=/projects/http-app",
        None,
    )
    .await;
    assert_eq!(snapshot.0, StatusCode::OK);
    assert_eq!(snapshot.1["conversation_id"], "conversation-http");
    // The artifact of a page turn travels with the page.
    assert!(snapshot.1["rows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["kind"] == "artifact"
            && row["collection"] == "flow_run_requests"
            && row["id"] == "request-http"
            && row["turn_id"] == "turn-a"));
    assert_eq!(snapshot.1["turn_ids"], json!(["turn-a"]));
    assert_eq!(snapshot.1["older_cursor"], Value::Null);
    let revision = crate::conversation_revision(&snapshot.1);

    let output = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversations/conversation-http/tool-output/segment-tool?project_path=/projects/http-app",
        None,
    )
    .await;
    assert_eq!(output.0, StatusCode::OK);
    assert_eq!(
        output.1,
        json!({"output": "full output", "output_size": 11})
    );
    // Externalized output comes from SQLite `tool_outputs`; a missing row is
    // reported as 404, never its preview passed off as the full output.
    let output_uri = |segment: &str| {
        format!("/workspace/api/conversations/conversation-http/tool-output/{segment}?project_path=/projects/http-app")
    };
    let present = request_json(app.clone(), "GET", &output_uri("segment-present"), None).await;
    assert_eq!(present.0, StatusCode::OK);
    assert_eq!(
        present.1,
        json!({"output": "present output", "output_size": 14})
    );
    let wrong_project = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversations/conversation-http/tool-output/segment-present?project_path=/projects/other",
        None,
    )
    .await;
    assert_eq!(
        wrong_project.0,
        StatusCode::NOT_FOUND,
        "{}",
        wrong_project.1
    );
    let missing = request_json(app.clone(), "GET", &output_uri("segment-missing"), None).await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND, "{}", missing.1);
    assert!(!missing.1.to_string().contains("ONLY PREVIEW"));

    for payload in [
        json!({"project_path": "/projects/http-app", "chat_mode": "plan"}),
        json!({"project_path": "/projects/http-app", "chat_mode": "plan", "expected_revision": "0"}),
    ] {
        let expected = if payload.get("expected_revision").is_some() {
            StatusCode::CONFLICT
        } else {
            StatusCode::BAD_REQUEST
        };
        let rejected = request_json(
            app.clone(),
            "PUT",
            "/workspace/api/conversations/conversation-http/settings",
            Some(payload),
        )
        .await;
        assert_eq!(rejected.0, expected);
        let unchanged = request_json(
            app.clone(),
            "GET",
            "/workspace/api/conversations/conversation-http?project_path=/projects/http-app",
            None,
        )
        .await;
        assert_eq!(unchanged.1, snapshot.1);
    }

    let settings_response = request_json(
        app.clone(),
        "PUT",
        "/workspace/api/conversations/conversation-http/settings",
        Some(json!({"project_path": "/projects/http-app", "chat_mode": "plan", "expected_revision": revision})),
    )
    .await;
    assert_eq!(settings_response.0, StatusCode::OK);
    // A MutationAck: the conversation row and the mode-change turn, at one new revision.
    let ack = &settings_response.1;
    let changes = &ack["changes"];
    assert_eq!(
        crate::conversation_payload(changes)["metadata"]["chat_mode"],
        "plan"
    );
    assert_eq!(
        crate::row_payloads(changes, "turn")[0]["kind"],
        "mode_change"
    );
    assert_eq!(changes["rows"].as_array().unwrap().len(), 2);
    assert!(ack["revision"].as_str().unwrap().parse::<u64>().unwrap() > revision.parse().unwrap());
    assert_eq!(changes["watermark"], ack["revision"]);
    assert_eq!(
        crate::conversation_payload(changes)["settings"]["models"]["revision"],
        ack["revision"]
    );

    let rejected = request_json(app.clone(), "PUT",
        "/workspace/api/conversations/conversation-http/settings",
        Some(json!({"project_path": "/projects/http-app", "chat_mode": "chat", "expected_revision": revision}))).await;
    assert_eq!(rejected.0, StatusCode::CONFLICT);
    let unchanged = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversations/conversation-http?project_path=/projects/http-app",
        None,
    )
    .await;
    assert_eq!(crate::conversation_revision(&unchanged.1), ack["revision"]);

    // An unchanged setting allocates no revision: the current row at its revision.
    let noop = request_json(app.clone(), "PUT",
        "/workspace/api/conversations/conversation-http/settings",
        Some(json!({"project_path": "/projects/http-app", "chat_mode": "plan", "expected_revision": ack["revision"]}))).await;
    assert_eq!(noop.0, StatusCode::OK, "{}", noop.1);
    assert_eq!(noop.1["revision"], ack["revision"]);
    assert_eq!(
        noop.1["changes"]["from_revision"],
        noop.1["changes"]["watermark"]
    );
    assert_eq!(noop.1["changes"]["rows"].as_array().unwrap().len(), 1);
    assert_eq!(noop.1["changes"]["rows"][0]["revision"], ack["revision"]);

    let deleted = request_json(
        app,
        "DELETE",
        "/workspace/api/conversations/conversation-http?project_path=/projects/http-app",
        None,
    )
    .await;
    assert_eq!(deleted.0, StatusCode::OK);
    assert_eq!(
        deleted.1,
        json!({
            "status": "deleted",
            "conversation_id": "conversation-http",
            "project_path": "/projects/http-app"
        })
    );
    assert!(!project.conversations_dir.join("conversation-http").exists());
    assert_eq!(
        crate::shared_store(&settings.data_dir)
            .database()
            .read(|read| read.tool_output("conversation-http", "segment-present"))
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn empty_thread_created_through_settings_persists_until_deleted() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = "/projects/http-empty";
    let session = spark_agent_adapter::AgentSession::Conversation("conversation-empty".into());
    let store = crate::shared_store(&settings.data_dir);
    let secret = store.agent_tokens.token(session.clone()).unwrap();
    let project = ProjectRegistry::new(&settings.data_dir)
        .ensure_project_paths(project_path)
        .expect("project");
    let app = crate::store_app_default(settings.clone());

    let created = request_json(
        app.clone(),
        "PUT",
        "/workspace/api/conversations/conversation-empty/settings",
        Some(json!({"project_path": project_path, "expected_revision": "0"})),
    )
    .await;
    assert_eq!(created.0, StatusCode::OK);
    let created_rows = created.1["changes"]["rows"].as_array().unwrap();
    assert_eq!(created_rows.len(), 1);
    assert_eq!(created_rows[0]["id"], "conversation-empty");
    assert_eq!(created_rows[0]["revision"], created.1["revision"]);

    // A fresh app reads only what was persisted, like a browser reload.
    let reloaded_app = crate::store_app_default(settings.clone());
    let listed = request_json(
        reloaded_app.clone(),
        "GET",
        "/workspace/api/projects/conversations?project_path=/projects/http-empty",
        None,
    )
    .await;
    assert_eq!(listed.0, StatusCode::OK);
    assert_eq!(listed.1["project_path"], "/projects/http-empty");
    let listed = crate::summary_entries(&listed.1);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["conversation_id"], "conversation-empty");
    assert_eq!(listed[0]["revision"], created.1["revision"]);
    let reloaded = request_json(
        reloaded_app.clone(),
        "GET",
        "/workspace/api/conversations/conversation-empty?project_path=/projects/http-empty",
        None,
    )
    .await;
    assert_eq!(reloaded.0, StatusCode::OK);
    assert_eq!(
        crate::conversation_revision(&reloaded.1),
        created.1["revision"]
    );
    assert_eq!(reloaded.1["turn_ids"], json!([]));
    assert!(!reloaded.1.to_string().contains(&secret));
    assert!(store.agent_tokens.resolve(&secret).is_some());

    let deleted = request_json(
        reloaded_app.clone(),
        "DELETE",
        "/workspace/api/conversations/conversation-empty?project_path=/projects/http-empty",
        None,
    )
    .await;
    assert_eq!(deleted.0, StatusCode::OK);
    assert!(store.agent_tokens.resolve(&secret).is_none());
    assert!(store.agent_tokens.token(session).is_none());
    assert!(!project
        .conversations_dir
        .join("conversation-empty")
        .exists());
    let listed = request_json(
        reloaded_app,
        "GET",
        "/workspace/api/projects/conversations?project_path=/projects/http-empty",
        None,
    )
    .await;
    assert!(crate::summary_entries(&listed.1).is_empty());
    // A fresh open of a deleted conversation is not found.
    let reopened = request_json(
        crate::store_app_default(settings.clone()),
        "GET",
        "/workspace/api/conversations/conversation-empty?project_path=/projects/http-empty",
        None,
    )
    .await;
    assert_eq!(reopened.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn project_conversation_list_allocates_missing_summary_handles() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = "/projects/http-list";
    let project = ProjectRegistry::new(&settings.data_dir)
        .ensure_project_paths(project_path)
        .expect("project");
    write_state(
        &project.conversations_dir,
        "conversation-no-handle",
        json!({
            "schema_version": 5,
            "settings_schema_version": 1,
            "revision": 1,
            "conversation_id": "conversation-no-handle",
            "project_path": project_path,
            "chat_mode": "chat",
            "provider": "codex",
            "model": null,
            "reasoning_effort": null,
            "title": "Needs handle",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:01Z",
            "turns": [],
            "segments": []
        }),
    );
    let app = crate::store_app_default(settings.clone());

    let listed = request_json(
        app,
        "GET",
        "/workspace/api/projects/conversations?project_path=/projects/http-list",
        None,
    )
    .await;

    assert_eq!(listed.0, StatusCode::OK);
    let handle = crate::summary_entries(&listed.1)[0]["handle"]
        .as_str()
        .expect("handle")
        .to_string();
    let handle = handle.as_str();
    assert_eq!(handle.split('-').count(), 2);
    let stored = crate::shared_store(&settings.data_dir)
        .database()
        .read(|read| read.conversation("conversation-no-handle"))
        .expect("rows")
        .expect("conversation");
    assert_eq!(stored.handle.as_deref(), Some(handle));
}

#[tokio::test]
async fn conversation_routes_return_json_errors_for_bad_inputs_and_unsupported_state() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let app = crate::store_app_default(settings);

    let unknown = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversations/missing?project_path=/projects/http-errors",
        None,
    )
    .await;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND);
    assert_eq!(
        unknown.1,
        json!({"detail": "Unknown conversation: missing"})
    );

    let malformed = request_text(
        app.clone(),
        "PUT",
        "/workspace/api/conversations/conversation-old/settings",
        "{not-json",
        Some("application/json"),
    )
    .await;
    assert_eq!(malformed.0, StatusCode::BAD_REQUEST);
    assert!(malformed.2.starts_with("application/json"));
    let malformed_body: Value = serde_json::from_str(&malformed.1).expect("json");
    assert!(malformed_body["detail"]
        .as_str()
        .expect("detail")
        .contains("Failed to parse"));

    let missing_delete_query = request_json(
        app,
        "DELETE",
        "/workspace/api/conversations/conversation-old",
        None,
    )
    .await;
    assert_eq!(missing_delete_query.0, StatusCode::BAD_REQUEST);
    assert!(missing_delete_query.1["detail"]
        .as_str()
        .expect("detail")
        .contains("project_path"));
}

async fn request_json(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    let request = if let Some(body) = body {
        builder = builder.header("content-type", "application/json");
        builder
            .body(Body::from(body.to_string()))
            .expect("request body")
    } else {
        builder.body(Body::empty()).expect("request body")
    };
    let response = app.oneshot(crate::local(request)).await.expect("response");
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value = serde_json::from_slice::<Value>(&bytes).expect("json");
    (status, value, content_type)
}

async fn request_text(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: &str,
    content_type: Option<&str>,
) -> (StatusCode, String, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(content_type) = content_type {
        builder = builder.header("content-type", content_type);
    }
    let request = builder
        .body(Body::from(body.to_string()))
        .expect("request body");
    let response = app.oneshot(crate::local(request)).await.expect("response");
    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        String::from_utf8(bytes.to_vec()).expect("utf-8"),
        content_type,
    )
}

fn write_state(conversations_dir: &Path, conversation_id: &str, payload: Value) {
    assert_eq!(payload["conversation_id"], conversation_id);
    crate::write_conversation_snapshot(
        conversations_dir
            .ancestors()
            .nth(3)
            .expect("data directory"),
        &payload,
    );
}

fn settings(root: &Path) -> SparkSettings {
    crate::isolate_home();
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
        project_roots: Vec::<PathBuf>::new(),
    };
    std::fs::create_dir_all(&settings.config_dir).expect("config dir");
    std::fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )
    .expect("spark.toml");
    settings
}

fn history_turn(id: &str, status: &str, content: &str) -> Value {
    json!({"id": id, "role": "user", "content": content, "timestamp": "2026-01-01T00:00:00Z",
        "status": status, "kind": "message"})
}

fn seed_history(
    settings: &SparkSettings,
    project_path: &str,
    conversation_id: &str,
    turns: Vec<Value>,
) {
    ProjectRegistry::new(&settings.data_dir)
        .ensure_project_paths(project_path)
        .expect("project");
    crate::write_conversation_snapshot(
        &settings.data_dir,
        &json!({
            "schema_version": 5, "settings_schema_version": 1, "revision": 1,
            "conversation_id": conversation_id, "project_path": project_path,
            "chat_mode": "chat", "provider": "codex", "model": null, "reasoning_effort": null,
            "title": "Paged", "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
            "turns": turns, "segments": []
        }),
    );
}

/// Windows page newest first by keyset; in-flight turns are pinned; a turn
/// moved after a cursor opened resets it, and newest-end inserts do not.
#[tokio::test]
async fn conversation_pages_keyset_pin_in_flight_turns_and_reset_when_a_turn_moves() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = "/projects/paged";
    // Built first: startup recovery fails messages a previous process left queued.
    let app = crate::store_app_default(settings.clone());
    seed_history(
        &settings,
        project_path,
        "conversation-paged",
        vec![
            history_turn("t0", "complete", "zero"),
            history_turn("t1", "queued", "one"),
            history_turn("t2", "complete", "two"),
            history_turn("t3", "complete", "three"),
            history_turn("t4", "complete", "four"),
        ],
    );
    let page = |query: String| {
        let app = app.clone();
        async move {
            request_json(
                app,
                "GET",
                &format!("/workspace/api/conversations/conversation-paged?project_path=/projects/paged{query}"),
                None,
            )
            .await
        }
    };
    let newest = page("&limit=2".into()).await;
    assert_eq!(newest.0, StatusCode::OK);
    assert_eq!(newest.1["turn_ids"], json!(["t3", "t4"]));
    assert_eq!(newest.1["pinned_turn_ids"], json!(["t1"]));
    let cursor = newest.1["older_cursor"]
        .as_str()
        .expect("older cursor")
        .to_string();
    let older = page(format!("&limit=2&before={cursor}")).await;
    assert_eq!(older.1["turn_ids"], json!(["t1", "t2"]));
    // An older page is not a live catch-up: same watermark contract, no pins twice.
    assert_eq!(older.1["pinned_turn_ids"], json!([]));
    let oldest = page(format!(
        "&limit=2&before={}",
        older.1["older_cursor"].as_str().unwrap()
    ))
    .await;
    assert_eq!(oldest.1["turn_ids"], json!(["t0"]));
    assert_eq!(oldest.1["older_cursor"], Value::Null);

    // A newest-end insert keeps the cursor valid.
    let repository =
        spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir));
    repository
        .append_system_turn("conversation-paged", project_path, "mode_change", "plan")
        .unwrap();
    let appended = repository
        .read_snapshot("conversation-paged", None)
        .unwrap()
        .unwrap()["turns"][5]["id"]
        .clone();
    assert_eq!(
        page(format!("&limit=2&before={cursor}")).await.1["turn_ids"],
        json!(["t1", "t2"])
    );
    // Rewriting the queued turn moves it to the end: the cursor resets.
    repository
        .fail_queued_message("conversation-paged", project_path, "t1", "not sent")
        .unwrap();
    let reset = page(format!("&limit=2&before={cursor}")).await;
    assert_eq!(reset.0, StatusCode::CONFLICT, "{}", reset.1);
    assert_eq!(reset.1["code"], "window_reset");
    assert_eq!(reset.1["reason"], "order_changed");
    assert_eq!(reset.1["generation"], newest.1["generation"]);
    let reopened = page("&limit=2".into()).await;
    assert_eq!(reopened.1["turn_ids"], json!([appended, "t1"]));

    // Limits and cursors are validated; another generation's cursor resets.
    for bad in [
        "&limit=0",
        "&limit=101",
        "&limit=many",
        "&before=%%%",
        "&before=e30",
    ] {
        assert_eq!(page(bad.into()).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    let foreign = spark_workspace::live::encode_page_cursor(
        "another-generation",
        "conversation-paged",
        &spark_storage::conversation::PageCursor {
            opening_revision: 1,
            before_position: 3,
            before_turn_id: "t3".into(),
        },
    );
    let stale = page(format!("&before={foreign}")).await;
    assert_eq!(stale.0, StatusCode::CONFLICT);
    assert_eq!(stale.1["reason"], "generation_changed");
    let other_conversation = spark_workspace::live::encode_page_cursor(
        newest.1["generation"].as_str().unwrap(),
        "conversation-other",
        &spark_storage::conversation::PageCursor {
            opening_revision: 1,
            before_position: 3,
            before_turn_id: "t3".into(),
        },
    );
    assert_eq!(
        page(format!("&before={other_conversation}")).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        page(format!("&before={}", "A".repeat(2049))).await.0,
        StatusCode::BAD_REQUEST
    );
}

/// The changes route: rows after a cursor, a reset for another generation
/// or a cursor ahead, 400 for malformed revisions, and a deleted
/// conversation's tombstone for an old cursor.
#[tokio::test]
async fn conversation_changes_route_answers_cursors_with_rows_resets_and_tombstones() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = "/projects/changes";
    seed_history(
        &settings,
        project_path,
        "conversation-changes",
        vec![history_turn("t0", "complete", "zero")],
    );
    let app = crate::store_app_default(settings.clone());
    let window = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversations/conversation-changes?project_path=/projects/changes",
        None,
    )
    .await;
    let generation = window.1["generation"].as_str().unwrap().to_string();
    let changes = |query: String| {
        let app = app.clone();
        async move {
            request_json(app, "GET", &format!("/workspace/api/conversations/conversation-changes/changes?project_path=/projects/changes{query}"), None).await
        }
    };
    let all = changes(format!("&generation={generation}&since=0")).await;
    assert_eq!(all.0, StatusCode::OK);
    assert_eq!(all.1["watermark"], window.1["watermark"]);
    assert!(crate::row_payloads(&all.1, "turn")
        .iter()
        .any(|turn| turn["id"] == "t0"));
    let none = changes(format!(
        "&generation={generation}&since={}",
        window.1["watermark"].as_str().unwrap()
    ))
    .await;
    assert_eq!(none.1["rows"], json!([]));
    for (query, reason) in [
        (
            "&generation=elsewhere&since=0".to_string(),
            "generation_changed",
        ),
        (
            format!("&generation={generation}&since=999999"),
            "cursor_ahead",
        ),
    ] {
        let reset = changes(query).await;
        assert_eq!(reset.0, StatusCode::CONFLICT);
        assert_eq!(
            (reset.1["code"].as_str(), reset.1["reason"].as_str()),
            (Some("resync_required"), Some(reason))
        );
    }
    for bad in [
        "&generation=g&since=-1",
        "&generation=g&since=1.5",
        "&since=0",
    ] {
        assert_eq!(
            changes(bad.into()).await.0,
            StatusCode::BAD_REQUEST,
            "{bad}"
        );
    }
    let deleted = request_json(
        app.clone(),
        "DELETE",
        "/workspace/api/conversations/conversation-changes?project_path=/projects/changes",
        None,
    )
    .await;
    assert_eq!(deleted.0, StatusCode::OK);
    let after = changes(format!(
        "&generation={generation}&since={}",
        window.1["watermark"].as_str().unwrap()
    ))
    .await;
    assert_eq!(after.0, StatusCode::OK);
    let tombstones: Vec<&Value> = after.1["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["deleted"] == true)
        .collect();
    assert!(tombstones
        .iter()
        .any(|row| row["kind"] == "conversation" && row["id"] == "conversation-changes"));
    assert!(tombstones
        .iter()
        .any(|row| row["kind"] == "turn" && row["id"] == "t0"));
    assert!(tombstones.iter().all(|row| row["payload"].is_null()));
}

/// A send, its turn's progress and a settings update carry only the rows
/// they change: their size does not grow with the conversation's history.
#[tokio::test]
async fn acceptance_progress_and_settings_results_stay_bounded_by_their_changes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = "/projects/bounded";
    let filler = "history ".repeat(128);
    seed_history(
        &settings,
        project_path,
        "conversation-bounded",
        (0..300)
            .map(|index| history_turn(&format!("old-{index}"), "complete", &filler))
            .collect(),
    );
    let backend =
        crate::workspace_conversation_turn_route_contracts::ScriptedAgentTurnBackend::new(vec![
            spark_agent_adapter::AgentTurnOutput {
                final_assistant_text: Some("Bounded answer.".to_string()),
                ..Default::default()
            },
        ]);
    let app = crate::store_app(settings.clone(), std::sync::Arc::new(backend));
    let history_bytes = crate::stored_snapshot(&settings.data_dir, "conversation-bounded")
        .to_string()
        .len();
    assert!(history_bytes > 300 * 1024);
    let sent = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations/conversation-bounded/turns",
        Some(json!({"project_path": project_path, "message": "Short", "provider": "codex"})),
    )
    .await;
    assert_eq!(sent.0, StatusCode::OK, "{}", sent.1);
    let rows = sent.1["changes"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(sent.1.to_string().len() < 16 * 1024);
    // The completion's commits change only this turn's rows and the summary.
    let generation = sent.1["generation"].as_str().unwrap();
    let mut progress = Value::Null;
    for _ in 0..200 {
        progress = request_json(
            app.clone(),
            "GET",
            &format!(
                "/workspace/api/conversations/conversation-bounded/changes?project_path={project_path}&generation={generation}&since={}",
                sent.1["revision"].as_str().unwrap()
            ),
            None,
        )
        .await
        .1;
        if crate::row_payloads(&progress, "turn")
            .iter()
            .any(|turn| turn["status"] == "complete" && turn["content"] == "Bounded answer.")
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let progress_rows = progress["rows"].as_array().unwrap();
    assert!(
        progress_rows
            .iter()
            .all(|row| !row["id"].as_str().unwrap().starts_with("old-")),
        "{progress}"
    );
    assert!(progress.to_string().len() < 16 * 1024);
    let saved = request_json(
        app,
        "PUT",
        "/workspace/api/conversations/conversation-bounded/settings",
        Some(json!({"project_path": project_path, "chat_mode": "chat",
            "expected_revision": crate::conversation_payload(&progress)["settings"]["models"]["revision"]})),
    )
    .await;
    assert_eq!(saved.0, StatusCode::OK, "{}", saved.1);
    assert_eq!(saved.1["changes"]["rows"].as_array().unwrap().len(), 1);
    assert!(saved.1.to_string().len() < 8 * 1024);
}

#[tokio::test]
async fn conversation_by_handle_read_and_settings_handle_scope_contracts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = "/projects/handle-read";
    let project = ProjectRegistry::new(&settings.data_dir)
        .ensure_project_paths(project_path)
        .expect("project");
    write_state(
        &project.conversations_dir,
        "conversation-by-handle",
        json!({
            "schema_version": 5,
            "settings_schema_version": 1,
            "revision": 1,
            "conversation_id": "conversation-by-handle",
            "conversation_handle": "bright-lynx",
            "project_path": project_path,
            "chat_mode": "chat",
            "provider": "codex",
            "model": null,
            "reasoning_effort": null,
            "title": "Handle Read Thread",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:02Z",
            "turns": [
                history_turn("t0", "complete", "first"),
                history_turn("t1", "complete", "second"),
                history_turn("t2", "complete", "third")
            ],
            "segments": []
        }),
    );
    let app = crate::store_app_default(settings.clone());

    let newest = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversations/by-handle/bright-lynx?limit=2",
        None,
    )
    .await;
    assert_eq!(newest.0, StatusCode::OK, "{}", newest.1);
    assert_eq!(newest.1["conversation_id"], "conversation-by-handle");
    assert_eq!(newest.1["turn_ids"], json!(["t1", "t2"]));
    let cursor = newest.1["older_cursor"]
        .as_str()
        .expect("older cursor")
        .to_string();

    let older = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/conversations/by-handle/bright-lynx?limit=2&before={cursor}"),
        None,
    )
    .await;
    assert_eq!(older.0, StatusCode::OK, "{}", older.1);
    assert_eq!(older.1["turn_ids"], json!(["t0"]));
    assert_eq!(older.1["older_cursor"], Value::Null);

    for bad_limit in ["0", "101", "abc"] {
        let invalid = request_json(
            app.clone(),
            "GET",
            &format!("/workspace/api/conversations/by-handle/bright-lynx?limit={bad_limit}"),
            None,
        )
        .await;
        assert_eq!(
            invalid.0,
            StatusCode::BAD_REQUEST,
            "{bad_limit}: {}",
            invalid.1
        );
    }

    let unknown = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversations/by-handle/no-such-handle",
        None,
    )
    .await;
    assert_eq!(unknown.0, StatusCode::NOT_FOUND, "{}", unknown.1);

    // Settings by conversation_handle match settings by conversation_id + project_path.
    let settings_by_handle = request_json(
        app.clone(),
        "GET",
        "/workspace/api/settings?conversation_handle=bright-lynx",
        None,
    )
    .await;
    let settings_by_id = request_json(
        app.clone(),
        "GET",
        "/workspace/api/settings?conversation_id=conversation-by-handle&project_path=/projects/handle-read",
        None,
    )
    .await;
    assert_eq!(
        settings_by_handle.0,
        StatusCode::OK,
        "{}",
        settings_by_handle.1
    );
    assert_eq!(settings_by_handle.1, settings_by_id.1);

    let unknown_settings = request_json(
        app.clone(),
        "GET",
        "/workspace/api/settings?conversation_handle=no-such-handle",
        None,
    )
    .await;
    assert_eq!(
        unknown_settings.0,
        StatusCode::NOT_FOUND,
        "{}",
        unknown_settings.1
    );

    for bad_combo in [
        "/workspace/api/settings?conversation_handle=bright-lynx&conversation_id=conversation-by-handle",
        "/workspace/api/settings?conversation_handle=bright-lynx&client_id=client-1",
        "/workspace/api/settings?conversation_handle=bright-lynx&project_path=/projects/handle-read",
    ] {
        let rejected = request_json(app.clone(), "GET", bad_combo, None).await;
        assert_eq!(rejected.0, StatusCode::BAD_REQUEST, "{bad_combo}: {}", rejected.1);
    }

    // Deleted conversations return 404 on both by-handle routes.
    let deleted = request_json(
        app.clone(),
        "DELETE",
        "/workspace/api/conversations/conversation-by-handle?project_path=/projects/handle-read",
        None,
    )
    .await;
    assert_eq!(deleted.0, StatusCode::OK);
    let after_delete_read = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversations/by-handle/bright-lynx",
        None,
    )
    .await;
    assert_eq!(after_delete_read.0, StatusCode::NOT_FOUND);
    let after_delete_settings = request_json(
        app,
        "GET",
        "/workspace/api/settings?conversation_handle=bright-lynx",
        None,
    )
    .await;
    assert_eq!(after_delete_settings.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn create_conversation_route_supports_idle_and_peer_thread_message_creation() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let project_path = project.to_string_lossy().to_string();
    crate::shared_store(&settings.data_dir)
        .ensure_project_paths(&project_path)
        .unwrap();
    let app = crate::store_app_default(settings.clone());

    // 1. Create an idle conversation with explicit settings and mode.
    let (status, idle, _) = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations",
        Some(json!({
            "project_path": project_path,
            "provider": "codex",
            "model": "gpt-5",
            "reasoning_effort": "high",
            "chat_mode": "plan",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{idle}");
    let idle_id = idle["conversation_id"].as_str().expect("id").to_string();
    let idle_handle = idle["conversation_handle"]
        .as_str()
        .expect("handle")
        .to_string();
    assert!(idle_id.starts_with("conversation-"), "{idle_id}");
    assert!(!idle_handle.is_empty());
    assert_eq!(idle["chat_mode"], "plan");
    assert_eq!(idle["effective"]["provider"], "codex");
    assert_eq!(idle["effective"]["model"], "gpt-5");
    assert_eq!(idle["effective"]["reasoning_effort"], "high");
    assert!(idle["settings"]["models"].is_object(), "{idle}");
    assert!(idle.get("message_accepted").is_none(), "{idle}");

    // Immediately addressable by handle for spark send / by-handle read.
    let (read_status, page, _) = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/conversations/by-handle/{idle_handle}"),
        None,
    )
    .await;
    assert_eq!(read_status, StatusCode::OK, "{page}");
    assert_eq!(page["conversation_id"], idle_id);

    // 2. Create a peer conversation with an opening thread.message from idle_handle.
    let (peer_status, peer, _) = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations",
        Some(json!({
            "project_path": project_path,
            "provider": "codex",
            "model": "gpt-5",
            "message": "Opening peer note",
            "from_conversation_handle": idle_handle,
        })),
    )
    .await;
    assert_eq!(peer_status, StatusCode::OK, "{peer}");
    assert_eq!(peer["message_accepted"], true);
    let peer_id = peer["conversation_id"].as_str().expect("peer id");
    let events =
        spark_storage::ConversationRepository::new(crate::shared_store(&settings.data_dir))
            .inbox_events(peer_id)
            .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "thread.message");
    assert_eq!(
        events[0].payload["sender"]["conversation_handle"],
        idle_handle
    );
    assert_eq!(events[0].payload["sender"]["conversation_kind"], "chat");
    assert_eq!(events[0].payload["sender"]["provider"], "codex");
    assert_eq!(events[0].payload["sender"]["model"], "gpt-5");
    assert_eq!(events[0].payload["message"], "Opening peer note");

    // Structured inbox_events appear on delivered inbox turns across id, by-handle, and changes routes.
    let peer_handle = peer["conversation_handle"].as_str().expect("peer handle");
    let (by_id_status, by_id, _) = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/conversations/{peer_id}?project_path={project_path}"),
        None,
    )
    .await;
    assert_eq!(by_id_status, StatusCode::OK, "{by_id}");
    let by_id_turn = by_id["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "turn" && row["payload"]["role"] == "user")
        .expect("peer turn in GET /{id}");
    assert_eq!(
        by_id_turn["payload"]["inbox_events"][0]["kind"],
        "thread.message"
    );
    assert_eq!(
        by_id_turn["payload"]["inbox_events"][0]["payload"]["sender"]["conversation_handle"],
        idle_handle
    );
    assert_eq!(
        by_id_turn["payload"]["inbox_events"][0]["payload"]["sender"]["conversation_kind"],
        "chat"
    );
    assert_eq!(
        by_id_turn["payload"]["inbox_events"][0]["payload"]["sender"]["provider"],
        "codex"
    );
    assert_eq!(
        by_id_turn["payload"]["inbox_events"][0]["payload"]["sender"]["model"],
        "gpt-5"
    );

    let (by_handle_status, by_handle, _) = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/conversations/by-handle/{peer_handle}"),
        None,
    )
    .await;
    assert_eq!(by_handle_status, StatusCode::OK, "{by_handle}");
    let by_handle_turn = by_handle["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "turn" && row["payload"]["role"] == "user")
        .expect("peer turn in GET /by-handle/{handle}");
    assert_eq!(
        by_handle_turn["payload"]["inbox_events"],
        by_id_turn["payload"]["inbox_events"]
    );

    let generation = by_id["generation"].as_str().expect("generation");
    let (changes_status, changes, _) = request_json(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/conversations/{peer_id}/changes?project_path={project_path}&generation={generation}&since=0"
        ),
        None,
    )
    .await;
    assert_eq!(changes_status, StatusCode::OK, "{changes}");
    let changes_turn = changes["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "turn" && row["payload"]["role"] == "user")
        .expect("peer turn in GET /{id}/changes");
    assert_eq!(
        changes_turn["payload"]["inbox_events"],
        by_id_turn["payload"]["inbox_events"]
    );

    // 3. Reject invalid requests and unknown sender handles cleanly.
    let (bad_from_only, _, _) = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations",
        Some(json!({ "from_conversation_handle": idle_handle })),
    )
    .await;
    assert_eq!(bad_from_only, StatusCode::BAD_REQUEST);

    let (bad_msg_only, _, _) = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations",
        Some(json!({ "message": "Missing sender" })),
    )
    .await;
    assert_eq!(bad_msg_only, StatusCode::BAD_REQUEST);

    let (unknown_sender, _, _) = request_json(
        app,
        "POST",
        "/workspace/api/conversations",
        Some(json!({
            "project_path": project_path,
            "message": "Hi",
            "from_conversation_handle": "no-such-handle",
        })),
    )
    .await;
    assert_eq!(unknown_sender, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn peer_links_does_not_shadow_a_conversation_id() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    seed_history(&settings, "/projects/one", "peer-links", vec![]);
    let app = crate::store_app_default(settings);
    let uri = "/workspace/api/conversations/peer-links?project_path=/projects/one";
    let (status, page, _) = request_json(app.clone(), "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["conversation_id"], "peer-links");
    let (status, deleted, _) = request_json(app, "DELETE", uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["status"], "deleted");
    assert_eq!(deleted["conversation_id"], "peer-links");
}

#[tokio::test]
async fn peer_links_group_local_messages_by_direction_across_projects() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let store = crate::shared_store(&settings.data_dir);
    seed_history(&settings, "/projects/one", "a", vec![]);
    // A local ID can equal a remote sender's qualified handle.
    seed_history(&settings, "/projects/two", "blue-bird@remote", vec![]);
    let app = crate::store_app_default(settings);
    crate::conversation_seed::write_rows(&store, |tx, _| {
        tx.execute_batch(
            r#"INSERT INTO inbox_events (conversation_id, seq, event_id, at, kind, source, payload, delivered_at)
             VALUES
             ('blue-bird@remote', 1, '1', '2026-01-01T01:00:00Z', 'thread.message', 'a', '{}', '2026-01-01T01:00:01Z'),
             ('blue-bird@remote', 2, '2', '2026-01-01T02:00:00Z', 'thread.message', 'a', '{}', NULL),
             ('a', 1, '3', '2026-01-01T03:00:00Z', 'thread.message', 'blue-bird@remote',
              '{"sender":{"conversation_id":"blue-bird@remote","conversation_handle":"local-bird"},"message":"Local reply"}', NULL),
             ('a', 2, '4', '2026-01-01T04:00:00Z', 'thread.message', 'a', '{}', NULL),
             ('a', 3, '5', '2026-01-01T05:00:00Z', 'thread.message', 'blue-bird@remote',
              '{"sender":{"conversation_id":"remote-chat","conversation_handle":"blue-bird@remote",
                          "conversation_kind":"chat","project_path":"/remote","environment_id":"remote"},
                "message":"Remote reply","can_reply":true}', NULL),
             ('a', 4, '6', '2026-01-01T06:00:00Z', 'trigger.fired', 'blue-bird@remote', '{}', NULL);"#,
        )
    });
    let uri = "/workspace/api/conversation-peer-links";
    let (status, body, _) = request_json(app.clone(), "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({"links": [
            {"source":"a","target":"blue-bird@remote","last_at":"2026-01-01T02:00:00Z","count":2},
            {"source":"blue-bird@remote","target":"a","last_at":"2026-01-01T03:00:00Z","count":1}
        ], "remote_links": [
            {"source":"remote-chat","source_environment_id":"remote","source_handle":"blue-bird","target":"a","last_at":"2026-01-01T05:00:00Z","count":1}
        ]})
    );

    spark_storage::ConversationRepository::new(store)
        .delete_conversation("a", "/projects/one")
        .unwrap();
    let (status, body, _) = request_json(app, "GET", uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"links": [], "remote_links": []}));
}

#[tokio::test]
async fn post_conversation_message_records_outgoing_peer_message_on_sender_page_and_changes() {
    use super::workspace_conversation_turn_route_contracts::{
        wait_for_conversation_snapshot, ScriptedAgentTurnBackend,
    };

    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project = temp.path().join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    let project_path = project.to_string_lossy().to_string();
    crate::shared_store(&settings.data_dir)
        .ensure_project_paths(&project_path)
        .unwrap();
    let backend = ScriptedAgentTurnBackend::new(vec![spark_agent_adapter::AgentTurnOutput {
        final_assistant_text: Some("Ready".into()),
        ..Default::default()
    }]);
    let app = crate::store_app(settings.clone(), std::sync::Arc::new(backend));

    // Create sender conversation with a completed assistant turn and a titled recipient conversation.
    let (s_status, sender_body, _) = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations",
        Some(json!({ "project_path": project_path })),
    )
    .await;
    assert_eq!(s_status, StatusCode::OK, "{sender_body}");
    let sender_id = sender_body["conversation_id"].as_str().unwrap().to_string();
    let sender_handle = sender_body["conversation_handle"]
        .as_str()
        .unwrap()
        .to_string();

    let (turn_status, turn_body, _) = request_json(
        app.clone(),
        "POST",
        &format!("/workspace/api/conversations/{sender_id}/turns"),
        Some(json!({
            "project_path": project_path,
            "message": "Coordinate release",
        })),
    )
    .await;
    assert_eq!(turn_status, StatusCode::OK, "{turn_body}");
    wait_for_conversation_snapshot(&settings, &sender_id, &project_path, |snapshot| {
        snapshot["turns"][1]["status"] == "complete"
    })
    .await;

    let (r_status, recipient_body, _) = request_json(
        app.clone(),
        "POST",
        "/workspace/api/conversations",
        Some(json!({
            "project_path": project_path,
            "provider": "codex",
            "model": "gpt-5",
        })),
    )
    .await;
    assert_eq!(r_status, StatusCode::OK, "{recipient_body}");
    let recipient_id = recipient_body["conversation_id"]
        .as_str()
        .unwrap()
        .to_string();
    let recipient_handle = recipient_body["conversation_handle"]
        .as_str()
        .unwrap()
        .to_string();

    // Capture sender's watermark before sending so we can verify incremental changes delivery.
    let (before_status, before_page, _) = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/conversations/{sender_id}?project_path={project_path}"),
        None,
    )
    .await;
    assert_eq!(before_status, StatusCode::OK, "{before_page}");
    let generation = before_page["generation"].as_str().unwrap().to_string();
    let since = before_page["watermark"].as_str().unwrap().to_string();

    let (send_status, send_body, _) = request_json(
        app.clone(),
        "POST",
        &format!("/workspace/api/conversations/by-handle/{recipient_handle}/messages"),
        Some(json!({
            "conversation_handle": sender_handle,
            "message": "Please verify the migration script.",
        })),
    )
    .await;
    assert_eq!(send_status, StatusCode::ACCEPTED, "{send_body}");
    assert_eq!(send_body["ok"], true);

    // Outgoing peer_message segment appears on sender's page read and incremental changes.
    let (after_status, after_page, _) = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/conversations/{sender_id}?project_path={project_path}"),
        None,
    )
    .await;
    assert_eq!(after_status, StatusCode::OK, "{after_page}");
    let page_segment = after_page["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "segment" && row["payload"]["kind"] == "peer_message")
        .expect("outgoing peer_message segment in sender page");
    assert_eq!(
        page_segment["payload"]["content"],
        "Please verify the migration script."
    );
    assert_eq!(
        page_segment["payload"]["recipient"]["conversation_id"],
        recipient_id
    );
    assert_eq!(
        page_segment["payload"]["recipient"]["conversation_handle"],
        recipient_handle
    );
    assert_eq!(
        page_segment["payload"]["recipient"]["conversation_kind"],
        "chat"
    );
    assert_eq!(page_segment["payload"]["recipient"]["provider"], "codex");
    assert_eq!(page_segment["payload"]["recipient"]["model"], "gpt-5");

    let (changes_status, changes_body, _) = request_json(
        app,
        "GET",
        &format!(
            "/workspace/api/conversations/{sender_id}/changes?project_path={project_path}&generation={generation}&since={since}"
        ),
        None,
    )
    .await;
    assert_eq!(changes_status, StatusCode::OK, "{changes_body}");
    let change_segment = changes_body["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "segment" && row["payload"]["kind"] == "peer_message")
        .expect("outgoing peer_message segment in sender changes");
    assert_eq!(change_segment["payload"], page_segment["payload"]);
}

#[tokio::test]
async fn peer_requests_bind_the_actor_and_route_each_update_to_the_other_participant() {
    use super::environment_auth_route_contracts::agent_request;
    use super::workspace_conversation_turn_route_contracts::ScriptedAgentTurnBackend;
    use spark_agent_adapter::{AgentSession, AgentTurnOutput};

    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    std::fs::create_dir_all(&settings.project_root).unwrap();
    let app = crate::store_app(
        settings.clone(),
        std::sync::Arc::new(ScriptedAgentTurnBackend::new(vec![
            AgentTurnOutput::default(
            );
            12
        ])),
    );
    let store = crate::shared_store(&settings.data_dir);
    let repo = spark_storage::ConversationRepository::new(store.clone());
    let archive = temp.path().join("archive");
    std::fs::create_dir(&archive).unwrap();
    crate::shared_store(&settings.data_dir)
        .ensure_project_paths(settings.project_root.to_str().unwrap())
        .unwrap();
    crate::shared_store(&settings.data_dir)
        .ensure_project_paths(archive.to_str().unwrap())
        .unwrap();
    let [(editor, a), (archivist, b), (outsider, c)] = ["editor", "archivist", "other"].map(|id| {
        let project = if id == "archivist" {
            &archive
        } else {
            &settings.project_root
        };
        repo.touch_conversation(id, project.to_str().unwrap())
            .unwrap();
        (
            repo.find_conversation_handle(id).unwrap().unwrap(),
            store
                .agent_tokens
                .token(AgentSession::Conversation(id.into()))
                .unwrap(),
        )
    });
    let path = "/workspace/api/conversation-requests";
    let open =
        json!({"conversation_handle":editor, "to":archivist, "message":"Check the catalogue"});
    let (_, peer) = super::environment_auth_route_contracts::pair_token(&app, "peer").await;
    for token in [&b, &c, &peer] {
        agent_request(
            &app,
            token,
            "POST",
            path,
            open.clone(),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    for body in [
        json!({"conversation_handle":editor,"to":editor,"message":"self"}),
        json!({"conversation_handle":editor,"to":format!("{archivist}@away"),"message":"remote"}),
        json!({"conversation_handle":editor,"to":archivist,"message":" "}),
        json!({"conversation_handle":editor,"to":archivist,"status":"completed","message":"skip"}),
    ] {
        agent_request(&app, &a, "POST", path, body, StatusCode::BAD_REQUEST).await;
    }
    assert!(repo.inbox_events("archivist").unwrap().is_empty());
    let first = agent_request(&app, &a, "POST", path, open, StatusCode::OK).await;
    assert_eq!(first["status"], "open");
    assert_eq!(first["version"], 1);
    assert_eq!(first["assignee"], "archivist");
    assert_eq!(first["requester_handle"], editor);
    let id = first["id"].as_str().unwrap();
    let update = format!("{path}/{id}");
    let change = |handle: &str, status: &str| json!({"conversation_handle":handle, "status":status,"message":format!("Report {status}")});
    for (from, token, status, expected) in [
        (&archivist, &peer, "resolved", StatusCode::FORBIDDEN),
        (&editor, &peer, "withdrawn", StatusCode::FORBIDDEN),
        (&"user".to_owned(), &peer, "resolved", StatusCode::FORBIDDEN),
        (&outsider, &c, "resolved", StatusCode::FORBIDDEN),
        (&editor, &a, "resolved", StatusCode::FORBIDDEN),
        (&archivist, &b, "withdrawn", StatusCode::FORBIDDEN),
        (&archivist, &b, "progress", StatusCode::BAD_REQUEST),
        (&archivist, &b, "completed", StatusCode::BAD_REQUEST),
        (&archivist, &b, "open", StatusCode::BAD_REQUEST),
    ] {
        agent_request(&app, token, "POST", &update, change(from, status), expected).await;
    }
    let send = |to: &str| format!("/workspace/api/conversations/by-handle/{to}/messages");
    let note = |from: &str, id: &str| json!({"conversation_handle":from, "request_id":id,"message":"Checking two editions"});
    for (token, to, body, expected) in [
        (
            &a,
            editor.clone(),
            note(&archivist, id),
            StatusCode::FORBIDDEN,
        ),
        (
            &c,
            editor.clone(),
            note(&outsider, id),
            StatusCode::FORBIDDEN,
        ),
        (
            &b,
            outsider.clone(),
            note(&archivist, id),
            StatusCode::FORBIDDEN,
        ),
        (
            &b,
            format!("{editor}@away"),
            note(&archivist, id),
            StatusCode::BAD_REQUEST,
        ),
        (
            &b,
            editor.clone(),
            note(&archivist, "missing"),
            StatusCode::NOT_FOUND,
        ),
        (
            &b,
            editor.clone(),
            note(&archivist, id),
            StatusCode::ACCEPTED,
        ),
    ] {
        agent_request(&app, token, "POST", &send(&to), body, expected).await;
    }
    // A question in the other direction is an independent commitment.
    let question = agent_request(
        &app,
        &b,
        "POST",
        path,
        json!({"conversation_handle":archivist, "to":editor, "message":"Which edition?"}),
        StatusCode::OK,
    )
    .await;
    for (filter, expected) in [
        (format!("from={editor}"), json!([first])),
        (
            format!(
                "to={archivist}&from={editor}&project_path={}",
                archive.display()
            ),
            json!([first]),
        ),
        (
            format!(
                "to={editor}&project_path={}",
                settings.project_root.display()
            ),
            json!([question]),
        ),
        (format!("to={editor}&from={editor}"), json!([])),
        (
            format!("to={editor}&conversation_handle={outsider}"),
            json!([]),
        ),
        (format!("project_path={}", temp.path().display()), json!([])),
    ] {
        let rows = agent_request(
            &app,
            &c,
            "GET",
            &format!("{path}?{filter}"),
            Value::Null,
            StatusCode::OK,
        )
        .await;
        assert_eq!(rows["requests"], expected, "{filter}");
    }
    let question_url = format!("{path}/{}", question["id"].as_str().unwrap());
    agent_request(
        &app,
        &b,
        "POST",
        &question_url,
        change(&archivist, "withdrawn"),
        StatusCode::OK,
    )
    .await;
    let list = format!("{path}?conversation_handle={editor}");
    let waiting = agent_request(&app, &a, "GET", &list, Value::Null, StatusCode::OK).await;
    assert_eq!(waiting, json!({"requests":[first]}));
    let done = agent_request(
        &app, &b, "POST", &update,
        json!({"conversation_handle":archivist,"status":"resolved","message":"Archive unavailable."}),
        StatusCode::OK,
    ).await;
    assert_eq!(done["status"], "resolved");
    assert_eq!(done["version"], 2);
    assert_eq!(done["update"], "Archive unavailable.");
    agent_request(
        &app,
        &a,
        "POST",
        &update,
        change(&editor, "withdrawn"),
        StatusCode::CONFLICT,
    )
    .await;
    // Referencing a closed request never reopens or edits it.
    agent_request(
        &app,
        &a,
        "POST",
        &send(&archivist),
        note(&editor, id),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(
        request_json(app.clone(), "GET", path, None).await.1,
        json!({"requests":[]})
    );
    assert_eq!(
        request_json(app, "GET", &format!("{list}&from={editor}&all=true"), None)
            .await
            .1,
        json!({"requests":[done]})
    );
    let events = repo.inbox_events("editor").unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0].payload["request_id"], id);
    assert!(events[0].payload.get("request").is_none());
    assert_eq!(
        events[3].payload["request"],
        json!({"id":id,"status":"resolved","version":2})
    );
    assert_eq!(repo.inbox_events("archivist").unwrap().len(), 2);
    assert!(repo.inbox_events("other").unwrap().is_empty());
}

#[tokio::test]
async fn user_requests_allow_paired_replies_and_only_an_answer_wakes_the_requester() {
    use super::environment_auth_route_contracts::agent_request;
    use super::workspace_conversation_turn_route_contracts::ScriptedAgentTurnBackend;
    use spark_agent_adapter::{AgentSession, AgentTurnOutput};

    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    std::fs::create_dir_all(&settings.project_root).unwrap();
    crate::shared_store(&settings.data_dir)
        .ensure_project_paths(settings.project_root.to_str().unwrap())
        .unwrap();
    let app = crate::store_app(
        settings.clone(),
        std::sync::Arc::new(ScriptedAgentTurnBackend::new(vec![
            AgentTurnOutput::default(),
        ])),
    );
    let store = crate::shared_store(&settings.data_dir);
    let repo = spark_storage::ConversationRepository::new(store.clone());
    let [(editor, token), (_, impostor)] = ["editor", "user"].map(|id| {
        repo.touch_conversation(id, settings.project_root.to_str().unwrap())
            .unwrap();
        (
            repo.find_conversation_handle(id).unwrap().unwrap(),
            store
                .agent_tokens
                .token(AgentSession::Conversation(id.into()))
                .unwrap(),
        )
    });
    let path = "/workspace/api/conversation-requests";
    let ask = json!({"conversation_handle":editor,"to":"user","message":"Include the preview?"});
    let first = agent_request(&app, &token, "POST", path, ask.clone(), StatusCode::OK).await;
    let id = first["id"].as_str().unwrap();
    let url = format!("{path}/{id}");
    assert!(first["assignee"].is_null());
    assert_eq!(first["assignee_handle"], "user");
    assert_eq!(repo.inbox_sequence("editor").unwrap(), (0, 0));
    assert!(repo.pending_inbox_events("editor").unwrap().is_empty());
    assert!(repo.peer_requests(Some("user"), false).unwrap().is_empty());
    let answer =
        json!({"conversation_handle":"user","status":"resolved","message":"Just public dates."});
    for actor in [&token, &impostor] {
        agent_request(
            &app,
            actor,
            "POST",
            &url,
            answer.clone(),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    let item = &request_json(app.clone(), "GET", "/workspace/api/attention", None)
        .await
        .1["items"][0];
    assert_eq!(item["kind"], "user_request");
    assert_eq!(item["question"], ask["message"]);
    assert_eq!(item["conversation_id"], "editor");
    assert_eq!(item["id"], id);
    let graph = request_json(
        app.clone(),
        "GET",
        "/workspace/api/conversation-peer-links?include_chats=true",
        None,
    )
    .await
    .1;
    let chat = graph["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "editor")
        .unwrap();
    assert_eq!(chat["payload"]["needs_attention"], true);
    assert_eq!(graph["requests"], json!([]));
    assert!(!graph.to_string().contains("Include the preview?"));
    let filtered = agent_request(
        &app,
        &token,
        "GET",
        &format!("{path}?from={editor}&to=user"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(filtered["requests"], json!([first]));
    let (_, peer) = super::environment_auth_route_contracts::pair_token(&app, "peer").await;
    let result = agent_request(&app, &peer, "POST", &url, answer.clone(), StatusCode::OK).await;
    assert_eq!(result["status"], "resolved");
    assert_eq!(result["update"], answer["message"]);
    assert_eq!(
        request_json(app.clone(), "POST", &url, Some(answer))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let second = agent_request(&app, &token, "POST", path, ask, StatusCode::OK).await;
    agent_request(
        &app,
        &token,
        "POST",
        &format!("{path}/{}", second["id"].as_str().unwrap()),
        json!({"conversation_handle":editor,"status":"withdrawn","message":"I found the answer."}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        request_json(app, "GET", "/workspace/api/attention", None)
            .await
            .1["items"],
        json!([])
    );
    let events = repo.inbox_events("editor").unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[1].kind, "user.response");
    assert_eq!(events[1].payload["message"], "Just public dates.");
    assert!(events[1].delivered_at.is_some());
    assert_eq!(repo.inbox_sequence("editor").unwrap(), (2, 2));
    assert!(repo.peer_links().unwrap().is_empty());
}
