use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use spark_agent_adapter::AgentTurnOutput;
use spark_common::events::{
    TurnStreamChannel, TurnStreamEvent, TurnStreamEventKind, TurnStreamSource,
};
use spark_common::settings::SparkSettings;
use spark_storage::ProjectRegistry;
use spark_workspace::{
    ConversationTurnRequest, FlowRunRequestCreateByHandleRequest, FlowRunRequestReviewRequest,
    ProposedPlanReviewRequest,
};

#[test]
fn by_handle_run_request_launches_immediately_with_an_inline_launch() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    write_native_execution_profile(&settings);
    crate::install_named_flow(&settings, "ops/review", simple_flow());
    seed_conversation(
        &settings,
        project_path.to_str().expect("utf-8"),
        "conversation-review",
    );
    let service = crate::conversations(settings.clone());

    let launched = service
        .create_flow_run_request_by_handle(
            "amber-anchor",
            FlowRunRequestCreateByHandleRequest {
                flow_name: "ops/review".to_string(),
                summary: "Run the review flow.".to_string(),
                goal: Some("Ship the reviewed change.".to_string()),
                launch_context: Some(json!({"context.request.id": "REQ-1"})),
                model: Some("gpt-5".to_string()),
                llm_provider: Some("OpenAI".to_string()),
                llm_profile: None,
                reasoning_effort: Some("HIGH".to_string()),
                execution_profile_id: Some("native".to_string()),
                node_overrides: None,
            },
        )
        .expect("launched");

    assert_eq!(launched["conversation_id"], "conversation-review");
    let run_id = launched["run_id"].as_str().expect("run id");
    assert!(run_id.starts_with("run-"));
    let snapshot = service
        .get_snapshot(
            "conversation-review",
            Some(project_path.to_str().expect("utf-8")),
        )
        .expect("snapshot");
    assert_eq!(snapshot["flow_run_requests"], json!([]));
    let launch = &snapshot["flow_launches"][0];
    assert_eq!(launch["status"], "launched");
    assert_eq!(launch["run_id"], run_id);
    assert_eq!(launch["source_turn_id"], "turn-assistant");
    assert_eq!(launch["source_segment_id"], launched["segment_id"]);
    assert_eq!(launch["llm_provider"], "openai");
    assert_eq!(launch["reasoning_effort"], "high");
    assert_eq!(snapshot["segments"][0]["kind"], "flow_launch");
}

#[test]
fn by_handle_run_request_attaches_to_in_flight_assistant_turn() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    write_native_execution_profile(&settings);
    crate::install_named_flow(&settings, "ops/review", simple_flow());
    seed_conversation_with_assistant_status(
        &settings,
        project_path.to_str().expect("utf-8"),
        "conversation-first-turn",
        "streaming",
    );
    let service = crate::conversations(settings.clone());

    service
        .create_flow_run_request_by_handle(
            "amber-anchor",
            FlowRunRequestCreateByHandleRequest {
                flow_name: "ops/review".to_string(),
                summary: "Run the review flow.".to_string(),
                execution_profile_id: Some("native".to_string()),
                ..FlowRunRequestCreateByHandleRequest::default()
            },
        )
        .expect("launched during the conversation's first in-flight turn");

    let snapshot = service
        .get_snapshot(
            "conversation-first-turn",
            Some(project_path.to_str().expect("utf-8")),
        )
        .expect("snapshot");
    assert_eq!(snapshot["flow_launches"][0]["status"], "launched");
    assert_eq!(
        snapshot["flow_launches"][0]["source_turn_id"],
        "turn-assistant"
    );
}

#[test]
fn legacy_pending_flow_run_requests_can_still_be_rejected_or_launched() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    write_native_execution_profile(&settings);
    crate::install_named_flow(&settings, "ops/review", simple_flow());
    seed_conversation_with_requests(
        &settings,
        project_path.to_str().expect("utf-8"),
        "conversation-launch",
        "complete",
        json!([
            pending_request("request-reject", "conversation-launch", &project_path, None),
            pending_request(
                "request-launch",
                "conversation-launch",
                &project_path,
                Some("native")
            ),
            pending_request(
                "request-broken",
                "conversation-launch",
                &project_path,
                Some("missing-profile")
            ),
        ]),
    );
    let service = crate::conversations(settings.clone());
    let review = |request_id: &str, disposition: &str| {
        service
            .review_flow_run_request(
                "conversation-launch",
                request_id,
                FlowRunRequestReviewRequest {
                    project_path: project_path.to_string_lossy().into_owned(),
                    disposition: disposition.to_string(),
                    message: "Reviewed.".to_string(),
                    ..FlowRunRequestReviewRequest::default()
                },
            )
            .expect("reviewed");
        service
            .get_snapshot(
                "conversation-launch",
                Some(project_path.to_str().expect("utf-8")),
            )
            .expect("snapshot")
    };

    let rejected = review("request-reject", "rejected");
    assert_eq!(
        request_by_id(&rejected, "request-reject")["status"],
        "rejected"
    );
    assert!(runs_dir_is_empty(&settings));
    let approved = review("request-launch", "approved");
    let launched = request_by_id(&approved, "request-launch");
    assert_eq!(launched["status"], "launched");
    assert!(launched["run_id"]
        .as_str()
        .expect("run id")
        .starts_with("run-"));
    crate::assert_owned(
        &settings,
        launched["run_id"].as_str().expect("run id"),
        "conversation-launch",
    );
    let failed = review("request-broken", "approved");
    let failed = request_by_id(&failed, "request-broken");
    assert_eq!(failed["status"], "launch_failed");
    assert!(!failed["launch_error"].as_str().expect("error").is_empty());
}

