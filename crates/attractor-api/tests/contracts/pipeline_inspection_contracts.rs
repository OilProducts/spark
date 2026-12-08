use std::fs;
use std::path::Path;

use attractor_api::{handle_attractor_request, AttractorApiService, PipelineStartRequest};
use attractor_runtime::{human_gate_pending_event, CreateRunRequest, RunStore};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;

#[test]
fn execution_inventory_and_scoped_activity_routes_keep_resources_independent() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project = temp.path().join("Project Executions");
    let nested = project.join("nested");
    fs::create_dir_all(&nested).expect("project");
    let unnormalized_project = nested.join("..").to_string_lossy().into_owned();
    let expected_project_path = spark_storage::ProjectRegistry::new(&settings.data_dir)
        .project_paths(&unnormalized_project)
        .expect("normalized project paths")
        .project_path;
    let store = RunStore::for_settings(&settings);
    let mut record = attractor_core::RunRecord::new("run-executions", &unnormalized_project);
    record.status = "running".to_string();
    let paths = store
        .create_run(CreateRunRequest {
            record,
            ..Default::default()
        })
        .expect("run");
    let root = paths.logs_dir().join("work/executions/2-1");
    fs::create_dir_all(&root).expect("execution root");
    fs::write(root.join("status.json"), r#"{"outcome":"success"}"#).expect("status");

    let mut child_record =
        attractor_core::RunRecord::new("run-executions-child", &unnormalized_project);
    child_record.parent_run_id = Some("run-executions".to_string());
    child_record.parent_node_id = Some("work".to_string());
    child_record.root_run_id = Some("run-executions".to_string());
    child_record.child_invocation_index = Some(1);
    let child_paths = store
        .create_run(CreateRunRequest {
            record: child_record,
            ..Default::default()
        })
        .expect("child run");
    let child_exec = child_paths.logs_dir().join("sub_step/executions/1-0");
    fs::create_dir_all(&child_exec).expect("child execution root");
    fs::write(child_exec.join("status.json"), r#"{"outcome":"success"}"#).expect("child status");

    let detail = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-executions",
        "",
        settings.clone(),
    );
    assert_eq!(detail.status_code, 200);
    assert_eq!(detail.body["project_path"], json!(expected_project_path));
    assert_eq!(detail.body["executions"][0]["node_id"], "work");
    assert_eq!(detail.body["executions"][0]["stage_index"], 2);
    assert_eq!(detail.body["executions"][0]["attempt"], 1);
    assert_eq!(
        detail.body["executions"][0]["conversation_id"],
        json!(attractor_runtime::execution_conversation_id(
            "run-executions",
            "work",
            2,
            1
        ))
    );
    assert_eq!(
        detail.body["child_runs"][0]["run_id"],
        "run-executions-child"
    );
    assert_eq!(
        detail.body["child_runs"][0]["project_path"],
        json!(expected_project_path)
    );
    assert_eq!(
        detail.body["child_runs"][0]["record"]["project_path"],
        json!(expected_project_path)
    );
    assert_eq!(
        detail.body["child_runs"][0]["executions"][0]["conversation_id"],
        json!(attractor_runtime::execution_conversation_id(
            "run-executions-child",
            "sub_step",
            1,
            0
        ))
    );

    // Per-execution transcripts are served by spark-http from SQLite, and
    // per-execution /events is retired.
    let transcript = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-executions/executions/work/2-1/transcript",
        "",
        settings.clone(),
    );
    assert_eq!(transcript.status_code, 404);
    let events = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-executions/executions/work/2-1/events",
        "",
        settings,
    );
    assert_eq!(events.status_code, 404);
}

