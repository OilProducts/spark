use std::path::Path;

use serde_json::{json, Map, Value};
use spark_storage::{
    StorageError, TriggerAction, TriggerDefinition, TriggerRepositories, TriggerState,
    TriggerStateHistoryEntry,
};

/// Repositories over a temp SPARK_HOME and a project directory.
fn fixture(root: &Path) -> (TriggerRepositories, String) {
    let home = root.join("spark-home");
    let project = root.join("project");
    std::fs::create_dir_all(&project).expect("project");
    // Trigger repositories record canonical project paths; a temp dir may sit
    // behind a symlink (macOS /var -> /private/var).
    let project = project.canonicalize().expect("canonical project");
    (
        TriggerRepositories::new(home.join("config"), home.clone()),
        project.to_string_lossy().into_owned(),
    )
}

fn org(project: &str) -> std::path::PathBuf {
    spark_common::project::definitions_dir(Path::new(project))
}

/// Runs git in `dir`, returning whether it succeeded and its stdout.
fn git(dir: &Path, args: &[&str]) -> (bool, String) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("run git");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
    )
}

/// Names of the files in `dir`.
fn file_names(dir: &Path) -> Vec<String> {
    let mut names = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn webhook_definitions_keep_credentials_out_of_the_definition_file() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let repository = repositories.definitions(&project).expect("repository");
    let definition = webhook_definition("trigger-storage");

    repository.put(&definition).expect("write definition");
    let path = repository.definition_path(&definition.id).expect("path");
    let text = std::fs::read_to_string(&path).expect("definition toml");
    assert!(text.contains("[action]"));
    assert!(text.contains(r#"static_context_json = "{\"origin\":\"compat\"}""#));
    for absent in ["webhook_key", "secret_hash", "enabled", "project_path"] {
        assert!(
            !text.contains(absent),
            "{absent} stays out of the definition file"
        );
    }

    let loaded = repository
        .get("trigger-storage")
        .expect("read definition")
        .expect("definition");
    assert!(!loaded.revision.is_empty());
    assert_eq!(loaded.project_path, repository.project_path());
    assert!(loaded.source.is_empty());
    assert_eq!(
        serde_json::to_value(TriggerDefinition {
            source: Map::new(),
            ..definition
        })
        .unwrap(),
        serde_json::to_value(loaded).unwrap()
    );
}

#[test]
fn schedule_poll_and_flow_event_sources_round_trip_source_shapes() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let repository = repositories.definitions(&project).expect("repository");
    for mut definition in [
        definition_with_source(
            "trigger-schedule",
            "schedule",
            Map::from_iter([
                ("kind".to_string(), json!("weekly")),
                ("weekdays".to_string(), json!(["mon", "fri"])),
                ("hour".to_string(), json!(9)),
                ("minute".to_string(), json!(30)),
                ("timezone".to_string(), json!("America/New_York")),
            ]),
        ),
        definition_with_source(
            "trigger-poll",
            "poll",
            Map::from_iter([
                ("url".to_string(), json!("https://example.test/items")),
                ("interval_seconds".to_string(), json!(60)),
                ("items_path".to_string(), json!("items")),
                ("item_id_path".to_string(), json!("id")),
                ("headers".to_string(), json!({"x-test": "1"})),
            ]),
        ),
        definition_with_source(
            "trigger-flow-event",
            "flow_event",
            Map::from_iter([
                ("flow_name".to_string(), json!("upstream.dot")),
                ("statuses".to_string(), json!(["completed", "failed"])),
            ]),
        ),
    ] {
        definition.revision = repository.put(&definition).expect("write definition");
        definition.project_path = repository.project_path().to_string();
        // Poll headers may be credentials: the shared file never holds them.
        definition.source.remove("headers");
        assert_eq!(
            repository
                .get(&definition.id)
                .expect("read")
                .expect("definition"),
            definition
        );
    }
}

#[test]
fn definitions_are_plain_files_and_writes_leave_the_project_history_unchanged() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let repository = repositories.definitions(&project).expect("repository");
    let org = org(&project);
    assert_eq!(repository.root_dir(), org.join("triggers"));
    assert_eq!(
        repository.definition_path("trigger-a").expect("path"),
        org.join("triggers/trigger-a.toml")
    );
    assert!(repository.definition_path("../bad").is_err());
    // The project is itself a Git repository; Spark never commits to it.
    assert!(git(Path::new(&project), &["init", "-q"]).0);

    let mut first = webhook_definition("trigger-a");
    first.revision = repository.put(&first).expect("create");
    first.name = "Renamed".into();
    first.revision = repository.put(&first).expect("edit");
    first.name = "Again".into();
    first.revision = repository.put(&first).expect("edit");
    assert_eq!(repository.get("trigger-a").unwrap().unwrap().name, "Again");

    // No lock or temp files among the definitions: only the definition.
    assert_eq!(file_names(&org.join("triggers")), vec!["trigger-a.toml"]);

    repository
        .delete("trigger-a", &first.revision)
        .expect("delete");
    assert!(repository.get("trigger-a").expect("missing").is_none());
    let mut second = webhook_definition("trigger-b");
    second.revision = repository.put(&second).expect("create");
    repository
        .delete("trigger-b", &second.revision)
        .expect("delete");
    assert!(file_names(&org.join("triggers")).is_empty());

    // Unchanged parent history: no commit, no HEAD.
    assert!(
        !git(
            Path::new(&project),
            &["rev-parse", "--verify", "-q", "HEAD"]
        )
        .0
    );
    assert_eq!(
        git(Path::new(&project), &["rev-list", "--all"]),
        (true, String::new())
    );
    assert!(!org.join(".git").exists());
}

