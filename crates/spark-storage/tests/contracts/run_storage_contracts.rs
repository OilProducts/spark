use std::collections::BTreeSet;
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use spark_storage::conversation::{
    CommitNotice, StateDatabase, STATE_DATABASE_FILE_NAME, STATE_DATABASE_SCHEMA_VERSION,
};
use spark_storage::{ConversationStore, StorageError, StoredRunRow};

fn run_row(run_id: &str, project_path: &str, status: &str, sort_key: &str) -> StoredRunRow {
    StoredRunRow {
        run_id: run_id.to_string(),
        project_id: "proj-1".to_string(),
        project_path: project_path.to_string(),
        working_directory: project_path.to_string(),
        owner_conversation_id: None,
        title: None,
        status: status.to_string(),
        parent_run_id: None,
        parent_node_id: None,
        root_run_id: run_id.to_string(),
        child_invocation_index: None,
        sort_key: sort_key.to_string(),
        revision: 0,
        record_json: json!({
            "run_id": run_id,
            "status": status,
            "project_path": project_path,
            "working_directory": project_path,
            "started_at": sort_key,
        }),
        subtree_usage_json: None,
    }
}

#[test]
fn schema_v12_drops_workflow_projection_sets_busy_timeout_and_fails_closed_on_v11() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("spark-home");
    let db = StateDatabase::open_shared(&home).expect("open_shared");
    assert_eq!(STATE_DATABASE_SCHEMA_VERSION, 16);
    assert_eq!(db.pragma("busy_timeout").unwrap(), "5000");

    let raw = rusqlite::Connection::open(home.join(STATE_DATABASE_FILE_NAME)).unwrap();
    let tables: BTreeSet<String> = raw
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for expected in [
        "runs",
        "run_launch_contexts",
        "run_checkpoints",
        "run_events",
        "workflow_milestones",
        "remote_owners",
    ] {
        assert!(tables.contains(expected), "missing table {expected}");
    }
    assert!(
        !tables.contains("workflow_projection"),
        "workflow_projection must be absent in schema v12"
    );

    let indexes: BTreeSet<String> = raw
        .prepare("SELECT name FROM sqlite_master WHERE type = 'index'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    for expected in [
        "runs_project_listing",
        "runs_workdir_listing",
        "runs_all_listing",
        "runs_revision",
        "runs_child_invocation",
        "runs_root",
        "runs_active",
        "runs_owner",
        "run_events_type",
    ] {
        assert!(indexes.contains(expected), "missing index {expected}");
    }

    drop(db);
    raw.execute("UPDATE store_meta SET schema_version = 11", [])
        .unwrap();
    drop(raw);

    let error = StateDatabase::open_shared(&home)
        .err()
        .expect("v11 must fail closed");
    assert!(
        matches!(
            error,
            StorageError::UnsupportedConversationDatabase {
                found: 11,
                expected: STATE_DATABASE_SCHEMA_VERSION,
                ..
            }
        ),
        "{error}"
    );
    let message = error.to_string();
    assert!(
        message.contains("workflow runs, checkpoints, run events")
            && message.contains(
                "on-disk run artifacts (logs/, artifacts/, result/, manifest.json) are kept"
            ),
        "{message}"
    );
}

