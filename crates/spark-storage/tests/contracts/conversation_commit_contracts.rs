use std::collections::BTreeMap;
use std::fs;

use serde_json::{json, Value};
use spark_storage::conversation::{
    record_from_snapshot, snapshot_from_record, Accepted, Admission, Answer, ArtifactChange,
    ArtifactCollection, ArtifactOutcome, CommitNotice, ConversationCommit,
    ConversationMetadataPatch, Delivery, EntityKind, EntityRow, ExecutionOutcome,
    FlowRequestApproval, MessageInput, Settlement, TransientStreamBody, TransientStreamEvent,
    TOOL_OUTPUT_INLINE_LIMIT_BYTES,
};
use spark_storage::{ConversationRepository, ConversationStore, ProjectRegistry, StorageError};

use crate::conversation_seed::{put_blob_reference, put_tool_output, write_rows};

fn setup(project_path: &str) -> (tempfile::TempDir, ConversationRepository) {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("spark-home");
    ProjectRegistry::new(&home)
        .ensure_project_paths(project_path)
        .expect("project paths");
    let store = ConversationStore::open(&home).expect("store");
    (temp, ConversationRepository::new(store))
}

fn conversation_dir(
    temp: &tempfile::TempDir,
    project_path: &str,
    conversation_id: &str,
) -> std::path::PathBuf {
    ProjectRegistry::new(temp.path().join("spark-home"))
        .ensure_project_paths(project_path)
        .expect("project paths")
        .conversations_dir
        .join(conversation_id)
}

/// The full projection of a conversation's committed state.
fn snapshot(repo: &ConversationRepository, conversation_id: &str) -> Value {
    repo.read_snapshot(conversation_id, None)
        .expect("read")
        .expect("snapshot")
}

/// The row a commit changed, by kind and id.
fn changed<'a>(commit: &'a ConversationCommit, kind: EntityKind, id: &str) -> &'a EntityRow {
    commit
        .changes
        .rows
        .iter()
        .find(|row| row.kind == kind && row.id == id)
        .unwrap_or_else(|| panic!("changed {kind:?} {id}"))
}

fn message(user_turn_id: &str, assistant_turn_id: &str, content: &str) -> MessageInput {
    MessageInput {
        admission: Admission::Start,
        user_turn_id: user_turn_id.to_string(),
        content: content.to_string(),
        attachments: None,
        client_request_sha256: None,
        expected_settings_revision: 0,
        settings: ConversationMetadataPatch::default(),
        held: false,
        assistant_turn_id: assistant_turn_id.to_string(),
        execution_settings: json!({}),
    }
}

/// Accept a message that starts `turn-assistant`.
fn start(
    repo: &ConversationRepository,
    conversation_id: &str,
    project_path: &str,
    content: &str,
) -> ConversationCommit {
    let (commit, accepted) = repo
        .accept_message(
            conversation_id,
            project_path,
            message("turn-user", "turn-assistant", content),
        )
        .expect("accept message");
    assert!(matches!(accepted, Accepted::Started { .. }), "{accepted:?}");
    commit.expect("acceptance commit")
}

/// Record one provider event of the running `turn-assistant`.
fn record(
    repo: &ConversationRepository,
    conversation_id: &str,
    project_path: &str,
    event: Value,
) -> Option<ConversationCommit> {
    repo.record_provider_event(
        conversation_id,
        project_path,
        "turn-assistant",
        &serde_json::from_value(event).expect("provider event"),
        &BTreeMap::new(),
    )
    .expect("record event")
    .commit
}

/// A completed tool call of `turn-assistant`.
fn tool_event(tool_call: Value) -> Value {
    json!({"kind": "tool_call_completed", "tool_call": tool_call})
}

/// Record a completed tool call carrying `output` (externalized when large).
fn record_tool(
    repo: &ConversationRepository,
    conversation_id: &str,
    project_path: &str,
    call_id: &str,
    output: &str,
) -> ConversationCommit {
    record(
        repo,
        conversation_id,
        project_path,
        tool_event(json!({"id": call_id, "output": output})),
    )
    .expect("tool commit")
}

/// The segment a tool call of `turn-assistant` writes.
fn tool_segment_id(call_id: &str) -> String {
    format!("segment-tool-turn-assistant-{call_id}")
}

/// Answer and settle `turn-assistant`.
fn settle(repo: &ConversationRepository, conversation_id: &str, project_path: &str) -> Settlement {
    record(
        repo,
        conversation_id,
        project_path,
        json!({"kind": "content_completed", "channel": "assistant",
            "phase": "final_answer", "message": "Done."}),
    );
    repo.settle_execution(
        conversation_id,
        project_path,
        "turn-assistant",
        ExecutionOutcome::Returned {
            final_text: Some("Done.".to_string()),
            token_usage: None,
            token_usage_breakdown: None,
            app_thread_id: None,
            app_turn_id: None,
            thread_resume_failure: None,
            continued_question: None,
        },
        &BTreeMap::new(),
    )
    .expect("settle")
}

#[test]
fn a_first_message_titles_its_chat_by_its_first_paragraph_of_prose() {
    use spark_storage::conversation::title_from_first_message;
    assert_eq!(
        title_from_first_message("Does this look right?\n\n```js\nconst a = 1\n```\n\nAnd this?"),
        "Does this look right?"
    );
    assert_eq!(
        title_from_first_message("Fix the bug\nwhere saves fail:\n```\npanic\n```"),
        "Fix the bug where saves fail:"
    );
    // Only code: the code, without its fences.
    assert_eq!(
        title_from_first_message("```rust\nfn main() {}\n```"),
        "fn main() {}"
    );
    assert_eq!(
        title_from_first_message(&"word ".repeat(20))
            .chars()
            .count(),
        64
    );
}

#[test]
fn accepting_a_message_creates_the_conversation_and_returns_only_changed_rows() {
    let project_path = "/projects/commit-basics";
    let _temp = tempfile::tempdir().expect("tempdir");
    let home = _temp.path().join("spark-home");
    let repo = ConversationRepository::new(ConversationStore::open(&home).expect("store"));

    let commit = start(
        &repo,
        "conversation-a",
        project_path,
        "Hello there commit boundary",
    );

    // One home-global revision per transaction, stamped on every changed row.
    assert_eq!(commit.revision, 1);
    assert_eq!(commit.changes.from_revision, 0);
    assert_eq!(commit.changes.watermark, 1);
    assert_eq!(commit.changes.rows.len(), 3);
    assert!(commit.changes.rows.iter().all(|row| row.revision == 1));
    let conversation = changed(&commit, EntityKind::Conversation, "conversation-a");
    let summary = conversation.payload.as_ref().expect("summary");
    assert_eq!(summary["title"], "Hello there commit boundary");
    assert_eq!(summary["handle"].as_str().unwrap().split('-').count(), 2);
    assert!(!summary["created_at"].as_str().unwrap().is_empty());
    assert!(summary.get("turns").is_none());
    assert_eq!(
        changed(&commit, EntityKind::Turn, "turn-user")
            .payload
            .as_ref()
            .unwrap()["content"],
        "Hello there commit boundary"
    );

    let second = record(
        &repo,
        "conversation-a",
        project_path,
        json!({"kind": "tool_call_started", "tool_call": {"id": "call-a"}}),
    )
    .expect("second commit");
    assert_eq!(second.revision, 2);
    // Only the new segment, the turn it started streaming and the
    // conversation's summary changed.
    assert_eq!(second.changes.rows.len(), 3, "{:?}", second.changes.rows);
    assert_eq!(
        changed(&second, EntityKind::Segment, &tool_segment_id("call-a")).order,
        Some(1)
    );
    assert_eq!(
        changed(&second, EntityKind::Turn, "turn-assistant")
            .payload
            .as_ref()
            .unwrap()["status"],
        "streaming"
    );

    let persisted = repo
        .read_snapshot("conversation-a", Some(project_path))
        .expect("read")
        .expect("snapshot");
    assert_eq!(persisted["revision"], 2);
    assert_eq!(persisted["turns"].as_array().expect("turns").len(), 2);
    assert_eq!(persisted["segments"][0]["id"], tool_segment_id("call-a"));
    // Every entity is a database row; no split conversation files exist.
    let stored = repo
        .store()
        .database()
        .read(|read| read.conversation("conversation-a"))
        .expect("rows")
        .expect("conversation row");
    assert_eq!(stored.turns.len(), 2);
    assert_eq!(stored.segments.len(), 1);
    assert_eq!(stored.metadata["revision"], 2);
    assert!(stored.metadata.get("turns").is_none());
    let root = conversation_dir(&_temp, project_path, "conversation-a");
    for legacy in [
        "conversation.json",
        "transcript.jsonl",
        "event-log.json",
        "events.jsonl",
        "provider-events.jsonl",
        "artifacts",
    ] {
        assert!(!root.join(legacy).exists(), "unexpected {legacy}");
    }
}

#[test]
fn provider_events_keep_segment_orders_stable_for_late_updates() {
    let project_path = "/projects/commit-orders";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-c", project_path, "Run two tools");
    for call_id in ["call-early", "call-late"] {
        record(
            &repo,
            "conversation-c",
            project_path,
            json!({"kind": "tool_call_started", "tool_call": {"id": call_id}}),
        )
        .expect("started");
    }
    let started = snapshot(&repo, "conversation-c")["revision"]
        .as_i64()
        .unwrap();

    // A late completion of the older tool keeps its original order even
    // though a newer segment now exists.
    let late = record_tool(&repo, "conversation-c", project_path, "call-early", "final");

    let persisted = repo
        .read_snapshot("conversation-c", Some(project_path))
        .expect("read")
        .expect("snapshot");
    let segments = persisted["segments"].as_array().expect("segments");
    let find = |id: &str| {
        segments
            .iter()
            .find(|segment| segment["id"] == id)
            .unwrap_or_else(|| panic!("segment {id}"))
    };
    let early = find(&tool_segment_id("call-early"));
    assert_eq!(early["order"], 1);
    assert_eq!(early["status"], "complete");
    assert_eq!(early["tool_call"]["output"], "final");
    assert_eq!(find(&tool_segment_id("call-late"))["order"], 2);
    assert_eq!(late.revision, started + 1);
}