#[test]
fn inspection_routes_read_durable_pipeline_state_and_artifacts() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("Project Inspect");
    let service = AttractorApiService::new(settings.clone());
    let start = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-inspect".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        model: Some("compat-model".to_string()),
        launch_context: Some(
            [("context.topic".to_string(), json!("inspect"))]
                .into_iter()
                .collect(),
        ),
        ..PipelineStartRequest::default()
    });
    assert_eq!(start.body["status"], json!("started"));
    let detail = service.get_pipeline("run-inspect");
    assert_eq!(detail.status_code, 200);
    assert_eq!(detail.body["pipeline_id"], json!("run-inspect"));
    assert_eq!(detail.body["run_id"], json!("run-inspect"));
    assert_eq!(detail.body["status"], json!("completed"));
    assert!(detail.body["progress"]["completed_count"].as_u64().unwrap() >= 1);
    assert_eq!(
        detail.body["launch_context"],
        json!({"context.topic": "inspect"})
    );

    // The runs list stays lean: launch inputs are detail-only, but the first
    // one names a run that has no title.
    let listed = service.list_runs();
    let listed_run = listed.body["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .find(|run| run["run_id"] == json!("run-inspect"))
        .expect("listed run");
    assert!(listed_run.get("launch_context").is_none());
    assert_eq!(listed_run["first_launch_input"], json!("inspect"));

    let checkpoint = service.get_pipeline_checkpoint("run-inspect");
    assert_eq!(checkpoint.status_code, 200);
    assert_eq!(
        checkpoint.body["checkpoint"]["context"]["_attractor.runtime.launch_model"],
        json!("compat-model")
    );

    let context = service.get_pipeline_context("run-inspect");
    assert_eq!(context.status_code, 200);
    assert_eq!(
        context.body["context"]["internal.run_id"],
        json!("run-inspect")
    );

    let result = service.get_pipeline_result("run-inspect");
    assert_eq!(result.status_code, 200);
    assert_eq!(result.body["run_id"], json!("run-inspect"));
    assert!(matches!(
        result.body["state"].as_str(),
        Some("ready" | "unavailable")
    ));

    let artifacts = service.list_pipeline_artifacts("run-inspect");
    assert_eq!(artifacts.status_code, 200);
    let listed = artifacts.body["artifacts"]
        .as_array()
        .expect("artifacts")
        .iter()
        .map(|artifact| artifact["path"].as_str().expect("path"))
        .collect::<Vec<_>>();
    for present in ["artifacts/flow/flow-definition.json", "manifest.json"] {
        assert!(
            listed.contains(&present),
            "{present} missing from {listed:?}"
        );
    }
    for absent in [
        "checkpoint.json",
        "run.log",
        "state.json",
        "logs/manifest.json",
        "logs/checkpoint.json",
    ] {
        assert!(!listed.contains(&absent), "{absent} listed in {listed:?}");
    }
    assert_eq!(
        service
            .get_pipeline_artifact_file("run-inspect", "run.log")
            .status_code,
        404
    );

    let source =
        service.get_pipeline_artifact_file("run-inspect", "artifacts/flow/flow-definition.json");
    assert_eq!(source.status_code, 200);
    assert_eq!(source.content_type, "application/json");
    let definition: Value =
        serde_json::from_str(source.body.as_str().expect("source")).expect("definition JSON");
    assert_eq!(definition["id"], json!("api_inspect"));

    assert_eq!(source.download, None);

    // A download is the file's exact bytes, named by its last segment in a
    // safe quoted form, whether the file is text or binary. The fixture name
    // is one Windows can create; quotes, backslashes and control bytes are
    // covered by the unit test on `attachment_file_name` in src/lib.rs.
    let bundle = RunStore::for_settings(&settings)
        .read_run_bundle("run-inspect")
        .expect("read")
        .expect("run");
    let binary = vec![0x89, b'P', b'N', b'G', 0x00, 0xff, 0xfe];
    fs::write(
        bundle.paths.artifacts_dir().join("notes (draft);v1.bin"),
        &binary,
    )
    .expect("binary artifact");
    let definition_bytes = fs::read(
        bundle
            .paths
            .artifacts_dir()
            .join("flow/flow-definition.json"),
    )
    .expect("source");
    for (encoded, name, content_type, bytes) in [
        (
            "artifacts/notes%20%28draft%29%3Bv1.bin",
            "notes__draft__v1.bin",
            "application/octet-stream",
            &binary,
        ),
        (
            "artifacts/flow/flow-definition.json",
            "flow-definition.json",
            "application/json",
            &definition_bytes,
        ),
        // Spellings storage normalizes keep the resolved file's name.
        (
            "artifacts/flow/flow-definition.json/",
            "flow-definition.json",
            "application/json",
            &definition_bytes,
        ),
        (
            "artifacts/flow/./flow-definition.json/.",
            "flow-definition.json",
            "application/json",
            &definition_bytes,
        ),
    ] {
        for query in ["?download=1", "?download=true"] {
            let download = handle_attractor_request(
                "GET",
                &format!("/attractor/pipelines/run-inspect/artifacts/{encoded}{query}"),
                "",
                settings.clone(),
            );
            assert_eq!(download.status_code, 200, "{encoded}{query}");
            assert_eq!(download.content_type, content_type);
            assert_eq!(
                download.download,
                Some((format!("attachment; filename=\"{name}\""), bytes.clone())),
                "{encoded}{query}"
            );
        }
    }
    // Anything else is the ordinary preview, which shows text only.
    let preview = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-inspect/artifacts/artifacts/notes%20%28draft%29%3Bv1.bin?download=0",
        "",
        settings.clone(),
    );
    assert_eq!(preview.status_code, 415);
    assert_eq!(preview.download, None);
    let missing_download = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-inspect/artifacts/artifacts/missing.txt?download=1",
        "",
        settings.clone(),
    );
    assert_eq!(missing_download.status_code, 404);
    assert_eq!(missing_download.download, None);
    // Documents that run script are downloads even as previews.
    for (name, content_type) in [
        ("page.html", "text/html; charset=utf-8"),
        ("page.HTM", "text/html; charset=utf-8"),
        ("page.xhtml", "application/xhtml+xml"),
        ("icon.svg", "image/svg+xml"),
        ("feed.xml", "application/xml"),
    ] {
        fs::write(bundle.paths.artifacts_dir().join(name), "<script></script>").unwrap();
        let preview = handle_attractor_request(
            "GET",
            &format!("/attractor/pipelines/run-inspect/artifacts/artifacts/{name}"),
            "",
            settings.clone(),
        );
        assert_eq!(preview.status_code, 200, "{name}");
        assert_eq!(preview.content_type, content_type, "{name}");
        assert_eq!(
            preview.download,
            Some((
                format!("attachment; filename=\"{name}\""),
                b"<script></script>".to_vec()
            )),
            "{name}"
        );
    }

    let traversal = service.get_pipeline_artifact_file("run-inspect", "../run.json");
    assert_eq!(traversal.status_code, 400);
    assert_eq!(traversal.body, json!({"detail": "Invalid artifact path"}));

    let encoded_traversal = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-inspect/artifacts/%2E%2E/run.json",
        "",
        settings.clone(),
    );
    assert_eq!(encoded_traversal.status_code, 400);
    assert_eq!(
        encoded_traversal.body,
        json!({"detail": "Invalid artifact path"})
    );

    let missing_artifact =
        service.get_pipeline_artifact_file("run-inspect", "artifacts/missing.txt");
    assert_eq!(missing_artifact.status_code, 404);
    assert_eq!(
        missing_artifact.body,
        json!({"detail": "Artifact not found"})
    );

    let preview = service.get_pipeline_graph_preview("run-inspect", false);
    assert_eq!(preview.status_code, 200);
    assert_eq!(preview.body["status"], json!("ok"));

    // Graph preview and Continue read the flow snapshot and SQLite run
    // metadata (never flat-file events.jsonl).
    let paths = RunStore::for_settings(&settings)
        .find_run_root("run-inspect")
        .expect("find run")
        .expect("run root");
    assert!(!paths.root.join("events.jsonl").exists());
    let preview = service.get_pipeline_graph_preview("run-inspect", false);
    assert_eq!(preview.status_code, 200, "{:?}", preview.body);
    assert_eq!(preview.body["status"], json!("ok"));
    let continued = service.continue_pipeline_route(
        "run-inspect",
        attractor_api::ContinuePipelineRequest {
            start_node: "task".to_string(),
            flow_source_mode: "snapshot".to_string(),
            ..Default::default()
        },
    );
    assert_eq!(continued.status_code, 200, "{:?}", continued.body);
    assert_eq!(
        continued.body["status"],
        json!("started"),
        "{:?}",
        continued.body
    );
    let run_id = continued.body["run_id"].as_str().expect("continued run id");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while service.get_pipeline(run_id).body["status"] != json!("completed") {
        assert!(
            std::time::Instant::now() < deadline,
            "continued run did not complete"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn result_route_assembles_prose_from_markdown_and_reports_missing_markdown() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project = temp.path().join("Project Result");
    fs::create_dir_all(&project).expect("project");
    let store = RunStore::for_settings(&settings);
    let mut record = attractor_core::RunRecord::new("run-result", project.to_string_lossy());
    record.status = "completed".to_string();
    let paths = store
        .create_run(CreateRunRequest {
            record,
            ..Default::default()
        })
        .expect("run");
    store
        .write_result(
            &paths,
            &attractor_core::RunResult {
                run_id: "run-result".to_string(),
                status: "completed".to_string(),
                state: "ready".to_string(),
                display_mode: Some("summary".to_string()),
                body_markdown: "# Report\n".to_string(),
                ..Default::default()
            },
        )
        .expect("write result");

    let stored: Value =
        serde_json::from_str(&fs::read_to_string(paths.result_json()).expect("result json"))
            .expect("result JSON");
    assert_eq!(stored["display_mode"], json!("summary"));
    assert!(stored.get("body_markdown").is_none(), "{stored}");

    let service = AttractorApiService::new(settings);
    let result = service.get_pipeline_result("run-result");
    assert_eq!(result.status_code, 200);
    assert_eq!(result.body["state"], json!("ready"));
    assert_eq!(result.body["body_markdown"], json!("# Report\n"));

    fs::remove_file(paths.result_markdown()).expect("remove result.md");
    let missing = service.get_pipeline_result("run-result");
    assert_eq!(missing.status_code, 500, "{:?}", missing.body);
    assert!(
        missing.body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("result.md")),
        "{:?}",
        missing.body
    );
}