#[test]
fn run_read_query_plans_use_expected_indexes_without_unintended_table_scans() {
    let temp = tempfile::tempdir().expect("tempdir");
    let db = StateDatabase::open_shared(temp.path().join("spark-home")).expect("open");
    let plans = db.run_read_query_plans().expect("query plans");

    let by_name: std::collections::HashMap<&str, &Vec<String>> = plans
        .iter()
        .map(|(name, details)| (*name, details))
        .collect();

    let assert_plan = |name: &str,
                       required_fragments: &[&str],
                       allow_temp_btree: bool,
                       allow_index_scan: bool| {
        let details = by_name
            .get(name)
            .unwrap_or_else(|| panic!("missing named query plan: {name}"));
        for detail in *details {
            assert!(
                !detail.starts_with("SCAN runs\0")
                    && detail != "SCAN runs"
                    && detail != "SCAN run_events",
                "{name} must not perform full table scan: {details:?}"
            );
            if !allow_index_scan {
                assert!(
                    !detail.starts_with("SCAN "),
                    "{name} must use SEARCH, not SCAN: {details:?}"
                );
            }
            if !allow_temp_btree {
                assert!(
                    !detail.contains("TEMP B-TREE"),
                    "{name} must not build a TEMP B-TREE: {details:?}"
                );
            }
        }
        for fragment in required_fragments {
            assert!(
                details.iter().any(|detail| detail.contains(fragment)),
                "{name} plan should contain {fragment:?}: {details:?}"
            );
        }
    };

    assert_plan(
        "runs_all_listing",
        &["USING INDEX runs_all_listing"],
        false,
        true,
    );
    assert_plan(
        "runs_project_listing",
        &[
            "MULTI-INDEX OR",
            "USING INDEX runs_project_listing (project_path=?)",
            "USING INDEX runs_workdir_listing (working_directory=?)",
        ],
        true,
        false,
    );
    assert_plan(
        "runs_changes_all",
        &["USING INDEX runs_revision (revision>? AND revision<?)"],
        false,
        false,
    );
    assert_plan(
        "runs_changes_for_project",
        &["USING INDEX runs_revision (revision>? AND revision<?)"],
        false,
        false,
    );
    assert_plan(
        "run_events_before",
        &["USING PRIMARY KEY (run_id=? AND seq<?)"],
        false,
        false,
    );
    assert_plan(
        "run_events_after",
        &["USING PRIMARY KEY (run_id=? AND seq>?)"],
        false,
        false,
    );
    assert_plan(
        "direct_children",
        &["USING INDEX runs_child_invocation (parent_run_id=?)"],
        false,
        false,
    );
    assert_plan(
        "next_child_invocation_index",
        &["USING COVERING INDEX runs_child_invocation (parent_run_id=? AND parent_node_id=?)"],
        false,
        false,
    );
    assert_plan(
        "runs_by_root",
        &["USING INDEX runs_root (root_run_id=?)"],
        false,
        false,
    );
    {
        let details = by_name
            .get("subtree_runs")
            .expect("missing named query plan: subtree_runs");
        for detail in *details {
            // Recursive CTE worktable scans (`SCAN s` / `SCAN subtree`) are expected;
            // `runs` (aliased `r` or `c` or unaliased) must never be scanned.
            assert!(
                !detail.starts_with("SCAN runs")
                    && detail != "SCAN r"
                    && !detail.starts_with("SCAN r ")
                    && detail != "SCAN c"
                    && !detail.starts_with("SCAN c "),
                "subtree_runs must never scan runs: {details:?}"
            );
            assert!(
                !detail.contains("TEMP B-TREE"),
                "subtree_runs must not build a TEMP B-TREE: {details:?}"
            );
        }
        for fragment in [
            "SEARCH r USING INDEX sqlite_autoindex_runs_1 (run_id=?)",
            "SEARCH runs USING COVERING INDEX sqlite_autoindex_runs_1 (run_id=?)",
            "SEARCH c USING INDEX runs_child_invocation (parent_run_id=?)",
        ] {
            assert!(
                details.iter().any(|detail| detail.contains(fragment)),
                "subtree_runs plan should contain {fragment:?}: {details:?}"
            );
        }
    }
    assert_plan(
        "active_roots",
        &["USING INDEX runs_active (status=?)"],
        true,
        false,
    );
    assert_plan(
        "active_waiting",
        &["USING INDEX runs_active (status=?)"],
        false,
        false,
    );
    assert_plan("owned_root_runs", &["USING INDEX runs_owner"], false, true);
    assert_plan(
        "runs_by_owner",
        &["USING INDEX runs_owner (owner_conversation_id=?)"],
        false,
        false,
    );
    assert_plan(
        "pending_human_gates",
        &[
            "SEARCH e USING INDEX run_events_type (run_id=? AND event_type=?)",
            "SEARCH a USING INDEX run_events_type (run_id=? AND event_type=?)",
        ],
        false,
        false,
    );
    assert_plan(
        "codergen_adapter_events",
        &["USING INDEX run_events_type (run_id=? AND event_type=?)"],
        false,
        false,
    );
    assert_plan(
        "stage_events",
        &["USING INDEX run_events_type (run_id=? AND event_type=?)"],
        true,
        false,
    );
    assert_plan(
        "interview_completed_events_after",
        &["USING INDEX run_events_type (run_id=? AND event_type=? AND seq>?)"],
        false,
        false,
    );
    assert_plan(
        "human_gate_and_interview_events",
        &["USING INDEX run_events_type (run_id=? AND event_type=?)"],
        true,
        false,
    );
}

#[test]
fn concurrent_append_event_yields_dense_gap_free_sequences() {
    let temp = tempfile::tempdir().expect("tempdir");
    let db = StateDatabase::open_shared(temp.path().join("spark-home")).expect("open");
    db.write_run::<_, StorageError>(|tx| {
        tx.insert_run(&run_row(
            "run-seq",
            "/repo",
            "running",
            "2026-01-01T00:00:00Z",
        ))
    })
    .expect("seed run");

    let threads = 8;
    let per_thread = 25;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::new();
    for worker in 0..threads {
        let db = db.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            let mut allocated = Vec::with_capacity(per_thread);
            for index in 0..per_thread {
                let (_, event) = db
                    .write_run::<_, StorageError>(|tx| {
                        tx.append_event(
                            "run-seq",
                            "Log",
                            "2026-01-01T00:00:01Z",
                            &json!({"worker": worker, "index": index}),
                        )
                    })
                    .expect("append");
                allocated.push(event.seq);
            }
            allocated
        }));
    }

    let mut all_seqs = Vec::new();
    for handle in handles {
        all_seqs.extend(handle.join().expect("join"));
    }
    all_seqs.sort();
    let expected: Vec<i64> = (1..=(threads * per_thread) as i64).collect();
    assert_eq!(all_seqs, expected);

    let stored = db
        .read(|read| read.all_run_events("run-seq"))
        .expect("read");
    assert_eq!(stored.len(), threads * per_thread);
    assert_eq!(stored.iter().map(|e| e.seq).collect::<Vec<_>>(), expected);
    assert_eq!(
        db.read(|read| read.count_run_events("run-seq")).unwrap(),
        (threads * per_thread) as i64
    );
}

