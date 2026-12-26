use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use spark_storage::conversation::{STATE_DATABASE_FILE_NAME, STATE_DATABASE_SCHEMA_VERSION};
use spark_storage::{ConversationStore, StateDatabase, StorageError};

fn v19(home: &Path) -> Connection {
    drop(StateDatabase::open(home).unwrap());
    assert!(!home.join("state-backups").exists());
    let db = Connection::open(home.join(STATE_DATABASE_FILE_NAME)).unwrap();
    db.execute_batch(
        "ALTER TABLE environment_links DROP COLUMN invite_origins;
         ALTER TABLE environment_links DROP COLUMN peer_ip;
         UPDATE store_meta SET schema_version=19;",
    )
    .unwrap();
    db
}

fn v15(home: &Path) -> Connection {
    let db = v19(home);
    // Restore the previous table names. Keep committed records in the WAL
    // so a backup that just copies the main file will fail this test.
    db.execute_batch(
        "PRAGMA wal_autocheckpoint = 0;
         DROP TABLE board_bindings;
         DROP TABLE board_posts;
         DROP TABLE remote_owners;
         ALTER TABLE archived_missions RENAME TO missions;
         ALTER TABLE archived_standing_roles RENAME TO standing_roles;
         CREATE TABLE delegations_in (delegation_id TEXT PRIMARY KEY, result TEXT) WITHOUT ROWID;
         CREATE TABLE delegations_out (delegation_id TEXT PRIMARY KEY, phase TEXT) WITHOUT ROWID;
         INSERT INTO delegations_in VALUES ('in', 'result');
         INSERT INTO delegations_out VALUES ('out', 'accepted');
         INSERT INTO environment_links (environment_id, origin, label, token, created_at)
            VALUES ('peer', 'https://example.org', 'Remote', 'secret', 'time');
         INSERT INTO conversations (id, project_path, created_at, updated_at, revision, title,
            preview, running, needs_attention, launched_run_ids, metadata)
            VALUES ('c', '/p', 'time', 'time', 41, 'Saved', '', 0, 0, '[]', '{}');
         UPDATE store_meta SET schema_version = 15, generation = 'original', next_revision = 42;",
    )
    .unwrap();
    db
}

fn backups(home: &Path) -> Vec<PathBuf> {
    fs::read_dir(home.join("state-backups"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect()
}

fn assert_original(db: &Connection) {
    assert!(db
        .query_row(
            "SELECT schema_version = 15 AND generation = 'original' AND next_revision = 42
          AND (SELECT token FROM environment_links) = 'secret'
          AND (SELECT result FROM delegations_in) = 'result'
          AND (SELECT phase FROM delegations_out) = 'accepted'
          AND NOT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'remote_owners')
         FROM store_meta",
            [],
            |row| row.get::<_, bool>(0),
        )
        .unwrap());
}

#[test]
fn startup_upgrades_once_and_keeps_a_private_standalone_v15_snapshot() {
    let home = tempfile::tempdir().unwrap();
    let db = v15(home.path());
    let store = ConversationStore::open(home.path()).unwrap();
    assert_eq!(store.database().generation(), "original");
    assert!(db
        .query_row(
            "SELECT schema_version = ?1 AND next_revision = 42
          AND (SELECT token = 'secret' AND invite_origins = '[]' AND peer_ip IS NULL FROM environment_links)
          AND (SELECT title FROM conversations WHERE id = 'c') = 'Saved'
          AND (SELECT result FROM archived_delegations_in) = 'result'
          AND (SELECT phase FROM archived_delegations_out) = 'accepted'
          AND NOT EXISTS (SELECT 1 FROM remote_owners INDEXED BY remote_roster)
         FROM store_meta",
            [STATE_DATABASE_SCHEMA_VERSION],
            |row| row.get::<_, bool>(0),
        )
        .unwrap());
    drop(store);
    drop(StateDatabase::open(home.path()).unwrap());

    let files = backups(home.path());
    assert_eq!(files.len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&files[0]).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let restored = home.path().join("restored.sqlite3");
    fs::copy(&files[0], &restored).unwrap();
    assert_original(&Connection::open(restored).unwrap());
}

#[test]
fn backup_failure_stops_before_changing_the_schema() {
    let home = tempfile::tempdir().unwrap();
    let db = v15(home.path());
    fs::write(home.path().join("state-backups"), "occupied").unwrap();
    let error = StateDatabase::open_shared(home.path()).err().unwrap();
    assert!(error.to_string().contains("Could not back up"), "{error}");
    assert_original(&db);
}

#[test]
fn failed_upgrade_rolls_back_every_statement_and_preserves_the_backup_on_retry() {
    let home = tempfile::tempdir().unwrap();
    let db = v15(home.path());
    // Fail at the last statement, after both renames and the new table.
    db.execute_batch("CREATE INDEX remote_roster ON delegations_out(phase)")
        .unwrap();
    let error = ConversationStore::open(home.path()).unwrap_err();
    let backup = backups(home.path()).pop().unwrap();
    assert!(
        error
            .to_string()
            .contains(backup.file_name().unwrap().to_str().unwrap()),
        "{error}"
    );
    assert_original(&db);
    db.execute_batch("DROP INDEX remote_roster").unwrap();
    drop(StateDatabase::open_shared(home.path()).unwrap());
    assert_eq!(backups(home.path()).len(), 2);
    assert_original(&Connection::open(backup).unwrap());
}

#[test]
fn integrity_failure_rolls_back_the_schema_version_too() {
    let home = tempfile::tempdir().unwrap();
    let db = v15(home.path());
    db.execute_batch(
        "PRAGMA foreign_keys = OFF;
         INSERT INTO run_checkpoints VALUES ('missing-run', '{}');",
    )
    .unwrap();
    let error = ConversationStore::open(home.path()).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Foreign key violation in run_checkpoints"),
        "{error}"
    );
    assert_original(&db);
}