/// An approval keeps an ACP harness's opaque effort ID through its launch;
/// other providers' efforts stay lowercase.
#[test]
fn approvals_launch_with_an_acp_effort_id_exactly() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    write_native_execution_profile(&settings);
    crate::install_named_flow(&settings, "ops/review", simple_flow());
    seed_conversation_with_requests(
        &settings,
        project_path.to_str().expect("utf-8"),
        "conversation-effort",
        "complete",
        json!([
            pending_request(
                "request-acp",
                "conversation-effort",
                &project_path,
                Some("native")
            ),
            pending_request(
                "request-api",
                "conversation-effort",
                &project_path,
                Some("native")
            ),
        ]),
    );
    let service = crate::conversations(settings.clone());
    let approve = |request_id: &str, provider: &str| {
        service
            .review_flow_run_request(
                "conversation-effort",
                request_id,
                FlowRunRequestReviewRequest {
                    project_path: project_path.to_string_lossy().into_owned(),
                    disposition: "approved".to_string(),
                    message: "Reviewed.".to_string(),
                    llm_provider: Some(provider.to_string()),
                    model: Some("test-model".to_string()),
                    reasoning_effort: Some("High".to_string()),
                    ..FlowRunRequestReviewRequest::default()
                },
            )
            .expect("approved");
        let snapshot = service
            .get_snapshot(
                "conversation-effort",
                Some(project_path.to_str().expect("utf-8")),
            )
            .expect("snapshot");
        let request = request_by_id(&snapshot, request_id).clone();
        assert_eq!(request["status"], "launched", "{request}");
        let record = attractor_runtime::RunStore::for_settings(&settings)
            .read_run_bundle(request["run_id"].as_str().expect("run id"))
            .expect("read run")
            .and_then(|bundle| bundle.record)
            .expect("record");
        (request["reasoning_effort"].clone(), record.reasoning_effort)
    };

    assert_eq!(
        approve("request-acp", "acp:fake"),
        (json!("High"), Some("High".to_string()))
    );
    assert_eq!(
        approve("request-api", "openai"),
        (json!("high"), Some("high".to_string()))
    );
}

/// A stale rejection that lands while an approval's launch runs cannot stop
/// the run, which stays linked to its request.
#[test]
fn a_rejection_during_an_approvals_launch_keeps_its_run() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    write_native_execution_profile(&settings);
    crate::install_named_flow(&settings, "ops/review", simple_flow());
    seed_conversation_with_requests(
        &settings,
        project_path.to_str().expect("utf-8"),
        "conversation-race",
        "complete",
        json!([pending_request(
            "request-race",
            "conversation-race",
            &project_path,
            Some("native")
        )]),
    );
    // The launch's first run event waits until the rejection is in.
    let (entered, launching) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let pause = std::sync::Mutex::new(Some((entered, released)));
    let service = crate::conversations(settings.clone()).with_run_event_observer(
        std::sync::Arc::new(move |_: &str| {
            let paused = pause.lock().unwrap().take();
            if let Some((entered, released)) = paused {
                entered.send(()).expect("entered");
                released.recv().expect("released");
            }
        }),
    );
    let review = |disposition: &str| FlowRunRequestReviewRequest {
        project_path: project_path.to_string_lossy().into_owned(),
        disposition: disposition.to_string(),
        message: format!("{disposition} by a reviewer."),
        ..FlowRunRequestReviewRequest::default()
    };

    let approving = std::thread::spawn({
        let (service, approval) = (service.clone(), review("approved"));
        move || service.review_flow_run_request("conversation-race", "request-race", approval)
    });
    launching
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the approved request launches");
    service
        .review_flow_run_request("conversation-race", "request-race", review("rejected"))
        .expect("rejected while its launch runs");
    release.send(()).expect("release");
    approving
        .join()
        .expect("approval thread")
        .expect("the approval itself succeeded");

    let snapshot = service
        .get_snapshot(
            "conversation-race",
            Some(project_path.to_str().expect("utf-8")),
        )
        .expect("snapshot");
    let request = request_by_id(&snapshot, "request-race");
    assert_eq!(request["status"], "launched", "{request}");
    assert!(
        request["run_id"]
            .as_str()
            .is_some_and(|run| !run.is_empty()),
        "{request}"
    );
}

fn pending_request(
    id: &str,
    conversation_id: &str,
    project_path: &Path,
    execution_profile_id: Option<&str>,
) -> Value {
    json!({
        "id": id,
        "created_at": "2026-01-01T00:00:01Z",
        "updated_at": "2026-01-01T00:00:01Z",
        "flow_name": "ops/review",
        "summary": "Requested before launches were direct.",
        "project_path": project_path,
        "conversation_id": conversation_id,
        "source_turn_id": "turn-assistant",
        "status": "pending",
        "execution_profile_id": execution_profile_id,
    })
}

