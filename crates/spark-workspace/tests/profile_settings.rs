#[path = "../../test-fixtures/isolated_spark_env.rs"]
mod isolated_spark_env;
use serde_json::{json, Value};
use spark_common::settings::{resolve_settings_with_env, SettingsOverrides, SparkSettings};
use spark_workspace::settings::{update_workspace_settings, workspace_settings};

fn fixture() -> (tempfile::TempDir, SparkSettings) {
    let temp = tempfile::tempdir().unwrap();
    let settings = resolve_settings_with_env(
        &SettingsOverrides {
            data_dir: Some(temp.path().join("home")),
            ..Default::default()
        },
        &std::collections::BTreeMap::new(),
    )
    .unwrap();
    std::fs::create_dir_all(&settings.bundled_dir().join("flows")).unwrap();
    (temp, settings)
}
/// The shared revision of the installation settings document.
fn revision(settings: &SparkSettings) -> String {
    spark_storage::settings::read_settings_document(&settings.config_dir.join("spark.toml"))
        .unwrap()
        .revision
}
fn exec_profile(id: &str) -> Value {
    json!({"id": id, "label": id, "mode": "native", "enabled": true, "capabilities": [], "metadata": {}})
}
fn save(
    settings: &SparkSettings,
    section: &str,
    revision: &str,
    value: Value,
) -> spark_workspace::WorkspaceResult<Value> {
    update_workspace_settings(
        settings,
        &shared_store(&(settings).data_dir),
        serde_json::from_value(
            json!({"section": section, "expected_revision": revision, "value": value}),
        )
        .unwrap(),
    )
}
#[test]
fn execution_profiles_validate_mounts_metadata_defaults_and_preserve_the_document_on_failure() {
    let (_temp, settings) = fixture();
    let profile = json!({"id":"container", "label":"Container", "mode":"local_container", "enabled":true, "image":"worker:latest", "capabilities":["shell"], "metadata":{"container.mounts":["/host:/worker:ro"], "custom":true}});
    let first = save(
        &settings,
        "execution_profiles",
        "absent",
        json!({"profiles":[profile.clone()], "default_execution_profile_id":"container"}),
    )
    .unwrap();
    let rev = first["execution_profiles"]["revision"].as_str().unwrap();
    let path = settings.config_dir.join("spark.toml");
    let source = std::fs::read(&path).unwrap();
    for mounts in [
        json!("bad"),
        json!(["bad"]),
        json!(["/host::ro"]),
        json!([42]),
    ] {
        let mut invalid = profile.clone();
        invalid["metadata"]["container.mounts"] = mounts;
        assert!(save(
            &settings,
            "execution_profiles",
            rev,
            json!({"profiles":[invalid], "default_execution_profile_id":"container"})
        )
        .is_err());
        assert_eq!(std::fs::read(&path).unwrap(), source);
    }
    assert!(save(
        &settings,
        "execution_profiles",
        rev,
        json!({"profiles":[profile], "default_execution_profile_id":"missing"})
    )
    .is_err());
    let registry = spark_storage::ProjectRegistry::new(&settings.data_dir);
    registry
        .register_project_with_execution_profile("/project", Some("container"))
        .unwrap();
    let error = save(
        &settings,
        "execution_profiles",
        rev,
        json!({"profiles":[], "default_execution_profile_id":null}),
    )
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("project defaults of /project.execution_profile_id"),
        "{error}"
    );
}
#[test]
fn simultaneous_profile_writers_cannot_overwrite_each_other() {
    let (_temp, settings) = fixture();
    let first = save(
        &settings,
        "execution_profiles",
        "absent",
        json!({"profiles": [exec_profile("original")], "default_execution_profile_id": null}),
    )
    .unwrap();
    let revision = first["execution_profiles"]["revision"].as_str().unwrap();
    let barrier = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let writers: Vec<_> = ["first", "second"]
            .into_iter()
            .map(|id| {
                let settings = &settings;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    save(
                        settings,
                        "execution_profiles",
                        revision,
                        json!({"profiles": [exec_profile(id)], "default_execution_profile_id": null}),
                    )
                })
            })
            .collect();
        writers
            .into_iter()
            .map(|writer| writer.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|result| matches!(result, Err(spark_workspace::WorkspaceError::Conflict(_))))
            .count(),
        1
    );
}