#[test]
fn write_run_record_preserves_title_and_strips_launch_context_while_point_reads_rehydrate() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("spark-home");
    let db = StateDatabase::open_shared(&home).expect("open");

    let mut created = run_row("run-1", "/repo", "running", "2026-01-01T00:00:00Z");
    created.title = Some("Generated title".to_string());
    created.owner_conversation_id = Some("conv-owner".to_string());
    created.record_json["title"] = json!("Generated title");
    created.record_json["launch_context"] = json!({
        "context.spark_owner": {"conversation_id": "conv-owner"},
        "context.input": "build slice 1",
    });

    db.write_run::<_, StorageError>(|tx| tx.insert_run(&created))
        .expect("insert_run");

    // Verify raw SQLite storage stripped both title and launch_context from record_json.
    let raw = rusqlite::Connection::open(home.join(STATE_DATABASE_FILE_NAME)).unwrap();
    let stored_record_text: String = raw
        .query_row(
            "SELECT record_json FROM runs WHERE run_id = 'run-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let stored_record: Value = serde_json::from_str(&stored_record_text).unwrap();
    assert!(stored_record.get("title").is_none());
    assert!(stored_record.get("launch_context").is_none());

    // Rewrite with stale in-memory record (title: None, owner: None, modified launch_context).
    let mut stale = run_row("run-1", "/repo", "completed", "2026-01-01T00:00:00Z");
    stale.title = None;
    stale.owner_conversation_id = None;
    stale.record_json["launch_context"] = json!({"tampered": true});
    stale.record_json["ended_at"] = json!("2026-01-01T00:05:00Z");

    db.write_run::<_, StorageError>(|tx| tx.write_run_record(&stale))
        .expect("write_run_record");

    // Raw record_json still contains neither title nor launch_context.
    let rewritten_record_text: String = raw
        .query_row(
            "SELECT record_json FROM runs WHERE run_id = 'run-1'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let rewritten_record: Value = serde_json::from_str(&rewritten_record_text).unwrap();
    assert!(rewritten_record.get("title").is_none());
    assert!(rewritten_record.get("launch_context").is_none());

    // Point read rehydrates original launch_context and preserved title & owner.
    let point = db
        .read(|read| read.get_run("run-1"))
        .expect("get_run")
        .expect("present");
    assert_eq!(point.title.as_deref(), Some("Generated title"));
    assert_eq!(point.owner_conversation_id.as_deref(), Some("conv-owner"));
    assert_eq!(point.record_json["title"], json!("Generated title"));
    assert_eq!(
        point.record_json["launch_context"]["context.input"],
        json!("build slice 1")
    );
    assert!(point.record_json["launch_context"]
        .get("tampered")
        .is_none());

    // Listing queries preserve title and omit launch_context.
    let listed = db.read(|read| read.list_runs()).expect("list_runs");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].title.as_deref(), Some("Generated title"));
    assert_eq!(listed[0].record_json["title"], json!("Generated title"));
    assert!(listed[0].record_json.get("launch_context").is_none());

    let by_project = db
        .read(|read| read.list_runs_for_project("/repo"))
        .expect("list_runs_for_project");
    assert_eq!(by_project.len(), 1);
    assert!(by_project[0].record_json.get("launch_context").is_none());

    // Updating with an explicit Some(title) replaces title.
    let mut retitled = stale;
    retitled.title = Some("Updated title".to_string());
    db.write_run::<_, StorageError>(|tx| tx.write_run_record(&retitled))
        .expect("retitle");
    let after_retitle = db.read(|read| read.get_run("run-1")).unwrap().unwrap();
    assert_eq!(after_retitle.title.as_deref(), Some("Updated title"));
    assert_eq!(after_retitle.record_json["title"], json!("Updated title"));
}