#[cfg(unix)]
#[test]
fn a_failed_staging_write_leaves_the_definition_as_it_was_and_a_retry_succeeds() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let repository = repositories.definitions(&project).expect("repository");
    let mut saved = webhook_definition("trigger-a");
    saved.revision = repository.put(&saved).expect("create");
    let path = repository.definition_path("trigger-a").unwrap();
    let original = std::fs::read(&path).unwrap();
    // A read-only definitions directory makes every staged write fail.
    use std::os::unix::fs::PermissionsExt;
    let triggers = repository.root_dir();
    std::fs::set_permissions(&triggers, std::fs::Permissions::from_mode(0o555)).unwrap();

    // A failed create leaves no definition behind.
    assert!(repository.put(&webhook_definition("trigger-b")).is_err());
    assert!(repository.get("trigger-b").unwrap().is_none());

    // A failed edit leaves the old definition bytes and revision.
    let mut edited = saved.clone();
    edited.name = "Edited".into();
    assert!(repository.put(&edited).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original);
    let current = repository.get("trigger-a").unwrap().unwrap();
    assert_eq!(
        (current.name.as_str(), &current.revision),
        ("Storage trigger", &saved.revision)
    );
    assert_eq!(file_names(&repository.root_dir()), vec!["trigger-a.toml"]);

    // Once staging works again, retrying with the original revision succeeds.
    std::fs::set_permissions(&triggers, std::fs::Permissions::from_mode(0o755)).unwrap();
    repository.put(&edited).expect("retry edit");
    assert_eq!(repository.get("trigger-a").unwrap().unwrap().name, "Edited");
}

/// A definition too large to write under the child's file-size limit.
fn oversized_definition(id: &str) -> TriggerDefinition {
    let mut definition = webhook_definition(id);
    definition
        .action
        .static_context
        .insert("padding".into(), json!("x".repeat(8192)));
    definition
}

/// Run in a child process under `ulimit -f`: writes an oversized definition
/// and exits 0 only if the write was refused.
#[test]
fn oversized_trigger_write_child() {
    let (Ok(root), Ok(mode)) = (
        std::env::var("SPARK_TEST_TRIGGER_ROOT"),
        std::env::var("SPARK_TEST_TRIGGER_MODE"),
    ) else {
        return;
    };
    let root = Path::new(&root);
    let home = root.join("spark-home");
    let repository = TriggerRepositories::new(home.join("config"), home.clone())
        .definitions(&root.join("project").to_string_lossy())
        .unwrap();
    let mut definition = oversized_definition(if mode == "edit" {
        "trigger-a"
    } else {
        "trigger-b"
    });
    if mode == "edit" {
        definition.revision = repository.get("trigger-a").unwrap().unwrap().revision;
    }
    std::process::exit(if repository.put(&definition).is_err() {
        0
    } else {
        1
    });
}