#[test]
fn different_section_writers_serialize_on_one_document_revision() {
    let native = json!({"id":"native", "label":"Native", "mode":"native", "enabled":true, "capabilities":[], "metadata":{}});
    let barrier = std::sync::Barrier::new(2);
    let writes = [
        ("models", json!({"provider": "codex", "model": "gpt-5.4"})),
        (
            "execution_profiles",
            json!({"profiles":[native], "default_execution_profile_id":"native"}),
        ),
        ("connections", json!({"server_port":9123})),
    ];
    for pair in [[0, 1], [1, 2], [2, 0]] {
        let (_temp, settings) = fixture();
        let start = revision(&settings);
        let results = std::thread::scope(|scope| {
            let writers: Vec<_> = pair
                .map(|index| {
                    let (settings, barrier, start) = (&settings, &barrier, &start);
                    let (section, value) = writes[index].clone();
                    scope.spawn(move || {
                        barrier.wait();
                        (index, save(settings, section, start, value))
                    })
                })
                .into_iter()
                .collect();
            writers
                .into_iter()
                .map(|writer| writer.join().unwrap())
                .collect::<Vec<_>>()
        });
        // Exactly one writer wins; the stale one retries on the new revision.
        let lost: Vec<_> = results
            .iter()
            .filter(|(_, result)| {
                matches!(result, Err(spark_workspace::WorkspaceError::Conflict(_)))
            })
            .map(|(index, _)| *index)
            .collect();
        assert_eq!(lost.len(), 1, "{results:?}");
        let (section, value) = writes[lost[0]].clone();
        save(&settings, section, &revision(&settings), value).unwrap();
        let view = workspace_settings(&settings).unwrap();
        for index in pair {
            match writes[index].0 {
                "models" => assert_eq!(view["models"]["stored"]["provider"], "codex"),
                "execution_profiles" => assert_eq!(
                    view["execution_profiles"]["stored"]["default_execution_profile_id"],
                    "native"
                ),
                _ => assert_eq!(view["connections"]["stored"]["server_port"], 9123),
            }
        }
        assert_eq!(
            view["execution_profiles"]["revision"],
            view["connections"]["revision"]
        );
    }
}

#[test]
fn profile_sections_follow_external_installation_edits_and_ignore_former_files() {
    let (_temp, settings) = fixture();
    std::fs::create_dir_all(&settings.config_dir).unwrap();
    std::fs::write(
        settings.config_dir.join("llm-profiles.toml"),
        "[profiles.old]\nprovider='openai_compatible'\nbase_url='http://localhost:4000/v1'\nmodels=['m']\n",
    )
    .unwrap();
    std::fs::write(
        settings.config_dir.join("execution-profiles.toml"),
        "[profiles.old]\nlabel='Old'\nmode='native'\n",
    )
    .unwrap();
    let view = workspace_settings(&settings).unwrap();
    assert!(view.get("llm_profiles").is_none());
    assert_eq!(
        view["execution_profiles"]["stored"]["profiles"][0]["id"],
        "native"
    );
    assert_eq!(
        view["execution_profiles"]["stored"]["profiles"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let saved = save(
        &settings,
        "execution_profiles",
        "absent",
        json!({"profiles": [exec_profile("team")], "default_execution_profile_id": null}),
    )
    .unwrap();
    let stale = saved["execution_profiles"]["revision"].as_str().unwrap();
    let path = settings.config_dir.join("spark.toml");
    let source = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        format!("{source}\n[execution_profiles.edited]\nlabel='Edited'\nmode='native'\n"),
    )
    .unwrap();
    let view = workspace_settings(&settings).unwrap();
    assert_eq!(
        view["execution_profiles"]["stored"]["profiles"][0]["id"],
        "edited"
    );
    assert_eq!(
        view["execution_profiles"]["stored"]["profiles"][1]["id"],
        "team"
    );
    assert_ne!(view["execution_profiles"]["revision"], stale);
    assert!(matches!(
        save(
            &settings,
            "execution_profiles",
            stale,
            json!({"profiles": [], "default_execution_profile_id": null})
        ),
        Err(spark_workspace::WorkspaceError::Conflict(_))
    ));
    assert!(
        std::fs::read_to_string(settings.config_dir.join("llm-profiles.toml"))
            .unwrap()
            .contains("[profiles.old]")
    );
}

#[test]
fn deletion_cannot_pass_a_reference_waiting_at_the_real_document_boundary() {
    use fs2::FileExt;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let (_temp, settings) = fixture();
    let first = save(
        &settings,
        "execution_profiles",
        "absent",
        json!({
            "default_execution_profile_id": "native",
            "profiles": [
                {"id": "native", "label": "Native", "mode": "native", "enabled": true},
                {"id": "dev", "label": "Dev", "mode": "native", "enabled": true}
            ]
        }),
    )
    .unwrap();
    let profile_revision = first["execution_profiles"]["revision"].as_str().unwrap();
    let registry = spark_storage::ProjectRegistry::new(&settings.data_dir);
    registry.register_project("/project").unwrap();
    let revision = registry.project_settings("/project").unwrap().revision;
    let (locked_tx, locked_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    std::thread::scope(|scope| {
        // An unrelated writer holds the state database's write transaction.
        let database = settings
            .data_dir
            .join(spark_storage::conversation::STATE_DATABASE_FILE_NAME);
        let blocker = scope.spawn(move || {
            let connection = rusqlite::Connection::open(database).unwrap();
            connection.execute_batch("BEGIN IMMEDIATE").unwrap();
            locked_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(4)).unwrap();
            connection.execute_batch("COMMIT").unwrap();
        });
        locked_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let reference = scope.spawn(|| {
            save(
                &settings,
                "project_execution",
                &revision,
                json!({"project_path":"/project", "execution_profile_id":"dev"}),
            )
        });
        let lock_path = settings.config_dir.join("profile-references.lock");
        let probe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(lock_path)
            .unwrap();
        // The database's busy timeout bounds how long the reference waits.
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match FileExt::try_lock_exclusive(&probe) {
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("unexpected lock failure: {error}"),
                Ok(()) => FileExt::unlock(&probe).unwrap(),
            }
            assert!(
                Instant::now() < deadline,
                "reference writer did not acquire the graph lock"
            );
            std::thread::yield_now();
        }
        let deletion = scope.spawn(|| {
            save(
                &settings,
                "execution_profiles",
                profile_revision,
                json!({
                    "default_execution_profile_id": "native",
                    "profiles": [
                        {"id": "native", "label": "Native", "mode": "native", "enabled": true}
                    ]
                }),
            )
        });
        release_tx.send(()).unwrap();
        blocker.join().unwrap();
        reference.join().unwrap().unwrap();
        assert!(deletion
            .join()
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("project defaults of /project.execution_profile_id"));
    });
    assert_eq!(
        registry
            .project_settings("/project")
            .unwrap()
            .execution_profile_id
            .as_deref(),
        Some("dev")
    );
}