/// A run stopped at its `max_steps` bound is paused: settled, so a result still
/// pending reads as unavailable.
#[test]
fn result_route_reports_a_paused_run_with_a_pending_result_as_unavailable() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project = temp.path().join("Project Paused");
    fs::create_dir_all(&project).expect("project");
    let store = RunStore::for_settings(&settings);
    let mut record = attractor_core::RunRecord::new("run-paused", project.to_string_lossy());
    record.status = "paused".to_string();
    let paths = store
        .create_run(CreateRunRequest {
            record,
            ..Default::default()
        })
        .expect("run");
    store
        .write_result(
            &paths,
            &attractor_core::RunResult::pending("run-paused", "running"),
        )
        .expect("write result");

    let result = AttractorApiService::new(settings).get_pipeline_result("run-paused");
    assert_eq!(result.status_code, 200, "{:?}", result.body);
    assert_eq!(
        (&result.body["status"], &result.body["state"]),
        (&json!("paused"), &json!("unavailable"))
    );
}

#[cfg(unix)]
#[test]
fn artifact_endpoint_rejects_symlink_file_escape() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("Project Symlink Artifact");
    let service = AttractorApiService::new(settings.clone());
    service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-symlink-artifact".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });

    let bundle = RunStore::for_settings(&settings)
        .read_run_bundle("run-symlink-artifact")
        .expect("read")
        .expect("run");
    let outside_file = temp.path().join("outside-secret.txt");
    fs::write(&outside_file, "secret").expect("outside file");
    std::os::unix::fs::symlink(
        &outside_file,
        bundle.paths.artifacts_dir().join("secret-link.txt"),
    )
    .expect("artifact symlink");

    let response = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-symlink-artifact/artifacts/artifacts/secret-link.txt",
        "",
        settings.clone(),
    );
    assert_eq!(response.status_code, 400);
    assert_eq!(response.body, json!({"detail": "Invalid artifact path"}));

    let artifacts = service.list_pipeline_artifacts("run-symlink-artifact");
    assert_eq!(artifacts.status_code, 200);
    assert!(!artifacts.body["artifacts"]
        .as_array()
        .expect("artifacts")
        .iter()
        .any(|artifact| artifact["path"] == json!("artifacts/secret-link.txt")));
}

#[test]
fn artifact_endpoint_rejects_oversized_files_with_413() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("Project Oversized Artifact");
    let service = AttractorApiService::new(settings.clone());
    service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-oversized-artifact".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });

    let store = RunStore::for_settings(&settings);
    let bundle = store
        .read_run_bundle("run-oversized-artifact")
        .expect("read")
        .expect("run");
    let oversized_len = attractor_runtime::MAX_ARTIFACT_READ_BYTES + 1;
    let huge_path = bundle.paths.artifacts_dir().join("huge.log");
    fs::File::create(&huge_path)
        .expect("create")
        .set_len(oversized_len)
        .expect("set_len");

    match store.read_artifact(&bundle.paths, "artifacts/huge.log") {
        Err(attractor_runtime::RuntimeStorageError::ArtifactTooLarge {
            size_bytes,
            max_bytes,
            ..
        }) => {
            assert_eq!(size_bytes, oversized_len);
            assert_eq!(max_bytes, attractor_runtime::MAX_ARTIFACT_READ_BYTES);
        }
        other => panic!("expected ArtifactTooLarge, got {other:?}"),
    }

    for path in [
        "/attractor/pipelines/run-oversized-artifact/artifacts/artifacts/huge.log",
        "/attractor/pipelines/run-oversized-artifact/artifacts/artifacts/huge.log?download=1",
    ] {
        let response = handle_attractor_request("GET", path, "", settings.clone());
        assert_eq!(response.status_code, 413, "{path}");
        assert!(
            response.body["detail"]
                .as_str()
                .is_some_and(|detail| detail.contains("too large")),
            "{path}: {}",
            response.body
        );
    }

    #[cfg(unix)]
    {
        // Containment must be checked before size so symlinks cannot probe outside file sizes.
        let outside_huge = temp.path().join("outside-huge.bin");
        fs::File::create(&outside_huge)
            .expect("create outside")
            .set_len(oversized_len)
            .expect("set_len outside");
        std::os::unix::fs::symlink(
            &outside_huge,
            bundle.paths.artifacts_dir().join("escape-huge.bin"),
        )
        .expect("symlink");
        let escape = handle_attractor_request(
            "GET",
            "/attractor/pipelines/run-oversized-artifact/artifacts/artifacts/escape-huge.bin",
            "",
            settings,
        );
        assert_eq!(escape.status_code, 400);
        assert_eq!(escape.body, json!({"detail": "Invalid artifact path"}));
    }
}