#[test]
fn child_invocation_index_uniqueness_rejects_non_null_duplicates_and_allows_nulls() {
    let temp = tempfile::tempdir().expect("tempdir");
    let db = StateDatabase::open_shared(temp.path().join("spark-home")).expect("open");

    let parent = run_row("parent-1", "/repo", "running", "2026-01-01T00:00:00Z");
    let make_child = |run_id: &str, index: Option<i64>| {
        let mut child = run_row(run_id, "/repo", "running", "2026-01-01T00:00:01Z");
        child.parent_run_id = Some("parent-1".to_string());
        child.parent_node_id = Some("subflow_node".to_string());
        child.root_run_id = "parent-1".to_string();
        child.child_invocation_index = index;
        child
    };

    db.write_run::<_, StorageError>(|tx| {
        tx.insert_run(&parent)?;
        assert_eq!(
            tx.next_child_invocation_index("parent-1", "subflow_node")?,
            1
        );
        tx.insert_run(&make_child("child-1", Some(1)))?;
        assert_eq!(
            tx.next_child_invocation_index("parent-1", "subflow_node")?,
            2
        );
        // NULL child_invocation_index values are distinct in SQLite UNIQUE indexes.
        tx.insert_run(&make_child("child-null-a", None))?;
        tx.insert_run(&make_child("child-null-b", None))?;
        Ok(())
    })
    .expect("seed");

    let duplicate =
        db.write_run::<_, StorageError>(|tx| tx.insert_run(&make_child("child-dup", Some(1))));
    assert!(
        matches!(duplicate, Err(StorageError::ConversationDatabase(_))),
        "duplicate non-NULL (parent_run_id, parent_node_id, child_invocation_index) must fail: {duplicate:?}"
    );

    assert_eq!(
        db.read(|r| r.next_child_invocation_index("parent-1", "subflow_node"))
            .unwrap(),
        2
    );
    assert_eq!(
        db.read(|r| r.list_direct_children("parent-1"))
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn open_shared_is_atomic_resolves_symlinks_avoids_prepare_on_hit_and_releases_on_drop() {
    let temp = tempfile::tempdir().expect("tempdir");
    let fresh_home = temp.path().join("nested/fresh-home");
    assert!(!fresh_home.exists());

    // Concurrent first-time open_shared on a fresh non-existent directory yields one shared handle.
    let threads = 6;
    let barrier = Arc::new(Barrier::new(threads));
    let mut handles = Vec::new();
    for _ in 0..threads {
        let home = fresh_home.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            StateDatabase::open_shared(&home).expect("open_shared")
        }));
    }
    let opened: Vec<Arc<StateDatabase>> = handles
        .into_iter()
        .map(|handle| handle.join().expect("join"))
        .collect();
    for other in &opened[1..] {
        assert!(Arc::ptr_eq(&opened[0], other));
    }

    // Unix-specific checks: symlinked home + symlinked DB file + zero prepare_private_files on cache hit.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let link_home = temp.path().join("link-home");
        symlink(&fresh_home, &link_home).expect("symlink home");
        let via_link_home = StateDatabase::open_shared(&link_home).expect("open via link_home");
        assert!(Arc::ptr_eq(&opened[0], &via_link_home));

        let db_link_home = temp.path().join("db-link-home");
        std::fs::create_dir_all(&db_link_home).expect("mkdir");
        symlink(
            fresh_home.join(STATE_DATABASE_FILE_NAME),
            db_link_home.join(STATE_DATABASE_FILE_NAME),
        )
        .expect("symlink db");
        let via_db_link = StateDatabase::open_shared(&db_link_home).expect("open via db link");
        assert!(Arc::ptr_eq(&opened[0], &via_db_link));

        // Cache hit must not invoke prepare_private_files (leaves relaxed 0o644 untouched).
        let db_file = fresh_home.join(STATE_DATABASE_FILE_NAME);
        std::fs::set_permissions(&db_file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let hit = StateDatabase::open_shared(&fresh_home).expect("cache hit");
        assert!(Arc::ptr_eq(&opened[0], &hit));
        assert_eq!(
            std::fs::metadata(&db_file).unwrap().permissions().mode() & 0o777,
            0o644,
            "cache hit must not call prepare_private_files"
        );
        drop(via_link_home);
        drop(via_db_link);
        drop(hit);
    }

    // Drop every handle; registry Weak expires and a fresh open re-runs prepare_private_files.
    let weak = Arc::downgrade(&opened[0]);
    drop(opened);
    assert!(weak.upgrade().is_none(), "registry must hold only Weak");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let reopened = StateDatabase::open_shared(&fresh_home).expect("reopen");
        let db_file = fresh_home.join(STATE_DATABASE_FILE_NAME);
        assert_eq!(
            std::fs::metadata(&db_file).unwrap().permissions().mode() & 0o777,
            0o600,
            "fresh open after drop must re-run prepare_private_files"
        );
        drop(reopened);
    }

    // ConversationStore shares StateDatabase and releases server.lock cleanly on Drop.
    let store_home = temp.path().join("store-home");
    let store = ConversationStore::open(&store_home).expect("store open");
    let shared = StateDatabase::open_shared(&store_home).expect("shared open");
    assert_eq!(store.database().generation(), shared.generation());

    // Commit listener installed on ConversationStore receives writes made through shared StateDatabase.
    let notices = Arc::new(Mutex::new(Vec::<CommitNotice>::new()));
    let sink = notices.clone();
    store.set_commit_listener(Arc::new(move |notice: &CommitNotice| {
        sink.lock().unwrap().push(notice.clone());
    }));
    shared
        .write_run::<_, StorageError>(|tx| {
            tx.insert_run(&run_row(
                "r-shared",
                "/repo",
                "running",
                "2026-01-01T00:00:00Z",
            ))?;
            tx.record_inbox_run("r-shared");
            Ok(())
        })
        .expect("write via shared db");
    let received = notices.lock().unwrap();
    assert_eq!(received.len(), 1);
    assert!(received[0].runs_overview_changed);
    assert_eq!(
        received[0].runs,
        vec![(
            "r-shared".to_string(),
            "/repo".to_string(),
            "/repo".to_string()
        )]
    );
    assert_eq!(received[0].inbox_run_ids, vec!["r-shared".to_string()]);
    drop(received);
    drop(shared);
    drop(store);

    // Reopening ConversationStore immediately succeeds (no leaked server.lock).
    let reopened_store = ConversationStore::open(&store_home).expect("reopen after drop");
    assert!(reopened_store
        .database()
        .read(|r| r.run_exists("r-shared"))
        .unwrap());
}