#[cfg(unix)]
#[test]
fn a_failed_or_partial_write_leaves_the_original_definition_and_nothing_malformed() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let repository = repositories.definitions(&project).expect("repository");
    let saved = repository
        .put(&webhook_definition("trigger-a"))
        .expect("create");
    let path = repository.definition_path("trigger-a").unwrap();
    let original = std::fs::read(&path).unwrap();
    for mode in ["edit", "create"] {
        // File writes past one block fail with EFBIG instead of a signal.
        // Its output goes to pipes: the limit would also refuse writes to a
        // redirected log file.
        let output = std::process::Command::new("sh")
            .args(["-c", "trap '' XFSZ; ulimit -f 1; exec \"$0\" \"$@\""])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "workspace_trigger_contracts::oversized_trigger_write_child",
            ])
            .env("SPARK_TEST_TRIGGER_ROOT", temp.path())
            .env("SPARK_TEST_TRIGGER_MODE", mode)
            .output()
            .unwrap();
        assert_eq!(
            output.status.code(),
            Some(0),
            "{mode}: the oversized write is refused: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(std::fs::read(&path).unwrap(), original, "{mode}");
        assert_eq!(
            repository.get("trigger-a").unwrap().unwrap().revision,
            saved
        );
        assert!(repository.get("trigger-b").unwrap().is_none(), "{mode}");
        assert_eq!(
            file_names(&repository.root_dir()),
            vec!["trigger-a.toml"],
            "{mode}"
        );
    }
}

#[test]
fn runtime_state_updates_serialize_in_database_transactions() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let paths = spark_storage::ProjectRegistry::new(temp.path().join("spark-home"))
        .ensure_project_paths(&project)
        .unwrap();
    let states = repositories.runtime_state(&project).expect("states");
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let holder = {
        let states = states.clone();
        std::thread::spawn(move || {
            states
                .update("trigger-a", |state| {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    state.enabled = false;
                    state.secret_hash = Some("rotated".into());
                })
                .unwrap();
        })
    };
    started_rx.recv().unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let refresher = {
        let states = states.clone();
        std::thread::spawn(move || {
            let state = states
                .update("trigger-a", |state| state.next_run_at = Some("next".into()))
                .unwrap();
            done_tx.send(state).unwrap();
        })
    };
    // The second writer waits for the first instead of saving a stale copy.
    assert!(done_rx
        .recv_timeout(std::time::Duration::from_millis(200))
        .is_err());
    release_tx.send(()).unwrap();
    holder.join().unwrap();
    let refreshed = done_rx.recv().unwrap();
    refresher.join().unwrap();
    assert!(!refreshed.enabled);
    assert_eq!(refreshed.secret_hash.as_deref(), Some("rotated"));
    let stored = states.load("trigger-a").unwrap();
    assert_eq!(
        (
            stored.enabled,
            stored.secret_hash.as_deref(),
            stored.next_run_at.as_deref()
        ),
        (false, Some("rotated"), Some("next"))
    );
    // Rows in the state database: no state file or lock anywhere.
    assert!(!paths.root.join("triggers").exists());
    assert!(!org(&project).join("triggers").exists());
}

#[test]
fn reads_create_nothing_and_the_first_write_creates_the_definition_file() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = temp.path().join("spark-home");
    let project = temp.path().join("fresh");
    std::fs::create_dir_all(&project).expect("project");
    let repositories = TriggerRepositories::new(home.join("config"), home.clone());
    let repository = repositories
        .definitions(&project.to_string_lossy())
        .expect("repository");
    assert!(repository.list().expect("list").is_empty());
    assert!(repository.get("trigger-a").expect("get").is_none());
    assert!(!project.join(".spark").exists(), "reads create nothing");

    // The first write creates the definition file and nothing else.
    repository
        .put(&webhook_definition("trigger-a"))
        .expect("create");
    assert!(project
        .join(".spark/definitions/triggers/trigger-a.toml")
        .is_file());
    let spark = project.join(".spark");
    let mut pending = vec![spark.clone()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            assert_ne!(path.file_name().unwrap(), ".git", "{}", path.display());
            if path.is_dir() {
                pending.push(path);
            }
        }
    }
    assert!(!spark.join("state").exists());
}