#[test]
fn completed_plan_segments_create_proposed_plan_artifacts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let service = crate::conversations(settings(temp.path()));
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let (prepared, _) = service
        .start_turn(
            "conversation-plan",
            ConversationTurnRequest {
                project_path: project_path.to_string_lossy().into_owned(),
                message: "Draft a plan.".to_string(),
                chat_mode: Some("plan".to_string()),
                ..ConversationTurnRequest::default()
            },
        )
        .expect("start turn");

    let snapshot = service
        .ingest_agent_turn_output(
            "conversation-plan",
            project_path.to_str().expect("utf-8"),
            &prepared.assistant_turn_id,
            "plan",
            AgentTurnOutput {
                events: vec![plan_completed(
                    "# Reviewable Proposed Plan\n\n1. Add the artifact.\n2. Wire the route.",
                )],
                final_assistant_text: None,
                ..AgentTurnOutput::default()
            },
        )
        .expect("ingest plan");

    assert_eq!(snapshot["proposed_plans"][0]["status"], "pending_review");
    assert_eq!(
        snapshot["proposed_plans"][0]["title"],
        "Reviewable Proposed Plan"
    );
    assert_eq!(
        snapshot["segments"][0]["artifact_id"],
        snapshot["proposed_plans"][0]["id"]
    );
}

#[test]
fn rejected_plan_note_reaches_the_next_plan_mode_turn_only() {
    let temp = tempfile::tempdir().expect("tempdir");
    let service = crate::conversations(settings(temp.path()));
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let project = project_path.to_str().expect("utf-8");
    let send = |chat_mode: &str, event: TurnStreamEvent| {
        let (prepared, _) = service
            .start_turn(
                "conversation-plan",
                ConversationTurnRequest {
                    project_path: project.to_string(),
                    message: "Revise it.".to_string(),
                    chat_mode: Some(chat_mode.to_string()),
                    ..ConversationTurnRequest::default()
                },
            )
            .expect("start turn");
        let prompt = service
            .prepare_agent_turn_request(&prepared)
            .expect("agent turn request")
            .prompt;
        let snapshot = service
            .ingest_agent_turn_output(
                "conversation-plan",
                project,
                &prepared.assistant_turn_id,
                chat_mode,
                AgentTurnOutput {
                    events: vec![event],
                    ..AgentTurnOutput::default()
                },
            )
            .expect("ingest");
        (prompt, snapshot)
    };
    let reject = |plan_id: &str, note: &str| {
        service
            .review_proposed_plan(
                "conversation-plan",
                plan_id,
                ProposedPlanReviewRequest {
                    project_path: project.to_string(),
                    disposition: "rejected".to_string(),
                    review_note: Some(note.to_string()),
                },
            )
            .expect("rejected");
    };

    // Two pending plans; the older one is rejected while the newer still exists,
    // in the same second the plan turns started.
    send("plan", plan_completed("# Older Plan\n\n1. Step."));
    let mut newer = plan_completed("# Newer Plan\n\n1. Step.");
    newer.source.item_id = Some("plan-item-newer".to_string());
    let (_, snapshot) = send("plan", newer);
    let plans = snapshot["proposed_plans"].as_array().expect("plans");
    assert_eq!(plans.len(), 2);
    reject(
        plans[0]["id"].as_str().expect("id"),
        "Needs acceptance criteria.",
    );

    assert_eq!(send("chat", assistant_completed("Noted.")).0, "Revise it.");
    assert_eq!(
        send("plan", assistant_completed("Noted.")).0,
        "The user rejected your previous plan with this note:\nNeeds acceptance criteria.\n\nRevise it."
    );
    assert_eq!(send("plan", assistant_completed("Noted.")).0, "Revise it.");

    // A plan turn that started earlier does not count as having received a later rejection.
    reject(plans[1]["id"].as_str().expect("id"), "Split it up.");
    assert_eq!(
        send("plan", assistant_completed("Noted.")).0,
        "The user rejected your previous plan with this note:\nSplit it up.\n\nRevise it."
    );
    assert_eq!(send("plan", assistant_completed("Noted.")).0, "Revise it.");
}