#[test]
fn run_queries_gates_trees_wakeup_and_milestones_work_end_to_end() {
    let temp = tempfile::tempdir().expect("tempdir");
    let db = StateDatabase::open_shared(temp.path().join("spark-home")).expect("open");

    // Seed root (project_path != working_directory), child, grandchild, paused run, and waiting run.
    let mut root = run_row("root-1", "/proj/a", "running", "2026-01-01T00:00:02Z");
    root.working_directory = "/work/a".to_string();
    root.owner_conversation_id = Some("conv-1".to_string());

    let mut child = run_row("child-1", "/proj/a", "running", "2026-01-01T00:00:03Z");
    child.working_directory = "/work/sub".to_string();
    child.parent_run_id = Some("root-1".to_string());
    child.parent_node_id = Some("n1".to_string());
    child.root_run_id = "root-1".to_string();
    child.child_invocation_index = Some(1);

    let mut grandchild = run_row("grand-1", "/proj/a", "waiting", "2026-01-01T00:00:04Z");
    grandchild.parent_run_id = Some("child-1".to_string());
    grandchild.parent_node_id = Some("n2".to_string());
    grandchild.root_run_id = "root-1".to_string();
    grandchild.child_invocation_index = Some(1);

    let paused = run_row("paused-1", "/proj/b", "paused", "2026-01-01T00:00:01Z");

    let (rev1, ()) = db
        .write_run::<_, StorageError>(|tx| {
            tx.insert_run(&root)?;
            tx.insert_run(&child)?;
            tx.insert_run(&grandchild)?;
            tx.insert_run(&paused)?;
            tx.put_checkpoint("root-1", &json!({"current_node": "n1"}))?;
            Ok(())
        })
        .expect("seed runs");
    let rev1 = rev1.expect("committed revision");

    // No-op write_run consumes no revision.
    let (noop_rev, ()) = db.write_run::<_, StorageError>(|_tx| Ok(())).expect("noop");
    assert_eq!(noop_rev, None);

    // Listing order and project_path / working_directory matching.
    let all_ids: Vec<String> = db
        .read(|r| r.list_runs())
        .unwrap()
        .into_iter()
        .map(|r| r.run_id)
        .collect();
    assert_eq!(all_ids, ["grand-1", "child-1", "root-1", "paused-1"]);
    assert_eq!(
        db.read(|r| r.list_runs_for_project("/work/a"))
            .unwrap()
            .into_iter()
            .map(|r| r.run_id)
            .collect::<Vec<_>>(),
        ["root-1"]
    );
    assert_eq!(
        db.read(|r| r.list_runs_for_project("/proj/a"))
            .unwrap()
            .len(),
        3
    );

    // Active roots and waiting runs exclude 'paused'.
    assert_eq!(db.read(|r| r.active_root_run_ids()).unwrap(), ["root-1"]);
    assert_eq!(
        db.read(|r| r.list_waiting_runs())
            .unwrap()
            .into_iter()
            .map(|r| r.run_id)
            .collect::<Vec<_>>(),
        ["grand-1"]
    );

    // Owner lookup resolves through tree root for descendants.
    let owner = db.read(|r| r.run_owner("grand-1")).unwrap().unwrap();
    assert_eq!(owner.owner_conversation_id.as_deref(), Some("conv-1"));
    assert_eq!(owner.root_run_id, "root-1");
    assert_eq!(
        db.read(|r| r.list_owned_root_runs())
            .unwrap()
            .into_iter()
            .map(|r| r.run_id)
            .collect::<Vec<_>>(),
        ["root-1"]
    );

    // Subtree queries for both root and non-root nodes.
    assert_eq!(
        db.read(|r| r.list_subtree_runs("root-1"))
            .unwrap()
            .into_iter()
            .map(|r| r.run_id)
            .collect::<Vec<_>>(),
        ["child-1", "grand-1", "root-1"]
    );
    assert_eq!(
        db.read(|r| r.list_subtree_runs("child-1"))
            .unwrap()
            .into_iter()
            .map(|r| r.run_id)
            .collect::<Vec<_>>(),
        ["child-1", "grand-1"]
    );

    // Checkpoint read + update.
    assert_eq!(
        db.read(|r| r.run_checkpoint("root-1")).unwrap(),
        Some(json!({"current_node": "n1"}))
    );

    // Ancestor revision bump touches grand-1, child-1, root-1 without mutating record_json.
    let (rev2, (ancestors, touched)) = db
        .write_run::<_, StorageError>(|tx| {
            let ancestors = tx.ancestor_run_ids("grand-1")?;
            let touched = tx.bump_run_and_ancestors_revision("grand-1")?;
            tx.set_subtree_usage("root-1", Some(&json!({"token_usage": 42})))?;
            Ok((ancestors, touched))
        })
        .expect("bump ancestors");
    let rev2 = rev2.expect("rev2");
    assert!(rev2 > rev1);
    assert_eq!(ancestors, ["child-1", "root-1"]);
    assert_eq!(touched.len(), 3);
    let changed_work_a = db
        .read(|r| r.runs_changed_since(rev1, Some("/work/a")))
        .unwrap();
    assert_eq!(changed_work_a.len(), 1);
    assert_eq!(changed_work_a[0].run_id, "root-1");
    assert_eq!(
        changed_work_a[0].subtree_usage_json,
        Some(json!({"token_usage": 42}))
    );

    // Pending human gates, InterviewCompleted, CodergenAdapter, stage events, and pagination.
    db.write_run::<_, StorageError>(|tx| {
        tx.append_event("root-1", "StageStarted", "t1", &json!({"node_id": "a"}))?;
        tx.append_event("root-1", "CodergenAdapter", "t2", &json!({"tokens": 10}))?;
        tx.append_event("root-1", "StageCompleted", "t3", &json!({"node_id": "a"}))?;
        tx.append_event("root-1", "StageStarted", "t4", &json!({"node_id": "b"}))?;
        // q1: answered via InterviewCompleted
        tx.append_event("root-1", "human_gate", "t5", &json!({"question_id": "q1"}))?;
        tx.append_event(
            "root-1",
            "InterviewCompleted",
            "t6",
            &json!({"question_id": "q1", "answer": "yes"}),
        )?;
        // q2: answered via a later human_gate row with non-null answer
        tx.append_event("root-1", "human_gate", "t7", &json!({"question_id": "q2"}))?;
        tx.append_event(
            "root-1",
            "human_gate",
            "t8",
            &json!({"question_id": "q2", "answer": "approved"}),
        )?;
        // q3: still pending
        tx.append_event("root-1", "human_gate", "t9", &json!({"question_id": "q3"}))?;
        Ok(())
    })
    .expect("append events");

    let pending = db.read(|r| r.pending_human_gates("root-1")).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].payload["question_id"], json!("q3"));
    assert_eq!(
        db.read(|r| r.interview_completed_events_after("root-1", 0))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        db.read(|r| r.codergen_adapter_events("root-1"))
            .unwrap()
            .len(),
        1
    );
    let stages = db.read(|r| r.stage_events("root-1")).unwrap();
    assert_eq!(
        stages
            .iter()
            .map(|e| (e.seq, e.event_type.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (1, "StageStarted"),
            (3, "StageCompleted"),
            (4, "StageStarted"),
        ]
    );
    let page = db.read(|r| r.events_before("root-1", Some(5), 2)).unwrap();
    assert_eq!(page.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![4, 3]);
    assert_eq!(
        db.read(|r| r.latest_event("root-1")).unwrap().unwrap().seq,
        9
    );

    // Workflow milestones insert idempotently and support tail + after cursors.
    let (_, (m1, m1_dup, m2)) = db
        .write_run::<_, StorageError>(|tx| {
            let m1 = tx.insert_workflow_milestone(
                "root-1:run_started",
                json!({"id": "root-1:run_started", "kind": "run_started"}),
            )?;
            let m1_dup = tx.insert_workflow_milestone(
                "root-1:run_started",
                json!({"id": "root-1:run_started", "kind": "run_started"}),
            )?;
            let m2 = tx.insert_workflow_milestone(
                "root-1:run_completed",
                json!({"id": "root-1:run_completed", "kind": "run_completed"}),
            )?;
            Ok((m1, m1_dup, m2))
        })
        .expect("milestones");
    assert_eq!(m1.unwrap()["seq"], json!(0));
    assert!(m1_dup.is_none());
    assert_eq!(m2.unwrap()["seq"], json!(1));
    let (tail_seq, tail) = db.workflow_milestones_tail(1).unwrap();
    assert_eq!(tail_seq, 1);
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0]["kind"], json!("run_completed"));
    let (after_seq, after) = db.workflow_milestones_after(0).unwrap();
    assert_eq!(after_seq, 1);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0]["kind"], json!("run_completed"));

    // run_wakeup Condvar wakes a blocked waiter promptly on commit.
    let gen = db.run_wakeup_generation();
    let waiter_db = db.clone();
    let started = Instant::now();
    let waiter =
        std::thread::spawn(move || waiter_db.wait_for_run_change(gen, Duration::from_secs(5)));
    std::thread::sleep(Duration::from_millis(20));
    db.write_run::<_, StorageError>(|tx| tx.bump_run_revision("root-1"))
        .expect("bump");
    let next_gen = waiter.join().expect("waiter join");
    assert_ne!(next_gen, gen);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "condvar wakeup should resolve immediately"
    );
}