/// A subagent's text, even one it calls final, is its own segment and never
/// the turn's reply.
#[test]
fn subagent_segments_stay_out_of_the_turns_final_answer() {
    let project_path = "/projects/commit-subagent";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-s", project_path, "Delegate");
    record(
        &repo,
        "conversation-s",
        project_path,
        json!({"kind": "content_completed", "channel": "assistant", "phase": "final_answer",
            "message": "Subagent report.", "source": {"item_id": "block-1", "parent_call_id": "toolu_agent"}}),
    );
    assert_eq!(snapshot(&repo, "conversation-s")["turns"][1]["content"], "");
    settle(&repo, "conversation-s", project_path);

    let persisted = snapshot(&repo, "conversation-s");
    assert_eq!(persisted["turns"][1]["content"], "Done.");
    assert_eq!(persisted["turns"][1]["status"], "complete");
    let report = persisted["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|segment| segment["content"] == "Subagent report.")
        .expect("subagent segment");
    assert_eq!(report["parent_call_id"], "toolu_agent");
    assert_eq!(
        report["id"],
        "segment-subagent-11-toolu_agent-assistant-turn-assistant-block-1"
    );
}

/// A subagent's failure is its own: the turn goes on to its answer.
#[test]
fn subagent_errors_fail_only_the_subagent() {
    let project_path = "/projects/commit-subagent-error";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-e", project_path, "Delegate");
    record(
        &repo,
        "conversation-e",
        project_path,
        json!({"kind": "content_delta", "channel": "assistant", "content_delta": "Working",
            "source": {"item_id": "block-0"}}),
    );
    let event = |value: Value, held: &BTreeMap<String, String>| {
        repo.record_provider_event(
            "conversation-e",
            project_path,
            "turn-assistant",
            &serde_json::from_value(value).expect("provider event"),
            held,
        )
        .expect("record event")
    };
    let source = json!({"item_id": "block-1", "parent_call_id": "toolu_agent"});
    let (child, _) = event(
        json!({"kind": "content_delta", "channel": "assistant", "content_delta": "Check",
            "source": source}),
        &BTreeMap::new(),
    )
    .opened
    .expect("subagent text opens");
    let parent = "segment-assistant-turn-assistant".to_string();
    let held = BTreeMap::from([
        (parent.clone(), "Working on it".to_string()),
        (child.clone(), "Checking colors".to_string()),
    ]);
    let ended = event(
        json!({"kind": "error", "error": "Subagent crashed.", "source": source}),
        &held,
    )
    .ended;
    assert_eq!(ended, vec![child.clone()]);
    let during = snapshot(&repo, "conversation-e");
    assert_eq!(during["turns"][1]["status"], "streaming");
    let segment = |snapshot: &Value, id: &str| {
        snapshot["segments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|segment| segment["id"] == id)
            .cloned()
            .expect("segment")
    };
    assert!(segment(&during, &parent).get("completed_at").is_none());
    assert_eq!(segment(&during, &child)["content"], "Checking colors");
    settle(&repo, "conversation-e", project_path);

    let persisted = snapshot(&repo, "conversation-e");
    assert_eq!(persisted["turns"][1]["status"], "complete");
    assert_eq!(persisted["turns"][1]["content"], "Done.");
    let failed = persisted["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|segment| segment["status"] == "failed")
        .expect("the subagent's failed segment");
    assert_eq!(failed["id"], child);
    assert_eq!(failed["content"], "Checking colors");
    assert_eq!(failed["parent_call_id"], "toolu_agent");
    assert_eq!(failed["error"], "Subagent crashed.");
}

/// A turn that fails after its subagent did leaves the subagent's own error.
#[test]
fn a_failed_turn_keeps_its_failed_subagents_error() {
    let project_path = "/projects/commit-subagent-then-turn-error";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-f", project_path, "Delegate");
    let source = json!({"item_id": "block-1", "parent_call_id": "toolu_agent"});
    for event in [
        json!({"kind": "content_delta", "channel": "assistant", "content_delta": "Check",
            "source": source}),
        json!({"kind": "error", "error": "Subagent crashed.", "source": source}),
    ] {
        record(&repo, "conversation-f", project_path, event);
    }
    repo.settle_execution(
        "conversation-f",
        project_path,
        "turn-assistant",
        ExecutionOutcome::Failed {
            message: "stream disconnected".to_string(),
            error_code: None,
            details: None,
        },
        &BTreeMap::new(),
    )
    .expect("settle");

    let persisted = snapshot(&repo, "conversation-f");
    assert_eq!(persisted["turns"][1]["error"], "stream disconnected");
    let child = persisted["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|segment| segment["parent_call_id"] == "toolu_agent")
        .expect("subagent segment");
    assert_eq!(child["status"], "failed");
    assert_eq!(child["error"], "Subagent crashed.");
}

/// Commit notices name the segments a commit ends and the executions it
/// settles or removes, so a listener can retire their display text. A return
/// that only waits for an answer settles nothing.
#[test]
fn commit_notices_name_ended_segments_and_settled_executions() {
    let project_path = "/projects/commit-notices";
    let (_temp, repo) = setup(project_path);
    let notices = std::sync::Arc::new(std::sync::Mutex::new(Vec::<CommitNotice>::new()));
    let sink = notices.clone();
    repo.store()
        .set_commit_listener(std::sync::Arc::new(move |notice: &CommitNotice| {
            sink.lock().unwrap().push(notice.clone());
        }));
    let since = |count: usize| notices.lock().unwrap()[count..].to_vec();
    let event = |conversation_id: &str, value: Value, held: &BTreeMap<String, String>| {
        repo.record_provider_event(
            conversation_id,
            project_path,
            "turn-assistant",
            &serde_json::from_value(value).expect("provider event"),
            held,
        )
        .expect("record event")
    };
    let delta = json!({"kind": "content_delta", "channel": "assistant",
        "content_delta": "Let", "source": {"item_id": "item-1"}});
    let mine = |segment_id: &str| {
        (
            "conversation-n".to_string(),
            "turn-assistant".to_string(),
            segment_id.to_string(),
        )
    };
    start(&repo, "conversation-n", project_path, "Ask first");

    // Opening a segment ends nothing; its end names it.
    let count = notices.lock().unwrap().len();
    let (segment_id, committed) = event("conversation-n", delta.clone(), &BTreeMap::new())
        .opened
        .expect("opened");
    assert_eq!(committed, "");
    let held = BTreeMap::from([(segment_id.clone(), "Let me ask.".to_string())]);
    let ended = event(
        "conversation-n",
        json!({"kind": "content_completed", "channel": "assistant",
            "message": "Let me ask.", "source": {"item_id": "item-1"}}),
        &held,
    );
    assert_eq!(ended.ended, [segment_id.clone()]);
    let closed: Vec<_> = since(count)
        .into_iter()
        .flat_map(|notice| notice.closed_segments)
        .collect();
    assert_eq!(closed, [mine(&segment_id)]);

    // A question-only return keeps the execution open.
    event(
        "conversation-n",
        json!({"kind": "request_user_input_requested", "source": {"item_id": "input-1"},
            "request_user_input": {"itemId": "input-1", "questions": [{"id": "decision",
                "header": "Approve", "question": "Approve?", "isOther": false,
                "isSecret": false, "options": [{"label": "Approve", "description": "Go"}]}]}}),
        &BTreeMap::new(),
    );
    let count = notices.lock().unwrap().len();
    let waiting = repo
        .settle_execution(
            "conversation-n",
            project_path,
            "turn-assistant",
            ExecutionOutcome::Returned {
                final_text: None,
                token_usage: None,
                token_usage_breakdown: None,
                app_thread_id: None,
                app_turn_id: None,
                thread_resume_failure: None,
                continued_question: None,
            },
            &BTreeMap::new(),
        )
        .expect("question-only return");
    assert!(!waiting.settled);
    assert!(since(count)
        .iter()
        .all(|notice| notice.settled_executions.is_empty()));

    // The answer's continuation settles it, once.
    let (_, answer) = repo
        .answer_question(
            "conversation-n",
            project_path,
            "decision",
            &BTreeMap::from([("decision".to_string(), "Approve".to_string())]),
            None,
        )
        .expect("answer");
    assert!(matches!(answer, Answer::Answered(_)), "{answer:?}");
    let count = notices.lock().unwrap().len();
    assert!(settle(&repo, "conversation-n", project_path).settled);
    let settled: Vec<_> = since(count)
        .into_iter()
        .flat_map(|notice| notice.settled_executions)
        .collect();
    assert_eq!(
        settled,
        [("conversation-n".to_string(), "turn-assistant".to_string())]
    );

    // Deleting a conversation removes its open execution.
    start(
        &repo,
        "conversation-gone",
        project_path,
        "Stream then vanish",
    );
    event("conversation-gone", delta, &BTreeMap::new());
    let count = notices.lock().unwrap().len();
    repo.delete_conversation("conversation-gone", project_path)
        .expect("delete");
    let removed = since(count);
    assert_eq!(removed.len(), 1);
    assert_eq!(
        removed[0].settled_executions,
        [(
            "conversation-gone".to_string(),
            "turn-assistant".to_string()
        )]
    );
}

/// A provider error naming no item, as Codex reports one, ends every open
/// segment of the turn with the text held for it and the failure
/// lifecycle, and its commit names them all. The execution stays open
/// until the backend's outcome settles it.
#[test]
fn a_provider_error_ends_every_open_segment_but_not_the_execution() {
    let project_path = "/projects/commit-error";
    let (_temp, repo) = setup(project_path);
    let notices = std::sync::Arc::new(std::sync::Mutex::new(Vec::<CommitNotice>::new()));
    let sink = notices.clone();
    repo.store()
        .set_commit_listener(std::sync::Arc::new(move |notice: &CommitNotice| {
            sink.lock().unwrap().push(notice.clone());
        }));
    start(&repo, "conversation-e", project_path, "Work");
    let event = |value: Value, held: &BTreeMap<String, String>| {
        repo.record_provider_event(
            "conversation-e",
            project_path,
            "turn-assistant",
            &serde_json::from_value(value).expect("provider event"),
            held,
        )
        .expect("record event")
    };
    let mut held = BTreeMap::new();
    for (delta, text) in [
        (
            json!({"kind": "content_delta", "channel": "reasoning", "content_delta": "Th",
                "source": {"item_id": "reasoning-1"}}),
            "Thinking",
        ),
        (
            json!({"kind": "content_delta", "channel": "assistant", "content_delta": "Wo",
                "source": {"item_id": "message-1"}}),
            "Working",
        ),
    ] {
        let (segment_id, _) = event(delta, &BTreeMap::new()).opened.expect("opened");
        held.insert(segment_id, text.to_string());
    }
    event(
        json!({"kind": "tool_call_started", "tool_call": {"id": "call-1"}}),
        &BTreeMap::new(),
    );
    let (tool, _) = event(
        json!({"kind": "tool_call_updated", "content_delta": "out",
            "source": {"item_id": "call-1"}}),
        &BTreeMap::new(),
    )
    .opened
    .expect("tool output opened");
    assert_eq!(tool, tool_segment_id("call-1"));
    held.insert(tool.clone(), "output so far".to_string());
    let count = notices.lock().unwrap().len();

    let outcome = event(
        json!({"kind": "error", "error": "stream disconnected",
            "source": {"backend": "codex-app-server", "raw_kind": "error"}}),
        &held,
    );

    let mut ended = outcome.ended.clone();
    ended.sort();
    assert_eq!(ended, held.keys().cloned().collect::<Vec<_>>());
    let notices = notices.lock().unwrap()[count..].to_vec();
    let closed: Vec<_> = notices
        .iter()
        .flat_map(|notice| notice.closed_segments.iter().map(|(_, _, id)| id.clone()))
        .collect();
    for segment_id in held.keys() {
        assert!(closed.contains(segment_id), "{segment_id}: {closed:?}");
    }
    assert!(notices
        .iter()
        .all(|notice| notice.settled_executions.is_empty()));
    let persisted = snapshot(&repo, "conversation-e");
    for (segment_id, text) in &held {
        let segment = persisted["segments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|segment| &segment["id"] == segment_id)
            .unwrap_or_else(|| panic!("segment {segment_id}"));
        assert_eq!(segment["status"], "failed", "{segment}");
        assert!(segment["completed_at"].is_string(), "{segment}");
        let stored = if segment_id == &tool {
            assert_eq!(
                segment["tool_call"]["error_code"],
                "tool_completion_missing"
            );
            &segment["tool_call"]["output"]
        } else {
            &segment["content"]
        };
        assert_eq!(stored, text.as_str(), "{segment}");
    }
    let assistant = persisted["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|turn| turn["id"] == "turn-assistant")
        .unwrap();
    assert_eq!(assistant["status"], "failed", "{assistant}");
    assert_eq!(assistant["error"], "stream disconnected", "{assistant}");

    let settlement = repo
        .settle_execution(
            "conversation-e",
            project_path,
            "turn-assistant",
            ExecutionOutcome::Failed {
                message: "stream disconnected".to_string(),
                error_code: None,
                details: None,
            },
            &BTreeMap::new(),
        )
        .expect("settle");
    assert!(settlement.settled);
}

/// A question-only return waits for its answer's continuation even with
/// its provider turn boundary recorded after the question; the continuation's
/// own return settles, failing when it brought no final answer.
#[test]
fn a_question_only_return_waits_for_its_continuation_which_settles() {
    let project_path = "/projects/commit-continuation";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-q", project_path, "Ask first");
    record(
        &repo,
        "conversation-q",
        project_path,
        json!({"kind": "request_user_input_requested", "source": {"item_id": "input-1"},
            "request_user_input": {"itemId": "input-1", "questions": [{"id": "decision",
                "header": "Approve", "question": "Approve?", "isOther": false,
                "isSecret": false, "options": [{"label": "Approve", "description": "Go"}]}]}}),
    );
    record(
        &repo,
        "conversation-q",
        project_path,
        json!({"kind": "turn_completed", "status": "completed",
            "source": {"app_turn_id": "app-turn", "raw_kind": "turn_completed"}}),
    );
    let (_, answer) = repo
        .answer_question(
            "conversation-q",
            project_path,
            "decision",
            &BTreeMap::from([("decision".to_string(), "Approve".to_string())]),
            None,
        )
        .expect("answer");
    let Answer::Answered(answered) = answer else {
        panic!("{answer:?}");
    };
    let returned = |continued_question: Option<String>| {
        repo.settle_execution(
            "conversation-q",
            project_path,
            "turn-assistant",
            ExecutionOutcome::Returned {
                final_text: None,
                token_usage: None,
                token_usage_breakdown: None,
                app_thread_id: None,
                app_turn_id: None,
                thread_resume_failure: None,
                continued_question,
            },
            &BTreeMap::new(),
        )
        .expect("return")
        .settled
    };

    assert!(!returned(None), "the original return waits");
    assert!(returned(Some(answered.segment_id.clone())));
    let persisted = snapshot(&repo, "conversation-q");
    let assistant = persisted["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|turn| turn["id"] == "turn-assistant")
        .unwrap();
    assert_eq!(assistant["status"], "failed", "{assistant}");
    assert_eq!(
        assistant["error"], "The agent completed the turn without a final answer.",
        "{assistant}"
    );
    // Settled once: a late return changes nothing.
    assert!(!returned(Some(answered.segment_id)));
}

#[test]
fn a_form_question_keeps_only_a_valid_typed_reply_and_expires_when_withdrawn() {
    use spark_common::forms::FormReply;
    let project_path = "/projects/commit-form";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-f", project_path, "Ask with a form");
    let form = json!({"harness": "acp:fake", "harness_label": "Fake", "message": "Pick.",
        "schema": {"type": "object", "properties": {
            "count": {"type": "integer"}, "agree": {"type": "boolean"},
            "note": {"type": "string", "enum": ["a", "bb"], "minLength": 2}},
            "required": ["count", "agree"]}});
    let ask = |request_id: &str, status: Option<&str>| {
        let mut request = json!({"request_id": request_id, "questions": [], "form": form});
        if let Some(status) = status {
            request["status"] = json!(status);
        }
        record(
            &repo,
            "conversation-f",
            project_path,
            json!({"kind": "request_user_input_requested", "source": {"item_id": request_id},
                "request_user_input": request}),
        );
    };
    let answer = |request_id: &str, reply: Option<Value>| {
        let reply = reply.map(|reply| serde_json::from_value::<FormReply>(reply).unwrap());
        repo.answer_question(
            "conversation-f",
            project_path,
            request_id,
            &BTreeMap::from([("count".to_string(), "0".to_string())]),
            reply.as_ref(),
        )
        .map(|(_, answer)| answer)
    };
    let asked = |request_id: &str| {
        snapshot(&repo, "conversation-f")["segments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|segment| segment["request_user_input"]["request_id"] == request_id)
            .cloned()
            .unwrap()
    };

    ask("acp-form-1", None);
    assert_eq!(asked("acp-form-1")["status"], "pending");
    assert_eq!(asked("acp-form-1")["request_user_input"]["form"], form);
    assert_eq!(asked("acp-form-1")["content"], "Pick.");
    for invalid in [
        None,
        Some(json!({"action": "accept", "content": {"count": "0", "agree": false}})),
        Some(json!({"action": "accept", "content": {"agree": false}})),
        Some(json!({"action": "accept", "content": {"count": 0, "agree": false, "other": 1}})),
        // A listed choice still has to meet the field's other constraints.
        Some(json!({"action": "accept", "content": {"count": 0, "agree": false, "note": "a"}})),
    ] {
        assert!(
            answer("acp-form-1", invalid.clone()).is_err(),
            "{invalid:?}"
        );
        assert_eq!(asked("acp-form-1")["status"], "pending", "{invalid:?}");
    }
    let reply = json!({"action": "accept", "content": {"count": 0, "agree": false}});
    let Answer::Answered(answered) = answer("acp-form-1", Some(reply.clone())).unwrap() else {
        panic!("answered");
    };
    assert_eq!(answered.request["reply"], reply);
    let persisted = asked("acp-form-1");
    assert_eq!(persisted["status"], "complete");
    assert_eq!(persisted["request_user_input"]["status"], "answered");
    assert_eq!(
        persisted["request_user_input"]["reply"], reply,
        "kept as typed"
    );
    assert_eq!(persisted["request_user_input"]["answers"], json!({}));
    assert_eq!(persisted["content"], "Accepted.\ncount: 0\nagree: false");
    assert!(matches!(
        answer("acp-form-1", Some(reply)).unwrap(),
        Answer::Unchanged
    ));
    assert!(answer("acp-form-1", Some(json!({"action": "decline"}))).is_err());

    // A form the turn withdraws expires, takes no reply and never revives.
    ask("acp-form-2", None);
    ask("acp-form-2", Some("expired"));
    assert_eq!(
        asked("acp-form-2")["request_user_input"]["status"],
        "expired"
    );
    assert!(answer("acp-form-2", Some(json!({"action": "cancel"}))).is_err());
    ask("acp-form-2", None);
    assert_eq!(
        asked("acp-form-2")["request_user_input"]["status"],
        "expired"
    );

    // A question with string answers takes no form reply, and a form no answers.
    record(
        &repo,
        "conversation-f",
        project_path,
        json!({"kind": "request_user_input_requested", "source": {"item_id": "input-1"},
            "request_user_input": {"itemId": "input-1", "questions": [
                {"id": "count", "header": "Count", "question": "How many?"}]}}),
    );
    assert!(answer("input-1", Some(json!({"action": "decline"}))).is_err());
    assert!(matches!(
        answer("input-1", None).unwrap(),
        Answer::Answered(_)
    ));
}

/// A steer the running turn accepted but ended without reading fails on the
/// provider's report, though no delivered event came and the execution never
/// held its row. Text held when it was accepted stays before it, and the
/// turn still settles.
#[test]
fn a_steer_the_turn_never_read_fails_on_the_providers_report() {
    let project_path = "/projects/commit-steer";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-s", project_path, "Start");
    let opened = repo
        .record_provider_event(
            "conversation-s",
            project_path,
            "turn-assistant",
            &serde_json::from_value(json!({"kind": "content_delta", "channel": "assistant",
                "content_delta": "Work", "source": {"item_id": "item-1"}}))
            .expect("event"),
            &BTreeMap::new(),
        )
        .expect("delta");
    let (open_segment, _) = opened.opened.expect("opened");
    let mut steer = message("turn-steer", "unused", "Also do this");
    steer.admission = Admission::Send;
    let (_, accepted) = repo
        .accept_message("conversation-s", project_path, steer)
        .expect("steer");
    assert!(
        matches!(accepted, Accepted::DeliveryPending { .. }),
        "{accepted:?}"
    );
    repo.record_message_delivery("conversation-s", project_path, "turn-steer", true)
        .expect("handed to the provider");

    let held = BTreeMap::from([(open_segment.clone(), "Working".to_string())]);
    record(
        &repo,
        "conversation-s",
        project_path,
        json!({"kind": "user_message_not_delivered", "source": {"item_id": "turn-steer"},
            "message": "Not sent: the turn ended before the agent read it."}),
    )
    .expect("report commit");
    repo.record_provider_event(
        "conversation-s",
        project_path,
        "turn-assistant",
        &serde_json::from_value(json!({"kind": "content_completed", "channel": "assistant",
            "message": "Working", "source": {"item_id": "item-1"}}))
        .expect("event"),
        &held,
    )
    .expect("completion");
    assert!(settle(&repo, "conversation-s", project_path).settled);

    let persisted = snapshot(&repo, "conversation-s");
    let segment = |id: &str| {
        persisted["segments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|segment| segment["id"] == id)
            .unwrap_or_else(|| panic!("segment {id}: {persisted}"))
            .clone()
    };
    let steer = segment("segment-user-message-turn-steer");
    assert_eq!(steer["status"], "failed", "{steer}");
    assert_eq!(
        steer["error"],
        "Not sent: the turn ended before the agent read it."
    );
    assert_eq!(steer["content"], "Also do this");
    assert_eq!(segment(&open_segment)["content"], "Working");
    let assistant = persisted["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|turn| turn["id"] == "turn-assistant")
        .unwrap();
    assert_eq!(assistant["status"], "complete", "{assistant}");
}

/// Delivery reports outlive their execution: after it settles they still
/// record delivery truth, and never revive it. The same outcome again
/// changes nothing. A delivered message the turn ended without reading
/// fails; a delivery after that, an unknown message or a report from
/// another execution is rejected and recreates nothing.
#[test]
fn delivery_reports_after_settlement_record_only_delivery_truth() {
    let project_path = "/projects/commit-delivery";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-d", project_path, "Start");
    for id in ["turn-read", "turn-unread"] {
        let mut steer = message(id, "unused", "Also do this");
        steer.admission = Admission::Send;
        let (_, accepted) = repo
            .accept_message("conversation-d", project_path, steer)
            .expect("steer");
        assert!(
            matches!(accepted, Accepted::DeliveryPending { .. }),
            "{accepted:?}"
        );
        repo.record_message_delivery("conversation-d", project_path, id, true)
            .expect("handed to the provider");
    }
    assert!(settle(&repo, "conversation-d", project_path).settled);
    let report = |kind: &str, message_id: &str, turn_id: &str| {
        repo.record_provider_event(
            "conversation-d",
            project_path,
            turn_id,
            &serde_json::from_value(json!({"kind": kind, "source": {"item_id": message_id},
                "message": "Not sent."}))
            .expect("event"),
            &BTreeMap::new(),
        )
    };
    let row = |collection: &str, id: &str| {
        snapshot(&repo, "conversation-d")[collection]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .cloned()
    };

    assert!(
        report("user_message_delivered", "turn-read", "turn-assistant")
            .expect("late delivered report")
            .commit
            .is_some()
    );
    assert!(report(
        "user_message_not_delivered",
        "turn-unread",
        "turn-assistant"
    )
    .expect("late not-delivered report")
    .commit
    .is_some());
    let assistant = row("turns", "turn-assistant").unwrap();
    assert_eq!(assistant["status"], "complete", "{assistant}");
    assert_eq!(assistant["content"], "Done.", "{assistant}");
    assert!(!settle(&repo, "conversation-d", project_path).settled);

    for (kind, message_id) in [
        ("user_message_delivered", "turn-read"),
        ("user_message_not_delivered", "turn-unread"),
    ] {
        let repeated = report(kind, message_id, "turn-assistant").expect("same outcome");
        assert!(repeated.commit.is_none(), "{kind} {message_id}");
    }
    for (kind, message_id, turn_id) in [
        ("user_message_delivered", "turn-unread", "turn-assistant"),
        ("user_message_delivered", "turn-missing", "turn-assistant"),
        ("user_message_delivered", "turn-read", "turn-other"),
    ] {
        let error = report(kind, message_id, turn_id).expect_err("rejected report");
        assert!(
            matches!(error, StorageError::ConversationCommitRejected { .. }),
            "{kind} {message_id} {turn_id}: {error:?}"
        );
    }
    let error = repo
        .record_message_delivery("conversation-d", project_path, "turn-missing", false)
        .expect_err("no such accepted message");
    assert!(
        matches!(error, StorageError::ConversationCommitRejected { .. }),
        "{error:?}"
    );

    assert!(row("segments", "segment-user-message-turn-missing").is_none());
    let read = row("segments", "segment-user-message-turn-read").unwrap();
    assert_eq!(read["status"], "complete", "{read}");
    assert!(read["delivered_at"].is_string(), "{read}");
    let unread = row("segments", "segment-user-message-turn-unread").unwrap();
    assert_eq!(unread["status"], "failed", "{unread}");
    assert_eq!(unread["error"], "Not sent.", "{unread}");
    assert!(unread.get("delivered_at").is_none(), "{unread}");

    // The turn ended without reading the message it took.
    assert!(
        report("user_message_not_delivered", "turn-read", "turn-assistant")
            .expect("not read")
            .commit
            .is_some()
    );
    let unread_after_reading = row("segments", "segment-user-message-turn-read").unwrap();
    assert_eq!(unread_after_reading["status"], "failed");
    assert_eq!(
        unread_after_reading["order"], read["order"],
        "keeps its place"
    );
    report("user_message_delivered", "turn-read", "turn-assistant")
        .expect_err("delivered after not delivered");
}

/// Operations on a conversation that does not exist, or on a turn that owns
/// no execution, write nothing.
#[test]
fn operations_on_missing_conversations_or_turns_write_nothing() {
    let project_path = "/projects/commit-rejects";
    let (_temp, repo) = setup(project_path);
    let watermark = || {
        repo.store()
            .database()
            .read(|read| Ok(read.watermark()))
            .unwrap()
    };
    let event = || -> spark_common::events::TurnStreamEvent {
        serde_json::from_value(json!({"kind": "tool_call_started", "tool_call": {"id": "x"}}))
            .unwrap()
    };

    let error = repo
        .record_provider_event(
            "conversation-d",
            project_path,
            "turn-assistant",
            &event(),
            &BTreeMap::new(),
        )
        .expect_err("event for an unknown conversation");
    assert!(matches!(
        error,
        StorageError::ConversationCommitRejected { .. }
    ));
    let error = repo
        .change_artifacts(
            "conversation-d",
            project_path,
            Vec::new(),
            Some("flow launched".to_string()),
        )
        .expect_err("artifacts of an unknown conversation");
    assert!(matches!(
        error,
        StorageError::ConversationCommitRejected { .. }
    ));
    assert_eq!(watermark(), 0);
    assert!(repo
        .read_snapshot("conversation-d", Some(project_path))
        .expect("read")
        .is_none());

    // An event for a turn that owns no execution is ignored: no revision.
    repo.touch_conversation("conversation-d", project_path)
        .expect("create");
    let before = snapshot(&repo, "conversation-d");
    let mark = watermark();
    let outcome = repo
        .record_provider_event(
            "conversation-d",
            project_path,
            "turn-missing",
            &event(),
            &BTreeMap::new(),
        )
        .expect("ignored event");
    assert!(outcome.commit.is_none());
    assert_eq!(watermark(), mark);
    assert_eq!(snapshot(&repo, "conversation-d"), before);
}

#[test]
fn settings_updates_and_workflow_events_commit_as_rows() {
    let project_path = "/projects/commit-metadata";
    let (_temp, repo) = setup(project_path);

    let (commit, _) = repo
        .update_settings(
            "conversation-e",
            project_path,
            None,
            ConversationMetadataPatch {
                chat_mode: Some("plan".to_string()),
                provider: Some("codex".to_string()),
                model: Some(Some("gpt-5.3-codex".to_string())),
                ..ConversationMetadataPatch::default()
            },
        )
        .expect("settings commit");
    let commit = commit.expect("commit");
    assert_eq!(commit.revision, 1);
    // The metadata travels as the conversation row; the mode change as a turn.
    let metadata = &changed(&commit, EntityKind::Conversation, "conversation-e")
        .payload
        .as_ref()
        .unwrap()["metadata"];
    assert_eq!(metadata["chat_mode"], "plan");
    assert_eq!(metadata["model"], "gpt-5.3-codex");
    let settings_revision = metadata["settings_revision"].as_i64().unwrap();
    assert_eq!(settings_revision, commit.revision);
    assert!(commit
        .changes
        .rows
        .iter()
        .any(|row| row.kind == EntityKind::Turn
            && row.payload.as_ref().unwrap()["kind"] == "mode_change"));

    // The workflow event is its own row.
    let (event, outcome) = repo
        .change_artifacts(
            "conversation-e",
            project_path,
            Vec::new(),
            Some("flow launched".to_string()),
        )
        .expect("event commit");
    assert_eq!(outcome, ArtifactOutcome::Changed(Vec::new()));
    assert!(event
        .expect("event commit")
        .changes
        .rows
        .iter()
        .any(|row| row.kind == EntityKind::Artifact
            && row.collection.as_deref() == Some("event_log")));

    let (cleared, _) = repo
        .update_settings(
            "conversation-e",
            project_path,
            Some(settings_revision),
            ConversationMetadataPatch {
                model: Some(None),
                ..ConversationMetadataPatch::default()
            },
        )
        .expect("clear model");
    assert_eq!(
        changed(
            &cleared.expect("clear commit"),
            EntityKind::Conversation,
            "conversation-e"
        )
        .payload
        .as_ref()
        .unwrap()["metadata"]["model"],
        Value::Null
    );

    let persisted = repo
        .read_snapshot("conversation-e", Some(project_path))
        .expect("read")
        .expect("snapshot");
    assert_eq!(persisted["chat_mode"], "plan");
    assert_eq!(persisted["model"], Value::Null);
    assert_eq!(persisted["event_log"][0]["message"], "flow launched");
}

#[test]
fn tool_events_externalize_oversized_outputs() {
    let project_path = "/projects/commit-tool-output";
    let (temp, repo) = setup(project_path);
    let big_output = format!(
        "line\u{2014}{}",
        "y".repeat(TOOL_OUTPUT_INLINE_LIMIT_BYTES * 2)
    );
    let segment_id = tool_segment_id("call-1");
    let read_output = |segment_id: &str| {
        repo.read_segment_tool_output("conversation-h", Some(project_path), segment_id)
            .expect("read output")
    };

    start(&repo, "conversation-h", project_path, "Run tools");
    let commit = record_tool(&repo, "conversation-h", project_path, "call-1", &big_output);
    record_tool(
        &repo,
        "conversation-h",
        project_path,
        "../escape",
        &big_output,
    );

    // The persisted transcript and the commit both carry the bounded preview,
    // with no output_artifact path and no filesystem blobs created.
    let persisted = snapshot(&repo, "conversation-h");
    let stored_segment = |id: &str| {
        persisted["segments"]
            .as_array()
            .expect("segments")
            .iter()
            .find(|segment| segment["id"] == id)
            .unwrap_or_else(|| panic!("segment {id}"))["tool_call"]
            .clone()
    };
    let stored = stored_segment(&segment_id);
    assert_eq!(stored["output_truncated"], true);
    assert_eq!(
        stored["output_size"].as_u64().expect("size") as usize,
        big_output.len()
    );
    assert!(stored["output"].as_str().expect("preview").len() <= TOOL_OUTPUT_INLINE_LIMIT_BYTES);
    assert!(stored.get("output_artifact").is_none(), "{stored}");
    assert_eq!(
        changed(&commit, EntityKind::Segment, &segment_id)
            .payload
            .as_ref()
            .unwrap()["tool_call"]["output_truncated"],
        true
    );

    // Full output lives in SQLite `tool_outputs`, never under `tool-output/`.
    assert!(!conversation_dir(&temp, project_path, "conversation-h")
        .join("tool-output")
        .exists());
    assert_eq!(read_output(&segment_id), Some(big_output.clone()));

    // Non-filesystem-safe segment ids are also stored safely in SQLite without
    // touching the filesystem.
    let unsafe_id = tool_segment_id("../escape");
    let unsafe_stored = stored_segment(&unsafe_id);
    assert_eq!(unsafe_stored["output_truncated"], true);
    assert_eq!(read_output(&unsafe_id), Some(big_output.clone()));
    assert!(!conversation_dir(&temp, project_path, "conversation-h")
        .join("tool-output")
        .exists());

    // An event echoing the already-truncated preview preserves the `tool_outputs` row.
    record(
        &repo,
        "conversation-h",
        project_path,
        tool_event(json!({
            "id": "call-1",
            "output": stored["output"],
            "output_size": stored["output_size"],
            "output_truncated": true,
            "status": "complete",
        })),
    );
    assert_eq!(read_output(&segment_id), Some(big_output.clone()));

    // A new oversized output replaces the stored row in place.
    let second_output = "z".repeat(TOOL_OUTPUT_INLINE_LIMIT_BYTES * 2);
    record_tool(
        &repo,
        "conversation-h",
        project_path,
        "call-1",
        &second_output,
    );
    assert_eq!(read_output(&segment_id), Some(second_output));

    // A new oversized output with the same preview prefix and byte length still
    // updates the stored `tool_outputs` row.
    let same_prefix_different_tail =
        format!("{}TAIL", "z".repeat(TOOL_OUTPUT_INLINE_LIMIT_BYTES * 2 - 4));
    record_tool(
        &repo,
        "conversation-h",
        project_path,
        "call-1",
        &same_prefix_different_tail,
    );
    assert_eq!(read_output(&segment_id), Some(same_prefix_different_tail));

    // Replacing a truncated tool output with a small inline output deletes its
    // `tool_outputs` row in the same transaction.
    record_tool(&repo, "conversation-h", project_path, "call-1", "short");
    assert_eq!(read_output(&segment_id), None);
    assert_eq!(
        repo.store()
            .database()
            .read(|read| read.tool_output("conversation-h", &segment_id))
            .unwrap(),
        None
    );
}

/// A launch or recovery result is recorded only while its target still
/// waits for it; a newer decision or an earlier result keeps its state,
/// except a run started before its request's rejection.
#[test]
fn results_apply_only_to_artifacts_still_waiting_for_them() {
    let project_path = "/projects/commit-artifact-results";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-r", project_path, "Plan it");
    settle(&repo, "conversation-r", project_path);
    let change = |change: ArtifactChange| {
        repo.change_artifacts("conversation-r", project_path, vec![change], None)
            .expect("artifact operation")
            .1
    };
    let create = |collection: ArtifactCollection, id: &str, status: &str| {
        let outcome = change(ArtifactChange::Create {
            collection,
            artifact: json!({"id": id, "status": status}),
            owner: None,
            anchor_kind: "artifact".to_string(),
        });
        assert!(
            matches!(outcome, ArtifactOutcome::Changed(_)),
            "{outcome:?}"
        );
    };
    let refused = |outcome: ArtifactOutcome, expected: &str| match outcome {
        ArtifactOutcome::NotAllowed { status, .. } => assert_eq!(status, expected),
        outcome => panic!("expected a refusal in {expected}: {outcome:?}"),
    };
    let launched = |collection, artifact_id: &str, result: Result<&str, &str>| {
        change(ArtifactChange::LaunchResult {
            collection,
            artifact_id: artifact_id.to_string(),
            result: result.map(str::to_string).map_err(str::to_string),
        })
    };
    create(ArtifactCollection::FlowRunRequests, "request-r", "pending");
    create(ArtifactCollection::FlowLaunches, "launch-r", "pending");
    create(ArtifactCollection::RunRecoveries, "recovery-r", "pending");

    // A request rejected while its approval launches keeps its rejection
    // through a failed launch, and links the run of one that started.
    change(ArtifactChange::ApproveFlowRequest {
        request_id: "request-r".to_string(),
        message: "Go.".to_string(),
        approval: FlowRequestApproval {
            flow_name: "ops/review".to_string(),
            ..FlowRequestApproval::default()
        },
    });
    change(ArtifactChange::RejectFlowRequest {
        request_id: "request-r".to_string(),
        message: "Stop.".to_string(),
    });
    refused(
        launched(
            ArtifactCollection::FlowRunRequests,
            "request-r",
            Err("late"),
        ),
        "rejected",
    );
    assert!(matches!(
        launched(
            ArtifactCollection::FlowRunRequests,
            "request-r",
            Ok("run-1"),
        ),
        ArtifactOutcome::Changed(_)
    ));
    refused(
        launched(
            ArtifactCollection::FlowRunRequests,
            "request-r",
            Ok("run-5"),
        ),
        "launched",
    );
    // A direct launch and a recovery take one result.
    assert!(matches!(
        launched(ArtifactCollection::FlowLaunches, "launch-r", Ok("run-2")),
        ArtifactOutcome::Changed(_)
    ));
    refused(
        launched(ArtifactCollection::FlowLaunches, "launch-r", Err("late")),
        "launched",
    );
    let recovered = || {
        change(ArtifactChange::RecoveryResult {
            recovery_id: "recovery-r".to_string(),
            status: "started".to_string(),
            result_run_id: "run-3".to_string(),
            error: None,
        })
    };
    assert!(matches!(recovered(), ArtifactOutcome::Changed(_)));
    refused(recovered(), "started");

    let after = snapshot(&repo, "conversation-r");
    let artifact = |collection: &str, id: &str| {
        after[collection]
            .as_array()
            .unwrap()
            .iter()
            .find(|artifact| artifact["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{collection} {id}"))
    };
    let request = artifact("flow_run_requests", "request-r");
    assert_eq!(
        (&request["status"], &request["run_id"]),
        (&json!("launched"), &json!("run-1"))
    );
    let launch = artifact("flow_launches", "launch-r");
    assert_eq!(
        (&launch["status"], &launch["run_id"]),
        (&json!("launched"), &json!("run-2"))
    );
    assert!(launch.get("launch_error").is_none());
    let recovery = artifact("run_recoveries", "recovery-r");
    assert_eq!(recovery["status"], "started");
    assert_eq!(recovery["result_run_id"], "run-3");
}

#[test]
fn commit_snapshot_projection_round_trips_read_snapshot_output() {
    let project_path = "/projects/commit-roundtrip";
    let (_temp, repo) = setup(project_path);

    start(&repo, "conversation-f", project_path, "Round trip");
    record(
        &repo,
        "conversation-f",
        project_path,
        json!({"kind": "session_start"}),
    )
    .expect("agent event");
    settle(&repo, "conversation-f", project_path);
    let (_, outcome) = repo
        .change_artifacts(
            "conversation-f",
            project_path,
            vec![ArtifactChange::Create {
                collection: ArtifactCollection::FlowRunRequests,
                artifact: json!({"id": "request-a", "status": "pending"}),
                owner: None,
                anchor_kind: "flow_run_request".to_string(),
            }],
            None,
        )
        .expect("artifact commit");
    assert!(
        matches!(outcome, ArtifactOutcome::Changed(_)),
        "{outcome:?}"
    );

    let snapshot = repo
        .read_snapshot("conversation-f", Some(project_path))
        .expect("read")
        .expect("snapshot");
    let record = record_from_snapshot(&snapshot).expect("record");
    let segments = &record.transcript.segments;
    assert!(segments
        .iter()
        .any(|segment| segment.extra.get("event_kind") == Some(&json!("session_start"))));
    let anchor = segments
        .iter()
        .find(|segment| segment.artifact_id.as_deref() == Some("request-a"))
        .expect("anchor segment");
    assert_eq!(anchor.kind, "flow_run_request");
    assert_eq!(anchor.turn_id, "turn-assistant");
    let reprojected = snapshot_from_record(&record);
    assert_eq!(reprojected, snapshot);
}

#[test]
fn transient_stream_events_are_never_stored() {
    let project_path = "/projects/commit-transient";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-g", project_path, "Stream");

    // Transient events carry a stream sequence instead of a revision.
    let transient = TransientStreamEvent {
        conversation_id: "conversation-g".to_string(),
        turn_id: "turn-assistant".to_string(),
        stream_sequence: 4,
        base_revision: 1,
        body: TransientStreamBody::SegmentText {
            segment_id: "segment-live".to_string(),
            text: "partial".to_string(),
        },
    };
    let payload = serde_json::to_value(&transient).expect("serialize");
    assert!(payload.get("revision").is_none());

    // Only the committed turns are stored.
    let stored = repo
        .store()
        .database()
        .read(|read| read.conversation("conversation-g"))
        .expect("rows")
        .expect("conversation");
    assert_eq!(stored.turns.len(), 2);
    assert!(stored.segments.is_empty());
}

#[test]
fn concurrent_operations_serialize_revision_allocation_and_keep_all_turns() {
    let project_path = "/projects/concurrent-commit";
    let (_temp, repository) = setup(project_path);
    repository
        .append_system_turn("conversation-concurrent", project_path, "notice", "Initial")
        .unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|i| {
                let repository = repository.clone();
                let barrier = barrier.clone();
                scope.spawn(move || {
                    barrier.wait();
                    repository
                        .append_system_turn(
                            "conversation-concurrent",
                            project_path,
                            "notice",
                            &format!("Concurrent turn {i}"),
                        )
                        .unwrap()
                        .expect("commit")
                })
            })
            .collect();
        let revisions: std::collections::BTreeSet<_> = workers
            .into_iter()
            .map(|w| w.join().unwrap().revision)
            .collect();
        assert_eq!(revisions.len(), 8);
    });
    let snapshot = repository
        .read_snapshot("conversation-concurrent", Some(project_path))
        .unwrap()
        .unwrap();
    assert_eq!(snapshot["turns"].as_array().unwrap().len(), 9);
}

#[test]
fn competing_settings_updates_conflict_without_changing_history() {
    let project_path = "/projects/settings-conflict";
    let (_temp, repo) = setup(project_path);
    start(&repo, "chat", project_path, "Preserve this transcript");
    settle(&repo, "chat", project_path);
    let patches = [
        ConversationMetadataPatch {
            chat_mode: Some("plan".into()),
            ..Default::default()
        },
        ConversationMetadataPatch {
            model: Some(Some("gpt-5.3-codex".into())),
            ..Default::default()
        },
    ];
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let writers: Vec<_> = patches
        .iter()
        .cloned()
        .map(|patch| {
            let repo = repo.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                repo.update_settings("chat", project_path, Some(0), patch)
            })
        })
        .collect();
    let results: Vec<_> = writers
        .into_iter()
        .map(|writer| writer.join().unwrap())
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(StorageError::ConversationCommitRejected { .. })))
            .count(),
        1
    );
    let winner_snapshot = snapshot(&repo, "chat");
    let mode_changes = usize::from(winner_snapshot["chat_mode"] == "plan");
    assert_eq!(
        winner_snapshot["turns"].as_array().unwrap().len(),
        2 + mode_changes
    );
    let rows = || {
        repo.store()
            .database()
            .read(|read| read.conversation("chat"))
            .unwrap()
    };
    let before = rows();
    for patch in patches {
        assert!(matches!(
            repo.update_settings("chat", project_path, Some(0), patch),
            Err(StorageError::ConversationCommitRejected { .. })
        ));
    }
    // A message whose execution settings came from the old settings writes
    // nothing either.
    let (commit, accepted) = repo
        .accept_message(
            "chat",
            project_path,
            message("turn-user-2", "turn-assistant-2", "Next"),
        )
        .unwrap();
    assert_eq!(accepted, Accepted::SettingsChanged);
    assert!(commit.is_none());
    assert_eq!(rows(), before);
    assert_eq!(snapshot(&repo, "chat"), winner_snapshot);

    // Operations without settings still commit on top of the winner.
    repo.append_system_turn("chat", project_path, "notice", "Still here")
        .unwrap()
        .expect("commit");
    let after = snapshot(&repo, "chat");
    assert_eq!(after["chat_mode"], winner_snapshot["chat_mode"]);
    assert_eq!(after["model"], winner_snapshot["model"]);
    let winner_turns = winner_snapshot["turns"].as_array().unwrap();
    assert_eq!(
        after["turns"].as_array().unwrap()[..winner_turns.len()],
        winner_turns[..]
    );
}

/// A failed transaction leaves the database at the previous revision;
/// nothing staged becomes visible.
#[test]
fn failed_transactions_roll_back_rows() {
    let project_path = "/projects/rollback";
    let (temp, repo) = setup(project_path);
    start(&repo, "conversation-rollback", project_path, "Hello");
    settle(&repo, "conversation-rollback", project_path);
    let rows = || {
        repo.store()
            .database()
            .read(|read| read.conversation("conversation-rollback"))
            .unwrap()
    };
    let before = rows();
    let before_snapshot = snapshot(&repo, "conversation-rollback");
    let plan = ConversationMetadataPatch {
        chat_mode: Some("plan".to_string()),
        ..Default::default()
    };
    // The mode change is staged before the unknown attachment rejects the
    // message inside the transaction.
    let error = repo
        .accept_message(
            "conversation-rollback",
            project_path,
            MessageInput {
                attachments: Some(json!([{"id": "att-missing"}])),
                settings: plan.clone(),
                ..message("turn-second", "turn-answer", "Second")
            },
        )
        .expect_err("unknown attachment");
    assert!(
        matches!(error, StorageError::ConversationCommitRejected { .. }),
        "{error}"
    );
    assert_eq!(rows(), before);
    assert_eq!(snapshot(&repo, "conversation-rollback"), before_snapshot);

    // Retrying the valid part, even twice, commits the message once.
    let retry = || {
        repo.accept_message(
            "conversation-rollback",
            project_path,
            MessageInput {
                settings: plan.clone(),
                ..message("turn-second", "turn-answer", "Second")
            },
        )
        .unwrap()
    };
    let (first, accepted) = retry();
    assert!(matches!(accepted, Accepted::Started { .. }), "{accepted:?}");
    assert!(first.is_some());
    let (again, _) = retry();
    assert!(again.is_none());
    // What a reopened store reads matches the committed state.
    let committed = self::snapshot(&repo, "conversation-rollback");
    drop(repo);
    let repo = ConversationRepository::new(
        ConversationStore::open(temp.path().join("spark-home")).expect("reopen"),
    );
    assert_eq!(self::snapshot(&repo, "conversation-rollback"), committed);
    let turns: Vec<_> = committed["turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|turn| turn["kind"] == "message")
        .map(|turn| turn["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        turns,
        vec!["turn-user", "turn-assistant", "turn-second", "turn-answer"]
    );
    let mode_changes = committed["turns"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|turn| turn["kind"] == "mode_change")
        .count();
    assert_eq!(mode_changes, 1);
}

/// Externalized output is read from `tool_outputs`; inline output returns
/// `None`; a preview whose `tool_outputs` row is missing is an error, never
/// complete output. Project scoping and conversation deletion are respected.
#[test]
fn segment_tool_output_distinguishes_inline_present_and_missing_bytes() {
    let project_path = "/projects/tool-output-reads";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-reads", project_path, "Read outputs");
    for tool_call in [
        json!({"id": "inline", "output": "inline output"}),
        json!({"id": "present", "output": "PREVIEW", "output_truncated": true, "output_size": 19}),
        json!({"id": "missing", "output": "ONLY PREVIEW", "output_truncated": true, "output_size": 100000}),
    ] {
        record(
            &repo,
            "conversation-reads",
            project_path,
            tool_event(tool_call),
        )
        .expect("tool commit");
    }
    write_rows(repo.store(), |tx, _| {
        put_tool_output(
            tx,
            "conversation-reads",
            &tool_segment_id("present"),
            "full present output",
        )
    });
    let read = |call_id: &str| {
        repo.read_segment_tool_output(
            "conversation-reads",
            Some(project_path),
            &tool_segment_id(call_id),
        )
    };
    assert_eq!(read("inline").unwrap(), None);
    assert_eq!(
        read("present").unwrap().as_deref(),
        Some("full present output")
    );
    assert!(matches!(
        read("missing"),
        Err(StorageError::Io { source, .. }) if source.kind() == std::io::ErrorKind::NotFound
    ));
    assert_eq!(
        repo.read_segment_tool_output(
            "conversation-reads",
            Some("/projects/other"),
            &tool_segment_id("present"),
        )
        .unwrap(),
        None
    );

    repo.delete_conversation("conversation-reads", project_path)
        .unwrap();
    assert_eq!(read("present").unwrap(), None);
    assert_eq!(
        repo.store()
            .database()
            .read(|read| read.tool_output("conversation-reads", &tool_segment_id("present")))
            .unwrap(),
        None
    );
}

/// An open store checkpoints written transactions in the background.
#[test]
fn open_store_checkpoints_writes_periodically() {
    let project_path = "/projects/periodic-checkpoint";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-periodic", project_path, "Hello");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while repo.store().database().checkpoint_pending() {
        assert!(
            std::time::Instant::now() < deadline,
            "no passive checkpoint"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

fn big_output(fill: &str) -> String {
    fill.repeat(TOOL_OUTPUT_INLINE_LIMIT_BYTES * 2)
}

/// A conversation with an attached upload and an old draft, in a closed store.
fn conversation_with_attachments(temp: &tempfile::TempDir, conversation: &str) -> Vec<String> {
    let project_path = "/projects/corrupt-row";
    let home = temp.path().join("spark-home");
    ProjectRegistry::new(&home)
        .ensure_project_paths(project_path)
        .unwrap();
    let repo = ConversationRepository::new(ConversationStore::open(&home).unwrap());
    let sent = repo
        .create_attachment(conversation, project_path, "sent.txt", b"sent")
        .unwrap();
    let draft = repo
        .create_attachment(conversation, project_path, "draft.txt", b"draft")
        .unwrap();
    let (_, accepted) = repo
        .accept_message(
            conversation,
            project_path,
            MessageInput {
                attachments: Some(json!([{"id": sent.id}])),
                ..message("turn-sent", "turn-assistant", "Here")
            },
        )
        .unwrap();
    assert!(matches!(accepted, Accepted::Started { .. }), "{accepted:?}");
    vec![sent.id, draft.id]
}

/// A row that no longer parses must stop the prune: treating it as absent
/// would leave its bytes looking like an orphan to delete.
#[test]
fn a_corrupt_attachment_row_fails_the_prune_and_deletes_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let conversation = "conversation-corrupt-row";
    let project_path = "/projects/corrupt-row";
    let ids = conversation_with_attachments(&temp, conversation);
    let home = temp.path().join("spark-home");
    let attachments = conversation_dir(&temp, project_path, conversation).join("attachments");
    let raw = rusqlite::Connection::open(
        home.join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
    )
    .unwrap();
    assert_eq!(
        raw.execute(
            "UPDATE attachments SET payload = '{\"corrupt\":true}' WHERE attachment_id = ?1",
            [&ids[0]],
        )
        .unwrap(),
        1
    );
    drop(raw);

    let repo = ConversationRepository::new(ConversationStore::open(&home).unwrap());
    let error = repo
        .prune_attachments(
            conversation,
            project_path,
            time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        )
        .expect_err("a corrupt row fails the prune");
    assert!(error.to_string().contains(&ids[0]), "{error}");
    for id in &ids {
        assert!(
            fs::read_dir(attachments.join(id)).unwrap().next().is_some(),
            "{id} lost its bytes"
        );
    }
}

/// The row recheck behind the cleanup barrier: an old directory with no
/// attachment row stays while anything still references bytes under it.
#[test]
fn a_directory_with_a_live_reference_survives_the_prune() {
    let project_path = "/projects/live-reference";
    let conversation = "conversation-live-reference";
    let (temp, repo) = setup(project_path);
    start(&repo, conversation, project_path, "Hello");
    let attachments = conversation_dir(&temp, project_path, conversation).join("attachments");
    let referenced = attachments.join("att-referenced");
    let unreferenced = attachments.join("att-unreferenced");
    for dir in [&referenced, &unreferenced] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("content"), "bytes").unwrap();
    }
    let blob = referenced
        .join("content")
        .strip_prefix(repo.store().home_dir())
        .unwrap()
        .to_string_lossy()
        .replace('\\', "/");
    write_rows(repo.store(), |tx, revision| {
        put_blob_reference(tx, revision, conversation, "attachment", "att-other", &blob)
    });

    let removed = repo
        .prune_attachments(
            conversation,
            project_path,
            time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        )
        .unwrap();
    assert!(referenced.join("content").exists(), "{removed:?}");
    assert!(!unreferenced.exists(), "{removed:?}");
}

/// A missing or unknown settings version fails loading, naming the conversation.
#[test]
fn a_conversation_with_an_unsupported_settings_schema_version_does_not_load() {
    let project_path = "/projects/settings-version";
    for (version, shown) in [("1 + 1", "2"), ("NULL", "0")] {
        let (temp, repo) = setup(project_path);
        let conversation = "conversation-settings-version";
        start(&repo, conversation, project_path, "Hello");
        drop(repo);
        let home = temp.path().join("spark-home");
        let raw = rusqlite::Connection::open(
            home.join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
        )
        .unwrap();
        let updated = if version == "NULL" {
            raw.execute(
                "UPDATE conversations SET metadata = json_remove(metadata, '$.settings_schema_version')",
                [],
            )
        } else {
            raw.execute(
                "UPDATE conversations SET metadata = json_set(metadata, '$.settings_schema_version', 2)",
                [],
            )
        };
        assert_eq!(updated.unwrap(), 1);
        drop(raw);
        let repo = ConversationRepository::new(ConversationStore::open(&home).unwrap());
        let names_version = |error: StorageError| {
            let message = error.to_string();
            assert!(
                message.contains(conversation)
                    && message.contains(&format!("settings_schema_version {shown}")),
                "{message}"
            );
        };
        names_version(
            repo.append_system_turn(conversation, project_path, "notice", "Hello")
                .expect_err("an operation on an unsupported version fails"),
        );
        names_version(
            repo.read_snapshot(conversation, None)
                .expect_err("reading an unsupported version fails"),
        );
    }
}

const CRASH_CHILD_ENV: &str = "SPARK_CONVERSATION_CRASH_CHILD_HOME";

/// A process killed (aborted) in the middle of a SQL transaction rolls back
/// uncommitted rows (including `tool_outputs`) and revision allocation. This
/// is a process-crash check, not a power-loss check: the OS still writes
/// everything the process handed it.
#[test]
fn a_killed_process_keeps_committed_state_and_abandons_the_rest() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("spark-home");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "conversation_commit_contracts::process_kill_child",
            "--nocapture",
        ])
        .env(CRASH_CHILD_ENV, &home)
        .output()
        .expect("child test");
    assert!(!output.status.success(), "the child aborts: {output:?}");
    let project_path = "/projects/killed";
    let conversation = "conversation-killed";

    let repo = ConversationRepository::new(ConversationStore::open(&home).unwrap());
    let stored = repo
        .store()
        .database()
        .read(|read| read.conversation(conversation))
        .unwrap()
        .unwrap();
    let turns: Vec<_> = stored.turns.iter().map(|(id, ..)| id.as_str()).collect();
    assert_eq!(turns, vec!["turn-user", "turn-assistant"]);
    // The event committed before the crash is kept; the aborted transaction's
    // turn and tool_outputs row were rolled back.
    assert_eq!(stored.turns[1].2["status"], "streaming");
    assert!(stored.segments.is_empty());
    assert_eq!(
        repo.store()
            .database()
            .read(|read| read.tool_output(conversation, "segment-abandoned"))
            .unwrap(),
        None
    );
    // The aborted transaction's revision was never allocated.
    let watermark = repo
        .store()
        .database()
        .read(|read| Ok(read.watermark()))
        .unwrap();
    assert_eq!(watermark, 2);
    // The next operation takes the next revision.
    let next = record(
        &repo,
        conversation,
        project_path,
        json!({"kind": "tool_call_started", "tool_call": {"id": "call-after"}}),
    )
    .expect("next commit");
    assert_eq!(next.revision, 3);
}