#[test]
fn journal_events_questions_and_mounted_dispatch_preserve_route_shapes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("Project Journal");
    let service = AttractorApiService::new(settings.clone());
    service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-journal".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });

    let journal = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-journal/journal?limit=2",
        "",
        settings.clone(),
    );
    assert_eq!(journal.status_code, 200);
    assert_eq!(journal.body["pipeline_id"], json!("run-journal"));
    assert_eq!(
        journal.body["entries"].as_array().expect("entries").len(),
        2
    );
    assert!(journal.body["newest_sequence"].as_u64().is_some());
    assert!(journal.body["oldest_sequence"].as_u64().is_some());

    let invalid_journal = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-journal/journal?limit=0",
        "",
        settings.clone(),
    );
    assert_eq!(invalid_journal.status_code, 400);
    assert_eq!(
        invalid_journal.body,
        json!({"detail": "limit must be greater than zero"})
    );

    let events = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-journal/events?after_sequence=0",
        "",
        settings.clone(),
    );
    assert_eq!(events.status_code, 200);
    assert_eq!(events.content_type, "text/event-stream");
    let entries = sse_data_entries(events.body.as_str().expect("sse body"));
    assert!(!entries.is_empty());
    let sequences = entries
        .iter()
        .map(|entry| entry["sequence"].as_u64().expect("sequence"))
        .collect::<Vec<_>>();
    let mut sorted_sequences = sequences.clone();
    sorted_sequences.sort_unstable();
    assert_eq!(sequences, sorted_sequences);

    let no_cursor_events = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-journal/events",
        "",
        settings.clone(),
    );
    assert_eq!(no_cursor_events.status_code, 200);
    assert_eq!(no_cursor_events.content_type, "text/event-stream");
    assert_eq!(no_cursor_events.body, json!(""));

    let invalid_cursor_events = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-journal/events?after_sequence=not-a-number",
        "",
        settings.clone(),
    );
    assert_eq!(invalid_cursor_events.status_code, 400);
    assert_eq!(
        invalid_cursor_events.body,
        json!({"detail": "after_sequence must be zero or greater"})
    );

    let negative_cursor_events = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-journal/events?after_sequence=-1",
        "",
        settings.clone(),
    );
    assert_eq!(negative_cursor_events.status_code, 400);
    assert_eq!(
        negative_cursor_events.body,
        json!({"detail": "after_sequence must be zero or greater"})
    );

    let unknown_events = handle_attractor_request(
        "GET",
        "/attractor/pipelines/missing/events?after_sequence=0",
        "",
        settings.clone(),
    );
    assert_eq!(unknown_events.status_code, 404);
    assert_eq!(unknown_events.body, json!({"detail": "Unknown pipeline"}));

    let store = RunStore::for_settings(&settings);
    let bundle = store
        .read_run_bundle("run-journal")
        .expect("read")
        .expect("run");
    store
        .append_event(
            &bundle.paths,
            human_gate_pending_event(
                "run-journal",
                "question-1",
                "gate",
                "Flow",
                "Approve plan?",
                None,
                vec![json!({"label": "Approve", "value": "approve"})],
            ),
        )
        .expect("pending question");
    // An ended run's unanswered gate can take no answer, so it lists none.
    assert_eq!(
        service.list_pipeline_questions("run-journal").body,
        json!({"questions": []})
    );
    store
        .update_run_record("run-journal", |record| {
            record.status = "waiting".to_string();
        })
        .expect("park the run at its gate");
    let transcript = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-journal/transcript",
        "",
        settings.clone(),
    );
    assert_eq!(
        transcript.status_code, 404,
        "runs no longer expose a transcript"
    );

    let journal_after_question = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-journal/journal?limit=20",
        "",
        settings.clone(),
    );
    assert_eq!(journal_after_question.status_code, 200);
    let journal_json = serde_json::to_string(&journal_after_question.body).expect("journal json");
    assert!(journal_json.contains("Human gate pending"));
    assert!(!journal_json.contains("\"kind\":\"request_user_input\""));
    assert!(!journal_json.contains("\"request_user_input\""));

    let mut questions = service.list_pipeline_questions("run-journal");
    assert_eq!(questions.status_code, 200);
    let asked_at = questions.body["questions"][0]
        .as_object_mut()
        .and_then(|question| question.remove("asked_at"));
    assert!(
        asked_at
            .as_ref()
            .and_then(|value| value.as_str())
            .is_some_and(|value| !value.is_empty()),
        "a pending question carries when it was asked: {asked_at:?}"
    );
    assert_eq!(
        questions.body,
        json!({
            "questions": [
                {
                    "question_id": "question-1",
                    "run_id": "run-journal",
                    "node_id": "gate",
                    "flow_name": "Flow",
                    "prompt": "Approve plan?",
                    "options": [{"label": "Approve", "value": "approve"}],
                }
            ]
        })
    );

    // An answer naming no declared choice is rejected and keeps the gate waiting.
    let invalid = handle_attractor_request(
        "POST",
        "/attractor/pipelines/run-journal/questions/question-1/answer",
        &json!({"selected_value": "yes"}).to_string(),
        settings.clone(),
    );
    assert_eq!(
        invalid.body,
        json!({"status": "validation_error", "error": "\"yes\" is not one of this gate's choices."})
    );
    assert_eq!(
        service.list_pipeline_questions("run-journal").body["questions"][0]["question_id"],
        "question-1"
    );

    let answer = handle_attractor_request(
        "POST",
        "/attractor/pipelines/run-journal/questions/question-1/answer",
        &json!({"selected_value": "approve", "note": " Ship it after the freeze lifts. "})
            .to_string(),
        settings.clone(),
    );
    assert_eq!(answer.status_code, 200);
    assert_eq!(
        answer.body,
        json!({"status": "accepted", "pipeline_id": "run-journal", "question_id": "question-1"})
    );
    assert_eq!(
        service.list_pipeline_questions("run-journal").body,
        json!({"questions": []})
    );
    let answered_bundle = store
        .read_run_bundle("run-journal")
        .expect("read answered")
        .expect("run");
    assert!(answered_bundle.raw_events.iter().any(|event| {
        event.event_type == "InterviewCompleted"
            && event.payload.get("question_id") == Some(&json!("question-1"))
            && event.payload.get("answer") == Some(&json!("approve"))
            && event.payload.get("note") == Some(&json!("Ship it after the freeze lifts."))
            && event.payload.get("outcome_provenance") == Some(&json!("accepted"))
    }));
    let answered_transcript = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-journal/transcript",
        "",
        settings.clone(),
    );
    assert_eq!(answered_transcript.status_code, 404);

    service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-other".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    let wrong_run_answer = handle_attractor_request(
        "POST",
        "/attractor/pipelines/run-other/questions/question-1/answer",
        &json!({"selected_value": "approve"}).to_string(),
        settings.clone(),
    );
    assert_eq!(wrong_run_answer.status_code, 404);
    assert_eq!(
        wrong_run_answer.body,
        json!({"detail": "Unknown question for pipeline"})
    );

    let missing_pipeline = service.get_pipeline("missing");
    assert_eq!(missing_pipeline.status_code, 404);
    assert_eq!(missing_pipeline.body, json!({"detail": "Unknown pipeline"}));
}