#[test]
fn proposed_plan_review_writes_change_request_and_launch_artifact() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    crate::install_named_flow(
        &settings,
        "software-development/implement-change",
        simple_flow(),
    );
    seed_proposed_plan(
        &settings,
        project_path.to_str().expect("utf-8"),
        "conversation-plan",
    );
    let service = crate::conversations(settings);

    service
        .review_proposed_plan(
            "conversation-plan",
            "proposed-plan-inline",
            ProposedPlanReviewRequest {
                project_path: project_path.to_string_lossy().into_owned(),
                disposition: "rejected".to_string(),
                review_note: Some("Needs acceptance criteria.".to_string()),
            },
        )
        .expect("rejected");
    let rejected = service
        .get_snapshot(
            "conversation-plan",
            Some(project_path.to_str().expect("utf-8")),
        )
        .expect("snapshot");
    assert_eq!(rejected["proposed_plans"][0]["status"], "rejected");
    assert_eq!(
        rejected["proposed_plans"][0]["review_note"],
        "Needs acceptance criteria."
    );

    seed_proposed_plan(
        &settings_for_project(&project_path, temp.path()),
        project_path.to_str().expect("utf-8"),
        "conversation-plan-approved",
    );
    let service = crate::conversations(settings_for_project(&project_path, temp.path()));
    service
        .review_proposed_plan(
            "conversation-plan-approved",
            "proposed-plan-inline",
            ProposedPlanReviewRequest {
                project_path: project_path.to_string_lossy().into_owned(),
                disposition: "approved".to_string(),
                review_note: Some("Ready.".to_string()),
            },
        )
        .expect("approved");
    let approved = service
        .get_snapshot(
            "conversation-plan-approved",
            Some(project_path.to_str().expect("utf-8")),
        )
        .expect("snapshot");
    let plan = &approved["proposed_plans"][0];
    assert_eq!(plan["status"], "approved");
    assert_eq!(plan["review_note"], "Ready.");
    assert!(plan["written_change_request_path"]
        .as_str()
        .expect("path")
        .ends_with("/request.md"));
    let request_path = PathBuf::from(plan["written_change_request_path"].as_str().expect("path"));
    assert_eq!(
        fs::read_to_string(request_path).expect("request"),
        "# Reviewable Proposed Plan\n\n1. Add the artifact.\n"
    );
    let launch = &approved["flow_launches"][0];
    assert_eq!(launch["flow_name"], "software-development/implement-change");
    assert_eq!(launch["status"], "launched");
    assert_eq!(launch["run_id"], plan["run_id"]);
    crate::assert_owned(
        &settings_for_project(&project_path, temp.path()),
        plan["run_id"].as_str().expect("run id"),
        "conversation-plan-approved",
    );
}

pub(super) fn seed_conversation(
    settings: &SparkSettings,
    project_path: &str,
    conversation_id: &str,
) {
    seed_conversation_with_assistant_status(settings, project_path, conversation_id, "complete");
}

fn seed_conversation_with_assistant_status(
    settings: &SparkSettings,
    project_path: &str,
    conversation_id: &str,
    assistant_status: &str,
) {
    seed_conversation_with_requests(
        settings,
        project_path,
        conversation_id,
        assistant_status,
        json!([]),
    );
}

fn seed_conversation_with_requests(
    settings: &SparkSettings,
    project_path: &str,
    conversation_id: &str,
    assistant_status: &str,
    flow_run_requests: Value,
) {
    let registry = ProjectRegistry::new(&settings.data_dir);
    let _project = registry
        .ensure_project_paths(project_path)
        .expect("project");
    crate::write_conversation_snapshot(
        &settings.data_dir,
        &json!({
            "schema_version": 5,
            "settings_schema_version": 1,
            "revision": 0,
            "conversation_id": conversation_id,
            "conversation_handle": "amber-anchor",
            "project_path": project_path,
            "chat_mode": "chat",
            // A stale compatibility projection; turns resolve `model_settings`.
            "provider": "codex",
            "model": "stale-model",
            "llm_profile": "stale-profile",
            "reasoning_effort": "high",
            "title": "Review thread",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:01Z",
            "turns": [
                {
                    "id": "turn-user",
                    "role": "user",
                    "content": "Please prepare the change.",
                    "timestamp": "2026-01-01T00:00:00Z",
                    "status": "complete",
                    "kind": "message"
                },
                {
                    "id": "turn-assistant",
                    "role": "assistant",
                    "content": "I can request that flow.",
                    "timestamp": "2026-01-01T00:00:01Z",
                    "status": assistant_status,
                    "kind": "message"
                }
            ],
            "segments": [],
            "event_log": [],
            "flow_run_requests": flow_run_requests,
            "flow_launches": [],
            "run_recoveries": [],
            "proposed_plans": []
        }),
    );
}

fn seed_proposed_plan(settings: &SparkSettings, project_path: &str, conversation_id: &str) {
    write_legacy_conversation_files(
        &settings.data_dir,
        &json!({
            "schema_version": 5,
            "settings_schema_version": 1,
            "revision": 0,
            "conversation_id": conversation_id,
            "conversation_handle": "",
            "project_path": project_path,
            "chat_mode": "plan",
            "provider": "codex",
            "model": null,
            "llm_profile": null,
            "reasoning_effort": null,
            "title": "Plan review",
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:01Z",
            "turns": [
                {
                    "id": "turn-user-plan",
                    "role": "user",
                    "content": "Draft the implementation plan.",
                    "timestamp": "2026-01-01T00:00:00Z",
                    "status": "complete",
                    "kind": "message"
                },
                {
                    "id": "turn-assistant-plan",
                    "role": "assistant",
                    "content": "Here is the proposed plan.",
                    "timestamp": "2026-01-01T00:00:01Z",
                    "status": "complete",
                    "kind": "message"
                }
            ],
            "segments": [
                {
                    "id": "segment-plan-inline",
                    "turn_id": "turn-assistant-plan",
                    "order": 1,
                    "kind": "plan",
                    "role": "assistant",
                    "status": "complete",
                    "timestamp": "2026-01-01T00:00:01Z",
                    "updated_at": "2026-01-01T00:00:01Z",
                    "completed_at": "2026-01-01T00:00:01Z",
                    "content": "# Reviewable Proposed Plan\n\n1. Add the artifact.",
                    "artifact_id": "proposed-plan-inline",
                    "source": {}
                }
            ],
            "event_log": [],
            "flow_run_requests": [],
            "flow_launches": [],
            "run_recoveries": [],
            "proposed_plans": [
                {
                    "id": "proposed-plan-inline",
                    "created_at": "2026-01-01T00:00:01Z",
                    "updated_at": "2026-01-01T00:00:01Z",
                    "title": "Reviewable Proposed Plan",
                    "content": "# Reviewable Proposed Plan\n\n1. Add the artifact.",
                    "project_path": project_path,
                    "conversation_id": conversation_id,
                    "source_turn_id": "turn-assistant-plan",
                    "status": "pending_review",
                    "source_segment_id": "segment-plan-inline"
                }
            ]
        }),
    );
}