#[test]
fn process_kill_child() {
    let Some(home) = std::env::var_os(CRASH_CHILD_ENV) else {
        return;
    };
    let project_path = "/projects/killed";
    let conversation = "conversation-killed";
    let repo = ConversationRepository::new(ConversationStore::open(&home).unwrap());
    start(&repo, conversation, project_path, "Hello");
    record(
        &repo,
        conversation,
        project_path,
        json!({"kind": "token_usage_updated", "token_usage": {"total_tokens": 1}}),
    )
    .expect("event commit");
    // A transaction that writes a turn and a tool output, then aborts before commit.
    let store = repo.store();
    write_rows(store, |tx, revision| -> rusqlite::Result<()> {
        tx.execute(
            "INSERT INTO turns (conversation_id, turn_id, role, kind, position, status, \
             updated_at, revision, payload) VALUES (?1, 'turn-abandoned', 'assistant', \
             'message', 2, 'streaming', '2026-01-01T00:00:00Z', ?2, ?3)",
            rusqlite::params![
                conversation,
                revision,
                json!({
                    "id": "turn-abandoned",
                    "role": "assistant",
                    "kind": "message",
                    "content": "never committed",
                    "status": "streaming",
                    "timestamp": "2026-01-01T00:00:00Z",
                })
                .to_string(),
            ],
        )?;
        put_tool_output(tx, conversation, "segment-abandoned", &big_output("z"))?;
        std::process::abort()
    });
}