#[test]
fn standalone_open_respects_an_older_servers_home_lock() {
    let home = tempfile::tempdir().unwrap();
    let db = v15(home.path());
    let lock = fs::File::create(
        home.path()
            .join(spark_storage::conversation::SERVER_LOCK_FILE_NAME),
    )
    .unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    assert!(matches!(
        StateDatabase::open(home.path()),
        Err(StorageError::HomeLocked { .. })
    ));
    assert!(!home.path().join("state-backups").exists());
    assert_original(&db);
}

#[test]
fn v16_upgrade_preserves_records_and_pauses_only_bound_conversations() {
    let home = tempfile::tempdir().unwrap();
    let db = v19(home.path());
    db.execute_batch(r#"
        DROP TABLE board_bindings;
        DROP TABLE board_posts;
        UPDATE store_meta SET schema_version = 16, generation = 'old';
        ALTER TABLE archived_missions RENAME TO missions;
        ALTER TABLE archived_standing_roles RENAME TO standing_roles;
        INSERT INTO missions VALUES ('p','mission-one','{"project_path":"/p","source_conversation_id":"source","fields":{"title":"Exhibit","description":"Book room"}}');
        INSERT INTO standing_roles VALUES ('p','lead','{"project_path":"/p","replacement_conversation_id":"replacement","stopped_at":"then"}');
        INSERT INTO standing_roles VALUES ('p','editor','{"project_path":"/p"}');
    "#).unwrap();
    for id in [
        "mission-one",
        "mission-unrelated",
        "role-p-lead",
        "replacement",
        "role-p-editor",
    ] {
        db.execute(r#"INSERT INTO conversations (id, handle, project_path, created_at, updated_at, revision, title,
            preview, running, needs_attention, launched_run_ids, metadata)
            VALUES (?1, ?1, '/p', 'time', 'time', 1, 'Old', '', 0, 0, '[]', '{"revision":1,"model":"kept"}')"#, [id]).unwrap();
    }
    db.execute_batch("CREATE TRIGGER refuse_update BEFORE UPDATE ON conversations BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
    assert!(StateDatabase::open(home.path()).is_err());
    assert_eq!(
        db.query_row("SELECT schema_version FROM store_meta", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        16
    );
    db.execute_batch("SELECT payload FROM missions; DROP TRIGGER refuse_update;")
        .unwrap();
    let store = StateDatabase::open(home.path()).unwrap();
    assert_ne!(store.generation(), "old");
    let notices: i64 = db
        .query_row(
            "SELECT count(*) FROM turns WHERE role = 'system' AND kind = 'notice'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(notices, 3);
    let note: String = db.query_row("SELECT json_extract(payload, '$.content') FROM turns WHERE conversation_id='mission-one'", [], |r| r.get(0)).unwrap();
    assert!(note.contains("Book room"));
    assert!(note.contains("Inbox paused"));
    for (id, title) in [
        ("mission-one", "Exhibit"),
        ("replacement", "lead"),
        ("role-p-editor", "editor"),
        ("mission-unrelated", "Old"),
        ("role-p-lead", "Old"),
    ] {
        let (handle, label, metadata): (String, String, String) = db
            .query_row(
                "SELECT handle,title,metadata FROM conversations WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        let meta: serde_json::Value = serde_json::from_str(&metadata).unwrap();
        assert_eq!(label, title);
        assert_eq!(handle, id);
        assert_eq!(meta["model"], "kept");
        assert_eq!(meta["inbox_paused"] == true, title != "Old");
        if id == "mission-one" {
            assert_eq!(meta["created_by_conversation_id"], "source");
        }
    }
    assert_eq!(
        db.query_row(
            "SELECT json_extract(payload,'$.fields.description') FROM archived_missions",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        "Book room"
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM archived_standing_roles", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn v17_board_upgrade_is_atomic_and_posts_survive_reopen() {
    let home = tempfile::tempdir().unwrap();
    let db = v19(home.path());
    db.execute_batch(
        "DROP TABLE board_bindings;
         DROP TABLE board_posts;
         UPDATE store_meta SET schema_version=17, generation='saved', next_revision=42;
         INSERT INTO projects(project_id,project_path,display_name,created_at,last_opened_at)
         VALUES ('p','/project','Saved','then','then');
         CREATE INDEX board_by_topic ON projects(display_name);",
    )
    .unwrap();
    // Conflict at the final statement must roll back the table as well.
    let error = StateDatabase::open(home.path()).err().unwrap();
    assert!(error.to_string().contains("board_by_topic"), "{error}");
    assert!(db.query_row(
        "SELECT schema_version=17 AND NOT EXISTS (SELECT 1 FROM sqlite_master WHERE name='board_posts')
         AND (SELECT display_name FROM projects)='Saved' FROM store_meta", [], |r| r.get::<_,bool>(0)).unwrap());
    db.execute_batch("DROP INDEX board_by_topic").unwrap();
    let store = StateDatabase::open(home.path()).unwrap();
    assert_eq!(store.generation(), "saved");
    let topic = store
        .create_board_topic("/project", "user", "Catalogue", "Draft")
        .unwrap();
    let reply = store
        .reply_to_board_topic("/project", topic, "amber-owl", "Reviewed")
        .unwrap()
        .unwrap();
    drop(store);
    let store = StateDatabase::open(home.path()).unwrap();
    store
        .read(|r| {
            assert_eq!(r.watermark(), 41);
            let page = r.board_thread("/project", topic, None, None, 20)?.unwrap();
            assert_eq!(page["topic"]["subject"], "Catalogue");
            assert_eq!(page["replies"][0]["id"], reply);
            assert_eq!(page["replies"][0]["message"], "Reviewed");
            Ok(())
        })
        .unwrap();
    store
        .write_connection(|tx| {
            tx.execute("DELETE FROM projects", [])?;
            assert_eq!(
                tx.query_row("SELECT count(*) FROM board_posts", [], |r| r
                    .get::<_, i64>(0))?,
                0
            );
            Ok(())
        })
        .unwrap();
}

#[test]
fn v18_shared_board_upgrade_rolls_back_and_preserves_local_threads() {
    let home = tempfile::tempdir().unwrap();
    let db = v19(home.path());
    db.execute_batch(
        "DROP TABLE board_bindings;
         DROP INDEX board_by_client_post;
         ALTER TABLE board_posts DROP COLUMN client_post_id;
         UPDATE store_meta SET schema_version=18, generation='saved', next_revision=42;
         INSERT INTO projects(project_id,project_path,display_name,created_at,last_opened_at)
         VALUES ('p','/project','Saved','then','then');
         INSERT INTO board_posts(id,project_path,subject,author,created_at,message)
         VALUES (10,'/project','Catalogue','user','then','Draft');
         CREATE INDEX board_by_client_post ON projects(display_name);",
    )
    .unwrap();

    let error = StateDatabase::open(home.path()).err().unwrap();
    assert!(
        error.to_string().contains("board_by_client_post"),
        "{error}"
    );
    assert!(db
        .query_row(
            "SELECT schema_version=18
         AND NOT EXISTS (SELECT 1 FROM sqlite_master WHERE name='board_bindings')
         AND NOT EXISTS (SELECT 1 FROM pragma_table_info('board_posts') WHERE name='client_post_id')
         FROM store_meta",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap());
    // The old schema must remain writable after failure.
    db.execute_batch(
        "INSERT INTO board_posts(project_path,topic_id,author,created_at,message)
         VALUES ('/project',10,'user','later','Reviewed');
         DROP INDEX board_by_client_post;",
    )
    .unwrap();
    let store = StateDatabase::open(home.path()).unwrap();
    assert_eq!(store.generation(), "saved");
    let reply = || {
        store
            .reply_to_board_topic_once("/project", 10, "user", "Reviewed", Some("key"))
            .unwrap()
    };
    assert_eq!(reply(), Some((12, true)));
    assert_eq!(reply(), Some((12, false)));
    store
        .read(|r| {
            assert_eq!(r.watermark(), 41);
            assert_eq!(r.board_binding("/project")?, None);
            let page = r.board_thread("/project", 10, None, None, 20)?.unwrap();
            assert_eq!(page["topic"]["subject"], "Catalogue");
            assert_eq!(page["topic"]["reply_count"], 2);
            assert_eq!(page["replies"][0]["id"], 11);
            assert_eq!(page["replies"][0]["message"], "Reviewed");
            Ok(())
        })
        .unwrap();
}

#[test]
fn v19_link_upgrade_rolls_back_and_preserves_the_original_pairing() {
    let home = tempfile::tempdir().unwrap();
    let db = v19(home.path());
    db.execute_batch("INSERT INTO environment_links (environment_id,origin,label,token,cert_sha256,created_at)
        VALUES ('peer','https://192.0.2.1','Studio.local','secret',lower(hex(zeroblob(32))),'then');
        CREATE TRIGGER refuse_upgrade BEFORE UPDATE ON store_meta BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
    assert!(StateDatabase::open(home.path()).is_err());
    assert!(db.query_row("SELECT schema_version = 19 AND NOT EXISTS
        (SELECT 1 FROM pragma_table_info('environment_links') WHERE name IN ('invite_origins','peer_ip'))
        AND (SELECT token='secret' FROM environment_links) FROM store_meta",[], |row| row.get::<_, bool>(0)).unwrap());
    db.execute_batch("DROP TRIGGER refuse_upgrade").unwrap();
    drop(StateDatabase::open(home.path()).unwrap());
    assert!(db.query_row("SELECT origin='https://192.0.2.1' AND label='Studio.local' AND token='secret'
        AND cert_sha256=lower(hex(zeroblob(32))) AND created_at='then' AND invite_origins='[]' AND peer_ip IS NULL
        FROM environment_links WHERE environment_id='peer'", [], |row| row.get::<_, bool>(0)).unwrap());
}

#[test]
fn v20_recovers_direct_sends_without_promoting_inbox_deliveries() {
    let home = tempfile::tempdir().unwrap();
    drop(StateDatabase::open(home.path()).unwrap());
    let db = Connection::open(home.path().join(STATE_DATABASE_FILE_NAME)).unwrap();
    db.execute_batch(r#"
        UPDATE store_meta SET schema_version = 20, generation = 'old';
        INSERT INTO conversations(id, project_path, created_at, updated_at, revision, title,
            preview, running, needs_attention, launched_run_ids, metadata)
        VALUES ('c','/p','then','now',1,'Notes','',0,0,'[]','{"model":"kept"}');
        INSERT INTO turns(conversation_id,turn_id,role,kind,position,status,updated_at,revision,payload)
        VALUES ('c','u','user','message',0,'complete','now',1,'{"timestamp":"2026-01-01T10:00:00Z"}'),
               ('c','a','assistant','message',1,'complete','now',1,'{"timestamp":"2026-01-01T11:00:00Z"}'),
               ('c','i','user','message',2,'complete','now',1,'{"timestamp":"2026-01-03T10:00:00Z","inbox_events":[{}]}'),
               ('c','f','user','message',3,'complete','now',1,'{"timestamp":"2026-01-05T10:00:00Z","forked":true}');
        INSERT INTO segments(conversation_id,segment_id,turn_id,kind,sort_order,status,updated_at,revision,payload)
        VALUES ('c','s','a','user_message',0,'complete','now',1,'{"timestamp":"2026-01-02T10:00:00Z"}'),
               ('c','p','a','user_message',1,'complete','now',1,'{"timestamp":"2026-01-04T10:00:00Z","inbox_events":[{}]}');
        CREATE TRIGGER refuse_version BEFORE UPDATE OF schema_version ON store_meta BEGIN SELECT RAISE(ABORT,'blocked'); END;
    "#).unwrap();
    assert!(StateDatabase::open(home.path()).is_err());
    assert!(db.query_row("SELECT schema_version=20 AND generation='old' AND
        (SELECT json_type(metadata,'$.last_user_activity_at') IS NULL FROM conversations) FROM store_meta",
        [], |r| r.get::<_,bool>(0)).unwrap());
    db.execute_batch("DROP TRIGGER refuse_version").unwrap();
    let store = StateDatabase::open(home.path()).unwrap();
    assert_ne!(store.generation(), "old");
    let rows = store.read(|r| r.summaries(None)).unwrap();
    let meta = &rows[0].payload.as_ref().unwrap()["metadata"];
    assert_eq!(meta["model"], "kept");
    assert_eq!(meta["last_user_activity_at"], "2026-01-02T10:00:00Z");
}
