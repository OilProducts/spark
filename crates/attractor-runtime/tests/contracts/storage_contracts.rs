use std::collections::BTreeMap;

use attractor_core::{
    CheckpointState, ExitOutcome, ExitResult, FlowDefinition, FlowNode, FlowRoute, IndexMap,
    NodeConfig, NodeContracts, NodeKind, RunManifest, RunRecord,
};
use attractor_runtime::{
    checkpoint_saved_event, log_event, stage_completed_event, stage_started_event,
    stage_transition_event, CreateRunRequest, NodeArtifacts, RunStore,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use spark_storage::{read_json, write_json_atomic, JsonWriteOptions};

fn store(temp: &tempfile::TempDir) -> RunStore {
    RunStore::for_home(temp.path().join("spark-home"))
}

fn checkpoint(current_node: &str, completed_nodes: &[&str]) -> CheckpointState {
    CheckpointState {
        timestamp: "2026-06-22T17:40:17Z".to_string(),
        current_node: current_node.to_string(),
        completed_nodes: completed_nodes
            .iter()
            .map(|value| value.to_string())
            .collect(),
        context: BTreeMap::from([(
            "_attractor.node_outcomes".to_string(),
            json!({
                "start": {"status": "completed", "decision": "next"},
                "work": {"status": "completed", "decision": "done"}
            }),
        )]),
        retry_counts: BTreeMap::new(),
        visit_counts: Default::default(),
        logs: Vec::new(),
    }
}

fn record(run_id: &str, project_path: &str) -> RunRecord {
    let mut record = RunRecord::new(run_id, project_path);
    record.flow_name = "compat-flow".to_string();
    record.model = "compat-model".to_string();
    record.started_at = "2026-06-22T17:40:17Z".to_string();
    record
}

#[test]
fn create_run_writes_current_run_root_layout_and_initial_events() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project One");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let record = record("run-create", &project_path.to_string_lossy());
    let checkpoint = checkpoint("start", &[]);
    let manifest = RunManifest {
        goal: "Create layout".to_string(),
        graph_id: "CompatGraph".to_string(),
        start_node: "start".to_string(),
        started_at: record.started_at.clone(),
        extra: BTreeMap::new(),
    };

    let flow = serde_json::from_value::<FlowDefinition>(json!({
        "schema_version": "2",
        "id": "create",
        "nodes": {
            "start": { "kind": "start", "routes": { "next": { "to": "done", "description": "Finish." } } },
            "done": { "kind": "exit", "config": { "kind": "exit", "result": { "name": "completed", "outcome": "success" } } }
        }
    }))
    .expect("flow");
    let captured_definition = flow.to_canonical_json_string();
    let paths = store
        .create_run(CreateRunRequest {
            record: record.clone(),
            checkpoint: Some(checkpoint.clone()),
            manifest: Some(manifest),
            flow_definition_json: Some(captured_definition.clone()),
            flow_files: None,
        })
        .expect("create run");

    assert_eq!(
        paths.root,
        temp.path()
            .join("spark-home/projects")
            .join(&paths.project_id)
            .join("runs/run-create")
    );
    for path in [
        paths.manifest_json(),
        paths.result_json(),
        paths.result_markdown(),
        paths.artifacts_dir().join("flow/flow-definition.json"),
    ] {
        assert!(path.exists(), "{} should exist", path.display());
    }
    for absent in [
        "run.json",
        ".run.json.lock",
        "checkpoint.json",
        "events.jsonl",
    ] {
        assert!(
            !paths.root.join(absent).exists(),
            "{absent} should never be written to disk"
        );
    }
    let artifacts = store.list_artifacts(&paths).expect("list artifacts");
    assert!(
        !artifacts.iter().any(|item| item.path == "checkpoint.json"),
        "list_artifacts must exclude checkpoint.json"
    );
    let mut flow_artifacts = std::fs::read_dir(paths.artifacts_dir().join("flow"))
        .expect("flow artifacts")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .into_string()
                .expect("name")
        })
        .collect::<Vec<_>>();
    flow_artifacts.sort();
    assert_eq!(
        flow_artifacts,
        ["flow-definition.json"],
        "runs capture their flow as JSON only"
    );
    assert_eq!(
        store.read_graph_source(&paths).expect("read graph source"),
        Some(flow.normalize()),
        "the captured flow-definition.json is the run's graph source"
    );
    assert!(paths.logs_dir().is_dir());
    assert!(!paths.logs_dir().join("artifacts").exists());
    assert!(paths.artifacts_dir().is_dir());
    assert!(paths.result_dir().is_dir());
    for duplicate in [
        "state.json",
        "logs/checkpoint.json",
        "logs/manifest.json",
        "run.log",
    ] {
        assert!(
            !paths.root.join(duplicate).exists(),
            "{duplicate} should not be written"
        );
    }

    let loaded = store
        .read_run_record(&paths)
        .expect("read run record")
        .expect("run record");
    assert_eq!(loaded.run_id, "run-create");
    assert_eq!(
        loaded.effective_flow_hash.as_deref(),
        Some(format!("{:x}", Sha256::digest(captured_definition.as_bytes())).as_str()),
        "the durable hash must describe the exact captured flow-definition.json"
    );
    assert_eq!(loaded.provider, "");
    assert_eq!(loaded.llm_provider, "");

    let events = store.read_raw_events(&paths).expect("events");
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].sequence, Some(1));
    assert_eq!(events[0].event_type, "lifecycle");
    assert_eq!(events[1].event_type, "runtime");
    assert_eq!(events[2].event_type, "run_meta");

    let initial_result = store
        .read_result(&paths)
        .expect("read result")
        .expect("initial result");
    assert_eq!(initial_result.state, "pending");
    assert_eq!(initial_result.run_id, "run-create");
}

#[test]
fn create_run_uses_normalized_record_for_initial_events_and_result() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Normalize");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let mut record = record("run-normalized", &project_path.to_string_lossy());
    record.status = "success".to_string();
    record.provider = "openai".to_string();
    record.llm_provider = String::new();

    let paths = store
        .create_run(CreateRunRequest {
            record,
            checkpoint: Some(checkpoint("done", &["start"])),
            ..CreateRunRequest::default()
        })
        .expect("create run");

    let loaded = store
        .read_run_record(&paths)
        .expect("read run record")
        .expect("run record");
    assert_eq!(loaded.status, "completed");
    assert_eq!(loaded.provider, "openai");
    assert_eq!(loaded.llm_provider, "openai");

    let events = store.read_raw_events(&paths).expect("events");
    assert_eq!(events[1].payload["status"], "completed");
    assert_eq!(events[2].payload["status"], "completed");
    assert_eq!(events[2].payload["provider"], "openai");
    assert_eq!(events[2].payload["llm_provider"], "openai");

    let journal = store.read_journal(&paths).expect("journal");
    assert_eq!(journal[0].payload["status"], "completed");
    assert_eq!(journal[0].payload["provider"], "openai");
    assert_eq!(journal[0].payload["llm_provider"], "openai");
    assert_eq!(journal[1].payload["status"], "completed");

    let result = store
        .read_result(&paths)
        .expect("read result")
        .expect("result");
    assert_eq!(result.status, "completed");
}