// ---- Inbox -----------------------------------------------------------------

fn inbox_event(id: &str) -> spark_storage::conversation::NewInboxEvent {
    spark_storage::conversation::NewInboxEvent {
        id: id.to_string(),
        kind: "run.completed".to_string(),
        source: format!("run-{id}"),
        payload: json!({"status": "completed"}),
    }
}

fn request_event(
    source: &str,
    version: i64,
    status: &str,
    message: &str,
) -> spark_storage::conversation::NewInboxEvent {
    spark_storage::conversation::NewInboxEvent {
        id: format!("event-{version}-{status}"),
        kind: "thread.message".into(),
        source: source.into(),
        payload: json!({
            "sender": {"conversation_id": source}, "message": message,
            "request": {"id": "request-1", "status": status, "version": version}
        }),
    }
}

#[test]
fn peer_request_reads_the_opening_and_latest_version_across_inboxes_after_reopen() {
    let project = "/projects/request";
    let other_project = "/projects/assignee";
    let (temp, repo) = setup(project);
    ProjectRegistry::new(temp.path().join("spark-home"))
        .ensure_project_paths(other_project)
        .unwrap();
    repo.touch_conversation("a", project).unwrap();
    repo.touch_conversation("b", other_project).unwrap();
    repo.touch_conversation("other", project).unwrap();
    let opening = request_event("a", 1, "open", "Book a table");
    let first = repo
        .append_peer_request("b", opening.clone(), 0)
        .unwrap()
        .unwrap();
    assert_eq!(first.update, None);
    assert_eq!(first.requester_project_path, project);
    assert_eq!(first.assignee_project_path.as_deref(), Some(other_project));
    assert_eq!(
        first.requester_handle,
        repo.find_conversation_handle("a").unwrap()
    );
    assert_eq!(
        first.assignee_handle,
        repo.find_conversation_handle("b").unwrap()
    );
    assert_eq!(repo.inbox_events("b").unwrap()[0].payload, opening.payload);
    assert_eq!(json!(first), json!(repo.peer_request("request-1").unwrap()));

    let mut remote = request_event("b", 4, "resolved", "Ignore");
    remote.payload["sender"]["environment_id"] = json!("remote");
    repo.append_inbox_event("a", remote).unwrap();
    let mut plain = request_event("a", 5, "withdrawn", "Four");
    plain.payload.as_object_mut().unwrap().remove("request");
    plain.payload["request_id"] = json!("request-1");
    repo.append_inbox_event("b", plain).unwrap();
    assert_eq!(
        json!(first),
        json!(repo.peer_requests(Some("b"), false).unwrap()[0])
    );
    let resolution = request_event("b", 2, "resolved", "Booked");
    let saved = repo
        .append_peer_request("a", resolution, 1)
        .unwrap()
        .unwrap();
    assert_eq!(json!(saved), json!(repo.peer_request("request-1").unwrap()));
    assert_eq!(saved.updated_at, repo.inbox_events("a").unwrap()[1].at);
    // Force a tie, including a delivered opening, without depending on clock speed.
    write_rows(repo.store(), |tx, _| {
        tx.execute_batch("UPDATE inbox_events SET at = '2026-01-01T00:00:00Z', delivered_at = '2026-01-01T00:00:01Z'")
    });
    drop(repo);
    let repo = ConversationRepository::new(
        ConversationStore::open(temp.path().join("spark-home")).unwrap(),
    );
    for participant in [None, Some("a"), Some("b")] {
        let requests = repo.peer_requests(participant, true).unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(request.requester, "a");
        assert_eq!(request.assignee.as_deref(), Some("b"));
        assert_eq!(request.message, "Book a table");
        assert_eq!(request.version, 2);
        assert_eq!(request.status, "resolved");
        assert_eq!(request.update.as_deref(), Some("Booked"));
    }
    assert!(repo.peer_requests(Some("other"), true).unwrap().is_empty());
    assert!(repo.peer_request("missing").unwrap().is_none());
    repo.delete_conversation("a", project).unwrap();
    assert!(repo.peer_requests(None, true).unwrap().is_empty());
    assert!(repo.peer_request("request-1").unwrap().is_none());
    for (source, recipient) in [("a", "b"), ("b", "a")] {
        let event = request_event(source, 1, "open", "Late");
        assert!(repo
            .append_peer_request(recipient, event, 0)
            .unwrap()
            .is_none());
    }
}