#[test]
fn form_questions_list_their_form_and_take_only_a_valid_typed_reply() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let service = AttractorApiService::new(settings.clone());
    service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-form".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: temp.path().join("Project").to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    let store = RunStore::for_settings(&settings);
    let paths = store.read_run_bundle("run-form").unwrap().unwrap().paths;
    store
        .update_run_record("run-form", |record| record.status = "waiting".to_string())
        .unwrap();
    let active = attractor_runtime::clarification::ActiveClarification::new(&paths).unwrap();
    let form = json!({"harness": "acp:fake", "harness_label": "Fake", "message": "Pick.",
        "schema": {"type": "object", "properties": {
            "count": {"type": "integer", "title": "Count", "maximum": 9_007_199_254_740_992_u64},
            "agree": {"type": "boolean"}},
            "required": ["count"]}});
    let mut gate =
        human_gate_pending_event("run-form", "form-q", "task", "Flow", "Pick.", None, vec![]);
    gate.payload.extend([
        ("origin".to_string(), json!("agent_clarification")),
        ("clarification_id".to_string(), json!(active.id)),
        ("agent_request_id".to_string(), json!("acp-form-1")),
        ("question_type".to_string(), json!("FORM")),
        ("form".to_string(), form.clone()),
    ]);
    store.append_event(&paths, gate).unwrap();
    let plain =
        human_gate_pending_event("run-form", "plain-q", "gate", "Flow", "Go?", None, vec![]);
    store.append_event(&paths, plain).unwrap();

    let listed = service.list_pipeline_questions("run-form").body;
    let asked = listed["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|question| question["question_id"] == "form-q")
        .cloned()
        .expect("listed form question");
    assert_eq!(asked["question_type"], "FORM");
    assert_eq!(asked["form"], form, "the form is listed as asked");

    let post = |question: &str, body: Value| {
        handle_attractor_request(
            "POST",
            &format!("/attractor/pipelines/run-form/questions/{question}/answer"),
            &body.to_string(),
            settings.clone(),
        )
        .body
    };
    for (body, error) in [
        (
            json!({"selected_value": "0"}),
            "This question is a form: reply with an action.",
        ),
        (
            json!({"form": {"action": "accept", "content": {"count": "0"}}}),
            "Count must be a whole number.",
        ),
        (
            json!({"form": {"action": "accept", "content": {}}}),
            "Count is required.",
        ),
        (
            // One past a maximum it rounds to as an f64.
            json!({"form": {"action": "accept", "content": {"count": 9_007_199_254_740_993_u64}}}),
            "Count is above its maximum.",
        ),
    ] {
        assert_eq!(
            post("form-q", body),
            json!({"status": "validation_error", "error": error})
        );
    }
    assert_eq!(
        post("plain-q", json!({"form": {"action": "decline"}})),
        json!({"status": "validation_error", "error": "This question takes an answer, not a form reply."})
    );
    assert!(
        service.list_pipeline_questions("run-form").body["questions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|question| question["question_id"] == "form-q"),
        "an invalid reply leaves the form pending"
    );

    let reply = json!({"action": "accept", "content": {"count": 9_007_199_254_740_992_u64, "agree": false}});
    assert_eq!(post("form-q", json!({"form": reply}))["status"], "accepted");
    let events = store
        .read_run_bundle("run-form")
        .unwrap()
        .unwrap()
        .raw_events;
    let answered = events
        .iter()
        .find(|event| {
            event.event_type == "InterviewCompleted" && event.payload["question_id"] == "form-q"
        })
        .expect("answered");
    assert_eq!(
        answered.payload["form_reply"], reply,
        "kept as typed, every digit"
    );
    assert_eq!(
        answered.payload["answer"],
        "Accepted.\nCount: 9007199254740992\nagree: false"
    );
    assert_eq!(answered.payload["agent_request_id"], "acp-form-1");
    assert_eq!(
        post("form-q", json!({"form": {"action": "decline"}}))["detail"],
        "Unknown question for pipeline",
        "a duplicate reply finds nothing pending"
    );
    drop(active);
}

#[test]
fn run_listing_filters_by_project_path_query() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_a = temp.path().join("ProjectA");
    let project_b = temp.path().join("ProjectB");
    let service = AttractorApiService::new(settings.clone());
    service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-project-a".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_a.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-project-b".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_b.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });

    let unfiltered = service.list_runs();
    assert_eq!(unfiltered.status_code, 200);
    assert_eq!(unfiltered.body["runs"].as_array().expect("runs").len(), 2);

    let filtered = handle_attractor_request(
        "GET",
        &format!(
            "/attractor/runs?project_path={}",
            project_a.to_string_lossy()
        ),
        "",
        settings,
    );
    assert_eq!(filtered.status_code, 200);
    let runs = filtered.body["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["run_id"], "run-project-a");
}

#[test]
fn run_listing_includes_worktree_child_under_parent_project() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let parent_project = temp.path().join("parent-project");
    let worktree = temp.path().join("worktrees/child-run");
    let mut child =
        attractor_core::RunRecord::new("child-run", worktree.to_string_lossy().to_string());
    child.project_path = parent_project.to_string_lossy().to_string();
    child.parent_run_id = Some("parent-run".to_string());
    RunStore::for_settings(&settings)
        .create_run(CreateRunRequest {
            record: child,
            checkpoint: None,
            manifest: None,
            flow_definition_json: None,
            flow_files: None,
        })
        .expect("create child run");

    let response = handle_attractor_request(
        "GET",
        &format!(
            "/attractor/runs?project_path={}",
            parent_project.to_string_lossy()
        ),
        "",
        settings,
    );

    assert_eq!(response.status_code, 200);
    let runs = response.body["runs"].as_array().expect("runs");
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["run_id"], "child-run");
    assert_eq!(
        runs[0]["project_path"],
        parent_project.to_string_lossy().as_ref()
    );
    assert_eq!(
        runs[0]["working_directory"],
        worktree.to_string_lossy().as_ref()
    );
}

#[test]
fn journal_page_keeps_parent_and_child_sequence_spaces_independent() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("Project Combined");
    let service = AttractorApiService::new(settings.clone());
    service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-combined-parent".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });

    let store = RunStore::for_settings(&settings);
    let mut child = attractor_core::RunRecord::new(
        "run-combined-child",
        project_path.to_string_lossy().to_string(),
    );
    child.parent_run_id = Some("run-combined-parent".to_string());
    let child_paths = store
        .create_run(CreateRunRequest {
            record: child,
            checkpoint: None,
            manifest: None,
            flow_definition_json: None,
            flow_files: None,
        })
        .expect("create child run");
    store
        .append_event(
            &child_paths,
            attractor_runtime::log_event("run-combined-child", "[child] working"),
        )
        .expect("child event");

    let parent_paths = store
        .run_root(&project_path.to_string_lossy(), "run-combined-parent")
        .expect("parent paths");
    for (paths, node) in [(&parent_paths, "parent-task"), (&child_paths, "child-task")] {
        let root = paths.logs_dir().join(node).join("executions/1-0");
        fs::create_dir_all(&root).expect("execution root");
        fs::write(root.join("status.json"), r#"{"outcome":"success"}"#).expect("status");
    }

    let parent_detail = service.get_pipeline("run-combined-parent");
    let child_detail = service.get_pipeline("run-combined-child");
    assert!(parent_detail.body["executions"]
        .as_array()
        .expect("parent executions")
        .iter()
        .any(|execution| execution["node_id"] == "parent-task"));
    assert!(child_detail.body["executions"]
        .as_array()
        .expect("child executions")
        .iter()
        .any(|execution| execution["node_id"] == "child-task"));

    let journal = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-combined-parent/journal?limit=500",
        "",
        settings.clone(),
    );
    assert_eq!(journal.status_code, 200);
    let entries = journal.body["entries"].as_array().expect("entries");

    // Only the parent's source-local orchestration journal is returned.
    let sequences = entries
        .iter()
        .map(|entry| entry["sequence"].as_u64().expect("sequence"))
        .collect::<Vec<_>>();
    assert_eq!(journal.body["newest_sequence"], json!(sequences[0]));
    assert_eq!(
        journal.body["oldest_sequence"],
        json!(*sequences.last().unwrap())
    );
    assert!(sequences.windows(2).all(|pair| pair[0] >= pair[1]));
    assert!(entries
        .iter()
        .all(|entry| entry["source_scope"] != json!("child")));
}

/// An untitled run is named by the first input it was given in the order its
/// flow declares them, not in the order of their keys.
#[test]
fn the_first_declared_launch_input_names_an_untitled_run() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let mut flow = simple_flow();
    flow["inputs"] = json!([
        {"key": "context.request.target", "label": "Target"},
        {"key": "context.request.details", "label": "Details", "multiline": true}
    ]);
    let service = AttractorApiService::new(settings.clone());
    let start = service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-named".to_string()),
        flow_name: Some(crate::install_flow(&settings, flow)),
        working_directory: temp.path().join("project").to_string_lossy().to_string(),
        model: Some("compat-model".to_string()),
        launch_context: Some(
            [
                (
                    "context.request.details".to_string(),
                    json!("Line one\nLine two"),
                ),
                ("context.request.target".to_string(), json!("api-server")),
            ]
            .into_iter()
            .collect(),
        ),
        ..PipelineStartRequest::default()
    });
    assert_eq!(start.body["status"], json!("started"));
    let listed = service.list_runs();
    let run = listed.body["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .find(|run| run["run_id"] == json!("run-named"))
        .expect("listed run");
    assert_eq!(run["first_launch_input"], json!("api-server"));
}