#[test]
fn run_record_round_trips_normalization_title_preservation_and_launch_context_partitioning() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Two");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let mut initial = record("run-record", &project_path.to_string_lossy());
    initial.flow_name = "legacy".to_string();
    initial.status = "success".to_string();
    initial.provider = "openai".to_string();
    initial.llm_provider = String::new();
    initial.launch_context = Some(
        [("context.topic".to_string(), json!("partitioned"))]
            .into_iter()
            .collect(),
    );
    let paths = store
        .create_run(CreateRunRequest {
            record: initial,
            ..CreateRunRequest::default()
        })
        .expect("create run");

    let mut loaded = store
        .read_run_record(&paths)
        .expect("read record")
        .expect("record");
    assert_eq!(loaded.status, "completed");
    assert_eq!(loaded.llm_provider, "openai");
    assert_eq!(
        loaded.launch_context,
        Some(
            [("context.topic".to_string(), json!("partitioned"))]
                .into_iter()
                .collect()
        )
    );

    // Listing omits launch_context while point reads rehydrate it.
    let listed = store.list_run_records().expect("list runs");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].launch_context, None);

    // A utility-generated title survives a stale write_run_record with title: None.
    store
        .update_run_record("run-record", |rec| {
            rec.title = Some("Generated Title".to_string());
        })
        .expect("set title");
    loaded.title = None;
    loaded.outcome = Some("success".to_string());
    store
        .write_run_record(&paths, &loaded)
        .expect("rewrite record");

    let reloaded = store
        .read_run_record(&paths)
        .expect("reload")
        .expect("record");
    assert_eq!(reloaded.title.as_deref(), Some("Generated Title"));
    assert_eq!(reloaded.outcome.as_deref(), Some("success"));
    assert_eq!(reloaded.provider, "openai");
    assert_eq!(reloaded.llm_provider, "openai");
    assert_eq!(reloaded.continued_from_run_id, None);
    assert_eq!(
        reloaded.launch_context,
        Some(
            [("context.topic".to_string(), json!("partitioned"))]
                .into_iter()
                .collect()
        )
    );
}

#[test]
fn raw_events_append_and_normalize_to_newest_first_journal_entries() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Three");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let paths = store
        .create_run(CreateRunRequest {
            record: record("run-events", &project_path.to_string_lossy()),
            checkpoint: Some(checkpoint("start", &[])),
            ..CreateRunRequest::default()
        })
        .expect("create run");

    store
        .append_event(&paths, stage_started_event("run-events", 0, "work"))
        .expect("stage started");
    store
        .append_event(&paths, log_event("run-events", "[work] running"))
        .expect("log event");
    store
        .append_event(
            &paths,
            stage_completed_event("run-events", 0, "work", "done"),
        )
        .expect("stage completed");
    store
        .append_event(
            &paths,
            stage_transition_event("run-events", 0, "work", "done", "review", 2),
        )
        .expect("stage transition");
    store
        .append_event(
            &paths,
            checkpoint_saved_event("run-events", "done", vec!["work".to_string()]),
        )
        .expect("checkpoint event");

    let events = store.read_raw_events(&paths).expect("events");
    assert_eq!(events.len(), 8);
    assert_eq!(events.last().and_then(|event| event.sequence), Some(8));

    let journal = store.read_journal(&paths).expect("journal");
    assert_eq!(journal[0].id, "journal-8");
    assert_eq!(journal[0].kind, "checkpoint");
    assert_eq!(journal[0].summary, "Checkpoint saved at done");
    assert_eq!(journal[1].summary, "work → review on done (visit 2)");
    assert_eq!(journal[2].summary, "Stage work completed");
    assert_eq!(journal[3].summary, "[work] running");
    assert_eq!(journal[4].summary, "Stage work started");
    assert_eq!(journal[7].summary, "Run created");
}

#[test]
fn event_append_allocates_dense_monotonic_sequences_in_sqlite() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Tail");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let paths = store
        .create_run(CreateRunRequest {
            record: record("run-tail", &project_path.to_string_lossy()),
            checkpoint: Some(checkpoint("start", &[])),
            ..CreateRunRequest::default()
        })
        .expect("create run");

    let appended = store
        .append_event(&paths, log_event("run-tail", "[work] running"))
        .expect("append");
    let last_sequence = appended.sequence.expect("sequence");
    assert!(!paths.root.join("events.jsonl").exists());

    let appended = store
        .append_event(&paths, log_event("run-tail", "[work] still running"))
        .expect("second append");
    assert_eq!(appended.sequence, Some(last_sequence + 1));
    assert_eq!(
        store
            .latest_event("run-tail")
            .expect("latest")
            .and_then(|event| event.sequence),
        Some(last_sequence + 1)
    );
}

#[test]
fn raw_event_append_does_not_update_render_transcript() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Three");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let paths = store
        .create_run(CreateRunRequest {
            record: record("run-raw-only", &project_path.to_string_lossy()),
            checkpoint: Some(checkpoint("start", &[])),
            ..CreateRunRequest::default()
        })
        .expect("create run");

    store
        .append_event(&paths, stage_started_event("run-raw-only", 0, "work"))
        .expect("stage started");

    let events = store.read_raw_events(&paths).expect("events");
    assert_eq!(events.last().and_then(|event| event.sequence), Some(4));

    assert!(
        !paths.root.join("transcript.jsonl").exists(),
        "runs do not own transcripts"
    );
    assert!(store
        .list_node_executions(&paths)
        .expect("executions")
        .is_empty());
}