#[test]
fn hand_edited_definitions_are_read_as_they_are() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let repository = repositories.definitions(&project).expect("repository");
    let revision = repository
        .put(&webhook_definition("trigger-a"))
        .expect("create");
    let path = repository.definition_path("trigger-a").expect("path");
    let text = std::fs::read_to_string(&path).expect("text");
    std::fs::write(&path, text.replace("Storage trigger", "Edited by hand")).expect("edit");
    let loaded = repository
        .get("trigger-a")
        .expect("get")
        .expect("definition");
    assert_eq!(loaded.name, "Edited by hand");
    assert_ne!(loaded.revision, revision);
}

#[test]
fn the_same_id_in_two_projects_is_two_independent_triggers() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (_, first) = fixture(&temp.path().join("one"));
    let (_, second) = fixture(&temp.path().join("two"));
    let repositories = repositories_for(temp.path());
    for project in [&first, &second] {
        spark_storage::ProjectRegistry::new(temp.path().join("spark-home"))
            .ensure_project_paths(project)
            .expect("register");
    }
    let mut one = webhook_definition("trigger-a");
    one.name = "One".into();
    let mut two = webhook_definition("trigger-a");
    two.name = "Two".into();
    repositories
        .definitions(&first)
        .unwrap()
        .put(&one)
        .expect("first");
    repositories
        .definitions(&second)
        .unwrap()
        .put(&two)
        .expect("second");
    repositories
        .runtime_state(&first)
        .unwrap()
        .update("trigger-a", |state| state.enabled = true)
        .expect("state");

    let mut all = repositories
        .list_all()
        .expect("list all")
        .into_iter()
        .map(|definition| (definition.project_path, definition.name))
        .collect::<Vec<_>>();
    all.sort();
    let mut expected = vec![
        (first.clone(), "One".to_string()),
        (second.clone(), "Two".to_string()),
    ];
    expected.sort();
    assert_eq!(all, expected);
    assert!(
        repositories
            .runtime_state(&first)
            .unwrap()
            .load("trigger-a")
            .unwrap()
            .enabled
    );
    assert_eq!(
        repositories
            .runtime_state(&second)
            .unwrap()
            .get("trigger-a")
            .unwrap(),
        None
    );
}

fn repositories_for(root: &Path) -> TriggerRepositories {
    let home = root.join("spark-home");
    TriggerRepositories::new(home.join("config"), home)
}