fn simple_flow() -> Value {
    json!({
        "schema_version": "2",
        "id": "api_inspect",
        "title": "API Inspect",
        "nodes": {
            "start": {
                "kind": "start",
                "config": {"kind": "start"},
                "routes": {
                    "next": {"to": "task", "description": "Enter the first workflow step."}
                }
            },
            "task": {
                "kind": "agent_task",
                "label": "Task",
                "config": {"kind": "agent_task", "prompt": "Write an inspection note"},
                "contracts": {"response": "decision_envelope"},
                "routes": {"done": {"to": "done", "description": "The step is complete."}}
            },
            "done": {
                "kind": "exit",
                "config": {
                    "kind": "exit",
                    "result": {"name": "completed", "outcome": "success"}
                }
            }
        }
    })
}

fn sse_data_entries(body: &str) -> Vec<Value> {
    body.split("\n\n")
        .filter_map(|frame| frame.strip_prefix("data: "))
        .map(|payload| serde_json::from_str::<Value>(payload).expect("sse data json"))
        .collect()
}

fn settings(root: &Path) -> SparkSettings {
    let settings = SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        agents: Default::default(),
        project_root: root.join("project"),
        data_dir: root.join("spark-home"),
        config_dir: root.join("spark-home/config"),
        runtime_dir: root.join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::new(),
    };
    fs::create_dir_all(&settings.config_dir).expect("config dir");
    fs::write(
        settings.config_dir.join("spark.toml"),
        "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
    )
    .expect("spark.toml");
    settings
}

#[test]
fn answer_pipeline_question_resolves_unique_descendant_and_notifies_owning_run() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project_path = temp.path().join("ProjectDescendant");
    let observed_runs = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let observed_sink = observed_runs.clone();
    let store = RunStore::for_settings(&settings);
    store
        .database()
        .expect("database")
        .set_commit_listener(std::sync::Arc::new(move |notice| {
            observed_sink
                .lock()
                .expect("observed lock")
                .extend(notice.runs.iter().map(|(run_id, _, _)| run_id.clone()));
        }));
    let service = AttractorApiService::new(settings.clone());
    service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-root".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: project_path.to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    store
        .update_run_record("run-root", |record| record.status = "waiting".to_string())
        .expect("root waiting");

    let make_child = |id: &str, parent: &str| {
        let mut record =
            attractor_core::RunRecord::new(id, project_path.to_string_lossy().to_string());
        record.status = "waiting".to_string();
        record.parent_run_id = Some(parent.to_string());
        record.root_run_id = Some("run-root".to_string());
        store
            .create_run(CreateRunRequest {
                record,
                checkpoint: None,
                manifest: None,
                flow_definition_json: None,
                flow_files: None,
            })
            .expect("create descendant run")
    };
    let _child_paths = make_child("run-child-a", "run-root");
    let grandchild_paths = make_child("run-grandchild", "run-child-a");
    let sibling_paths = make_child("run-child-b", "run-root");

    store
        .append_event(
            &grandchild_paths,
            human_gate_pending_event(
                "run-grandchild",
                "q-unique",
                "gate",
                "SubFlow",
                "Approve grandchild?",
                None,
                vec![json!({"label": "Approve", "value": "approve"})],
            ),
        )
        .expect("grandchild question");

    let listed = service.list_pipeline_questions("run-root");
    assert_eq!(listed.status_code, 200);
    assert_eq!(listed.body["questions"].as_array().unwrap().len(), 1);
    assert_eq!(listed.body["questions"][0]["run_id"], "run-grandchild");

    observed_runs.lock().expect("observed lock").clear();
    let answered = service.answer_pipeline_question(
        "run-root",
        "q-unique",
        attractor_api::HumanAnswerRequest {
            selected_value: "approve".to_string(),
            note: "From root".to_string(),
            form: None,
        },
    );
    assert_eq!(answered.status_code, 200, "{}", answered.body);
    assert_eq!(
        answered.body,
        json!({
            "status": "accepted",
            "pipeline_id": "run-grandchild",
            "question_id": "q-unique"
        })
    );
    assert_eq!(
        service.list_pipeline_questions("run-root").body,
        json!({"questions": []})
    );
    assert!(
        observed_runs
            .lock()
            .expect("observed lock")
            .iter()
            .any(|run_id| run_id == "run-grandchild"),
        "expected observer notification for owning descendant run"
    );
    let grandchild_bundle = store
        .read_run_bundle("run-grandchild")
        .expect("read grandchild")
        .expect("grandchild bundle");
    assert!(grandchild_bundle.raw_events.iter().any(|event| {
        event.event_type == "InterviewCompleted"
            && event.payload.get("question_id") == Some(&json!("q-unique"))
            && event.payload.get("answer") == Some(&json!("approve"))
            && event.payload.get("note") == Some(&json!("From root"))
    }));
    let root_bundle = store
        .read_run_bundle("run-root")
        .expect("read root")
        .expect("root bundle");
    assert!(!root_bundle
        .raw_events
        .iter()
        .any(|event| event.event_type == "InterviewCompleted"));

    // Ambiguous question_id pending on two descendants returns 409 and answers neither.
    for (run_id, paths) in [
        ("run-grandchild", &grandchild_paths),
        ("run-child-b", &sibling_paths),
    ] {
        store
            .append_event(
                paths,
                human_gate_pending_event(
                    run_id,
                    "q-dup",
                    "gate",
                    "SubFlow",
                    "Approve?",
                    None,
                    vec![json!({"label": "Approve", "value": "approve"})],
                ),
            )
            .expect("dup question");
    }
    let ambiguous = service.answer_pipeline_question(
        "run-root",
        "q-dup",
        attractor_api::HumanAnswerRequest {
            selected_value: "approve".to_string(),
            note: String::new(),
            form: None,
        },
    );
    assert_eq!(ambiguous.status_code, 409, "{}", ambiguous.body);
    let detail = ambiguous.body["detail"].as_str().unwrap_or_default();
    assert!(detail.contains("run-grandchild"), "{detail}");
    assert!(detail.contains("run-child-b"), "{detail}");
    assert_eq!(
        service.list_pipeline_questions("run-root").body["questions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn pipeline_detail_and_runs_list_expose_stored_agent_settings() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project = temp.path().join("Project Agent Settings");
    fs::create_dir_all(&project).expect("project");
    let store = RunStore::for_settings(&settings);

    let mut with_settings =
        attractor_core::RunRecord::new("run-agent-settings", project.to_string_lossy());
    with_settings.status = "running".to_string();
    with_settings.agent_settings = [
        (
            "implement".to_string(),
            attractor_core::AgentSettings {
                provider: "claude-code".to_string(),
                model: Some("claude-opus-5-5[1m]".to_string()),
                reasoning_effort: Some("high".to_string()),
                ..Default::default()
            },
        ),
        (
            "review".to_string(),
            attractor_core::AgentSettings {
                provider: "openai".to_string(),
                model: Some("gpt-5.4".to_string()),
                reasoning_effort: None,
                ..Default::default()
            },
        ),
        (
            "acp_step".to_string(),
            attractor_core::AgentSettings {
                provider: "acp:fake".to_string(),
                model: Some(spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL.to_string()),
                reasoning_effort: None,
                ..Default::default()
            },
        ),
    ]
    .into_iter()
    .collect();
    store
        .create_run(CreateRunRequest {
            record: with_settings,
            ..Default::default()
        })
        .expect("create run with agent_settings");

    let mut without_settings =
        attractor_core::RunRecord::new("run-no-agent-settings", project.to_string_lossy());
    without_settings.status = "completed".to_string();
    store
        .create_run(CreateRunRequest {
            record: without_settings,
            ..Default::default()
        })
        .expect("create run without agent_settings");

    let detail = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-agent-settings",
        "",
        settings.clone(),
    );
    assert_eq!(detail.status_code, 200);
    assert_eq!(
        detail.body["agent_settings"],
        json!({
            "implement": {
                "provider": "claude-code",
                "model": "claude-opus-5-5[1m]",
                "reasoning_effort": "high"
            },
            "review": {
                "provider": "openai",
                "model": "gpt-5.4"
            },
            "acp_step": {
                "provider": "acp:fake",
                "model": spark_common::agent_settings::ACP_HARNESS_DEFAULT_MODEL
            }
        })
    );
    assert!(detail.body["agent_settings"].get("start").is_none());

    let listed = handle_attractor_request("GET", "/attractor/runs", "", settings.clone());
    assert_eq!(listed.status_code, 200);
    let listed_run = listed.body["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .find(|run| run["run_id"] == json!("run-agent-settings"))
        .expect("listed run");
    assert_eq!(listed_run["agent_settings"], detail.body["agent_settings"]);

    let legacy = handle_attractor_request(
        "GET",
        "/attractor/pipelines/run-no-agent-settings",
        "",
        settings,
    );
    assert_eq!(legacy.status_code, 200);
    assert!(legacy.body.get("agent_settings").is_none());
}

#[test]
fn cursorless_pipeline_events_checks_run_meta_without_reading_full_journal() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let service = AttractorApiService::new(settings.clone());
    service.start_pipeline(PipelineStartRequest {
        wait: Some(true),
        run_id: Some("run-cursorless-events".to_string()),
        flow_name: Some(crate::install_flow(&settings, simple_flow())),
        working_directory: temp.path().join("Project").to_string_lossy().to_string(),
        ..PipelineStartRequest::default()
    });
    let paths = RunStore::for_settings(&settings)
        .find_run_root("run-cursorless-events")
        .expect("find run root")
        .expect("run root");
    assert!(!paths.root.join("events.jsonl").exists());

    let empty = service.get_pipeline_events("run-cursorless-events", None);
    assert_eq!(empty.status_code, 200);
    assert_eq!(empty.body, json!(""));

    let missing = service.get_pipeline_events("run-does-not-exist", None);
    assert_eq!(missing.status_code, 404);
    assert_eq!(missing.body, json!({"detail": "Unknown pipeline"}));
}