#[test]
fn execution_conversation_id_is_deterministic_hex_and_delimited() {
    let id = attractor_runtime::execution_conversation_id("run-1", "implement", 3, 2);
    assert_eq!(id.len(), 5 + 32);
    assert!(id.starts_with("exec-"));
    assert!(id[5..]
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(
        id,
        attractor_runtime::execution_conversation_id("run-1", "implement", 3, 2)
    );
    // Null delimiters prevent boundary collisions between run_id and node_id.
    assert_ne!(
        attractor_runtime::execution_conversation_id("a", "bc", 1, 2),
        attractor_runtime::execution_conversation_id("ab", "c", 1, 2)
    );
    assert_ne!(
        attractor_runtime::execution_conversation_id("run-1", "implement", 12, 3),
        attractor_runtime::execution_conversation_id("run-1", "implement", 1, 23)
    );
}

#[test]
fn checkpoint_is_persisted_in_sqlite_and_never_written_to_disk() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Four");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let paths = store
        .create_run(CreateRunRequest {
            record: record("run-checkpoint", &project_path.to_string_lossy()),
            checkpoint: Some(checkpoint("start", &[])),
            ..CreateRunRequest::default()
        })
        .expect("create run");

    let expected = checkpoint("work", &["start"]);
    store
        .save_checkpoint(&paths, &expected)
        .expect("save checkpoint");
    assert_eq!(
        store
            .read_checkpoint(&paths)
            .expect("read checkpoint")
            .expect("checkpoint"),
        expected
    );
    assert!(!paths.root.join("checkpoint.json").exists());
    assert!(!paths.root.join("state.json").exists());
    assert!(!paths.logs_dir().join("checkpoint.json").exists());

    // Stray on-disk checkpoint copies are never consulted.
    for old in [
        paths.root.join("checkpoint.json"),
        paths.root.join("state.json"),
        paths.logs_dir().join("checkpoint.json"),
    ] {
        write_json_atomic(old, &checkpoint("old", &[]), JsonWriteOptions::default())
            .expect("old checkpoint");
    }
    assert_eq!(
        store
            .read_checkpoint(&paths)
            .expect("read checkpoint")
            .expect("checkpoint")
            .current_node,
        "work"
    );
}

#[test]
fn result_materialization_selects_successful_response_artifact_and_overlays_markdown() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Five");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let paths = store
        .create_run(CreateRunRequest {
            record: record("run-result", &project_path.to_string_lossy()),
            checkpoint: Some(checkpoint("done", &["start", "work"])),
            ..CreateRunRequest::default()
        })
        .expect("create run");
    store
        .write_node_artifacts(
            &paths,
            "work",
            1,
            0,
            &NodeArtifacts {
                prompt: Some("Prompt".to_string()),
                response: Some("Raw response body\n".to_string()),
                status: Some(json!({"status": "completed", "decision": "done"})),
            },
        )
        .expect("write node artifacts");
    let checkpoint = checkpoint("done", &["start", "work"]);
    let flow = result_flow(None);

    let result = store
        .materialize_result(&paths, "run-result", "completed", &flow, &checkpoint, None)
        .expect("materialize result");

    assert_eq!(result.state, "ready");
    assert_eq!(result.source_node_id.as_deref(), Some("work"));
    assert_eq!(
        result.source_artifact_path.as_deref(),
        Some("logs/work/executions/1-0/response.md")
    );
    assert_eq!(result.body_markdown, "Raw response body\n");
    assert_eq!(
        std::fs::read_to_string(paths.result_markdown()).expect("result md"),
        "Raw response body\n"
    );

    let metadata: serde_json::Value = read_json(paths.result_json()).expect("result json");
    assert_eq!(metadata["source_node_id"], "work");
    assert!(
        metadata.get("body_markdown").is_none(),
        "result.json stores metadata only: {metadata}"
    );

    std::fs::write(paths.result_markdown(), "Edited body\n").expect("edit markdown");
    let reread = store
        .read_result(&paths)
        .expect("read result")
        .expect("result");
    assert_eq!(reread.body_markdown, "Edited body\n");

    std::fs::remove_file(paths.result_markdown()).expect("remove markdown");
    let error = store
        .read_result(&paths)
        .expect_err("missing result.md is an error");
    assert!(error.to_string().contains("result.md"), "{error}");

    // An authored selection that names no node leaves the result unavailable
    // rather than falling back to the inferred `work`.
    for selection in [json!(["work"]), json!({"node": "work"})] {
        let mut flow = result_flow(None);
        flow.extensions
            .insert("spark.result_node".to_string(), selection.clone());
        let result = store
            .materialize_result(&paths, "run-result", "completed", &flow, &checkpoint, None)
            .expect("materialize result");
        assert_eq!(result.state, "unavailable", "{selection}");
        assert_eq!(result.source_node_id, None, "{selection}");
    }
}

