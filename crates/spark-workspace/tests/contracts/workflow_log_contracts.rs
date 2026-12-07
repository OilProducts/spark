use std::path::{Path, PathBuf};

use attractor_core::{RawRuntimeEvent, RunRecord};
use attractor_runtime::{CreateRunRequest, RunStore};
use serde_json::json;
use spark_common::settings::SparkSettings;
use spark_storage::StateDatabase;
use spark_workspace::{read_workflow_log_after, read_workflow_log_tail};

fn settings(root: &Path) -> SparkSettings {
    SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        agents: Default::default(),
        project_root: root.join("project"),
        data_dir: root.join("spark-home"),
        config_dir: root.join("spark-home/config"),
        runtime_dir: root.join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::<PathBuf>::new(),
    }
}

fn canonical_tempdir() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical tempdir");
    (temp, root)
}

fn seed_run(
    settings: &SparkSettings,
    run_id: &str,
    configure: impl FnOnce(&mut RunRecord),
) -> attractor_runtime::RunRootPaths {
    let store = RunStore::for_settings(settings);
    let mut record = RunRecord::new(run_id, "/spark-contract-fixture/project");
    record.flow_name = "ops/run.dot".to_string();
    record.started_at = "2026-01-01T00:00:00Z".to_string();
    configure(&mut record);
    store
        .create_run(CreateRunRequest {
            record,
            ..CreateRunRequest::default()
        })
        .expect("create run")
}

fn set_run_status(settings: &SparkSettings, run_id: &str, status: &str) {
    let store = RunStore::for_settings(settings);
    store
        .update_run_record(run_id, |record| {
            record.status = status.to_string();
        })
        .expect("update record");
}

fn gate_event(run_id: &str, question_id: &str, node_id: &str, scope: &str) -> RawRuntimeEvent {
    let mut event = RawRuntimeEvent::new("human_gate", run_id);
    event
        .payload
        .insert("question_id".into(), json!(question_id));
    event.payload.insert("node_id".into(), json!(node_id));
    event.payload.insert("source_scope".into(), json!(scope));
    event
}

#[test]
fn lifecycle_milestones_insert_atomically_and_idempotently() {
    let (_temp, root) = canonical_tempdir();
    let settings = settings(&root);
    let paths = seed_run(&settings, "run-lifecycle", |_| {});

    let started = read_workflow_log_tail(&settings, 100).expect("tail after start");
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].id, "run-lifecycle:run_started");
    assert_eq!(started[0].kind, "run_started");
    assert_eq!(started[0].message, "Started ops/run.dot");
    assert_eq!(started[0].project_path, "/spark-contract-fixture/project");
    assert_eq!(started[0].run_id, "run-lifecycle");
    assert_eq!(started[0].seq, 0);

    // Rewriting the same non-terminal record produces no duplicate start milestone.
    let store = RunStore::for_settings(&settings);
    let record = store.read_run_record(&paths).unwrap().unwrap();
    store.write_run_record(&paths, &record).unwrap();
    assert_eq!(
        read_workflow_log_tail(&settings, 100)
            .expect("repeat")
            .len(),
        1
    );

    set_run_status(&settings, "run-lifecycle", "completed");
    let database = StateDatabase::open_shared(&settings.data_dir).expect("db");
    let (after_seq, added) = read_workflow_log_after(&database, 0).expect("after");
    assert_eq!(after_seq, 1);
    assert_eq!(added.len(), 1);
    assert_eq!(added[0].kind, "run_completed");
    assert_eq!(added[0].message, "Completed ops/run.dot");
    assert_eq!(added[0].seq, 1);

    // Rewriting the terminal record produces no duplicate terminal milestone.
    set_run_status(&settings, "run-lifecycle", "completed");
    let (same_seq, after_terminal) = read_workflow_log_after(&database, 1).expect("repeat");
    assert_eq!(same_seq, 1);
    assert!(after_terminal.is_empty());

    let tail = read_workflow_log_tail(&settings, 100).expect("tail");
    assert_eq!(
        tail.iter()
            .map(|entry| entry.kind.as_str())
            .collect::<Vec<_>>(),
        ["run_started", "run_completed"],
    );
}