#[test]
fn peer_request_normalizes_legacy_history_without_rewriting_it() {
    let project = "/projects/legacy";
    let (_temp, repo) = setup(project);
    repo.touch_conversation("a", project).unwrap();
    repo.touch_conversation("b", project).unwrap();
    for (status, expected) in [
        ("requested", "open"),
        ("accepted", "open"),
        ("progress", "open"),
        ("question", "open"),
        ("answer", "open"),
        ("completed", "resolved"),
        ("failed", "resolved"),
        ("canceled", "withdrawn"),
    ] {
        let mut opening = request_event("a", 1, "requested", "Book a table");
        opening.id = format!("opening-{status}");
        opening.payload["request"]["id"] = json!(status);
        repo.append_inbox_event("b", opening).unwrap();
        if status != "requested" {
            let (source, target) = if matches!(status, "answer" | "canceled") {
                ("a", "b")
            } else {
                ("b", "a")
            };
            let mut update = request_event(source, 2, status, "Latest message");
            update.payload["request"]["id"] = json!(status);
            repo.append_inbox_event(target, update).unwrap();
        }
        let request = repo.peer_request(status).unwrap().unwrap();
        assert_eq!(request.requester, "a");
        assert_eq!(request.assignee.as_deref(), Some("b"));
        assert_eq!(request.message, "Book a table");
        assert_eq!(request.status, expected);
        if status != "requested" {
            assert_eq!(request.update.as_deref(), Some("Latest message"));
            assert_eq!(request.version, 2);
        }
    }
    assert_eq!(repo.peer_requests(Some("b"), false).unwrap().len(), 5);
    for (id, source, target, status) in [
        ("question", "b", "a", "resolved"),
        ("answer", "a", "b", "withdrawn"),
    ] {
        let mut close = request_event(source, 3, status, "Done");
        close.payload["request"]["id"] = json!(id);
        let saved = repo.append_peer_request(target, close, 2).unwrap().unwrap();
        assert_eq!(saved.status, status);
        assert_eq!(saved.version, 3);
        assert!(repo
            .inbox_events(target)
            .unwrap()
            .iter()
            .any(|event| event.payload["request"]["status"] == id));
    }
    assert_eq!(repo.peer_requests(None, false).unwrap().len(), 3);
}

#[test]
fn peer_request_only_one_terminal_reply_can_win_across_both_inboxes() {
    let project = "/projects/request-race";
    let (_temp, repo) = setup(project);
    for id in ["a", "b", "other"] {
        repo.touch_conversation(id, project).unwrap();
    }
    let opening = request_event("a", 1, "open", "Book a table");
    repo.append_peer_request("b", opening.clone(), 0)
        .unwrap()
        .unwrap();
    let mut duplicate = opening.clone();
    duplicate.id = "different-event".into();
    assert!(repo
        .append_peer_request("b", duplicate, 0)
        .unwrap()
        .is_none());
    let mut reused_id = request_event("a", 2, "withdrawn", "Duplicate");
    reused_id.id = opening.id;
    assert!(repo
        .append_peer_request("b", reused_id, 1)
        .unwrap()
        .is_none());
    for (from, to, status) in [
        ("other", "a", "resolved"),
        ("a", "b", "resolved"),
        ("b", "a", "withdrawn"),
        ("a", "b", "open"),
        ("b", "a", "progress"),
    ] {
        let invalid = request_event(from, 2, status, "Rejected");
        assert!(repo.append_peer_request(to, invalid, 1).unwrap().is_none());
    }
    let stale = request_event("a", 3, "withdrawn", "Wrong version");
    assert!(repo.append_peer_request("b", stale, 2).unwrap().is_none());
    let barrier = std::sync::Barrier::new(2);
    let (withdraw, resolve) = std::thread::scope(|scope| {
        let withdraw = scope.spawn(|| {
            barrier.wait();
            repo.append_peer_request("b", request_event("a", 2, "withdrawn", "Stop"), 1)
                .unwrap()
        });
        barrier.wait();
        let resolve = repo
            .append_peer_request("a", request_event("b", 2, "resolved", "Booked"), 1)
            .unwrap();
        (withdraw.join().unwrap(), resolve)
    });
    assert_ne!(withdraw.is_some(), resolve.is_some());
    let winner = withdraw.or(resolve).unwrap();
    assert_eq!(
        json!(repo.peer_requests(None, true).unwrap()),
        json!([winner])
    );
    assert!(repo.peer_requests(None, false).unwrap().is_empty());
    assert_eq!(
        json!(repo.peer_request("request-1").unwrap()),
        json!(winner)
    );
    let mut reopen = request_event("a", 1, "open", "Reopen");
    reopen.id = "event-reopen".into();
    assert!(repo.append_peer_request("b", reopen, 0).unwrap().is_none());
    let late = request_event("b", 3, "resolved", "Too late");
    assert!(repo.append_peer_request("a", late, 2).unwrap().is_none());
    assert_eq!(
        pending_ids(&repo, "a").len() + pending_ids(&repo, "b").len(),
        2
    );
}

fn pending_ids(repo: &ConversationRepository, conversation_id: &str) -> Vec<String> {
    repo.pending_inbox_events(conversation_id)
        .expect("pending")
        .into_iter()
        .map(|event| event.id)
        .collect()
}

fn inbox_batch(
    repo: &ConversationRepository,
    conversation_id: &str,
    project_path: &str,
    user_turn_id: &str,
    through_seq: i64,
) -> spark_storage::Result<Option<spark_storage::conversation::InboxAdmission>> {
    let mut input = message(user_turn_id, &format!("{user_turn_id}-assistant"), "");
    input.admission = Admission::Deliver;
    repo.accept_inbox_batch(conversation_id, project_path, through_seq, None, input)
        .map(|(_, admission)| admission)
}

#[test]
fn inbox_appends_deduplicate_by_id_and_reach_only_live_conversations() {
    let project_path = "/projects/inbox-append";
    let (_temp, repo) = setup(project_path);
    assert!(
        repo.append_inbox_event("inbox-a", inbox_event("e1"))
            .is_err(),
        "an address alone never creates a conversation"
    );
    assert_eq!(repo.conversation_project_path("inbox-a").unwrap(), None);

    repo.touch_conversation("inbox-a", project_path).unwrap();
    let watermark = |repo: &ConversationRepository| {
        repo.store()
            .database()
            .read(|read| Ok(read.watermark()))
            .unwrap()
    };
    let before = watermark(&repo);
    assert_eq!(
        repo.append_inbox_event("inbox-a", inbox_event("e1"))
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        repo.append_inbox_event("inbox-a", inbox_event("e1"))
            .unwrap(),
        None
    );
    assert_eq!(
        repo.append_inbox_event("inbox-a", inbox_event("e2"))
            .unwrap(),
        Some(2)
    );
    assert_eq!(watermark(&repo), before, "inbox rows allocate no revision");
    assert_eq!(pending_ids(&repo, "inbox-a"), vec!["e1", "e2"]);
    assert!(repo
        .register_inbox_run("inbox-a", "run-1", "flow", "Summary")
        .unwrap());

    repo.delete_conversation("inbox-a", project_path).unwrap();
    assert!(repo.inbox_events("inbox-a").unwrap().is_empty());
    assert!(repo.inbox_runs("inbox-a").unwrap().is_empty());
    // Late callbacks are rejected and recreate nothing.
    assert!(repo
        .append_inbox_event("inbox-a", inbox_event("e3"))
        .is_err());
    assert!(repo
        .register_inbox_run("inbox-a", "run-2", "flow", "Summary")
        .is_err());
    assert!(repo
        .set_inbox_run_status("inbox-a", "run-1", "completed")
        .is_err());
    assert!(repo.inbox_events("inbox-a").unwrap().is_empty());
    assert!(repo.inbox_runs("inbox-a").unwrap().is_empty());
    assert!(repo.pending_inbox_conversations().unwrap().is_empty());
}

#[test]
fn deleting_a_project_removes_its_inboxes_and_rejects_appends() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("spark-home");
    let project = temp.path().join("inbox-project");
    fs::create_dir_all(&project).unwrap();
    let project_path = project.to_string_lossy().to_string();
    let registry = ProjectRegistry::new(&home);
    registry.ensure_project_paths(&project_path).unwrap();
    let store = ConversationStore::open(&home).unwrap();
    let repo = ConversationRepository::new(store.clone());
    repo.touch_conversation("inbox-p", &project_path).unwrap();
    repo.append_inbox_event("inbox-p", inbox_event("e1"))
        .unwrap();
    repo.register_inbox_run("inbox-p", "run-1", "flow", "Summary")
        .unwrap();
    assert_eq!(repo.in_flight_inbox_runs().unwrap().len(), 1);

    let deleted = registry.deletable_project(&project_path).unwrap();
    store.delete_project(&deleted, &|_| {}).unwrap();
    assert!(repo.inbox_events("inbox-p").unwrap().is_empty());
    assert!(repo.in_flight_inbox_runs().unwrap().is_empty());
    assert!(repo.pending_inbox_conversations().unwrap().is_empty());
    assert!(repo
        .append_inbox_event("inbox-p", inbox_event("e2"))
        .is_err());
}