#[test]
fn repeated_visits_and_retries_preserve_separate_execution_attempts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Repeated Executions");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let paths = store
        .create_run(CreateRunRequest {
            record: record("run-repeated", &project_path.to_string_lossy()),
            ..Default::default()
        })
        .expect("run");
    for (stage, attempt, response) in [(1, 0, "visit one"), (2, 0, "failed"), (2, 1, "retry")] {
        store
            .write_node_artifacts(
                &paths,
                "work",
                stage,
                attempt,
                &NodeArtifacts {
                    response: Some(response.to_string()),
                    status: Some(if attempt == 0 && stage == 2 {
                        json!({"status": "error", "decision": "", "failure_kind": "runtime"})
                    } else {
                        json!({"status": "completed", "decision": "done"})
                    }),
                    ..Default::default()
                },
            )
            .expect("execution artifacts");
    }
    let executions = store.list_node_executions(&paths).expect("executions");
    let identities = executions
        .iter()
        .map(|execution| {
            (
                execution.stage_index,
                execution.attempt,
                execution.conversation_id.clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        identities,
        vec![
            (
                1,
                0,
                attractor_runtime::execution_conversation_id("run-repeated", "work", 1, 0),
            ),
            (
                2,
                0,
                attractor_runtime::execution_conversation_id("run-repeated", "work", 2, 0),
            ),
            (
                2,
                1,
                attractor_runtime::execution_conversation_id("run-repeated", "work", 2, 1),
            ),
        ]
    );
    assert_eq!(
        attractor_runtime::stage_started_event_for_attempt("run-repeated", 2, 1, "work").payload
            ["conversation_id"],
        json!(attractor_runtime::execution_conversation_id(
            "run-repeated",
            "work",
            2,
            1
        ))
    );
    assert_eq!(
        attractor_runtime::parallel_branch_node_started_event(
            "run-repeated",
            "fork",
            "lens",
            0,
            "work",
            2,
            1,
        )
        .payload["conversation_id"],
        json!(attractor_runtime::execution_conversation_id(
            "run-repeated",
            "work",
            2,
            1
        ))
    );
    assert_eq!(
        std::fs::read_to_string(paths.logs_dir().join("work/executions/2-0/response.md"))
            .expect("failed response"),
        "failed"
    );
}

#[test]
fn artifact_listing_is_relative_viewable_and_excludes_internal_state() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Six");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let paths = store
        .create_run(CreateRunRequest {
            record: record("run-artifacts", &project_path.to_string_lossy()),
            checkpoint: Some(checkpoint("work", &["start"])),
            manifest: Some(RunManifest {
                goal: "Artifacts".to_string(),
                graph_id: "Artifacts".to_string(),
                start_node: "start".to_string(),
                started_at: "2026-06-22T17:40:17Z".to_string(),
                extra: BTreeMap::new(),
            }),
            flow_definition_json: Some(
                "{\"schema_version\":\"2\",\"id\":\"artifacts\"}\n".to_string(),
            ),
            ..CreateRunRequest::default()
        })
        .expect("create run");
    store
        .write_node_artifacts(
            &paths,
            "work",
            1,
            0,
            &NodeArtifacts {
                prompt: Some("Prompt".to_string()),
                response: Some("Response".to_string()),
                status: Some(json!({"status": "completed", "decision": "done"})),
            },
        )
        .expect("node artifacts");
    // Each execution's capture kind comes from its sibling initial-context.kind; 3-0 recorded none.
    for (execution, kind) in [
        ("1-0", Some("codex_turn_input")),
        ("2-0", Some("assembled_messages")),
        ("3-0", None),
        ("5-0", Some("claude_code_turn_input")),
    ] {
        let root = paths.logs_dir().join("work/executions").join(execution);
        std::fs::create_dir_all(&root).expect("execution dir");
        std::fs::write(root.join("initial-context.txt"), "captured request")
            .expect("initial context");
        if let Some(kind) = kind {
            std::fs::write(root.join("initial-context.kind"), kind).expect("capture kind");
        }
    }
    // 6-0 has invalid UTF-8 in initial-context.kind: listing still succeeds with no label.
    let truncated = paths.logs_dir().join("work/executions/6-0");
    std::fs::create_dir_all(&truncated).expect("truncated execution dir");
    std::fs::write(truncated.join("initial-context.txt"), "captured request")
        .expect("initial context");
    std::fs::write(truncated.join("initial-context.kind"), b"partial \xE2\x82")
        .expect("invalid kind");
    std::fs::write(paths.logs_dir().join("work/notes.yaml"), "a: 1\n").expect("yaml artifact");
    // 4-0's kind file links outside the run root: never read, so it labels nothing.
    let outside = tempfile::tempdir().expect("outside dir");
    let outside_kind = outside.path().join("initial-context.kind");
    std::fs::write(&outside_kind, "codex_turn_input").expect("outside capture kind");
    let linked = paths.logs_dir().join("work/executions/4-0");
    std::fs::create_dir_all(&linked).expect("linked execution dir");
    std::fs::write(linked.join("initial-context.txt"), "captured request")
        .expect("initial context");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_kind, linked.join("initial-context.kind"))
        .expect("kind symlink");

    let artifacts = store.list_artifacts(&paths).expect("artifacts");
    let paths_only = artifacts
        .iter()
        .map(|artifact| artifact.path.as_str())
        .collect::<Vec<_>>();
    assert!(paths_only.contains(&"artifacts/flow/flow-definition.json"));
    assert!(paths_only.contains(&"logs/work/executions/1-0/response.md"));
    assert!(paths_only
        .iter()
        .all(|path| !path.ends_with("/initial-context.kind")));
    for (execution, kind) in [
        ("1-0", Some("codex_turn_input")),
        ("2-0", Some("assembled_messages")),
        ("3-0", None),
        ("4-0", None),
        ("5-0", Some("claude_code_turn_input")),
        ("6-0", None),
    ] {
        let path = format!("logs/work/executions/{execution}/initial-context.txt");
        let artifact = artifacts
            .iter()
            .find(|artifact| artifact.path == path)
            .expect("initial context listed");
        assert_eq!(artifact.context_capture_kind.as_deref(), kind, "{path}");
    }
    assert!(paths_only.contains(&"manifest.json"));
    assert!(paths_only.contains(&"result/result.json"));
    assert!(paths_only.contains(&"result/result.md"));
    for absent in [
        "checkpoint.json",
        "logs/manifest.json",
        "logs/checkpoint.json",
        "state.json",
        "run.log",
        "run.json",
        "events.jsonl",
    ] {
        assert!(
            !paths_only.contains(&absent),
            "{absent} should not be listed"
        );
    }
    assert!(artifacts
        .iter()
        .find(|artifact| artifact.path == "artifacts/flow/flow-definition.json")
        .is_some_and(|artifact| artifact.media_type == "application/json" && artifact.viewable));
    assert!(artifacts
        .iter()
        .find(|artifact| artifact.path == "logs/work/notes.yaml")
        .is_some_and(|artifact| artifact.media_type == "text/plain" && artifact.viewable));
    assert!(paths.safe_join("../run.json").is_err());
    assert!(paths.safe_join("/tmp/file").is_err());
}

#[cfg(unix)]
#[test]
fn artifact_listing_refuses_symlink_directory_escape() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Symlink");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let paths = store
        .create_run(CreateRunRequest {
            record: record("run-symlink-list", &project_path.to_string_lossy()),
            checkpoint: Some(checkpoint("work", &["start"])),
            ..CreateRunRequest::default()
        })
        .expect("create run");

    std::fs::write(paths.artifacts_dir().join("inside.txt"), "inside").expect("inside artifact");
    let outside = temp.path().join("outside-artifacts");
    std::fs::create_dir_all(&outside).expect("outside dir");
    std::fs::write(outside.join("secret.txt"), "secret").expect("outside file");
    std::os::unix::fs::symlink(&outside, paths.artifacts_dir().join("outside"))
        .expect("artifact symlink");

    let artifacts = store.list_artifacts(&paths).expect("artifacts");
    let paths_only = artifacts
        .iter()
        .map(|artifact| artifact.path.as_str())
        .collect::<Vec<_>>();
    assert!(paths_only.contains(&"artifacts/inside.txt"));
    assert!(!paths_only.contains(&"artifacts/outside/secret.txt"));
}

/// Default runs live in each project's private storage `G/runs`; a
/// configured external root keeps `<root>/<project-id>/<run-id>`. Both are
/// found by directory alone, with no project registration, and resetting runs
/// removes only run directories.
#[test]
fn default_and_external_run_roots_resolve_enumerate_and_reset_by_layout() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("home");
    let project = "/projects/layout";
    let project_id = spark_common::project::build_project_id(project).unwrap();
    let storage = home.join("projects").join(&project_id);
    let create = |store: &RunStore, run_id: &str| {
        store
            .create_run(CreateRunRequest {
                record: RunRecord::new(run_id, project),
                ..CreateRunRequest::default()
            })
            .unwrap()
    };

    let default = RunStore::for_home(home.clone());
    let paths = create(&default, "run-default");
    assert_eq!(paths.root, storage.join("runs/run-default"));
    let external_root = temp.path().join("external");
    let external = RunStore::for_runs_dir(&external_root);
    let external_paths = create(&external, "run-external");
    assert_eq!(
        external_paths.root,
        external_root.join(&project_id).join("run-external")
    );

    // Private siblings of `runs` are not runs.
    std::fs::create_dir_all(storage.join("work/checkout")).unwrap();
    std::fs::create_dir_all(home.join("projects/no-runs/memory")).unwrap();
    let found = default.find_run_root("run-default").unwrap().unwrap();
    assert_eq!(found, paths);
    assert!(default.read_run_meta("run-default").unwrap().is_some());
    assert!(default.find_run_root("run-external").unwrap().is_none());
    let ids: Vec<_> = default
        .list_run_records()
        .unwrap()
        .into_iter()
        .map(|record| record.run_id)
        .collect();
    assert_eq!(ids, vec!["run-default"]);
    assert!(external.read_run_meta("run-external").unwrap().is_some());
}