fn request_by_id<'a>(snapshot: &'a Value, request_id: &str) -> &'a Value {
    snapshot["flow_run_requests"]
        .as_array()
        .expect("requests")
        .iter()
        .find(|entry| entry["id"] == request_id)
        .expect("request")
}

pub(super) fn write_native_execution_profile(settings: &SparkSettings) {
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    fs::write(
        settings.config_dir.join("spark.toml"),
        r#"
[models]
provider = "codex"
model = "test-model"

[execution_profiles.native]
label = "Native"
mode = "native"
"#,
    )
    .expect("execution profile");
}

#[test]
fn chat_turn_ingest_persists_streamed_reasoning_segments() {
    let temp = tempfile::tempdir().expect("tempdir");
    let service = crate::conversations(settings(temp.path()));
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let (prepared, _) = service
        .start_turn(
            "conversation-reasoning",
            ConversationTurnRequest {
                project_path: project_path.to_string_lossy().into_owned(),
                message: "Do the thing.".to_string(),
                chat_mode: Some("chat".to_string()),
                ..ConversationTurnRequest::default()
            },
        )
        .expect("start turn");

    let reasoning_body =
        "**Inspecting the repo**\n\nLooked at the build files before choosing a fix.";
    let snapshot = service
        .ingest_agent_turn_output(
            "conversation-reasoning",
            project_path.to_str().expect("utf-8"),
            &prepared.assistant_turn_id,
            "chat",
            AgentTurnOutput {
                events: vec![
                    reasoning_event(TurnStreamEventKind::ContentDelta, "**Inspecting the repo**"),
                    reasoning_event(TurnStreamEventKind::ContentCompleted, reasoning_body),
                    assistant_completed("Done."),
                ],
                final_assistant_text: Some("Done.".to_string()),
                ..AgentTurnOutput::default()
            },
        )
        .expect("ingest turn");

    let segments = snapshot["segments"].as_array().expect("segments");
    let reasoning = segments
        .iter()
        .find(|segment| segment["kind"] == "reasoning")
        .unwrap_or_else(|| panic!("reasoning segment persisted: {segments:?}"));
    assert_eq!(reasoning["content"], reasoning_body);
    assert_eq!(reasoning["status"], "complete");

    // The committed snapshot, re-read from disk, retains the segment: this is
    // what a conversation reload shows.
    let reloaded = service
        .get_snapshot(
            "conversation-reasoning",
            Some(project_path.to_str().expect("utf-8")),
        )
        .expect("reload conversation");
    let reloaded_segments = reloaded["segments"].as_array().expect("segments");
    assert!(
        reloaded_segments
            .iter()
            .any(|segment| segment["kind"] == "reasoning" && segment["content"] == reasoning_body),
        "reasoning segment must survive reload: {reloaded_segments:?}"
    );
}

fn reasoning_event(kind: TurnStreamEventKind, content: &str) -> TurnStreamEvent {
    TurnStreamEvent {
        kind,
        channel: Some(TurnStreamChannel::Reasoning),
        source: TurnStreamSource {
            app_turn_id: Some("app-turn-reasoning".to_string()),
            item_id: Some("reason-1".to_string()),
            summary_index: Some(0),
            ..TurnStreamSource::default()
        },
        content_delta: Some(content.to_string()),
        message: None,
        tool_call: None,
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: None,
        status: None,
    }
}

fn assistant_completed(content: &str) -> TurnStreamEvent {
    TurnStreamEvent {
        kind: TurnStreamEventKind::ContentCompleted,
        channel: Some(TurnStreamChannel::Assistant),
        source: TurnStreamSource {
            app_turn_id: Some("app-turn-reasoning".to_string()),
            item_id: Some("msg-1".to_string()),
            ..TurnStreamSource::default()
        },
        content_delta: Some(content.to_string()),
        message: Some(content.to_string()),
        tool_call: None,
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: None,
        status: None,
    }
}

pub(super) fn plan_completed(content: &str) -> TurnStreamEvent {
    TurnStreamEvent {
        kind: TurnStreamEventKind::ContentCompleted,
        channel: Some(TurnStreamChannel::Plan),
        source: TurnStreamSource {
            app_turn_id: Some("app-turn-plan".to_string()),
            item_id: Some("plan-item".to_string()),
            summary_index: None,
            ..TurnStreamSource::default()
        },
        content_delta: Some(content.to_string()),
        message: Some(content.to_string()),
        tool_call: None,
        request_user_input: None,
        token_usage: None,
        error: None,
        error_code: None,
        details: None,
        phase: None,
        status: None,
    }
}