#[test]
fn inspection_endpoints_use_indexed_pagination_symlink_project_filter_and_parent_usage_rollups() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let service = AttractorApiService::new(settings.clone());
    let store = RunStore::for_settings(&settings);

    let real_project = temp.path().join("real-project");
    let work_dir = temp.path().join("worktree-dir");
    fs::create_dir_all(&real_project).expect("real project");
    fs::create_dir_all(&work_dir).expect("work dir");

    let mut parent =
        attractor_core::RunRecord::new("run-rollup-parent", real_project.to_string_lossy());
    parent.flow_name = "parent-flow".to_string();
    parent.working_directory = work_dir.to_string_lossy().into_owned();
    parent.model = "gpt-5".to_string();
    parent.status = "running".to_string();
    parent.launch_context = Some(std::collections::BTreeMap::from([(
        "context.user.goal".to_string(),
        json!("ship slice 3"),
    )]));
    let parent_paths = store
        .create_run(CreateRunRequest {
            record: parent,
            ..Default::default()
        })
        .expect("create parent");

    let mut child =
        attractor_core::RunRecord::new("run-rollup-child", real_project.to_string_lossy());
    child.flow_name = "child-flow".to_string();
    child.working_directory = work_dir.to_string_lossy().into_owned();
    child.model = "gpt-5.4".to_string();
    child.status = "running".to_string();
    child.parent_run_id = Some("run-rollup-parent".to_string());
    child.parent_node_id = Some("delegate".to_string());
    child.root_run_id = Some("run-rollup-parent".to_string());
    child.child_invocation_index = Some(1);
    let child_paths = store
        .create_run(CreateRunRequest {
            record: child,
            ..Default::default()
        })
        .expect("create child");

    let mut codergen = attractor_core::RawRuntimeEvent::new("CodergenAdapter", "run-rollup-child");
    codergen
        .payload
        .insert("node_id".to_string(), json!("work"));
    codergen.payload.insert(
        "adapter_event_type".to_string(),
        json!("codex_app_server_request_completed"),
    );
    codergen.payload.insert(
        "payload".to_string(),
        json!({"token_usage": {"input_tokens": 300, "output_tokens": 50}}),
    );
    store
        .append_event(&child_paths, codergen)
        .expect("append child usage");
    store
        .append_event(
            &parent_paths,
            attractor_runtime::log_event("run-rollup-parent", "log-1"),
        )
        .expect("log 1");
    store
        .append_event(
            &parent_paths,
            attractor_runtime::log_event("run-rollup-parent", "log-2"),
        )
        .expect("log 2");

    // Paginated journal and events return exact slices and 404 on unknown pipeline.
    let page1 = service.get_pipeline_journal("run-rollup-parent", Some(2), None);
    assert_eq!(page1.status_code, 200);
    assert_eq!(page1.body["entries"].as_array().unwrap().len(), 2);
    assert_eq!(page1.body["has_older"], json!(true));
    let oldest_seq = page1.body["oldest_sequence"].as_i64().unwrap();
    let page2 = service.get_pipeline_journal("run-rollup-parent", Some(2), Some(oldest_seq));
    assert_eq!(page2.status_code, 200);
    assert!(page2.body["entries"]
        .as_array()
        .unwrap()
        .iter()
        .all(|e| e["sequence"].as_i64().unwrap() < oldest_seq));
    let unknown_journal = service.get_pipeline_journal("unknown-pipeline", Some(10), None);
    assert_eq!(unknown_journal.status_code, 404);
    assert_eq!(unknown_journal.body, json!({"detail": "Unknown pipeline"}));

    let events = service.get_pipeline_events("run-rollup-parent", Some(oldest_seq - 1));
    assert_eq!(events.status_code, 200);
    let event_lines: Vec<&str> = events
        .body
        .as_str()
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("data: "))
        .collect();
    assert_eq!(event_lines.len(), 2);
    let unknown_events = service.get_pipeline_events("unknown-pipeline", Some(0));
    assert_eq!(unknown_events.status_code, 404);
    assert_eq!(unknown_events.body, json!({"detail": "Unknown pipeline"}));

    // list_runs_for_project matches both normalized project_path (including symlink)
    // and working_directory, and omits launch_context.
    #[cfg(unix)]
    {
        let symlink_project = temp.path().join("project-link");
        std::os::unix::fs::symlink(&real_project, &symlink_project).expect("symlink");
        let via_symlink = service.list_runs_for_project(Some(&symlink_project.to_string_lossy()));
        assert_eq!(via_symlink.status_code, 200);
        let listed = via_symlink.body["runs"].as_array().unwrap();
        assert_eq!(listed.len(), 2);
        assert!(listed.iter().all(|run| run.get("launch_context").is_none()));
    }
    let via_workdir = service.list_runs_for_project(Some(&work_dir.to_string_lossy()));
    assert_eq!(via_workdir.status_code, 200);
    assert_eq!(via_workdir.body["runs"].as_array().unwrap().len(), 2);

    // Complete child and parent, verify COUNT(*) child counts + rehydrated launch_context +
    // rolled-up usage even after deleting all run_events rows.
    store
        .update_run_record("run-rollup-child", |r| r.status = "completed".to_string())
        .expect("complete child");
    store
        .update_run_record("run-rollup-parent", |r| r.status = "completed".to_string())
        .expect("complete parent");

    let detail_before_wipe = service.get_pipeline("run-rollup-parent");
    assert_eq!(detail_before_wipe.status_code, 200);
    assert_eq!(
        detail_before_wipe.body["launch_context"]["context.user.goal"],
        json!("ship slice 3")
    );
    assert_eq!(detail_before_wipe.body["token_usage"], json!(350));
    assert_eq!(
        detail_before_wipe.body["child_runs"][0]["event_count"],
        json!(4)
    );
    assert_eq!(
        detail_before_wipe.body["child_runs"][0]["journal_count"],
        json!(4)
    );

    // Confirm stopped-tree reads serve persisted subtree_usage_json without scanning run_events.
    let sentinel_usage = json!({
        "token_usage": 8888,
        "token_usage_breakdown": {"input_tokens": 8000, "cached_input_tokens": 0, "output_tokens": 888, "total_tokens": 8888, "by_model": {}},
        "estimated_model_cost": null
    });
    store
        .database()
        .expect("db")
        .write_run::<_, spark_storage::StorageError>(|tx| {
            tx.set_subtree_usage("run-rollup-parent", Some(&sentinel_usage))?;
            Ok(())
        })
        .expect("set sentinel");

    let detail_after_sentinel = service.get_pipeline("run-rollup-parent");
    assert_eq!(detail_after_sentinel.status_code, 200);
    assert_eq!(detail_after_sentinel.body["token_usage"], json!(8888));
    assert_eq!(
        detail_after_sentinel.body["launch_context"]["context.user.goal"],
        json!("ship slice 3")
    );

    let list_after_sentinel = service.list_runs();
    let parent_row = list_after_sentinel.body["runs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["run_id"] == "run-rollup-parent")
        .expect("parent in list");
    assert_eq!(parent_row["token_usage"], json!(8888));
    assert!(parent_row.get("launch_context").is_none());
}