#[test]
fn standalone_external_store_isolates_sqlite_state_and_excludes_checkpoint_from_artifacts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let runs_dir = temp.path().join("runs");
    let project_path = temp.path().join("Project Fixture");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let store = RunStore::for_runs_dir(&runs_dir);
    let mut rec = record("run-m0-i04-api", &project_path.to_string_lossy());
    rec.status = "completed".to_string();
    rec.outcome = Some("success".to_string());
    rec.outcome_reason_code = Some("completed".to_string());
    rec.provider = "codex".to_string();
    rec.llm_provider = "codex".to_string();
    let paths = store
        .create_run(CreateRunRequest {
            record: rec,
            checkpoint: Some(checkpoint("done", &["start"])),
            manifest: Some(RunManifest {
                goal: "fixture".to_string(),
                graph_id: "Fixture".to_string(),
                start_node: "start".to_string(),
                started_at: "2026-06-22T17:40:17Z".to_string(),
                extra: BTreeMap::new(),
            }),
            ..CreateRunRequest::default()
        })
        .expect("create run");

    assert!(runs_dir.join("state.sqlite3").is_file());
    let loaded_record = store
        .read_run_record(&paths)
        .expect("read fixture run")
        .expect("record");
    assert_eq!(loaded_record.run_id, "run-m0-i04-api");
    assert_eq!(loaded_record.status, "completed");

    let loaded_checkpoint = store
        .read_checkpoint(&paths)
        .expect("read fixture checkpoint")
        .expect("checkpoint");
    assert_eq!(loaded_checkpoint.current_node, "done");
    assert_eq!(loaded_checkpoint.completed_nodes, vec!["start"]);

    let artifacts = attractor_runtime::list_artifacts(&paths).expect("fixture artifacts");
    assert!(artifacts
        .iter()
        .any(|artifact| artifact.path == "manifest.json"));
    assert!(!artifacts
        .iter()
        .any(|artifact| artifact.path == "checkpoint.json"));
}

fn result_flow(explicit_result_node: Option<&str>) -> FlowDefinition {
    let mut extensions = BTreeMap::new();
    if let Some(node_id) = explicit_result_node {
        extensions.insert("spark.result_node".to_string(), json!(node_id));
    }
    let route = |decision: &str, to: &str| {
        IndexMap::from([(
            decision.to_string(),
            FlowRoute {
                to: to.to_string(),
                description: format!("Continue to {to}."),
                ..FlowRoute::default()
            },
        )])
    };
    FlowDefinition {
        schema_version: "2".to_string(),
        id: "ResultGraph".to_string(),
        title: "ResultGraph".to_string(),
        nodes: BTreeMap::from([
            (
                "start".to_string(),
                FlowNode {
                    kind: NodeKind::Start,
                    routes: route("next", "work"),
                    ..FlowNode::default()
                },
            ),
            (
                "work".to_string(),
                FlowNode {
                    kind: NodeKind::AgentTask,
                    config: Some(NodeConfig::AgentTask {
                        prompt: "Work.".to_string(),
                    }),
                    contracts: Some(NodeContracts {
                        response: Some("decision_envelope".to_string()),
                        ..NodeContracts::default()
                    }),
                    routes: route("done", "done"),
                    ..FlowNode::default()
                },
            ),
            (
                "done".to_string(),
                FlowNode {
                    kind: NodeKind::Exit,
                    config: Some(NodeConfig::Exit {
                        result: ExitResult {
                            name: "completed".to_string(),
                            outcome: ExitOutcome::Success,
                        },
                        result_summary: Some(false),
                        result_summary_prompt: None,
                    }),
                    ..FlowNode::default()
                },
            ),
        ]),
        extensions,
        ..FlowDefinition::default()
    }
}

#[test]
fn terminal_child_lock_metadata_is_normalized_on_read_and_write() {
    let temp = tempfile::tempdir().unwrap();
    let store = store(&temp);
    let paths = store
        .create_run(CreateRunRequest {
            record: record("legacy-child", "/tmp/project"),
            ..Default::default()
        })
        .unwrap();
    for parent in [None, Some("parent")] {
        for status in [
            "running",
            "queued",
            "waiting",
            "completed",
            "failed",
            "canceled",
        ] {
            for state in ["inherited", "holding", "queued"] {
                let mut raw = record("legacy-child", "/tmp/project");
                raw.parent_run_id = parent.map(str::to_string);
                raw.status = status.to_string();
                raw.execution_lock = Some(attractor_core::RunExecutionLock {
                    identity: "same-lock".into(),
                    state: state.into(),
                    queue_position: Some(1),
                    ..Default::default()
                });
                store.write_run_record(&paths, &raw).unwrap();
                let loaded = store.read_run_record(&paths).unwrap().unwrap();
                let lock = loaded.execution_lock.as_ref().unwrap();
                let terminal_child =
                    parent.is_some() && matches!(status, "completed" | "failed" | "canceled");
                assert_eq!(lock.state, if terminal_child { "released" } else { state });
                assert_eq!(
                    lock.queue_position,
                    if terminal_child { None } else { Some(1) }
                );
                assert_eq!(lock.identity, "same-lock");
            }
        }
    }
}