#[test]
fn remote_roster_distinguishes_identical_run_ids_and_trims_only_finished_entries() {
    let project = "/projects/inbox-roster";
    let (temp, repo) = setup(project);
    let owner = "inbox-r";
    repo.touch_conversation(owner, project).unwrap();
    let work = spark_storage::environment::RemoteOwner {
        environment_id: "env-b".into(),
        kind: "run".into(),
        target_id: "same".into(),
        project_path: "/other".into(),
        caller: format!("conversation:{owner}"),
        owner_conversation_id: Some(owner.into()),
    };
    repo.register_inbox_run(owner, "same", "local", "Local")
        .unwrap();
    repo.record_remote_launch(&work, "build", "Remote").unwrap();
    let receipt = &snapshot(&repo, owner)["turns"][0];
    assert_eq!(receipt["remote_work"]["environment_id"], "env-b");
    assert_eq!(receipt["remote_work"]["target_id"], "same");
    assert!(repo.inbox_events(owner).unwrap().is_empty());
    assert_eq!(
        repo.in_flight_inbox_runs().unwrap(),
        [(owner.into(), "same".into())]
    );
    repo.set_inbox_run_status(owner, "same", "completed")
        .unwrap();
    let runs = repo.inbox_runs(owner).unwrap();
    assert_eq!(runs.len(), 2);
    assert!(runs[0].environment_id.is_none());
    assert_eq!(runs[0].status, "completed");
    assert_eq!(runs[1].environment_id.as_deref(), Some("env-b"));
    assert!(runs[1].in_flight());
    repo.trim_inbox_runs(owner, 0).unwrap();
    assert_eq!(repo.inbox_runs(owner).unwrap(), [runs[1].clone()]);
    repo.store()
        .database()
        .write_connection(|conn| {
            assert!(work.update(conn, "failed", None, true)?);
            assert!(!work.update(conn, "running", None, false)?);
            Ok(())
        })
        .unwrap();
    assert_eq!(repo.inbox_runs(owner).unwrap()[0].status, "failed");
    repo.trim_inbox_runs(owner, 0).unwrap();
    assert!(repo.inbox_runs(owner).unwrap().is_empty());
    assert_eq!(
        spark_storage::environment::EnvironmentRepository::new(temp.path().join("spark-home"))
            .owns_remote("env-b", "run", "same", &work.caller)
            .unwrap(),
        Some(true)
    );
}

#[test]
fn inbox_rosters_keep_final_statuses_and_the_newest_finished_runs() {
    let project_path = "/projects/inbox-roster";
    let (_temp, repo) = setup(project_path);
    repo.touch_conversation("inbox-r", project_path).unwrap();
    for run in ["run-1", "run-2", "run-3", "run-4"] {
        assert!(repo
            .register_inbox_run("inbox-r", run, "flow", run)
            .unwrap());
    }
    assert!(!repo
        .register_inbox_run("inbox-r", "run-1", "flow", "again")
        .unwrap());
    assert!(repo
        .set_inbox_run_status("inbox-r", "run-1", "waiting")
        .unwrap());
    assert!(!repo
        .set_inbox_run_status("inbox-r", "run-1", "waiting")
        .unwrap());
    for run in ["run-1", "run-2", "run-3"] {
        assert!(repo
            .set_inbox_run_status("inbox-r", run, "completed")
            .unwrap());
    }
    // A finished run keeps its final status.
    assert!(!repo
        .set_inbox_run_status("inbox-r", "run-1", "running")
        .unwrap());
    repo.trim_inbox_runs("inbox-r", 2).unwrap();
    let runs: Vec<(String, String)> = repo
        .inbox_runs("inbox-r")
        .unwrap()
        .into_iter()
        .map(|run| (run.run_id, run.status))
        .collect();
    assert_eq!(
        runs,
        vec![
            ("run-2".to_string(), "completed".to_string()),
            ("run-3".to_string(), "completed".to_string()),
            ("run-4".to_string(), "running".to_string()),
        ],
        "launch order, newest finished kept"
    );
    assert_eq!(
        repo.in_flight_inbox_runs().unwrap(),
        vec![("inbox-r".to_string(), "run-4".to_string())]
    );
}

#[test]
fn pinned_instructions_survive_reopen_and_unrelated_metadata_updates() {
    let project = "/projects/instructions";
    let (temp, repo) = setup(project);
    repo.touch_conversation("chat", project).unwrap();
    repo.set_conversation_instructions("chat", project, "  First\nSecond ")
        .unwrap();
    let pinned = snapshot(&repo, "chat");
    assert_eq!(pinned["instructions"], "First\nSecond");
    repo.set_conversation_instructions("chat", project, "First\nSecond")
        .unwrap();
    assert_eq!(snapshot(&repo, "chat"), pinned);
    repo.set_inbox_paused("chat", project, true).unwrap();
    drop(repo);
    let repo = ConversationRepository::new(
        ConversationStore::open(temp.path().join("spark-home")).unwrap(),
    );
    let head = repo.read_head("chat", None).unwrap().unwrap();
    assert_eq!(head["instructions"], pinned["instructions"]);
    let turn_instructions = || {
        repo.read_turn_request_context("chat", Some(project), None)
            .unwrap()
            .unwrap()
            .instructions
    };
    assert_eq!(turn_instructions().as_deref(), Some("First\nSecond"));
    repo.set_conversation_instructions("chat", project, "")
        .unwrap();
    assert_eq!(turn_instructions(), None);
    let cleared = snapshot(&repo, "chat");
    assert!(cleared.get("instructions").is_none());
    assert_eq!(cleared["inbox_paused"], true);
}

#[test]
fn inbox_pause_blocks_a_previously_read_batch_and_survives_reopen() {
    let project = "/projects/paused";
    let (temp, repo) = setup(project);
    repo.touch_conversation("chat", project).unwrap();
    repo.append_inbox_event("chat", inbox_event("e1")).unwrap();
    let boundary = repo.inbox_delivery_boundary("chat").unwrap();
    assert_eq!(boundary, 1);
    repo.set_inbox_paused("chat", project, true).unwrap();
    drop(repo);
    let repo = ConversationRepository::new(
        ConversationStore::open(temp.path().join("spark-home")).unwrap(),
    );
    assert_eq!(repo.inbox_delivery_boundary("chat").unwrap(), 0);
    assert!(inbox_batch(&repo, "chat", project, "held", boundary)
        .unwrap()
        .is_none());
    assert_eq!(pending_ids(&repo, "chat"), ["e1"]);
    repo.set_inbox_paused("chat", project, false).unwrap();
    assert!(inbox_batch(&repo, "chat", project, "resumed", boundary)
        .unwrap()
        .is_some());
    assert!(pending_ids(&repo, "chat").is_empty());
}

#[test]
fn inbox_openings_title_the_chat_from_the_subject() {
    let project = "/projects/catalogue";
    let (_temp, repo) = setup(project);
    for (kind, payload, subject) in [
        (
            "user.response",
            json!({"question":"Which date?", "message":"Friday"}),
            "Which date?",
        ),
        (
            "thread.message",
            json!({"message":"Confirm loan dates"}),
            "Confirm loan dates",
        ),
        (
            "trigger.fired",
            json!({"trigger_name":"Follow up", "message":"Check arrivals"}),
            "Check arrivals",
        ),
        (
            "trigger.fired",
            json!({"trigger_name":"New catalogue entries"}),
            "New catalogue entries",
        ),
    ] {
        repo.touch_conversation(subject, project).unwrap();
        repo.append_inbox_event(
            subject,
            spark_storage::conversation::NewInboxEvent {
                id: subject.into(),
                kind: kind.into(),
                source: "source".into(),
                payload,
            },
        )
        .unwrap();
        inbox_batch(&repo, subject, project, "first", 1)
            .unwrap()
            .unwrap();
        assert_eq!(
            repo.read_head(subject, None).unwrap().unwrap()["title"],
            subject
        );
    }
}