#[test]
fn persisted_trigger_definitions_are_validated_and_malformed_files_are_skipped_by_list() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let repository = repositories.definitions(&project).expect("repository");
    repository
        .put(&webhook_definition("trigger-valid"))
        .expect("write valid");

    let mut draft = webhook_definition("trigger-new-workspace-draft");
    draft.action.mode = "workspace_draft".to_string();
    match repository.put(&draft) {
        Err(StorageError::InvalidRepositoryPath { reason, .. }) => {
            assert_eq!(
                reason,
                "Trigger action mode must be static, mission, role, or conversation."
            )
        }
        other => panic!("expected workspace_draft creation to be rejected, got {other:?}"),
    }
    assert!(repository
        .get("trigger-new-workspace-draft")
        .expect("get")
        .is_none());

    let offsetless = definition_with_source(
        "trigger-offsetless-once",
        "schedule",
        Map::from_iter([
            ("kind".to_string(), json!("once")),
            ("run_at".to_string(), json!("2030-01-01T10:00:00")),
        ]),
    );
    match repository.put(&offsetless) {
        Err(StorageError::InvalidRepositoryPath { reason, .. }) => assert_eq!(
            reason,
            "One-shot schedule run_at must be an RFC 3339 timestamp with an offset or Z, such as 2030-01-01T10:00:00Z."
        ),
        other => panic!("expected offset-less run_at to be rejected, got {other:?}"),
    }
    let unknown_zone = definition_with_source(
        "trigger-unknown-zone",
        "schedule",
        Map::from_iter([
            ("kind".to_string(), json!("weekly")),
            ("weekdays".to_string(), json!(["mon"])),
            ("hour".to_string(), json!(9)),
            ("minute".to_string(), json!(0)),
            ("timezone".to_string(), json!("Mars/Olympus_Mons")),
        ]),
    );
    match repository.put(&unknown_zone) {
        Err(StorageError::InvalidRepositoryPath { reason, .. }) => assert_eq!(
            reason,
            "Unknown time zone: Mars/Olympus_Mons. Use a name such as America/New_York."
        ),
        other => panic!("expected an unknown time zone to be rejected, got {other:?}"),
    }

    for (trigger_id, toml, expected) in [
        (
            "trigger-missing-flow",
            persisted_trigger_toml(
                "trigger-missing-flow",
                "webhook",
                "",
                r#"webhook_key = "key"
secret_hash = "hash""#,
            ),
            "Trigger action requires a flow_name.",
        ),
        (
            "trigger-workspace-draft",
            persisted_trigger_toml(
                "trigger-workspace-draft",
                "flow_event",
                "ops/run.dot",
                r#"flow_name = "ops/run.dot"
statuses = ["completed"]"#,
            )
            .replace("[action]\n", "[action]\nmode = \"workspace_draft\"\n"),
            "Trigger action mode must be static, mission, role, or conversation.",
        ),
        (
            "trigger-unknown-source",
            persisted_trigger_toml(
                "trigger-unknown-source",
                "unknown",
                "ops/run.dot",
                r#"kind = "once"
run_at = "2026-06-23T10:00:00Z""#,
            ),
            "Unsupported trigger source type: unknown",
        ),
        (
            "trigger-invalid-schedule",
            persisted_trigger_toml(
                "trigger-invalid-schedule",
                "schedule",
                "ops/run.dot",
                r#"kind = "weekly"
weekdays = ["mon", "noday"]
hour = 9
minute = 0"#,
            ),
            "Weekly schedule triggers require weekdays using mon..sun.",
        ),
    ] {
        let path = repository
            .definition_path(trigger_id)
            .expect("definition path");
        std::fs::write(path, toml).expect("write malformed definition");
        assert_invalid_reason(repository.get(trigger_id), expected);
    }

    let listed = repository
        .list()
        .expect("list")
        .into_iter()
        .map(|definition| definition.id)
        .collect::<Vec<_>>();
    assert_eq!(listed, vec!["trigger-valid"]);
}

#[test]
fn trigger_runtime_state_repository_defaults_saves_updates_and_validates_ids() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let repository = repositories.runtime_state(&project).expect("repository");
    let project_id = spark_storage::ProjectRegistry::new(temp.path().join("spark-home"))
        .project_paths(&project)
        .expect("project paths")
        .project_id;

    // A trigger without an activation row is inactive.
    assert_eq!(
        repository.get("trigger-state").expect("missing state"),
        None
    );
    let missing = repository.load("trigger-state").expect("missing state");
    assert_eq!(missing, TriggerState::default());
    assert!(!missing.enabled, "a trigger is inactive until activated");
    // Claims and outcomes never create a row.
    assert_eq!(
        repository
            .update_existing("trigger-state", |state| state.enabled = true)
            .expect("claim"),
        None
    );
    assert_eq!(
        repository.get("trigger-state").expect("still missing"),
        None
    );
    // Only a registered project gets activation rows.
    assert!(matches!(
        repository.update("trigger-state", |state| state.enabled = true),
        Err(spark_storage::StorageError::ProjectNotRegistered { .. })
    ));
    assert_eq!(repository.get("trigger-state").unwrap(), None);
    spark_storage::ProjectRegistry::new(temp.path().join("spark-home"))
        .ensure_project_paths(&project)
        .unwrap();

    let saved = TriggerState {
        last_result: Some("queued".to_string()),
        ..TriggerState::default()
    };
    repository
        .save("trigger-state", &saved)
        .expect("save state");
    let updated = repository
        .update("trigger-state", |state| {
            state.last_error = Some("transient".to_string());
            state.recent_history.push(TriggerStateHistoryEntry {
                timestamp: "2026-06-23T10:00:00Z".to_string(),
                status: "failed".to_string(),
                message: "transient".to_string(),
                run_id: None,
            });
        })
        .expect("update state");
    assert_eq!(updated.last_result.as_deref(), Some("queued"));
    assert_eq!(updated.last_error.as_deref(), Some("transient"));
    assert_eq!(
        repository.load("trigger-state").expect("load updated"),
        updated
    );

    let raw = rusqlite::Connection::open(
        temp.path()
            .join("spark-home")
            .join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
    )
    .unwrap();
    let insert = |trigger_id: &str, state: &str| {
        raw.execute(
            "INSERT INTO trigger_activations (project_id, trigger_id, state) VALUES (?1, ?2, ?3)",
            [project_id.as_str(), trigger_id, state],
        )
        .unwrap();
    };
    insert("trigger-partial", r#"{"last_result":"completed"}"#);
    let partial = repository.load("trigger-partial").expect("load partial");
    assert_eq!(partial.last_result.as_deref(), Some("completed"));
    assert!(!partial.enabled);
    assert!(partial.recent_history.is_empty());
    // Malformed private state is an error, never an inactive default.
    insert("trigger-malformed", "not json");
    for result in [
        repository.load("trigger-malformed").map(drop),
        repository.update("trigger-malformed", |_| {}).map(drop),
    ] {
        assert!(
            matches!(result, Err(StorageError::JsonRead { .. })),
            "{result:?}"
        );
    }

    assert!(matches!(
        repository.get("bad/name"),
        Err(StorageError::InvalidRepositoryPath { .. })
    ));
    repository.delete("trigger-state").expect("delete state");
    assert_eq!(
        repository.get("trigger-state").expect("deleted state"),
        None
    );
}