#[test]
fn every_terminal_result_write_notifies_commit_listeners() {
    let temp = tempfile::tempdir().expect("tempdir");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let observed = seen.clone();
    let store = store(&temp);
    store
        .database()
        .expect("database")
        .set_commit_listener(std::sync::Arc::new(move |notice| {
            observed
                .lock()
                .unwrap()
                .extend(notice.terminal_run_ids.iter().cloned());
        }));
    let project_path = temp.path().join("Project Notify");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let paths = store
        .create_run(CreateRunRequest {
            record: record("run-failed", &project_path.to_string_lossy()),
            ..CreateRunRequest::default()
        })
        .expect("create run");
    seen.lock().unwrap().clear();
    // A failed run's result lands after pipeline_failed and must still notify.
    store
        .write_result(
            &paths,
            &attractor_runtime::failed_run_result("run-failed", "boom", None),
        )
        .expect("write failed result");
    assert_eq!(*seen.lock().unwrap(), ["run-failed"]);

    let mut record = record("run-orphan", &project_path.to_string_lossy());
    record.status = "cancel_requested".to_string();
    store
        .create_run(CreateRunRequest {
            record,
            ..CreateRunRequest::default()
        })
        .expect("create run");
    seen.lock().unwrap().clear();
    attractor_runtime::RuntimeControls::new(store.clone())
        .mark_canceled("run-orphan", "no executor")
        .expect("mark canceled");
    let paths = store.find_run_root("run-orphan").unwrap().unwrap();
    let result = store.read_result(&paths).unwrap().expect("result");
    assert_eq!(
        (result.status.as_str(), result.state.as_str()),
        ("canceled", "error")
    );
    assert!(seen.lock().unwrap().iter().any(|id| id == "run-orphan"));
}

#[test]
fn external_runs_root_uses_data_dir_sqlite_while_for_runs_dir_stays_isolated() {
    let temp = tempfile::tempdir().expect("tempdir");
    let data_dir = temp.path().join("spark-home");
    let external_runs = temp.path().join("external-runs");
    let standalone_runs = temp.path().join("standalone-runs");
    let project_path = temp.path().join("project");
    std::fs::create_dir_all(&project_path).expect("project dir");

    let settings = spark_common::settings::SparkSettings {
        startup_sources: BTreeMap::new(),
        connections: spark_common::settings::ConnectionSettings::default(),
        agents: Default::default(),
        project_root: project_path.clone(),
        data_dir: data_dir.clone(),
        config_dir: data_dir.join("config"),
        runtime_dir: data_dir.join("runtime"),
        runs_dir: Some(external_runs.clone()),
        ui_dir: None,
        project_roots: Vec::new(),
    };
    let settings_store = RunStore::for_settings(&settings);
    let paths = settings_store
        .create_run(CreateRunRequest {
            record: record("run-external-settings", &project_path.to_string_lossy()),
            checkpoint: Some(checkpoint("start", &[])),
            ..CreateRunRequest::default()
        })
        .expect("create run in external runs_dir");

    assert_eq!(paths.db_home, data_dir);
    assert!(
        paths.root.starts_with(&external_runs),
        "artifacts must live under external runs_dir: {}",
        paths.root.display()
    );
    assert!(
        data_dir.join("state.sqlite3").is_file(),
        "RunsRoot::External must store SQLite state in settings.data_dir"
    );
    assert!(
        !external_runs.join("state.sqlite3").exists(),
        "RunsRoot::External must never open state.sqlite3 under external runs_dir"
    );
    for absent in [
        "run.json",
        ".run.json.lock",
        "checkpoint.json",
        "events.jsonl",
    ] {
        assert!(!paths.root.join(absent).exists());
    }
    assert!(paths.manifest_json().is_file());

    // Reconstructing via RunStore::for_paths keeps pointing at data_dir/state.sqlite3.
    let via_paths = RunStore::for_paths(&paths);
    assert_eq!(
        via_paths
            .read_run_record(&paths)
            .expect("read via_paths")
            .expect("record")
            .run_id,
        "run-external-settings"
    );
    assert!(!external_runs.join("state.sqlite3").exists());

    // Standalone RunStore::for_runs_dir remains isolated in its own state.sqlite3.
    let standalone_store = RunStore::for_runs_dir(&standalone_runs);
    let standalone_paths = standalone_store
        .create_run(CreateRunRequest {
            record: record("run-standalone", &project_path.to_string_lossy()),
            checkpoint: Some(checkpoint("start", &[])),
            ..CreateRunRequest::default()
        })
        .expect("create standalone run");
    assert_eq!(standalone_paths.db_home, standalone_runs);
    assert!(standalone_runs.join("state.sqlite3").is_file());
    assert!(settings_store
        .find_run_root("run-standalone")
        .unwrap()
        .is_none());
    assert!(standalone_store
        .find_run_root("run-external-settings")
        .unwrap()
        .is_none());
}