#[test]
fn inbox_batches_admit_exactly_the_pending_events_they_take() {
    let project_path = "/projects/inbox-batch";
    let (temp, repo) = setup(project_path);
    repo.touch_conversation("inbox-b", project_path).unwrap();
    assert!(
        inbox_batch(&repo, "inbox-b", project_path, "turn-none", i64::MAX)
            .unwrap()
            .is_none()
    );
    repo.register_inbox_run("inbox-b", "run-e1", "implement", "Fix the bug")
        .unwrap();
    repo.append_inbox_event("inbox-b", inbox_event("e1"))
        .unwrap();
    repo.append_inbox_event("inbox-b", inbox_event("e2"))
        .unwrap();
    // Appended after the drain read its boundary.
    repo.append_inbox_event("inbox-b", inbox_event("e3"))
        .unwrap();

    let admission = inbox_batch(&repo, "inbox-b", project_path, "turn-batch", 2)
        .unwrap()
        .expect("admitted");
    assert!(
        matches!(admission.accepted, Accepted::Started { .. }),
        "{admission:?}"
    );
    let message = &admission.message;
    assert!(
        message.contains("[Inbox: 2 events delivered asynchronously"),
        "{message}"
    );
    assert!(message.contains("[event e1 from run-e1]"), "{message}");
    assert!(
        message.contains("Run run-e1 (implement, \"Fix the bug\") ended completed."),
        "{message}"
    );
    assert!(message.contains("[event e2 from run-e2]"), "{message}");
    assert!(!message.contains("e3"), "{message}");
    let persisted = snapshot(&repo, "inbox-b");
    let user = persisted["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|turn| turn["id"] == "turn-batch")
        .expect("user turn");
    assert_eq!(user["content"], json!(message));
    let stored_events = user["inbox_events"]
        .as_array()
        .expect("structured inbox_events on inbox user turn");
    assert_eq!(stored_events.len(), 2);
    assert_eq!(stored_events[0]["id"], "e1");
    assert_eq!(stored_events[0]["seq"], 1);
    assert_eq!(stored_events[0]["kind"], "run.completed");
    assert_eq!(stored_events[0]["source"], "run-e1");
    assert!(stored_events[0]["at"].is_string());
    assert_eq!(stored_events[0]["payload"]["status"], "completed");
    assert_eq!(stored_events[1]["id"], "e2");
    assert_eq!(stored_events[1]["seq"], 2);
    assert_eq!(pending_ids(&repo, "inbox-b"), vec!["e3"]);
    // The batch is taken: another drain through it finds no work.
    assert!(inbox_batch(&repo, "inbox-b", project_path, "turn-again", 2)
        .unwrap()
        .is_none());

    // After a restart the taken batch stays taken, structured inbox_events
    // survive on the turn, and the pending event waits for startup recovery.
    let home = temp.path().join("spark-home");
    drop(repo);
    let repo = ConversationRepository::new(ConversationStore::open(&home).unwrap());
    assert_eq!(pending_ids(&repo, "inbox-b"), vec!["e3"]);
    assert_eq!(
        repo.pending_inbox_conversations().unwrap(),
        vec![("inbox-b".to_string(), project_path.to_string())]
    );
    let restarted = snapshot(&repo, "inbox-b");
    let restarted_batch = restarted["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|turn| turn["id"] == "turn-batch")
        .expect("restarted user turn");
    assert_eq!(restarted_batch["inbox_events"].as_array().unwrap().len(), 2);

    // Live-joining a running turn preserves structured inbox_events on the
    // user_message segment and carries them onto the queued turn if delivery fails.
    let live_join = inbox_batch(&repo, "inbox-b", project_path, "turn-live", 3)
        .unwrap()
        .expect("joined running turn");
    assert!(matches!(
        live_join.accepted,
        Accepted::DeliveryPending { .. }
    ));
    let persisted_mid = snapshot(&repo, "inbox-b");
    let live_segment = persisted_mid["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|segment| segment["id"] == "segment-user-message-turn-live")
        .expect("user_message segment");
    assert_eq!(live_segment["inbox_events"].as_array().unwrap().len(), 1);
    assert_eq!(live_segment["inbox_events"][0]["id"], "e3");
    let (_, delivery) = repo
        .record_message_delivery("inbox-b", project_path, "turn-live", false)
        .unwrap();
    assert_eq!(delivery, Delivery::Queued);
    let persisted_queued = snapshot(&repo, "inbox-b");
    let queued_turn = persisted_queued["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|turn| turn["id"] == "turn-live")
        .expect("queued user turn");
    assert_eq!(queued_turn["inbox_events"].as_array().unwrap().len(), 1);
    assert_eq!(queued_turn["inbox_events"][0]["id"], "e3");

    // Ordinary human turns and begin-only turns omit inbox_events.
    repo.touch_conversation("human-c", project_path).unwrap();
    repo.accept_message(
        "human-c",
        project_path,
        self::message("turn-human", "assistant-human", "Plain human message"),
    )
    .unwrap();
    let human_snap = snapshot(&repo, "human-c");
    let human_turn = human_snap["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|turn| turn["id"] == "turn-human")
        .expect("human turn");
    assert!(human_turn.get("inbox_events").is_none(), "{human_turn}");

    repo.touch_conversation("begin-c", project_path).unwrap();
    let begin_only = repo
        .accept_inbox_batch(
            "begin-c",
            project_path,
            0,
            Some("Begin work."),
            MessageInput {
                admission: Admission::Deliver,
                expected_settings_revision: 0,
                ..self::message("turn-begin", "assistant-begin", "")
            },
        )
        .unwrap()
        .1
        .expect("begin-only admitted");
    assert!(matches!(begin_only.accepted, Accepted::Started { .. }));
    let begin_snap = snapshot(&repo, "begin-c");
    let begin_turn = begin_snap["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|turn| turn["id"] == "turn-begin")
        .expect("begin turn");
    assert!(begin_turn.get("inbox_events").is_none(), "{begin_turn}");
}

#[test]
fn a_failed_inbox_admission_leaves_no_turn_and_its_events_pending() {
    let project_path = "/projects/inbox-failure";
    let (temp, repo) = setup(project_path);
    repo.touch_conversation("inbox-f", project_path).unwrap();
    repo.append_inbox_event("inbox-f", inbox_event("e1"))
        .unwrap();
    // Fail the second write, after the transcript admission.
    let raw = rusqlite::Connection::open(
        temp.path()
            .join("spark-home")
            .join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
    )
    .unwrap();
    raw.execute_batch(
        "CREATE TRIGGER fail_inbox_consumption BEFORE UPDATE OF delivered_at ON inbox_events \
         BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
    )
    .unwrap();
    let error = inbox_batch(&repo, "inbox-f", project_path, "turn-failed", 1).unwrap_err();
    assert!(error.to_string().contains("injected failure"), "{error}");
    assert!(repo.read_turn("inbox-f", "turn-failed").unwrap().is_none());
    assert_eq!(pending_ids(&repo, "inbox-f"), vec!["e1"]);

    raw.execute_batch("DROP TRIGGER fail_inbox_consumption;")
        .unwrap();
    // A held conversation admits nothing and takes nothing.
    let mut held = message("turn-held", "turn-held-assistant", "");
    held.admission = Admission::Deliver;
    held.held = true;
    let (commit, admission) = repo
        .accept_inbox_batch("inbox-f", project_path, 1, None, held)
        .unwrap();
    assert!(commit.is_none());
    assert_eq!(admission.unwrap().accepted, Accepted::Busy { held: true });
    assert_eq!(pending_ids(&repo, "inbox-f"), vec!["e1"]);

    assert!(matches!(
        inbox_batch(&repo, "inbox-f", project_path, "turn-ok", 1)
            .unwrap()
            .unwrap()
            .accepted,
        Accepted::Started { .. }
    ));
    assert!(pending_ids(&repo, "inbox-f").is_empty());
}

#[test]
fn busy_inbox_batches_steer_once_and_failed_deliveries_stay_taken() {
    let project_path = "/projects/inbox-busy";
    let (temp, repo) = setup(project_path);
    start(&repo, "inbox-s", project_path, "Work");
    repo.append_inbox_event("inbox-s", inbox_event("e1"))
        .unwrap();
    let admission = inbox_batch(&repo, "inbox-s", project_path, "turn-steer", 1)
        .unwrap()
        .unwrap();
    assert_eq!(
        admission.accepted,
        Accepted::DeliveryPending {
            running_turn_id: "turn-assistant".to_string()
        }
    );
    assert!(pending_ids(&repo, "inbox-s").is_empty());
    // The provider rejected the live message: it queues behind the turn and
    // the events are not put back.
    repo.record_message_delivery("inbox-s", project_path, "turn-steer", false)
        .unwrap();
    let queued = repo.read_turn("inbox-s", "turn-steer").unwrap().unwrap();
    assert_eq!(queued["status"], "queued");
    assert!(pending_ids(&repo, "inbox-s").is_empty());

    // With a message queued ahead, a batch waits in the inbox.
    repo.append_inbox_event("inbox-s", inbox_event("e2"))
        .unwrap();
    let admission = inbox_batch(&repo, "inbox-s", project_path, "turn-wait", 2)
        .unwrap()
        .unwrap();
    assert_eq!(admission.accepted, Accepted::Busy { held: false });
    assert_eq!(pending_ids(&repo, "inbox-s"), vec!["e2"]);
    assert!(repo.read_turn("inbox-s", "turn-wait").unwrap().is_none());

    // A delivery interrupted by a restart fails visibly; its events are not
    // admitted again.
    start(&repo, "inbox-i", project_path, "Work");
    repo.append_inbox_event("inbox-i", inbox_event("e1"))
        .unwrap();
    assert!(matches!(
        inbox_batch(&repo, "inbox-i", project_path, "turn-interrupted", 1)
            .unwrap()
            .unwrap()
            .accepted,
        Accepted::DeliveryPending { .. }
    ));
    let home = temp.path().join("spark-home");
    drop(repo);
    let repo = ConversationRepository::new(ConversationStore::open(&home).unwrap());
    repo.recover_interrupted("inbox-i", project_path, true)
        .unwrap();
    let persisted = snapshot(&repo, "inbox-i");
    let steer = persisted["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|segment| segment["id"] == "segment-user-message-turn-interrupted")
        .expect("steer segment")
        .clone();
    assert_eq!(steer["status"], "failed", "{steer}");
    assert!(pending_ids(&repo, "inbox-i").is_empty());
    assert!(inbox_batch(&repo, "inbox-i", project_path, "turn-again", 1)
        .unwrap()
        .is_none());
}

#[test]
fn racing_inbox_drains_take_each_event_once() {
    let project_path = "/projects/inbox-race";
    let (_temp, repo) = setup(project_path);
    repo.touch_conversation("inbox-race", project_path).unwrap();
    for id in ["e1", "e2"] {
        repo.append_inbox_event("inbox-race", inbox_event(id))
            .unwrap();
    }
    let barrier = std::sync::Barrier::new(3);
    let (first, second) = std::thread::scope(|scope| {
        let drain = |turn: &'static str| {
            let (repo, barrier) = (&repo, &barrier);
            scope.spawn(move || {
                barrier.wait();
                inbox_batch(repo, "inbox-race", project_path, turn, 2).unwrap()
            })
        };
        let first = drain("turn-first");
        let second = drain("turn-second");
        let append = scope.spawn(|| {
            barrier.wait();
            repo.append_inbox_event("inbox-race", inbox_event("e3"))
                .unwrap()
        });
        assert_eq!(append.join().unwrap(), Some(3));
        (first.join().unwrap(), second.join().unwrap())
    });
    let admitted: Vec<_> = [first, second].into_iter().flatten().collect();
    assert_eq!(admitted.len(), 1, "{admitted:?}");
    assert!(admitted[0].message.contains("[event e1") && admitted[0].message.contains("[event e2"));
    assert_eq!(pending_ids(&repo, "inbox-race"), vec!["e3"]);
}

#[test]
fn output_only_tool_update_adopts_parent_call_id_into_the_existing_segment() {
    let project_path = "/projects/tool-parent";
    let (_temp, repo) = setup(project_path);
    start(&repo, "conversation-p", project_path, "Work");
    let event = |value: Value| {
        repo.record_provider_event(
            "conversation-p",
            project_path,
            "turn-assistant",
            &serde_json::from_value(value).expect("provider event"),
            &BTreeMap::new(),
        )
        .expect("record event")
    };
    event(json!({
        "kind": "tool_call_started",
        "tool_call": {"id": "call-sub", "kind": "command_execution", "title": "Run command"},
    }));
    let opened = event(json!({
        "kind": "tool_call_updated",
        "content_delta": "partial",
        "source": {"item_id": "call-sub", "parent_call_id": "toolu_agent"},
    }))
    .opened;
    assert_eq!(opened, Some((tool_segment_id("call-sub"), String::new())));
    let persisted = snapshot(&repo, "conversation-p");
    let segment = persisted["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|segment| segment["id"] == tool_segment_id("call-sub"))
        .expect("tool segment");
    assert_eq!(segment["parent_call_id"], "toolu_agent", "{segment}");
    assert_eq!(
        segment["tool_call"]["parent_call_id"], "toolu_agent",
        "{segment}"
    );
}

#[test]
fn run_node_transcript_lifecycle_reopen_delivery_settlement_and_serde() {
    use spark_storage::conversation::{ConversationScope, ExecutionState};

    // ExecutionOutcome serializes and deserializes cleanly for both variants.
    for outcome in [
        ExecutionOutcome::Returned {
            final_text: Some("done".to_string()),
            token_usage: Some(json!({"input_tokens": 10, "output_tokens": 5})),
            token_usage_breakdown: Some(json!({"total": 15})),
            app_thread_id: Some("th-1".to_string()),
            app_turn_id: Some("turn-1".to_string()),
            thread_resume_failure: Some(("lost".to_string(), Some("code".to_string()), None)),
            continued_question: Some("q-1".to_string()),
        },
        ExecutionOutcome::Failed {
            message: "boom".to_string(),
            error_code: Some("err".to_string()),
            details: Some(json!({"detail": true})),
        },
    ] {
        let encoded = serde_json::to_string(&outcome).expect("serialize");
        let decoded: ExecutionOutcome = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, outcome);
    }

    let project_path = "/projects/run-node-lifecycle";
    let (_temp, repo) = setup(project_path);

    // 1. start_execution_transcript creates user "prompt" (pos 0, complete) and
    //    assistant "response" (pos 1, streaming, settled = 0) with scope = run_node and handle = NULL.
    let conv_id = "run-1:node-a";
    let rev1 = repo
        .start_execution_transcript(
            conv_id,
            project_path,
            "Build the thing",
            json!({"model": "m1"}),
        )
        .expect("start execution transcript");
    assert!(rev1 >= 1);

    let stored = repo
        .store()
        .database()
        .read(|read| read.conversation(conv_id))
        .unwrap()
        .expect("stored");
    assert_eq!(stored.scope, ConversationScope::RunNode);
    assert_eq!(stored.handle, None);
    assert_eq!(stored.turns.len(), 2);
    assert_eq!(stored.turns[0].0, "prompt");
    assert_eq!(stored.turns[0].1, 0);
    assert_eq!(stored.turns[0].2["role"], "user");
    assert_eq!(stored.turns[0].2["status"], "complete");
    assert_eq!(stored.turns[0].2["content"], "Build the thing");
    assert_eq!(stored.turns[1].0, "response");
    assert_eq!(stored.turns[1].1, 1);
    assert_eq!(stored.turns[1].2["role"], "assistant");
    assert_eq!(stored.turns[1].2["status"], "streaming");
    assert_eq!(
        stored.turns[1].2["execution_settings"],
        json!({"model": "m1"})
    );

    // 2. Unified steering & record_delivery on RunNode:
    //    - Unaccepted delivery reports (delivered true or false) are rejected uniformly,
    //      matching workspace conversations.
    //    - accept_live_steer writes delivery_pending; record_message_delivery(..., false)
    //      removes the pending segment without queueing a follow-up user turn.
    //    - accept_live_steer -> record_message_delivery(..., true) -> user_message_delivered
    //      transitions delivery_pending -> complete -> delivered_at (flushing held prose),
    //      duplicate delivered is idempotent, and user_message_not_delivered marks it failed.
    let mut exec = ExecutionState::new(repo.clone(), conv_id, project_path, "response", None);
    exec.set_base_revision(rev1);
    exec.ingest(
        serde_json::from_value(json!({
            "kind": "content_delta",
            "channel": "assistant",
            "content_delta": "Working on it...",
            "source": {"app_thread_id": "thread-rn-1", "app_turn_id": "at-1", "item_id": "item-a1"},
        }))
        .unwrap(),
    )
    .expect("stream delta");
    // Runtime session recording still works on run_node rows.
    assert!(repo
        .read_runtime_session(conv_id, Some(project_path))
        .unwrap()
        .is_some());
    // Unaccepted delivery reports (both delivered and not delivered) are rejected on RunNode.
    for kind in ["user_message_not_delivered", "user_message_delivered"] {
        let error = exec
            .ingest(
                serde_json::from_value(json!({
                    "kind": kind,
                    "message": "unaccepted",
                    "source": {"item_id": "missing-msg"},
                }))
                .unwrap(),
            )
            .expect_err("unaccepted delivery report must be rejected on run_node");
        assert!(
            matches!(error, StorageError::ConversationCommitRejected { .. }),
            "{kind}: {error:?}"
        );
    }
    assert!(repo
        .read_segment(conv_id, "segment-user-message-missing-msg")
        .unwrap()
        .is_none());

    // Live steer whose send fails cleans up delivery_pending without queueing a follow-up turn.
    repo.accept_live_steer(conv_id, project_path, "steer-dropped", "Missed window")
        .expect("accept dropped steer");
    let pending_dropped = repo
        .read_segment(conv_id, "segment-user-message-steer-dropped")
        .unwrap()
        .expect("pending steer segment");
    assert_eq!(pending_dropped["status"], "delivery_pending");
    assert_eq!(pending_dropped["turn_id"], "response");
    assert_eq!(pending_dropped["content"], "Missed window");
    let (drop_commit, drop_delivery) = repo
        .record_message_delivery(conv_id, project_path, "steer-dropped", false)
        .expect("record failed live steer");
    assert!(drop_commit.is_some());
    assert_eq!(drop_delivery, Delivery::Rejected);
    assert!(repo
        .read_segment(conv_id, "segment-user-message-steer-dropped")
        .unwrap()
        .is_none());
    assert!(
        repo.read_turn(conv_id, "steer-dropped").unwrap().is_none(),
        "run_node failed steer must not queue a follow-up user turn"
    );

    // Accepted live steer transitions delivery_pending -> complete -> delivered_at and flushes prose.
    repo.accept_live_steer(conv_id, project_path, "steer-1", "Steer this way")
        .expect("accept steer-1");
    let pending_seg = repo
        .read_segment(conv_id, "segment-user-message-steer-1")
        .unwrap()
        .expect("pending steer-1");
    assert_eq!(pending_seg["status"], "delivery_pending");
    assert!(pending_seg.get("delivered_at").is_none());
    let (_, delivery) = repo
        .record_message_delivery(conv_id, project_path, "steer-1", true)
        .expect("handed to provider");
    assert_eq!(delivery, Delivery::Accepted);
    let handed_seg = repo
        .read_segment(conv_id, "segment-user-message-steer-1")
        .unwrap()
        .expect("handed steer-1");
    assert_eq!(handed_seg["status"], "complete");
    assert!(handed_seg.get("delivered_at").is_none());

    exec.ingest(
        serde_json::from_value(json!({
            "kind": "user_message_delivered",
            "message": "Steer this way",
            "source": {"item_id": "steer-1"},
        }))
        .unwrap(),
    )
    .expect("delivered updates accepted segment");
    let flushed = repo
        .read_segment(conv_id, "segment-assistant-at-1-item-a1")
        .unwrap()
        .expect("flushed assistant segment");
    assert_eq!(flushed["content"], "Working on it...");
    assert!(flushed.get("completed_at").is_some());
    let delivered_seg = repo
        .read_segment(conv_id, "segment-user-message-steer-1")
        .unwrap()
        .expect("delivered user message");
    assert_eq!(delivered_seg["kind"], "user_message");
    assert_eq!(delivered_seg["status"], "complete");
    assert_eq!(delivered_seg["content"], "Steer this way");
    assert!(delivered_seg["delivered_at"].is_string(), "{delivered_seg}");
    assert!(delivered_seg["order"].as_i64().unwrap() > flushed["order"].as_i64().unwrap());
    // Duplicate delivered is idempotent.
    exec.ingest(
        serde_json::from_value(json!({
            "kind": "user_message_delivered",
            "message": "Steer this way",
            "source": {"item_id": "steer-1"},
        }))
        .unwrap(),
    )
    .expect("duplicate delivered is idempotent");
    // Subsequent not_delivered marks the existing segment failed.
    exec.ingest(
        serde_json::from_value(json!({
            "kind": "user_message_not_delivered",
            "message": "Turn ended before reading",
            "source": {"item_id": "steer-1"},
        }))
        .unwrap(),
    )
    .expect("not delivered marks existing failed");
    let failed_seg = repo
        .read_segment(conv_id, "segment-user-message-steer-1")
        .unwrap()
        .expect("failed user message");
    assert_eq!(failed_seg["status"], "failed");
    assert_eq!(failed_seg["error"], "Turn ended before reading");
    // Delivered after not-delivered is rejected.
    let late_error = exec
        .ingest(
            serde_json::from_value(json!({
                "kind": "user_message_delivered",
                "message": "Steer this way",
                "source": {"item_id": "steer-1"},
            }))
            .unwrap(),
        )
        .expect_err("delivered after not-delivered must reject");
    assert!(matches!(
        late_error,
        StorageError::ConversationCommitRejected { .. }
    ));

    // 3. Simulate crash recovery: leaves open assistant segment failed and response turn failed+settled.
    exec.ingest(
        serde_json::from_value(json!({
            "kind": "content_delta",
            "channel": "assistant",
            "content_delta": "Interrupted output",
            "source": {"app_turn_id": "at-1", "item_id": "item-crashed"},
        }))
        .unwrap(),
    )
    .expect("open delta before crash");
    drop(exec);
    repo.recover_interrupted(conv_id, project_path, true)
        .expect("recover interrupted run_node");
    let after_crash = repo.read_turn(conv_id, "response").unwrap().unwrap();
    assert_eq!(after_crash["status"], "failed");
    let crashed_seg = repo
        .read_segment(conv_id, "segment-assistant-at-1-item-crashed-after-steer-1")
        .unwrap()
        .or_else(|| {
            repo.read_segment(conv_id, "segment-assistant-at-1-item-crashed")
                .unwrap()
        })
        .expect("crashed segment");
    assert_eq!(crashed_seg["status"], "failed");

    // 4. Reopen via start_execution_transcript: clears errors, sets streaming & settled = 0,
    //    updates execution_settings, and preserves all previously committed segments.
    let rev2 = repo
        .start_execution_transcript(
            conv_id,
            project_path,
            "Ignored new prompt",
            json!({"model": "m2"}),
        )
        .expect("reopen run_node");
    assert!(rev2 > rev1);
    let reopened = repo.read_turn(conv_id, "response").unwrap().unwrap();
    assert_eq!(reopened["status"], "streaming");
    assert!(reopened.get("error").is_none());
    assert_eq!(reopened["execution_settings"], json!({"model": "m2"}));
    assert!(repo
        .read_segment(conv_id, "segment-assistant-at-1-item-a1")
        .unwrap()
        .is_some());

    // 5. Tool-only resumed execution (even with a prior failed segment from crash recovery and
    //    a pending request_user_input) settles terminally as complete without MISSING_FINAL_ANSWER_ERROR.
    let mut exec2 = ExecutionState::new(repo.clone(), conv_id, project_path, "response", None);
    exec2.set_base_revision(rev2);
    exec2
        .ingest(
            serde_json::from_value(json!({
                "kind": "tool_call_completed",
                "tool_call": {"id": "call-only", "kind": "command_execution", "title": "Check", "status": "completed", "output": "ok"},
            }))
            .unwrap(),
        )
        .expect("tool call");
    exec2
        .ingest(
            serde_json::from_value(json!({
                "kind": "request_user_input_requested",
                "request_user_input": {
                    "request_id": "req-1",
                    "questions": [{"id": "q1", "question": "Proceed?", "question_type": "TEXT"}],
                },
            }))
            .unwrap(),
        )
        .expect("question");
    let settlement = exec2
        .settle(ExecutionOutcome::Returned {
            final_text: None,
            token_usage: None,
            token_usage_breakdown: None,
            app_thread_id: None,
            app_turn_id: None,
            thread_resume_failure: None,
            continued_question: None,
        })
        .expect("settle tool-only run_node");
    assert!(settlement.settled, "run_node settlement is always terminal");
    let completed = repo.read_turn(conv_id, "response").unwrap().unwrap();
    assert_eq!(completed["status"], "complete");
    let settled_steer_err = repo
        .accept_live_steer(conv_id, project_path, "steer-after-settle", "Too late")
        .expect_err("accept_live_steer must reject after settlement");
    assert!(
        matches!(
            settled_steer_err,
            StorageError::ConversationCommitRejected { .. }
        ),
        "{settled_steer_err:?}"
    );
    assert!(repo
        .read_segment(conv_id, "segment-user-message-steer-after-settle")
        .unwrap()
        .is_none());

    // 6. Empty-text execution also settles as complete, while provider Error still fails the turn.
    let empty_id = "run-1:empty-node";
    repo.start_execution_transcript(empty_id, project_path, "Do nothing", json!({}))
        .unwrap();
    let mut empty_exec =
        ExecutionState::new(repo.clone(), empty_id, project_path, "response", None);
    let empty_settlement = empty_exec
        .settle(ExecutionOutcome::Returned {
            final_text: None,
            token_usage: None,
            token_usage_breakdown: None,
            app_thread_id: None,
            app_turn_id: None,
            thread_resume_failure: None,
            continued_question: None,
        })
        .unwrap();
    assert!(empty_settlement.settled);
    assert_eq!(
        repo.read_turn(empty_id, "response").unwrap().unwrap()["status"],
        "complete"
    );

    let failed_id = "run-1:error-node";
    repo.start_execution_transcript(failed_id, project_path, "Fail", json!({}))
        .unwrap();
    let mut err_exec = ExecutionState::new(repo.clone(), failed_id, project_path, "response", None);
    err_exec
        .ingest(
            serde_json::from_value(json!({
                "kind": "error",
                "error": "Provider crashed",
            }))
            .unwrap(),
        )
        .unwrap();
    let err_settlement = err_exec
        .settle(ExecutionOutcome::Returned {
            final_text: None,
            token_usage: None,
            token_usage_breakdown: None,
            app_thread_id: None,
            app_turn_id: None,
            thread_resume_failure: None,
            continued_question: None,
        })
        .unwrap();
    assert!(err_settlement.settled);
    let failed_turn = repo.read_turn(failed_id, "response").unwrap().unwrap();
    assert_eq!(failed_turn["status"], "failed");
    assert_eq!(failed_turn["error"], "Provider crashed");

    // 7. Reopening a run_node transcript that already has a completed final_answer
    //    segment picks the LAST (newest) completed non-subagent final_answer on settle.
    let reopen_id = "run-1:reopen-final";
    let r1 = repo
        .start_execution_transcript(reopen_id, project_path, "Try again", json!({}))
        .unwrap();
    let mut first_exec =
        ExecutionState::new(repo.clone(), reopen_id, project_path, "response", None);
    first_exec.set_base_revision(r1);
    first_exec
        .ingest(
            serde_json::from_value(json!({
                "kind": "content_completed",
                "channel": "assistant",
                "phase": "final_answer",
                "message": "First attempt answer",
                "source": {"app_turn_id": "attempt-1", "item_id": "final-response"},
            }))
            .unwrap(),
        )
        .unwrap();
    first_exec
        .settle(ExecutionOutcome::Returned {
            final_text: Some("First attempt answer".to_string()),
            token_usage: None,
            token_usage_breakdown: None,
            app_thread_id: None,
            app_turn_id: None,
            thread_resume_failure: None,
            continued_question: None,
        })
        .unwrap();
    assert_eq!(
        repo.read_turn(reopen_id, "response").unwrap().unwrap()["content"],
        "First attempt answer"
    );

    let r2 = repo
        .start_execution_transcript(reopen_id, project_path, "Try again", json!({}))
        .unwrap();
    let mut second_exec =
        ExecutionState::new(repo.clone(), reopen_id, project_path, "response", None);
    second_exec.set_base_revision(r2);
    second_exec
        .ingest(
            serde_json::from_value(json!({
                "kind": "content_completed",
                "channel": "assistant",
                "phase": "final_answer",
                "message": "Second attempt answer",
                "source": {"app_turn_id": "attempt-2", "item_id": "final-response"},
            }))
            .unwrap(),
        )
        .unwrap();
    // A subagent's final_answer after the node's own must never win.
    second_exec
        .ingest(
            serde_json::from_value(json!({
                "kind": "content_completed",
                "channel": "assistant",
                "phase": "final_answer",
                "message": "Subagent answer",
                "source": {"app_turn_id": "attempt-2", "item_id": "sub-1", "parent_call_id": "call-sub"},
            }))
            .unwrap(),
        )
        .unwrap();
    second_exec
        .settle(ExecutionOutcome::Returned {
            final_text: Some("Second attempt answer".to_string()),
            token_usage: None,
            token_usage_breakdown: None,
            app_thread_id: None,
            app_turn_id: None,
            thread_resume_failure: None,
            continued_question: None,
        })
        .unwrap();
    assert_eq!(
        repo.read_turn(reopen_id, "response").unwrap().unwrap()["content"],
        "Second attempt answer"
    );
}

#[test]
fn run_node_scope_isolation_and_unregistered_or_deleting_projects() {
    use spark_storage::conversation::{CheckpointFault, ExecutionState};

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("spark-home");
    let store = ConversationStore::open(&home).unwrap();
    let repo = ConversationRepository::new(store.clone());

    // 1. RunNode on an unregistered project neither fails nor registers the project.
    let unregistered = "/projects/never-registered";
    let rn_unreg = "run-unreg:node-1";
    repo.start_execution_transcript(rn_unreg, unregistered, "Prompt", json!({}))
        .expect("run_node succeeds on unregistered project");
    assert!(
        ProjectRegistry::new(&home)
            .list_project_records()
            .unwrap()
            .is_empty(),
        "run_node must not register spurious projects"
    );
    assert_eq!(repo.find_conversation_handle(rn_unreg).unwrap(), None);
    assert!(repo.conversation_summaries(None).unwrap().is_empty());
    assert!(repo
        .list_conversation_ids_for_project(unregistered)
        .unwrap()
        .is_empty());

    // 2. Cross-scope mutations are rejected with ConversationCommitRejected.
    let registered = "/projects/registered";
    repo.create_conversation("ws-chat", registered, ConversationMetadataPatch::default())
        .unwrap();
    let rn_reg = "run-reg-node-1";
    repo.start_execution_transcript(rn_reg, registered, "Node prompt", json!({}))
        .unwrap();

    // Workspace mutations against a run_node row fail closed.
    assert!(matches!(
        repo.accept_message(rn_reg, registered, message("u1", "a1", "hi")),
        Err(StorageError::ConversationCommitRejected { .. })
    ));
    assert!(matches!(
        repo.update_settings(
            rn_reg,
            registered,
            None,
            ConversationMetadataPatch::default()
        ),
        Err(StorageError::ConversationCommitRejected { .. })
    ));
    assert!(matches!(
        repo.touch_conversation(rn_reg, registered),
        Err(StorageError::ConversationCommitRejected { .. })
    ));
    assert!(matches!(
        repo.append_system_turn(rn_reg, registered, "notice", "hi"),
        Err(StorageError::ConversationCommitRejected { .. })
    ));
    assert!(matches!(
        repo.append_inbox_event(rn_reg, inbox_event("e1")),
        Err(StorageError::ConversationCommitRejected { .. })
    ));
    assert!(matches!(
        repo.create_attachment(rn_reg, registered, "file.txt", b"hello"),
        Err(StorageError::ConversationCommitRejected { .. })
    ));
    assert!(matches!(
        repo.answer_question(
            rn_reg,
            registered,
            "req-1",
            &BTreeMap::from([("q1".to_string(), "yes".to_string())]),
            None,
        ),
        Err(StorageError::ConversationCommitRejected { .. })
    ));
    // delete_conversation skips run_node rows.
    repo.delete_conversation(rn_reg, registered).unwrap();
    assert!(repo.read_turn(rn_reg, "response").unwrap().is_some());

    // RunNode mutation against a workspace row fails closed.
    assert!(matches!(
        repo.start_execution_transcript("ws-chat", registered, "Prompt", json!({})),
        Err(StorageError::ConversationCommitRejected { .. })
    ));
    assert!(matches!(
        repo.answer_run_node_question(
            "ws-chat",
            registered,
            "req-1",
            &BTreeMap::from([("q1".to_string(), "yes".to_string())]),
            None,
        ),
        Err(StorageError::ConversationCommitRejected { .. })
    ));

    // 3. RunNode works even while its project has a pending deletion marker.
    let deleting_dir = temp.path().join("deleting-project");
    fs::create_dir_all(&deleting_dir).unwrap();
    let deleting = deleting_dir.to_string_lossy().to_string();
    let registry = ProjectRegistry::new(&home);
    registry.ensure_project_paths(&deleting).unwrap();
    repo.create_conversation("ws-del", &deleting, ConversationMetadataPatch::default())
        .unwrap();
    let deleted = registry.deletable_project(&deleting).unwrap();
    store
        .database()
        .fail_next_checkpoints([CheckpointFault::Busy]);
    assert!(store.delete_project(&deleted, &|_| {}).is_err());
    assert!(store.pending_project_deletion(&deleting).unwrap().is_some());

    // Workspace creation is rejected while deletion is pending, but run_node proceeds.
    assert!(repo
        .create_conversation("ws-new", &deleting, ConversationMetadataPatch::default())
        .is_err());
    let rn_del = "run-del:node-1";
    repo.start_execution_transcript(rn_del, &deleting, "Still running", json!({}))
        .expect("run_node succeeds on deleting project");
    let mut exec = ExecutionState::new(repo.clone(), rn_del, &deleting, "response", None);
    let settled = exec
        .settle(ExecutionOutcome::Returned {
            final_text: Some("finished".to_string()),
            token_usage: None,
            token_usage_breakdown: None,
            app_thread_id: None,
            app_turn_id: None,
            thread_resume_failure: None,
            continued_question: None,
        })
        .expect("run_node settles on deleting project");
    assert!(settled.settled);

    // Project deletion cleanup still completes despite the live run_node row.
    assert!(store.finish_project_deletion(&deleting).unwrap());
    assert!(repo.read_turn(rn_del, "response").unwrap().is_some());
}

#[test]
fn shared_execution_state_streams_segments_and_clears_thinking_on_settle_and_drop() {
    use spark_storage::conversation::ExecutionState;
    use std::sync::{Arc, Mutex};

    let project_path = "/projects/exec-state";
    let (_temp, repo) = setup(project_path);

    // Clearing active thinking on settle emits active=false once (not duplicated on Drop).
    let conv_settle = "run-exec:settle";
    let rev = repo
        .start_execution_transcript(conv_settle, project_path, "Think", json!({}))
        .unwrap();
    let frames = Arc::new(Mutex::new(Vec::<Value>::new()));
    {
        let sink = frames.clone();
        let mut exec = ExecutionState::new(
            repo.clone(),
            conv_settle,
            project_path,
            "response",
            Some(Arc::new(move |payload| {
                sink.lock().unwrap().push(payload);
            })),
        );
        exec.set_base_revision(rev);
        exec.ingest(spark_common::events::TurnStreamEvent::thinking_progress(
            true,
            Some(42),
        ))
        .unwrap();
        exec.settle(ExecutionOutcome::Returned {
            final_text: None,
            token_usage: None,
            token_usage_breakdown: None,
            app_thread_id: None,
            app_turn_id: None,
            thread_resume_failure: None,
            continued_question: None,
        })
        .unwrap();
    }
    let thinking: Vec<_> = frames
        .lock()
        .unwrap()
        .iter()
        .filter(|frame| frame["delta_kind"] == "thinking")
        .cloned()
        .collect();
    assert_eq!(thinking.len(), 2);
    assert_eq!(thinking[0]["active"], true);
    assert_eq!(thinking[0]["estimated_tokens"], 42);
    assert_eq!(thinking[1]["active"], false);
    assert_eq!(thinking[1]["estimated_tokens"], 42);
    assert!(
        thinking[1]["stream_sequence"].as_u64().unwrap()
            > thinking[0]["stream_sequence"].as_u64().unwrap()
    );

    // Dropping mid-thought without settling still emits active=false via Drop.
    let conv_drop = "run-exec:drop";
    repo.start_execution_transcript(conv_drop, project_path, "Think", json!({}))
        .unwrap();
    let drop_frames = Arc::new(Mutex::new(Vec::<Value>::new()));
    {
        let sink = drop_frames.clone();
        let mut exec = ExecutionState::new(
            repo.clone(),
            conv_drop,
            project_path,
            "response",
            Some(Arc::new(move |payload| {
                sink.lock().unwrap().push(payload);
            })),
        );
        exec.ingest(spark_common::events::TurnStreamEvent::thinking_progress(
            true,
            Some(77),
        ))
        .unwrap();
    }
    let drop_thinking: Vec<_> = drop_frames
        .lock()
        .unwrap()
        .iter()
        .filter(|frame| frame["delta_kind"] == "thinking")
        .cloned()
        .collect();
    assert_eq!(drop_thinking.len(), 2);
    assert_eq!(drop_thinking[0]["active"], true);
    assert_eq!(drop_thinking[1]["active"], false);
}

#[test]
fn conversation_execution_state_emits_segment_delta_for_text_and_segment_text_for_tool_output() {
    use spark_common::events::TurnStreamEvent;
    use spark_storage::conversation::ExecutionState;
    use std::sync::{Arc, Mutex};

    let project_path = "/projects/delta-stream-contract";
    let (_temp, repo) = setup(project_path);
    let conversation_id = "conversation-delta-contract";
    start(&repo, conversation_id, project_path, "Stream deltas");

    let frames = Arc::new(Mutex::new(Vec::<Value>::new()));
    let sink = frames.clone();
    let mut exec = ExecutionState::new(
        repo.clone(),
        conversation_id,
        project_path,
        "turn-assistant",
        Some(Arc::new(move |payload| {
            sink.lock().unwrap().push(payload);
        })),
    );

    let text_delta = |chunk: &str| -> TurnStreamEvent {
        serde_json::from_value(json!({
            "kind": "content_delta",
            "channel": "assistant",
            "content_delta": chunk,
            "source": { "item_id": "item-msg-1" }
        }))
        .unwrap()
    };

    exec.ingest(text_delta("Hel")).unwrap();
    exec.ingest(text_delta("lo")).unwrap();
    exec.ingest(text_delta(" world")).unwrap();

    // Start a tool call and stream bounded tool output updates.
    exec.ingest(
        serde_json::from_value(json!({
            "kind": "tool_call_started",
            "tool_call": {
                "id": "call-1",
                "kind": "command",
                "status": "running",
                "title": "bash"
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let tool_delta = |chunk: &str| -> TurnStreamEvent {
        serde_json::from_value(json!({
            "kind": "tool_call_updated",
            "content_delta": chunk,
            "source": { "item_id": "call-1" }
        }))
        .unwrap()
    };
    exec.ingest(tool_delta("out-1\n")).unwrap();
    exec.ingest(tool_delta("out-2\n")).unwrap();

    exec.settle(ExecutionOutcome::Returned {
        final_text: None,
        token_usage: None,
        token_usage_breakdown: None,
        app_thread_id: None,
        app_turn_id: None,
        thread_resume_failure: None,
        continued_question: None,
    })
    .unwrap();

    let recorded = frames.lock().unwrap();
    let text_frames: Vec<&Value> = recorded
        .iter()
        .filter(|frame| frame["delta_kind"] == "segment_delta")
        .collect();
    assert_eq!(text_frames.len(), 3, "{recorded:#?}");
    assert_eq!(text_frames[0]["delta"], "Hel");
    assert!(text_frames[0].get("prev_stream_sequence").is_none());
    let seq1 = text_frames[0]["stream_sequence"].as_u64().unwrap();
    assert_eq!(text_frames[1]["delta"], "lo");
    assert_eq!(text_frames[1]["prev_stream_sequence"], seq1);
    let seq2 = text_frames[1]["stream_sequence"].as_u64().unwrap();
    assert!(seq2 > seq1);
    assert_eq!(text_frames[2]["delta"], " world");
    assert_eq!(text_frames[2]["prev_stream_sequence"], seq2);

    let tool_frames: Vec<&Value> = recorded
        .iter()
        .filter(|frame| frame["delta_kind"] == "segment_text")
        .collect();
    assert_eq!(tool_frames.len(), 2, "{recorded:#?}");
    assert_eq!(tool_frames[0]["text"], "out-1\n");
    assert_eq!(tool_frames[1]["text"], "out-1\nout-2\n");

    // Durable flush wrote the full accumulated assistant text.
    let snapshot = repo
        .read_snapshot(conversation_id, Some(project_path))
        .unwrap()
        .unwrap();
    let record = record_from_snapshot(&snapshot).unwrap();
    let assistant_segment = record
        .transcript
        .segments
        .iter()
        .find(|segment| segment.kind == "assistant_message")
        .expect("assistant segment");
    assert_eq!(assistant_segment.content, "Hello world");
}