fn webhook_definition(id: &str) -> TriggerDefinition {
    definition_with_source(
        id,
        "webhook",
        Map::from_iter([
            // Ignored: webhook credentials live in runtime state.
            ("webhook_key".to_string(), json!("webhook-key")),
            ("secret_hash".to_string(), json!("secret-hash")),
        ]),
    )
}

fn definition_with_source(
    id: &str,
    source_type: &str,
    source: Map<String, Value>,
) -> TriggerDefinition {
    TriggerDefinition {
        revision: String::new(),
        project_path: String::new(),
        id: id.to_string(),
        name: "Storage trigger".to_string(),
        protected: false,
        source_type: source_type.to_string(),
        action: TriggerAction {
            mission_id: None,
            conversation_id: None,
            message: None,
            role: None,
            mode: "static".to_string(),
            flow_name: "ops/run.dot".to_string(),
            static_context: Map::from_iter([("origin".to_string(), json!("compat"))]),
        },
        source,
        created_at: "2026-06-22T16:16:08Z".to_string(),
        updated_at: "2026-06-22T16:16:08Z".to_string(),
    }
}

fn persisted_trigger_toml(
    id: &str,
    source_type: &str,
    flow_name: &str,
    source_body: &str,
) -> String {
    format!(
        r#"id = "{id}"
name = "Malformed"
protected = false
source_type = "{source_type}"
created_at = "2026-06-22T16:16:08Z"
updated_at = "2026-06-22T16:16:08Z"

[action]
flow_name = "{flow_name}"

[source]
{source_body}
"#
    )
}

fn assert_invalid_reason(result: spark_storage::Result<Option<TriggerDefinition>>, expected: &str) {
    match result {
        Err(StorageError::InvalidRepositoryPath { reason, .. }) => assert_eq!(reason, expected),
        Ok(_) => panic!("expected invalid definition {expected:?}, got success"),
        Err(error) => panic!("expected invalid definition {expected:?}, got {error}"),
    }
}

#[test]
fn definition_fingerprint_ignores_source_key_order() {
    let mut forward = webhook_definition("order");
    forward.source = json!({"a": 1, "b": {"x": 1, "y": 2}})
        .as_object()
        .unwrap()
        .clone();
    let mut reversed = forward.clone();
    reversed.source = json!({"b": {"y": 2, "x": 1}, "a": 1})
        .as_object()
        .unwrap()
        .clone();
    assert_eq!(
        spark_storage::definition_fingerprint(&forward),
        spark_storage::definition_fingerprint(&reversed)
    );
}