#[test]
fn run_store_derives_commit_notices_for_codergen_child_lifecycle_and_write_result() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("project-parent");
    let child_workdir = temp.path().join("child-worktree");
    std::fs::create_dir_all(&project_path).expect("parent dir");
    std::fs::create_dir_all(&child_workdir).expect("child dir");

    let notices = std::sync::Arc::new(std::sync::Mutex::new(Vec::<
        spark_storage::conversation::CommitNotice,
    >::new()));
    let capture = std::sync::Arc::clone(&notices);
    store
        .database()
        .expect("database")
        .set_commit_listener(std::sync::Arc::new(move |notice| {
            capture.lock().unwrap().push(notice.clone());
        }));

    let mut parent = record("run-parent", &project_path.to_string_lossy());
    parent.launch_context = Some(
        [(
            "context.spark_owner".to_string(),
            json!({"conversation_id": "conv-owner-1"}),
        )]
        .into_iter()
        .collect(),
    );
    let parent_paths = store
        .create_run(CreateRunRequest {
            record: parent,
            checkpoint: Some(checkpoint("start", &[])),
            ..CreateRunRequest::default()
        })
        .expect("create parent");

    let mut child = record("run-child", &project_path.to_string_lossy());
    child.working_directory = child_workdir.to_string_lossy().into_owned();
    child.parent_run_id = Some("run-parent".to_string());
    child.parent_node_id = Some("delegate".to_string());
    child.root_run_id = Some("run-parent".to_string());
    child.child_invocation_index = Some(1);
    let child_paths = store
        .create_run(CreateRunRequest {
            record: child.clone(),
            checkpoint: Some(checkpoint("start", &[])),
            ..CreateRunRequest::default()
        })
        .expect("create child");

    // 1. CodergenAdapter on active child bumps revision on child + parent without mutating token_usage.
    notices.lock().unwrap().clear();
    let parent_rev_before = store
        .database()
        .unwrap()
        .read(|tx| Ok(tx.get_run("run-parent")?.unwrap().revision))
        .unwrap();
    store
        .append_event(
            &child_paths,
            attractor_runtime::events::codergen_adapter_event(
                "run-child",
                "work",
                "turn.completed",
                json!({"usage": {"input_tokens": 10, "output_tokens": 5}}),
            ),
        )
        .expect("append codergen");
    let parent_rev_after = store
        .database()
        .unwrap()
        .read(|tx| Ok(tx.get_run("run-parent")?.unwrap().revision))
        .unwrap();
    assert!(parent_rev_after > parent_rev_before);
    assert_eq!(
        store
            .read_run_record(&child_paths)
            .unwrap()
            .unwrap()
            .token_usage,
        None,
        "CodergenAdapter append must not mutate record_json token_usage"
    );
    let captured = notices.lock().unwrap().clone();
    assert_eq!(captured.len(), 1);
    assert!(captured[0].runs_overview_changed);
    assert!(captured[0].runs.iter().any(|(id, _, _)| id == "run-child"));
    assert!(captured[0].runs.iter().any(|(id, _, _)| id == "run-parent"));

    // 2. Child human_gate / InterviewCompleted wakes root inbox_run_ids.
    notices.lock().unwrap().clear();
    store
        .append_event(
            &child_paths,
            attractor_runtime::human_gate_pending_event(
                "run-child",
                "q-1",
                "review",
                "compat-flow",
                "Approve?",
                None,
                vec![],
            ),
        )
        .expect("child gate");
    assert_eq!(notices.lock().unwrap()[0].inbox_run_ids, vec!["run-parent"]);

    // 3. Wait -> running transition wakes root inbox_run_ids.
    store
        .transition_wait_status(&child_paths, true)
        .expect("mark waiting");
    notices.lock().unwrap().clear();
    store
        .transition_wait_status(&child_paths, false)
        .expect("restore running");
    assert_eq!(notices.lock().unwrap()[0].inbox_run_ids, vec!["run-parent"]);

    // 4. Child transition to paused bumps parent revision + wakes inbox without terminal_run_ids.
    notices.lock().unwrap().clear();
    let mut paused_child = child.clone();
    paused_child.status = "paused".to_string();
    store
        .finalize_run_with_events(&child_paths, false, &paused_child, vec![])
        .expect("pause child");
    {
        let last = &notices.lock().unwrap()[0];
        assert!(last.runs.iter().any(|(id, _, _)| id == "run-parent"));
        assert_eq!(last.inbox_run_ids, vec!["run-parent"]);
        assert!(last.terminal_run_ids.is_empty());
    }

    // 5. Child transition to completed bumps parent revision + sets terminal_run_ids + inbox_run_ids.
    notices.lock().unwrap().clear();
    let mut completed_child = child;
    completed_child.status = "completed".to_string();
    store
        .finalize_run_with_events(&child_paths, false, &completed_child, vec![])
        .expect("complete child");
    {
        let last = &notices.lock().unwrap()[0];
        assert!(last.runs.iter().any(|(id, _, _)| id == "run-parent"));
        assert_eq!(last.terminal_run_ids, vec!["run-child"]);
        assert_eq!(last.inbox_run_ids, vec!["run-parent"]);
    }

    // 6. write_result bumps revision and notifies runs_overview, terminal_run_ids, and inbox_run_ids.
    notices.lock().unwrap().clear();
    store
        .write_result(
            &parent_paths,
            &attractor_runtime::failed_run_result("run-parent", "done", None),
        )
        .expect("write result");
    {
        let last = &notices.lock().unwrap()[0];
        assert!(last.runs_overview_changed);
        assert!(last.runs.iter().any(|(id, _, _)| id == "run-parent"));
        assert_eq!(last.terminal_run_ids, vec!["run-parent"]);
        assert_eq!(last.inbox_run_ids, vec!["run-parent"]);
    }
}

#[test]
fn atomic_finalize_honors_concurrent_cancel_requests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Race");
    std::fs::create_dir_all(&project_path).expect("project dir");

    // Deterministic check: once cancel_requested is committed, finalize_run_with_events(honor_cancel=true)
    // must return CancelRequested without overwriting status or appending terminal events.
    let paths = store
        .create_run(CreateRunRequest {
            record: record("run-cancel-det", &project_path.to_string_lossy()),
            checkpoint: Some(checkpoint("work", &["start"])),
            ..CreateRunRequest::default()
        })
        .expect("create run");
    assert_eq!(
        store.request_cancel_atomic("run-cancel-det").unwrap(),
        attractor_runtime::store::CancelRequestResult::Requested
    );
    let mut completed = record("run-cancel-det", &project_path.to_string_lossy());
    completed.status = "completed".to_string();
    let outcome = store
        .finalize_run_with_events(
            &paths,
            true,
            &completed,
            vec![attractor_runtime::pipeline_completed_event_with_reasons(
                "run-cancel-det",
                "done",
                "completed",
                Some("success".to_string()),
                None,
                None,
                0,
            )],
        )
        .expect("finalize");
    assert_eq!(
        outcome,
        attractor_runtime::store::FinalizeRunResult::CancelRequested
    );
    assert_eq!(
        store.run_status("run-cancel-det").unwrap().as_deref(),
        Some("cancel_requested")
    );
    assert!(
        !store
            .read_raw_events(&paths)
            .unwrap()
            .iter()
            .any(|event| event.event_type == "PipelineCompleted"),
        "deferred completion must not append PipelineCompleted"
    );

    // Multi-threaded race between request_cancel_atomic and finalize_run_with_events(honor_cancel=true).
    for attempt in 0..24 {
        let run_id = format!("run-race-{attempt}");
        let paths = store
            .create_run(CreateRunRequest {
                record: record(&run_id, &project_path.to_string_lossy()),
                checkpoint: Some(checkpoint("work", &["start"])),
                ..CreateRunRequest::default()
            })
            .expect("create race run");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let cancel_store = store.clone();
        let cancel_barrier = std::sync::Arc::clone(&barrier);
        let cancel_id = run_id.clone();
        let cancel_thread = std::thread::spawn(move || {
            cancel_barrier.wait();
            cancel_store.request_cancel_atomic(&cancel_id).unwrap()
        });

        let mut completed = record(&run_id, &project_path.to_string_lossy());
        completed.status = "completed".to_string();
        barrier.wait();
        let finalize_outcome = store
            .finalize_run_with_events(
                &paths,
                true,
                &completed,
                vec![attractor_runtime::pipeline_completed_event_with_reasons(
                    &run_id,
                    "done",
                    "completed",
                    Some("success".to_string()),
                    None,
                    None,
                    0,
                )],
            )
            .unwrap();
        let cancel_outcome = cancel_thread.join().unwrap();
        let final_status = store.run_status(&run_id).unwrap().unwrap();
        let events = store.read_raw_events(&paths).unwrap();
        let has_completed = events.iter().any(|e| e.event_type == "PipelineCompleted");
        match (finalize_outcome, cancel_outcome) {
            (
                attractor_runtime::store::FinalizeRunResult::Finalized,
                attractor_runtime::store::CancelRequestResult::Ignored,
            ) => {
                assert_eq!(final_status, "completed");
                assert!(has_completed);
            }
            (
                attractor_runtime::store::FinalizeRunResult::CancelRequested,
                attractor_runtime::store::CancelRequestResult::Requested,
            ) => {
                assert_eq!(final_status, "cancel_requested");
                assert!(!has_completed);
            }
            other => panic!("inconsistent race outcome for {run_id}: {other:?} ({final_status})"),
        }
    }
}