#[test]
fn wal_reader_pool_allows_concurrent_reads_during_in_flight_writes_and_uses_inbox_pending_index() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("spark-home");
    let db = StateDatabase::open_shared(&home).expect("open_shared");

    // Verify EXPLAIN QUERY PLAN for inbox_events(..., pending_only = true) uses inbox_events_pending.
    let plans = db.read_query_plans().expect("read_query_plans");
    let (_, inbox_plan) = plans
        .iter()
        .find(|(name, _)| *name == "inbox_events_pending")
        .expect("inbox_events_pending plan present");
    assert!(
        inbox_plan
            .iter()
            .any(|detail| detail.contains("INDEX inbox_events_pending (")),
        "inbox_events_pending should use partial index: {inbox_plan:?}"
    );
    for detail in inbox_plan {
        assert!(
            !detail.starts_with("SCAN") && !detail.contains("TEMP B-TREE"),
            "inbox_events_pending must not scan or sort: {inbox_plan:?}"
        );
    }

    // Verify pooled WAL reader pragmas and query_only enforcement.
    db.read_connection(|conn| {
        let query_only: i64 = conn.pragma_query_value(None, "query_only", |row| row.get(0))?;
        let foreign_keys: i64 =
            conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
        let busy_timeout: i64 =
            conn.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
        assert_eq!(query_only, 1);
        assert_eq!(foreign_keys, 1);
        assert_eq!(busy_timeout, 5000);
        let write_attempt = conn.execute(
            "INSERT INTO projects (project_id, project_path, display_name, created_at, last_opened_at) \
             VALUES ('p', '/p', 'p', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        );
        assert!(write_attempt.is_err(), "pooled reader must enforce query_only");
        Ok(())
    })
    .expect("read_connection pragmas");

    // Seed one committed run before testing concurrent WAL reads against an in-flight write.
    db.write_run::<_, StorageError>(|tx| {
        tx.insert_run(&run_row(
            "r-before",
            "/repo",
            "running",
            "2026-01-01T00:00:00Z",
        ))?;
        Ok(())
    })
    .expect("seed run");

    // Two concurrent read transactions enter simultaneously via separate pooled WAL readers.
    let read_barrier = Arc::new(Barrier::new(2));
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let db = db.clone();
            let barrier = read_barrier.clone();
            scope.spawn(move || {
                db.read(|read| {
                    barrier.wait();
                    assert!(read.run_exists("r-before")?);
                    Ok(())
                })
                .expect("concurrent read")
            });
        }
    });

    // While a write transaction holds the writer mutex and BEGIN IMMEDIATE, concurrent
    // reads complete immediately and see the pre-commit WAL snapshot.
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let writer_db = db.clone();
    let writer = std::thread::spawn(move || {
        writer_db
            .write_connection(|conn| {
                let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                tx.execute(
                    "INSERT INTO projects (project_id, project_path, display_name, created_at, last_opened_at) \
                     VALUES ('p-inflight', '/inflight', 'inflight', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                    [],
                )?;
                entered_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                tx.commit()?;
                Ok(())
            })
            .expect("writer commit");
    });

    entered_rx.recv().unwrap();
    let started = Instant::now();
    assert!(db.read(|read| read.run_exists("r-before")).unwrap());
    let inflight_visible: bool = db
        .read_connection(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = 'p-inflight')",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert!(
        !inflight_visible,
        "reader must see pre-commit WAL snapshot while write is uncommitted"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "WAL read must not block on in-flight writer"
    );

    release_tx.send(()).unwrap();
    writer.join().unwrap();
    assert!(db.checkpoint_pending());

    let committed_visible: bool = db
        .read_connection(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM projects WHERE project_id = 'p-inflight')",
                [],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert!(committed_visible);
}