#[test]
fn trigger_reconcile_skips_writes_and_double_reads_when_unchanged() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let home = temp.path().join("spark-home");
    spark_storage::ProjectRegistry::new(home.clone())
        .ensure_project_paths(&project)
        .expect("register project");
    let defs = repositories.definitions(&project).expect("defs");
    let mut def = webhook_definition("trigger-steady");
    def.revision = defs.put(&def).expect("put def");
    let loaded = defs.get("trigger-steady").unwrap().unwrap();
    let states = repositories.runtime_state(&project).expect("states");
    states
        .update("trigger-steady", |state| {
            state.enabled = true;
            state.fingerprint = Some(spark_storage::definition_fingerprint(&loaded));
        })
        .expect("activate");

    let db = spark_storage::StateDatabase::open_shared(&home).expect("db");
    db.checkpoint_if_written().expect("checkpoint");
    assert!(!db.checkpoint_pending());
    let observer = rusqlite::Connection::open(
        home.join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
    )
    .expect("observer");
    let version_before: i64 = observer
        .pragma_query_value(None, "data_version", |row| row.get(0))
        .expect("data_version");

    spark_storage::workspace_triggers::reset_definition_read_count();
    let reconciled = repositories
        .reconcile_project(&project)
        .expect("reconcile unchanged");
    assert_eq!(reconciled.definitions.len(), 1);
    assert!(reconciled.issues.is_empty());
    assert_eq!(
        spark_storage::workspace_triggers::definition_read_count(),
        1,
        "reconcile_rows must reuse scanned definitions without reading TOML a second time"
    );
    assert!(
        !db.checkpoint_pending(),
        "unchanged reconcile_project must not mark the database dirty"
    );
    let version_after: i64 = observer
        .pragma_query_value(None, "data_version", |row| row.get(0))
        .expect("data_version");
    assert_eq!(
        version_after, version_before,
        "unchanged reconcile_project must perform zero SQLite write transactions"
    );

    // Editing the operational content deactivates the row cleanly (re-reading
    // only the rare deactivation candidate under the write lock to avoid
    // disarming a concurrent edit + re-activation).
    let path = defs.definition_path("trigger-steady").unwrap();
    let edited = std::fs::read_to_string(&path)
        .unwrap()
        .replace("ops/run.dot", "ops/other.dot");
    std::fs::write(&path, edited).unwrap();

    spark_storage::workspace_triggers::reset_definition_read_count();
    let reconciled = repositories
        .reconcile_project(&project)
        .expect("reconcile modified");
    assert_eq!(reconciled.definitions.len(), 1);
    assert_eq!(
        spark_storage::workspace_triggers::definition_read_count(),
        2,
        "only the rare deactivation candidate is re-read under BEGIN IMMEDIATE"
    );
    let state = states.load("trigger-steady").unwrap();
    assert!(!state.enabled);
    assert_eq!(
        state.activation_error.as_deref(),
        Some(spark_storage::DEFINITION_CHANGED)
    );
}

#[test]
fn trigger_runtime_state_transact_skips_write_when_unchanged() {
    let temp = tempfile::tempdir().expect("tempdir");
    let (repositories, project) = fixture(temp.path());
    let home = temp.path().join("spark-home");
    spark_storage::ProjectRegistry::new(home.clone())
        .ensure_project_paths(&project)
        .expect("register project");
    let states = repositories.runtime_state(&project).expect("states");
    states
        .update("trigger-noop", |state| {
            state.enabled = true;
            state.next_run_at = Some("2030-01-01T00:00:00Z".to_string());
        })
        .expect("seed state");

    let db = spark_storage::StateDatabase::open_shared(&home).expect("db");
    db.checkpoint_if_written().expect("checkpoint");
    let observer = rusqlite::Connection::open(
        home.join(spark_storage::conversation::STATE_DATABASE_FILE_NAME),
    )
    .expect("observer");
    let version_before: i64 = observer
        .pragma_query_value(None, "data_version", |row| row.get(0))
        .expect("data_version");

    let unchanged = states
        .update_existing("trigger-noop", |_state| {})
        .expect("noop update_existing");
    assert!(unchanged.is_some());
    assert!(!db.checkpoint_pending());
    let version_after: i64 = observer
        .pragma_query_value(None, "data_version", |row| row.get(0))
        .expect("data_version");
    assert_eq!(
        version_after, version_before,
        "unchanged transact must skip write_in and commit"
    );
}