#[test]
fn in_process_run_stop_signal_flips_on_run_writes_avoids_sqlite_reads_and_drops_cleanly() {
    let temp = tempfile::tempdir().expect("tempdir");
    let store = store(&temp);
    let project_path = temp.path().join("Project Signals");
    std::fs::create_dir_all(&project_path).expect("project dir");
    let project_str = project_path.to_string_lossy().to_string();

    // 1. Subscribe on an active run: initially unsignaled, zero SQLite reads
    //    during polling, flips immediately on request_cancel_atomic, and drops cleanly.
    let cancel_paths = store
        .create_run(CreateRunRequest {
            record: record("run-signal-cancel", &project_str),
            checkpoint: Some(checkpoint("work", &["start"])),
            ..CreateRunRequest::default()
        })
        .expect("create cancel run");
    let signal = store
        .subscribe_stop_signal("run-signal-cancel")
        .expect("subscribe");
    let mut control = attractor_runtime::disk_execution_control(cancel_paths.clone());
    assert!(store.has_active_stop_signal("run-signal-cancel").unwrap());
    assert!(!signal.is_stopped());
    assert!(!signal.is_canceled());
    assert!(!signal.is_cancel_requested());
    assert_eq!(control(), None);

    // Bypass RunStore with a raw SQL update to prove polling reads only memory
    // and never queries SQLite on every tick.
    store
        .database()
        .unwrap()
        .write_connection(|conn| {
            conn.execute(
                "UPDATE runs SET status = 'cancel_requested' WHERE run_id = 'run-signal-cancel'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(
        !signal.is_stopped() && control().is_none(),
        "polling must read the in-memory atomic flag, not SQLite"
    );
    // Restore raw status back to running, then cancel through RunStore.
    store
        .database()
        .unwrap()
        .write_connection(|conn| {
            conn.execute(
                "UPDATE runs SET status = 'running' WHERE run_id = 'run-signal-cancel'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

    assert_eq!(
        store.request_cancel_atomic("run-signal-cancel").unwrap(),
        attractor_runtime::store::CancelRequestResult::Requested
    );
    assert!(signal.is_stopped());
    assert!(signal.is_canceled());
    assert!(signal.is_cancel_requested());
    assert_eq!(
        control(),
        Some(attractor_runtime::ExecutionControlAction::Cancel)
    );

    drop(signal);
    assert!(
        store.has_active_stop_signal("run-signal-cancel").unwrap(),
        "control closure still holds a live subscription"
    );
    drop(control);
    assert!(
        !store.has_active_stop_signal("run-signal-cancel").unwrap(),
        "registry entry drops automatically once all active guards drop"
    );

    // Subscribing to an already-canceled run starts signaled immediately from
    // the one-time initial DB status read.
    let resubscribed = store
        .subscribe_stop_signal("run-signal-cancel")
        .expect("resubscribe");
    assert!(resubscribed.is_stopped());
    assert!(resubscribed.is_canceled());
    assert!(resubscribed.is_cancel_requested());
    drop(resubscribed);
    assert!(!store.has_active_stop_signal("run-signal-cancel").unwrap());

    // 2. write_run_record(pause_requested) flips is_stopped() immediately while
    //    keeping is_canceled() / disk_execution_control false.
    let pause_paths = store
        .create_run(CreateRunRequest {
            record: record("run-signal-pause", &project_str),
            checkpoint: Some(checkpoint("work", &["start"])),
            ..CreateRunRequest::default()
        })
        .expect("create pause run");
    let pause_signal = store
        .subscribe_stop_signal("run-signal-pause")
        .expect("subscribe pause");
    let mut pause_control = attractor_runtime::disk_execution_control(pause_paths.clone());
    assert!(!pause_signal.is_stopped());
    let mut paused_record = record("run-signal-pause", &project_str);
    paused_record.status = "pause_requested".to_string();
    store
        .write_run_record(&pause_paths, &paused_record)
        .expect("write pause_requested");
    assert!(pause_signal.is_stopped());
    assert!(!pause_signal.is_canceled());
    assert!(!pause_signal.is_cancel_requested());
    assert_eq!(pause_control(), None);
    drop(pause_signal);
    drop(pause_control);
    assert!(!store.has_active_stop_signal("run-signal-pause").unwrap());

    // 3. update_run_record(failed), finalize_run_with_events(completed),
    //    mark_cancel_requested_atomic, and finalize_canceled_atomic all trigger signals.
    let fail_paths = store
        .create_run(CreateRunRequest {
            record: record("run-signal-fail", &project_str),
            checkpoint: Some(checkpoint("work", &["start"])),
            ..CreateRunRequest::default()
        })
        .expect("create fail run");
    let fail_signal = store.subscribe_stop_signal("run-signal-fail").unwrap();
    store
        .update_run_record("run-signal-fail", |r| r.status = "failed".to_string())
        .unwrap();
    assert!(fail_signal.is_stopped());
    assert!(!fail_signal.is_canceled());
    drop(fail_signal);
    let _ = fail_paths;

    let complete_paths = store
        .create_run(CreateRunRequest {
            record: record("run-signal-complete", &project_str),
            checkpoint: Some(checkpoint("work", &["start"])),
            ..CreateRunRequest::default()
        })
        .expect("create complete run");
    let complete_signal = store.subscribe_stop_signal("run-signal-complete").unwrap();
    let mut completed = record("run-signal-complete", &project_str);
    completed.status = "completed".to_string();
    assert_eq!(
        store
            .finalize_run_with_events(&complete_paths, true, &completed, Vec::new())
            .unwrap(),
        attractor_runtime::store::FinalizeRunResult::Finalized
    );
    assert!(complete_signal.is_stopped());
    drop(complete_signal);

    store
        .create_run(CreateRunRequest {
            record: record("run-signal-orphan", &project_str),
            checkpoint: Some(checkpoint("work", &["start"])),
            ..CreateRunRequest::default()
        })
        .expect("create orphan run");
    let orphan_signal = store.subscribe_stop_signal("run-signal-orphan").unwrap();
    store
        .mark_cancel_requested_atomic("run-signal-orphan")
        .unwrap();
    assert!(orphan_signal.is_stopped() && orphan_signal.is_cancel_requested());
    store
        .finalize_canceled_atomic("run-signal-orphan", "aborted")
        .unwrap();
    assert!(
        orphan_signal.is_stopped()
            && orphan_signal.is_canceled()
            && !orphan_signal.is_cancel_requested()
    );
    drop(orphan_signal);
    assert!(!store.has_active_stop_signal("run-signal-orphan").unwrap());
}