#[test]
fn failure_canceled_and_failure_outcome_milestones_format_reasons() {
    let (_temp, root) = canonical_tempdir();
    let settings = settings(&root);
    seed_run(&settings, "run-failed", |_| {});

    let store = RunStore::for_settings(&settings);
    let long_reason = format!("{}EXTRA\nstack trace line", "x".repeat(205));
    store
        .update_run_record("run-failed", |record| {
            record.status = "failed".to_string();
            record.outcome_reason_message = Some(long_reason);
        })
        .expect("update record");

    seed_run(&settings, "run-failure-exit", |_| {});
    store
        .update_run_record("run-failure-exit", |record| {
            record.status = "completed".to_string();
            record.outcome = Some("failure".to_string());
            record.outcome_reason_code = Some("rejected".to_string());
            record.outcome_reason_message = Some("review rejected\nsecond line".to_string());
        })
        .expect("update failure exit");

    seed_run(&settings, "run-canceled", |_| {});
    store
        .finalize_canceled_atomic("run-canceled", "aborted_by_user")
        .expect("cancel");

    let tail = read_workflow_log_tail(&settings, 100).expect("tail");
    let failed = tail
        .iter()
        .find(|entry| entry.id == "run-failed:run_failed")
        .expect("failed milestone");
    assert_eq!(
        failed.message,
        format!("ops/run.dot failed: {}…", "x".repeat(200))
    );

    let failure_exit = tail
        .iter()
        .find(|entry| entry.id == "run-failure-exit:run_completed")
        .expect("failure exit milestone");
    assert_eq!(
        failure_exit.message,
        "ops/run.dot ended rejected (failure): review rejected"
    );

    let canceled = tail
        .iter()
        .find(|entry| entry.id == "run-canceled:run_canceled")
        .expect("canceled milestone");
    assert_eq!(canceled.message, "Canceled ops/run.dot");
}

#[test]
fn waiting_milestones_come_from_root_gate_events_and_dedupe_by_question() {
    let (_temp, root) = canonical_tempdir();
    let settings = settings(&root);
    let paths = seed_run(&settings, "run-gated", |_| {});
    let store = RunStore::for_settings(&settings);

    store
        .append_event(
            &paths,
            gate_event("run-gated", "q-1", "approve-node", "root"),
        )
        .expect("append root gate");
    let tail = read_workflow_log_tail(&settings, 100).expect("tail");
    assert_eq!(tail.len(), 2);
    assert_eq!(tail[1].id, "run-gated:waiting:q-1");
    assert_eq!(tail[1].kind, "run_waiting_on_input");
    assert_eq!(tail[1].node_id.as_deref(), Some("approve-node"));
    assert_eq!(
        tail[1].message,
        "ops/run.dot is waiting for input at approve-node",
    );

    // Same question_id re-appended must not log twice (ON CONFLICT DO NOTHING).
    store
        .append_event(
            &paths,
            gate_event("run-gated", "q-1", "approve-node", "root"),
        )
        .expect("append duplicate gate");
    assert_eq!(read_workflow_log_tail(&settings, 100).unwrap().len(), 2);

    // Child-scope gates on the root run stay out of the log.
    store
        .append_event(
            &paths,
            gate_event("run-gated", "q-child", "child-node", "child"),
        )
        .expect("append child-scope gate");
    assert_eq!(read_workflow_log_tail(&settings, 100).unwrap().len(), 2);

    // Gates on a child run itself also stay out of the log.
    let child_paths = seed_run(&settings, "run-child-gated", |record| {
        record.parent_run_id = Some("run-gated".to_string());
        record.root_run_id = Some("run-gated".to_string());
    });
    store
        .append_event(
            &child_paths,
            gate_event("run-child-gated", "q-on-child", "child-node", "root"),
        )
        .expect("append gate on child run");
    assert_eq!(read_workflow_log_tail(&settings, 100).unwrap().len(), 2);
}

#[test]
fn child_runs_are_excluded_and_continuations_are_labeled() {
    let (_temp, root) = canonical_tempdir();
    let settings = settings(&root);

    seed_run(&settings, "run-child", |record| {
        record.parent_run_id = Some("run-parent".to_string());
    });
    set_run_status(&settings, "run-child", "completed");
    assert!(
        read_workflow_log_tail(&settings, 100)
            .expect("tail")
            .is_empty(),
        "child runs never reach the workflow log"
    );

    seed_run(&settings, "run-continued", |record| {
        record.continued_from_run_id = Some("run-original-1234".to_string());
    });
    let continued = read_workflow_log_tail(&settings, 100).expect("continued");
    assert_eq!(continued.len(), 1);
    assert_eq!(continued[0].kind, "run_continued");
    assert_eq!(continued[0].message, "Continued ops/run.dot from run-orig");
}

#[test]
fn terminal_recovery_failure_records_milestone_and_tail_applies_limit() {
    let (_temp, root) = canonical_tempdir();
    let settings = settings(&root);
    seed_run(&settings, "run-tail", |record| {
        record.status = "running".to_string();
    });
    assert!(!settings.data_dir.join("workspace/event-log.jsonl").exists());

    // Simulate startup recovery failing an interrupted run with missing flow snapshot.
    let api = attractor_api::AttractorApiService::new(settings.clone());
    let summary = api.recover_interrupted_runs();
    assert!(
        summary["failed"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        "expected recovery to fail run-tail: {summary}"
    );

    let tail = read_workflow_log_tail(&settings, 100).expect("tail");
    assert_eq!(
        tail.iter()
            .map(|entry| entry.kind.as_str())
            .collect::<Vec<_>>(),
        ["run_started", "run_failed"],
    );

    let limited = read_workflow_log_tail(&settings, 1).expect("limited tail");
    assert_eq!(limited.len(), 1);
    assert_eq!(
        limited[0].kind, "run_failed",
        "tail keeps the newest entries"
    );
}