#[test]
fn pending_questions_excludes_interview_completed_and_answered_human_gate_rows() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let service = AttractorApiService::new(settings.clone());
    let store = RunStore::for_settings(&settings);
    let project = temp.path().join("project");
    fs::create_dir_all(&project).expect("project dir");

    let mut parent = attractor_core::RunRecord::new("run-q-root", project.to_string_lossy());
    parent.status = "waiting".to_string();
    let parent_paths = store
        .create_run(CreateRunRequest {
            record: parent,
            ..Default::default()
        })
        .expect("create root");

    let mut child = attractor_core::RunRecord::new("run-q-child", project.to_string_lossy());
    child.status = "waiting".to_string();
    child.parent_run_id = Some("run-q-root".to_string());
    child.parent_node_id = Some("sub".to_string());
    child.root_run_id = Some("run-q-root".to_string());
    child.child_invocation_index = Some(1);
    let child_paths = store
        .create_run(CreateRunRequest {
            record: child,
            ..Default::default()
        })
        .expect("create child");

    // 1. Pending root question (unanswered).
    store
        .append_event(
            &parent_paths,
            human_gate_pending_event(
                "run-q-root",
                "q-pending",
                "gate",
                "Flow",
                "Still waiting?",
                None,
                vec![json!({"label": "Yes", "value": "yes"})],
            ),
        )
        .expect("q-pending");
    // 2. Root question answered via InterviewCompleted.
    store
        .append_event(
            &parent_paths,
            human_gate_pending_event(
                "run-q-root",
                "q-by-interview",
                "gate",
                "Flow",
                "Answered by interview?",
                None,
                vec![],
            ),
        )
        .expect("q-by-interview");
    store
        .append_event(
            &parent_paths,
            attractor_runtime::human_gate_answered_event(
                "run-q-root",
                "q-by-interview",
                Some("gate".to_string()),
                Some("Flow".to_string()),
                None,
                "approved".to_string(),
                None,
            ),
        )
        .expect("interview answer");
    // 3. Root human_gate row carrying a non-null answer inline.
    let mut inline_answered = human_gate_pending_event(
        "run-q-root",
        "q-inline-answer",
        "gate",
        "Flow",
        "Already answered inline?",
        None,
        vec![],
    );
    inline_answered
        .payload
        .insert("answer".to_string(), json!("yes"));
    store
        .append_event(&parent_paths, inline_answered)
        .expect("inline answered");
    // 4. Pending human_gate followed by a second human_gate row carrying a non-null answer.
    store
        .append_event(
            &parent_paths,
            human_gate_pending_event(
                "run-q-root",
                "q-followup-gate-answer",
                "gate",
                "Flow",
                "Answered by followup human_gate?",
                None,
                vec![],
            ),
        )
        .expect("followup pending");
    let mut followup_answer = human_gate_pending_event(
        "run-q-root",
        "q-followup-gate-answer",
        "gate",
        "Flow",
        "Answered by followup human_gate?",
        None,
        vec![],
    );
    followup_answer
        .payload
        .insert("answer".to_string(), json!("no"));
    store
        .append_event(&parent_paths, followup_answer)
        .expect("followup answer");
    // 5. Child pending question + child inline-answered question.
    store
        .append_event(
            &child_paths,
            human_gate_pending_event(
                "run-q-child",
                "q-child-pending",
                "child_gate",
                "ChildFlow",
                "Child waiting?",
                None,
                vec![],
            ),
        )
        .expect("child pending");
    let mut child_answered = human_gate_pending_event(
        "run-q-child",
        "q-child-inline",
        "child_gate",
        "ChildFlow",
        "Child answered?",
        None,
        vec![],
    );
    child_answered
        .payload
        .insert("answer".to_string(), json!("done"));
    store
        .append_event(&child_paths, child_answered)
        .expect("child answered");

    let listed = service.list_pipeline_questions("run-q-root");
    assert_eq!(listed.status_code, 200);
    let ids: Vec<&str> = listed.body["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["question_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["q-pending", "q-child-pending"]);
}
