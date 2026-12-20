use spark_storage::environment::{EnvironmentLink, EnvironmentRepository};
use spark_storage::{BoardBinding, StateDatabase, StorageError};

fn boards() -> (tempfile::TempDir, StateDatabase) {
    let home = tempfile::tempdir().unwrap();
    let db = StateDatabase::open(home.path()).unwrap();
    db.write_connection(|tx| {
        tx.execute_batch(
            "INSERT INTO projects(project_id,project_path,display_name,created_at,last_opened_at)
             VALUES ('a','/a','A','then','then'), ('b','/b','B','then','then');",
        )?;
        Ok(())
    })
    .unwrap();
    (home, db)
}

#[test]
fn binding_requires_matching_project_and_survives_unlink_until_leave_or_project_removal() {
    let (home, db) = boards();
    let topic = db
        .create_board_topic("/a", "user", "Topic", "Local")
        .unwrap();
    let links = EnvironmentRepository::new(home.path());
    let binding = BoardBinding {
        environment_id: "host".into(),
        project_path: "/shared".into(),
    };
    links
        .save_link(
            &EnvironmentLink {
                environment_id: binding.environment_id.clone(),
                label: "Host".into(),
                origin: "https://host.invalid".into(),
                cert_sha256: None,
                created_at: "then".into(),
            },
            "secret",
        )
        .unwrap();
    let host = Some(&binding);
    assert!(!db.set_board_binding("/missing", None, host).unwrap());
    assert!(db.set_board_binding("/a", None, host).unwrap());
    assert!(!db.set_board_binding("/a", None, None).unwrap());
    assert!(db.set_board_binding("/a", host, host).unwrap());
    assert_eq!(db.board_binding("/b").unwrap(), None);
    assert!(links.remove_link("host").unwrap());
    drop(db);

    let db = StateDatabase::open(home.path()).unwrap();
    assert_eq!(db.board_binding("/a").unwrap().as_ref(), host);
    assert!(matches!(
        db.create_board_topic("/a", "user", "Topic", "Stale"),
        Err(StorageError::InvalidConversationInput { .. })
    ));
    assert!(matches!(
        db.reply_to_board_topic("/a", topic, "user", "Stale"),
        Err(StorageError::InvalidConversationInput { .. })
    ));
    let other = BoardBinding {
        project_path: "/other".into(),
        ..binding.clone()
    };
    assert!(db.set_board_binding("/a", host, Some(&other)).unwrap());
    assert!(!db.set_board_binding("/a", host, None).unwrap());
    assert!(db.set_board_binding("/a", Some(&other), None).unwrap());
    assert_eq!(db.board_binding("/a").unwrap(), None);
    let reply = db
        .reply_to_board_topic("/a", topic, "user", "After leaving")
        .unwrap()
        .unwrap();
    assert_eq!(reply, topic + 1);

    assert!(db.set_board_binding("/a", None, host).unwrap());
    db.write_connection(|tx| {
        tx.execute("DELETE FROM projects WHERE project_path='/a'", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(db.board_binding("/a").unwrap(), None);
}

#[test]
fn post_keys_replay_only_exact_writes_for_the_same_project_and_author() {
    let (home, db) = boards();
    let author = "owl@host";
    let post = |db: &StateDatabase, project, who, subject, body| {
        db.create_board_topic_once(project, who, subject, body, Some("key"))
    };
    let (topic, inserted) = post(&db, "/a", author, "Plan", "Draft").unwrap();
    assert!(inserted);
    drop(db);
    let db = StateDatabase::open(home.path()).unwrap();
    assert_eq!(
        post(&db, "/a", author, "Plan", "Draft").unwrap(),
        (topic, false)
    );
    assert!(matches!(
        post(&db, "/a", author, "Other", "Draft"),
        Err(StorageError::InvalidConversationInput { .. })
    ));
    assert!(matches!(
        post(&db, "/a", author, "Plan", "Changed"),
        Err(StorageError::InvalidConversationInput { .. })
    ));
    assert!(post(&db, "/b", author, "Plan", "Draft").unwrap().1);
    let (other, inserted) = post(&db, "/a", "owl@elsewhere", "Plan", "Draft").unwrap();
    assert!(inserted);

    let reply =
        |project, to, key| db.reply_to_board_topic_once(project, to, author, "Draft", Some(key));
    assert!(matches!(
        reply("/a", topic, "key"),
        Err(StorageError::InvalidConversationInput { .. })
    ));
    assert_eq!(reply("/b", topic, "reply").unwrap(), None);
    let (id, inserted) = reply("/a", topic, "reply").unwrap().unwrap();
    assert!(inserted);
    assert_eq!(reply("/a", topic, "reply").unwrap(), Some((id, false)));
    assert!(matches!(
        reply("/a", other, "reply"),
        Err(StorageError::InvalidConversationInput { .. })
    ));
    assert_eq!(reply("/a", id, "new").unwrap(), None);
    let page = db
        .read(|r| r.board_thread("/a", topic, None, None, 20))
        .unwrap()
        .unwrap();
    assert_eq!(page["topic"]["reply_count"], 1);
    assert!(!page.to_string().contains("client_post_id"));
}

#[test]
fn concurrent_retries_from_independent_connections_insert_once() {
    let (home, first) = boards();
    let second = StateDatabase::open(home.path()).unwrap();
    let start = std::sync::Barrier::new(2);
    let post = |db: &StateDatabase| {
        start.wait();
        db.create_board_topic_once("/a", "user", "Plan", "Draft", Some("key"))
            .unwrap()
    };
    let (a, b) = std::thread::scope(|scope| {
        let pending = scope.spawn(|| post(&first));
        (post(&second), pending.join().unwrap())
    });
    assert_eq!(a.0, b.0);
    assert_ne!(a.1, b.1);
}