#[test]
fn connection_updates_preserve_other_sections_and_report_running_values() {
    let (_temp, mut settings) = fixture();
    settings.connections.server_port = Some(8000);
    save(
        &settings,
        "models",
        "absent",
        json!({"provider":"codex", "model":"gpt-5.4"}),
    )
    .unwrap();
    let view = workspace_settings(&settings).unwrap();
    let revision = view["connections"]["revision"].as_str().unwrap();
    let saved = save(
        &settings,
        "connections",
        revision,
        json!({"server_port":9123,"client_api_base_url":"https://spark.example"}),
    )
    .unwrap();
    assert_eq!(saved["connections"]["stored"]["server_port"], 9123);
    assert_eq!(saved["connections"]["effective"]["server_port"], 8000);
    assert_eq!(saved["models"]["stored"]["provider"], "codex");
    assert!(save(
        &settings,
        "connections",
        revision,
        json!({"server_port":8123})
    )
    .is_err());
}

#[test]
fn invalid_model_reference_is_scoped_and_repairable_without_blocking_connections() {
    let (_temp, settings) = fixture();
    let path = settings.config_dir.join("spark.toml");
    std::fs::create_dir_all(&settings.config_dir).unwrap();
    std::fs::write(&path, "[models]\nllm_profile='missing'\n").unwrap();
    let view = workspace_settings(&settings).unwrap();
    assert_eq!(view["models"]["stored"]["llm_profile"], "missing");
    assert!(view["models"]["effective"].is_null());
    assert!(!view["models"]["validation_errors"]
        .as_array()
        .unwrap()
        .is_empty());
    let saved = save(
        &settings,
        "connections",
        view["connections"]["revision"].as_str().unwrap(),
        json!({"client_api_base_url":"http://localhost:4987"}),
    )
    .unwrap();
    assert_eq!(
        saved["connections"]["effective"]["client_api_base_url"],
        spark_storage::settings::resolve_client_api_base_url(
            &spark_common::settings::resolve_settings_with_env(
                &Default::default(),
                &spark_common::paths::ProcessEnvironment
            )
            .unwrap()
            .config_dir,
            &spark_common::paths::ProcessEnvironment,
        )
        .unwrap()
        .0
    );
    assert_eq!(saved["models"]["stored"]["llm_profile"], "missing");
    let repaired = save(
        &settings,
        "models",
        saved["models"]["revision"].as_str().unwrap(),
        json!({"provider":"codex", "model":"gpt-5.4"}),
    )
    .unwrap();
    assert_eq!(repaired["models"]["validation_errors"], json!([]));
}