pub(super) fn simple_flow() -> Value {
    json!({
        "schema_version": "2",
        "id": "review",
        "nodes": {
            "start": {"kind": "start", "config": {"kind": "start"}, "routes": {"next": {"to": "done", "description": "Enter the first workflow step."}}},
            "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}}
        }
    })
}

fn runs_dir_is_empty(settings: &SparkSettings) -> bool {
    attractor_runtime::RunStore::for_settings(settings)
        .list_run_records()
        .expect("list runs")
        .is_empty()
}

pub(super) fn settings(root: &Path) -> SparkSettings {
    settings_for_project(&root.join("project"), root)
}

fn settings_for_project(project_root: &Path, root: &Path) -> SparkSettings {
    let settings = SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        providers: Default::default(),
        agents: Default::default(),
        project_root: project_root.to_path_buf(),
        data_dir: root.join("spark-home"),
        config_dir: root.join("spark-home/config"),
        runtime_dir: root.join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::<PathBuf>::new(),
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

fn write_legacy_conversation_files(data_dir: &Path, snapshot: &serde_json::Value) {
    crate::write_conversation_snapshot(data_dir, snapshot);
}

#[test]
fn pending_attention_aggregates_gates_requests_and_plan_reviews() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    write_native_execution_profile(&settings);
    crate::install_named_flow(&settings, "ops/review", simple_flow());
    seed_conversation_with_requests(
        &settings,
        project_path.to_str().expect("utf-8"),
        "conversation-attention",
        "complete",
        json!([pending_request(
            "request-attention",
            "conversation-attention",
            &project_path,
            None
        )]),
    );
    let service = crate::conversations(settings.clone());
    seed_proposed_plan(
        &settings,
        project_path.to_str().expect("utf-8"),
        "conversation-attention-plan",
    );

    let store = attractor_runtime::RunStore::for_settings(&settings);
    let mut waiting =
        attractor_core::RunRecord::new("run-attention-gate", project_path.to_string_lossy());
    waiting.flow_name = "software-development/run-retrospective".to_string();
    waiting.status = "waiting".to_string();
    let mut completed =
        attractor_core::RunRecord::new("run-attention-done", project_path.to_string_lossy());
    completed.status = "completed".to_string();
    for record in [waiting, completed] {
        store
            .create_run(attractor_runtime::CreateRunRequest {
                record,
                ..attractor_runtime::CreateRunRequest::default()
            })
            .expect("create run");
    }

    let items = service.pending_attention().expect("attention items");
    let kinds = items
        .iter()
        .map(|item| item["kind"].as_str().unwrap_or("").to_string())
        .collect::<Vec<_>>();
    assert_eq!(items.len(), 3, "{items:?}");
    assert!(kinds.contains(&"run_gate".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"flow_run_request".to_string()), "{kinds:?}");
    assert!(kinds.contains(&"proposed_plan".to_string()), "{kinds:?}");
    let gate = items
        .iter()
        .find(|item| item["kind"] == "run_gate")
        .expect("gate item");
    assert_eq!(gate["run_id"], "run-attention-gate");
    assert_eq!(gate["title"], "software-development/run-retrospective");
    assert_eq!(gate["flow_name"], "software-development/run-retrospective");
    assert!(
        !items
            .iter()
            .any(|item| item["run_id"] == "run-attention-done"),
        "terminal runs are not attention items"
    );
    let request = items
        .iter()
        .find(|item| item["kind"] == "flow_run_request")
        .expect("request item");
    assert_eq!(request["conversation_id"], "conversation-attention");
    assert_eq!(request["title"], "Requested before launches were direct.");
}