#[test]
fn side_repositories_reuse_open_shared_without_leaking_handles_or_server_lock() {
    use spark_storage::environment::{EnvironmentLink, EnvironmentRepository, PeerTokenStatus};
    use spark_storage::workspace_records::RecordRepository;
    use spark_storage::{ProjectRegistry, TriggerRepositories};

    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("spark-home");
    let store = ConversationStore::open(&home).expect("open store");
    let weak_db = Arc::downgrade(&StateDatabase::open_shared(&home).expect("shared db"));

    let registry = ProjectRegistry::new(&home);
    let project_path = temp.path().join("proj").to_string_lossy().into_owned();
    let project = registry
        .register_project(&project_path)
        .expect("register project");
    assert!(store.database().checkpoint_pending());
    store
        .database()
        .checkpoint_if_written()
        .expect("checkpoint");
    assert!(!store.database().checkpoint_pending());

    // Writes on each side repository go through the shared writer and mark checkpoint_pending.
    let missions = RecordRepository::missions(&home, &project.project_id);
    missions
        .write("m-1", &json!({"id": "m-1", "title": "Shared mission"}))
        .expect("write mission");
    assert!(store.database().checkpoint_pending());
    store
        .database()
        .checkpoint_if_written()
        .expect("checkpoint");

    let env_repo = EnvironmentRepository::new(&home);
    let (code, _) = env_repo.create_pairing_code("peer").unwrap();
    let (_, peer_secret) = env_repo.pair(&code, "").unwrap().unwrap();
    env_repo
        .save_link(
            &EnvironmentLink {
                environment_id: "env-peer".to_string(),
                origin: "http://127.0.0.1:9999".to_string(),
                label: "Peer".to_string(),
                cert_sha256: None,
                created_at: "2026-01-01T00:00:00Z".to_string(),
            },
            "peer-secret",
        )
        .expect("save link");
    assert!(store.database().checkpoint_pending());
    store
        .database()
        .checkpoint_if_written()
        .expect("checkpoint");

    let triggers = TriggerRepositories::new(&home, &home);
    let trigger_state = triggers
        .runtime_state(&project_path)
        .expect("trigger runtime state");
    trigger_state
        .update("trig-1", |state| {
            state.enabled = true;
            state.webhook_key = Some("wh-key-1".to_string());
        })
        .expect("update trigger state");
    assert!(store.database().checkpoint_pending());

    // On Unix, cache hit on StateDatabase::open_shared avoids prepare_private_files.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let db_file = home.join(STATE_DATABASE_FILE_NAME);
        std::fs::set_permissions(&db_file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(registry
            .read_project_record(&project_path)
            .unwrap()
            .is_some());
        assert!(missions.read("m-1").unwrap().is_some());
        assert!(matches!(
            env_repo.peer_token_status(&peer_secret).unwrap(),
            PeerTokenStatus::Active(_)
        ));
        assert!(trigger_state.get("trig-1").unwrap().is_some());
        assert_eq!(
            std::fs::metadata(&db_file).unwrap().permissions().mode() & 0o777,
            0o644,
            "side repositories must hit StateDatabase::open_shared cache"
        );
    }

    // While the shared writer lock is held, reads on all 4 side repositories still proceed
    // concurrently via pooled WAL readers without blocking.
    let (held_tx, held_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder_store = store.clone();
    let holder = std::thread::spawn(move || {
        holder_store
            .database()
            .write_connection(|_| {
                held_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
            .unwrap();
    });
    held_rx.recv().unwrap();
    let started = Instant::now();
    assert_eq!(
        registry
            .read_project_record(&project_path)
            .unwrap()
            .unwrap()
            .project_id,
        project.project_id
    );
    assert_eq!(
        missions.read("m-1").unwrap().unwrap()["title"],
        json!("Shared mission")
    );
    assert!(matches!(
        env_repo.peer_token_status(&peer_secret).unwrap(),
        PeerTokenStatus::Active(_)
    ));
    assert_eq!(
        triggers.find_webhook_key("wh-key-1").unwrap(),
        Some((project.project_path.clone(), "trig-1".to_string()))
    );
    assert!(trigger_state.get("trig-1").unwrap().unwrap().enabled);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "side repository reads must not block on the writer mutex"
    );
    release_tx.send(()).unwrap();
    holder.join().unwrap();

    // Dropping ConversationStore drops the last StateDatabase Arc (no leaked handles or server.lock).
    drop(store);
    assert!(
        weak_db.upgrade().is_none(),
        "side repositories must not leak strong StateDatabase references"
    );
    let reopened = ConversationStore::open(&home).expect("reopen without leaked server.lock");
    assert!(reopened
        .database()
        .read(|r| r.mission_ids())
        .unwrap()
        .contains("m-1"));
}