#[test]
fn disabling_referenced_execution_profile_fails_validate_and_save() {
    let (_temp, settings) = fixture();
    let profile = json!({"id":"native", "label":"Native", "mode":"native", "enabled":true, "capabilities":[], "metadata":{}});
    let first = save(
        &settings,
        "execution_profiles",
        "absent",
        json!({"profiles":[profile.clone()], "default_execution_profile_id":null}),
    )
    .unwrap();
    spark_storage::ProjectRegistry::new(&settings.data_dir)
        .register_project_with_execution_profile("/project", Some("native"))
        .unwrap();
    let mut disabled = profile;
    disabled["enabled"] = json!(false);
    let request = serde_json::from_value(json!({"section":"execution_profiles", "expected_revision":first["execution_profiles"]["revision"], "value":{"profiles":[disabled], "default_execution_profile_id":null}})).unwrap();
    let path = settings.config_dir.join("spark.toml");
    let before = std::fs::read(&path).unwrap();
    assert!(
        spark_workspace::settings::validate_workspace_settings_update(&settings, &request).is_err()
    );
    assert!(
        update_workspace_settings(&settings, &shared_store(&(&settings).data_dir), request)
            .is_err()
    );
    assert_eq!(std::fs::read(path).unwrap(), before);
}

#[test]
fn invalid_section_shape_preserves_stored_value_and_can_be_replaced_independently() {
    let (_temp, settings) = fixture();
    let path = settings.config_dir.join("spark.toml");
    std::fs::create_dir_all(&settings.config_dir).unwrap();
    std::fs::write(
        &path,
        "[runtime]\nproject_roots=42\n[models]\nprovider='codex'\nmodel='gpt-5.4'\n",
    )
    .unwrap();
    let view = workspace_settings(&settings).unwrap();
    assert_eq!(view["runtime"]["stored"]["project_roots"], 42);
    assert_eq!(view["runtime"]["active_startup"]["runs_dir"], json!(null));
    assert_eq!(
        view["runtime"]["repair_defaults"]["project_roots"],
        json!([])
    );
    assert_eq!(view["models"]["effective"]["provider"], "codex");
    let repaired = save(
        &settings,
        "runtime",
        view["runtime"]["revision"].as_str().unwrap(),
        view["runtime"]["repair_defaults"].clone(),
    )
    .unwrap();
    assert_eq!(repaired["runtime"]["validation_errors"], json!([]));
    assert_eq!(repaired["models"]["stored"], view["models"]["stored"]);
}

/// One conversation store per test home, shared by every service a test
/// builds, the way one app shares its store.
#[allow(dead_code)]
fn shared_store(
    data_dir: impl AsRef<std::path::Path>,
) -> std::sync::Arc<spark_storage::ConversationStore> {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    static STORES: OnceLock<Mutex<HashMap<PathBuf, Weak<spark_storage::ConversationStore>>>> =
        OnceLock::new();
    let data_dir = data_dir.as_ref();
    let mut stores = STORES
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if let Some(store) = stores.get(data_dir).and_then(Weak::upgrade) {
        return store;
    }
    let store = spark_storage::ConversationStore::open(data_dir).expect("conversation store");
    stores.insert(data_dir.to_path_buf(), Arc::downgrade(&store));
    store
}

#[allow(dead_code)]
fn conversations(
    settings: spark_common::settings::SparkSettings,
) -> spark_workspace::WorkspaceConversationService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceConversationService::new(settings, store)
}

#[allow(dead_code)]
fn conversations_with_backend(
    settings: spark_common::settings::SparkSettings,
    backend: std::sync::Arc<dyn spark_agent_adapter::AgentTurnBackend>,
) -> spark_workspace::WorkspaceConversationService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceConversationService::new_with_agent_turn_backend(
        settings, store, backend,
    )
}

#[allow(dead_code)]
fn conversations_with_factory(
    settings: spark_common::settings::SparkSettings,
    factory: attractor_api::RuntimeHandlerRunnerFactory,
) -> spark_workspace::WorkspaceConversationService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceConversationService::new_with_runtime_handler_runner_factory(
        settings, store, factory,
    )
}

#[allow(dead_code)]
fn conversations_with_factory_and_backend(
    settings: spark_common::settings::SparkSettings,
    factory: attractor_api::RuntimeHandlerRunnerFactory,
    backend: std::sync::Arc<dyn spark_agent_adapter::AgentTurnBackend>,
) -> spark_workspace::WorkspaceConversationService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceConversationService::new_with_runtime_handler_runner_factory_and_agent_turn_backend(
        settings, store, factory, backend,
    )
}

#[allow(dead_code)]
fn missions(
    settings: spark_common::settings::SparkSettings,
) -> spark_workspace::missions::WorkspaceMissionService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::missions::WorkspaceMissionService::new(settings, store)
}

#[allow(dead_code)]
fn roles(
    settings: spark_common::settings::SparkSettings,
) -> spark_workspace::roles::WorkspaceRoleService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::roles::WorkspaceRoleService::new(settings, store)
}

#[allow(dead_code)]
fn triggers(
    settings: spark_common::settings::SparkSettings,
) -> spark_workspace::WorkspaceTriggerService {
    let store = shared_store(&settings.data_dir);
    spark_workspace::WorkspaceTriggerService::new(settings, store)
}