#[test]
fn run_gate_attention_items_are_distinct_across_gates_and_runs() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let service = crate::conversations(settings.clone());
    let store = attractor_runtime::RunStore::for_settings(&settings);
    let mut paths = Vec::new();
    for run_id in ["run-a", "run-b"] {
        let mut waiting = attractor_core::RunRecord::new(run_id, project_path.to_string_lossy());
        waiting.status = "waiting".to_string();
        if run_id == "run-b" {
            waiting.title = Some("Hotfix approval".to_string());
        }
        store
            .create_run(attractor_runtime::CreateRunRequest {
                record: waiting,
                ..attractor_runtime::CreateRunRequest::default()
            })
            .expect("create run");
        paths.push(
            store
                .find_run_root(run_id)
                .expect("find run")
                .expect("run root"),
        );
    }
    let gate = |run_id: &str, question_id: &str, asked_at: &str| {
        let mut event = attractor_runtime::human_gate_pending_event(
            run_id,
            question_id,
            question_id,
            "flow",
            "Proceed?",
            None,
            Vec::new(),
        );
        event.emitted_at = asked_at.to_string();
        event
    };
    let attention = || {
        let mut items: Vec<(String, String)> = service
            .pending_attention()
            .expect("attention items")
            .iter()
            .filter(|item| item["kind"] == "run_gate")
            .map(|item| {
                (
                    item["run_id"].as_str().unwrap().to_string(),
                    format!("{}@{}", item["id"], item["updated_at"]),
                )
            })
            .collect();
        items.sort();
        items
    };

    // Question ids are run-local: both runs wait at a gate with the same id.
    store
        .append_event(&paths[0], gate("run-a", "gate-1", "2026-10-02T09:00:00Z"))
        .expect("run-a gate 1");
    store
        .append_event(&paths[1], gate("run-b", "gate-1", "2026-10-02T09:00:00Z"))
        .expect("run-b gate 1");
    let first = attention();
    assert_eq!(first.len(), 2, "{first:?}");
    assert_eq!(first[0].0, "run-a");
    assert_eq!(first[1].0, "run-b");
    assert_ne!(
        first[0].1, first[1].1,
        "runs at the same gate must be distinct items"
    );
    let items = service.pending_attention().expect("attention items");
    assert!(
        items
            .iter()
            .filter(|item| item["kind"] == "run_gate")
            .all(|item| item["question"] == "Proceed?"),
        "a gate's item carries what it asks: {items:?}"
    );
    let named = items
        .iter()
        .find(|item| item["kind"] == "run_gate" && item["run_id"] == "run-b")
        .expect("named run's gate");
    assert_eq!(
        named["title"], "Hotfix approval",
        "a run named at launch goes by its name"
    );

    store
        .append_event(
            &paths[0],
            attractor_runtime::human_gate_answered_event(
                "run-a", "gate-1", None, None, None, "yes", None,
            ),
        )
        .expect("answer run-a gate 1");
    store
        .append_event(&paths[0], gate("run-a", "gate-2", "2026-10-02T10:00:00Z"))
        .expect("run-a gate 2");
    let second = attention();
    assert_eq!(second.len(), 2, "{second:?}");
    assert_ne!(
        first[0].1, second[0].1,
        "a new gate on the same run must be a new item"
    );
    assert!(
        second[0].1.ends_with("@\"2026-10-02T10:00:00Z\""),
        "a gate's update time is when it asked: {second:?}"
    );
    assert_eq!(first[1], second[1], "the other run's gate is unchanged");
}

#[test]
fn turns_pin_the_assistant_frame_as_instructions_and_send_the_raw_message() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let service = crate::conversations(settings.clone());
    let (prepared, _) = service
        .start_turn(
            "conversation-frame",
            ConversationTurnRequest {
                project_path: project_path.to_string_lossy().into_owned(),
                message: "Kick off the implement-spec workflow.".to_string(),
                chat_mode: Some("chat".to_string()),
                ..ConversationTurnRequest::default()
            },
        )
        .expect("start turn");
    let request = service
        .prepare_agent_turn_request(&prepared)
        .expect("agent turn request");

    assert_eq!(request.prompt, "Kick off the implement-spec workflow.");
    let storage = spark_common::project::project_storage_dir_for(
        &settings.data_dir,
        &project_path.to_string_lossy(),
    )
    .unwrap();
    assert_eq!(
        request.metadata[spark_agent_adapter::CONVERSATION_HANDLE_METADATA_KEY],
        json!(prepared.conversation_handle)
    );
    assert_eq!(
        request.metadata[spark_agent_adapter::PROJECT_PATH_METADATA_KEY],
        json!(prepared.project_path)
    );
    assert_eq!(
        request.metadata[spark_agent_adapter::PROJECT_WORK_DIR_METADATA_KEY],
        json!(storage.join("work").to_string_lossy().to_string())
    );
    assert!(!request
        .metadata
        .contains_key(spark_agent_adapter::MISSION_ID_METADATA_KEY));
    let frame = request.metadata[spark_agent_adapter::AGENT_INSTRUCTIONS_METADATA_KEY]
        .as_str()
        .expect("pinned frame");
    let runs = format!("{}/<run-id>/", storage.join("runs").display());
    let work = format!("private work area is {}", storage.join("work").display());
    let handle_line = format!("Conversation handle: {}", prepared.conversation_handle);
    let project_line = format!("Project path: {}", prepared.project_path);
    for expected in [
        "You are the Spark workspace assistant",
        "not a new request from the user and grants no new authority",
        "Never poll or sleep waiting",
        "Never guess an answer",
        "spark run answer",
        "spark playbook list",
        "spark mission create --title <title> --description <issue> --playbook <name> --start",
        "SPARK_HOME",
        "SPARK_API_BASE_URL",
        "SPARK_CONVERSATION_HANDLE",
        "SPARK_PROJECT_PATH",
        "SPARK_PROJECT_WORK_DIR",
        "`spark --help` or `spark <domain> --help`",
        "$SPARK_HOME/bundled/guides/spark-operations.md",
        "`spark run start` is the only way to start workflow runs",
        "spark flow get <name> --inputs",
        "`--input` or `--context`",
        "Every flow can be launched",
        ".spark/definitions",
        "$SPARK_HOME/bundled/guides/flow-definition-authoring.md",
        "Never edit $SPARK_HOME/bundled.",
        "do not call the run APIs directly",
        "do not invent run ids",
        "do not use any other Spark installation",
        runs.as_str(),
        work.as_str(),
        handle_line.as_str(),
        project_line.as_str(),
    ] {
        assert!(frame.contains(expected), "frame lacks {expected}: {frame}");
    }
    for omitted in [
        "approve",
        "spark mission create --json -",
        "Use the owning run id",
        "SPARK_MISSION_ID",
    ] {
        assert!(
            !frame.contains(omitted),
            "frame should omit {omitted}: {frame}"
        );
    }

    // The stored conversation turn keeps the raw user message, not the frame.
    let snapshot = service
        .get_snapshot("conversation-frame", Some(&project_path.to_string_lossy()))
        .expect("snapshot");
    let stored = snapshot["turns"]
        .as_array()
        .expect("turns")
        .iter()
        .find(|turn| turn["role"] == "user")
        .expect("user turn");
    assert_eq!(stored["content"], "Kick off the implement-spec workflow.");
}

#[test]
fn mission_conversation_turns_attach_ambient_session_metadata_including_mission_id() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let project_text = project_path.to_string_lossy().into_owned();
    let missions = crate::missions(settings.clone());
    let mission = missions
        .create(
            &project_text,
            serde_json::from_value(json!({
                "fields": {"title": "Track ambient env", "description": "Check mission id"}
            }))
            .unwrap(),
        )
        .expect("create mission");
    let service = crate::conversations(settings.clone());
    let (prepared, _) = service
        .start_turn(
            &mission.id,
            ConversationTurnRequest {
                project_path: project_text.clone(),
                message: "Proceed.".to_string(),
                chat_mode: Some("chat".to_string()),
                ..ConversationTurnRequest::default()
            },
        )
        .expect("start mission turn");
    let request = service
        .prepare_agent_turn_request(&prepared)
        .expect("prepare mission turn");
    let expected_work =
        spark_common::project::project_work_dir(&settings.data_dir, &prepared.project_path)
            .expect("work dir");

    assert_eq!(
        request.metadata[spark_agent_adapter::CONVERSATION_HANDLE_METADATA_KEY],
        json!(prepared.conversation_handle)
    );
    assert_eq!(
        request.metadata[spark_agent_adapter::PROJECT_PATH_METADATA_KEY],
        json!(prepared.project_path)
    );
    assert_eq!(
        request.metadata[spark_agent_adapter::PROJECT_WORK_DIR_METADATA_KEY],
        json!(expected_work.to_string_lossy().to_string())
    );
    assert_eq!(
        request.metadata[spark_agent_adapter::MISSION_ID_METADATA_KEY],
        json!(mission.id)
    );
    let frame = request.metadata[spark_agent_adapter::AGENT_INSTRUCTIONS_METADATA_KEY]
        .as_str()
        .expect("pinned mission frame");
    for expected in [
        "SPARK_MISSION_ID",
        "SPARK_CONVERSATION_HANDLE",
        "SPARK_PROJECT_PATH",
        "SPARK_PROJECT_WORK_DIR",
        "`spark --help` or `spark <domain> --help`",
        "$SPARK_HOME/bundled/guides/spark-operations.md",
    ] {
        assert!(
            frame.contains(expected),
            "mission frame lacks {expected}: {frame}"
        );
    }
}

#[test]
fn resumed_thread_turns_keep_the_pinned_frame_out_of_the_prompt() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("project");
    fs::create_dir_all(&project_path).expect("project dir");
    let project = ProjectRegistry::new(&settings.data_dir)
        .ensure_project_paths(&project_path.to_string_lossy())
        .expect("project paths");
    // A resumed codex thread still gets the frame as pinned instructions.
    crate::write_conversation_snapshot(
        &settings.data_dir,
        &json!({
            "schema_version": 5,
            "settings_schema_version": 1,
            "revision": 1,
            "conversation_id": "conversation-resume",
            "project_path": project_path.to_string_lossy(),
            "turns": [],
            "segments": []
        }),
    );
    // A previous turn established the thread.
    crate::conversation_seed::write_rows(
        &crate::shared_store(&settings.data_dir),
        |tx, revision| {
            tx.execute(
                "INSERT INTO runtime_sessions (conversation_id, provider, revision, payload) \
                 VALUES ('conversation-resume', 'codex_app_server', ?1, ?2)",
                rusqlite::params![
                    revision,
                    json!({
                        "schema_version": 1,
                        "provider": "codex_app_server",
                        "thread_id": "thread-existing",
                        "established_at": "2026-01-01T00:00:00Z",
                        "resume_failed": false,
                        "updated_at": "2026-01-01T00:00:00Z",
                    })
                    .to_string(),
                ],
            )
        },
    );
    let _ = &project;

    let service = crate::conversations(settings.clone());
    let (prepared, _) = service
        .start_turn(
            "conversation-resume",
            ConversationTurnRequest {
                project_path: project_path.to_string_lossy().into_owned(),
                message: "Follow-up question.".to_string(),
                chat_mode: Some("chat".to_string()),
                ..ConversationTurnRequest::default()
            },
        )
        .expect("start turn");
    let request = service
        .prepare_agent_turn_request(&prepared)
        .expect("agent turn request");
    assert_eq!(request.prompt, "Follow-up question.");
    assert!(request
        .metadata
        .contains_key(spark_agent_adapter::AGENT_INSTRUCTIONS_METADATA_KEY));
}
