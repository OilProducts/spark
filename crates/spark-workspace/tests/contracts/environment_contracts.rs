//! Linked-environment discovery, transport and foreground submission.
use super::review_artifact_contracts::settings;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::environment::{EnvironmentLink, EnvironmentRepository};
use spark_workspace::{environments, WorkspaceError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

struct Home {
    _temp: tempfile::TempDir,
    settings: SparkSettings,
}
impl Home {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let settings = settings(&temp.path().canonicalize().unwrap());
        Self {
            _temp: temp,
            settings,
        }
    }
    fn environments(&self) -> EnvironmentRepository {
        EnvironmentRepository::new(&self.settings.data_dir)
    }
}

#[test]
fn dropped_acceptance_is_uncertain_and_cannot_be_resubmitted_by_the_follower() {
    use std::io::Read;
    let home = Home::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let link = EnvironmentLink {
        environment_id: "mac".into(),
        origin: format!("http://{}", listener.local_addr().unwrap()),
        label: "Mac".into(),
        cert_sha256: None,
        created_at: String::new(),
    };
    home.environments().save_link(&link, "token").unwrap();
    let peer = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0; 4096];
        let n = stream.read(&mut buf).unwrap();
        assert!(buf[..n].starts_with(b"POST /workspace/api/runs/launch "));
        drop(stream);
        listener
    });
    let store = crate::shared_store(&home.settings.data_dir);
    let err = environments::launch(
        &home.settings,
        &store,
        "mac",
        "/repo",
        None,
        None,
        json!({"flow_name":"x","summary":"s"}),
    )
    .unwrap_err();
    assert!(err.to_string().contains("confirm acceptance"), "{err}");
    let listener = peer.join().unwrap();
    environments::Follower::default().tick(&home.settings, &store);
    listener.set_nonblocking(true).unwrap();
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert!(home.environments().pending_reports().unwrap().is_empty());
}

#[test]
fn follower_still_collects_archived_remote_mission_reports_from_older_servers() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let home = Home::new();
    let store = crate::shared_store(&home.settings.data_dir);
    let repo = spark_storage::ConversationRepository::new(store.clone());
    std::fs::create_dir_all(&home.settings.project_root).unwrap();
    let project = home.settings.project_root.to_str().unwrap();
    repo.touch_conversation("owner", project).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        let body = json!({
            "target_id": "mission-old",
            "status": "closed",
            "questions": [],
            "result": {"mission_id": "mission-old", "title": "Legacy", "status": "done", "reason": "Finished"}
        })
        .to_string();
        let response = format!(
            "HTTP/1.1 200 OK\r\nX-Spark-Environment-Id: old-peer\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).unwrap();
        req
    });

    home.environments()
        .save_link(
            &EnvironmentLink {
                environment_id: "old-peer".into(),
                origin,
                label: "Old Peer".into(),
                cert_sha256: None,
                created_at: String::new(),
            },
            "peer-token",
        )
        .unwrap();
    let archived = spark_storage::environment::RemoteOwner {
        environment_id: "old-peer".into(),
        kind: "mission".into(),
        target_id: "mission-old".into(),
        project_path: "/remote/repo".into(),
        caller: "conversation:owner".into(),
        owner_conversation_id: Some("owner".into()),
    };
    repo.record_remote_launch(&archived, "", "Legacy").unwrap();

    environments::Follower::default().tick(&home.settings, &store);

    let req = server.join().unwrap();
    assert!(
        req.starts_with(
            "GET /workspace/api/missions/mission-old/report?project_path=%2Fremote%2Frepo HTTP/"
        ),
        "{req}"
    );
    assert!(home.environments().pending_reports().unwrap().is_empty());
    let events = repo.inbox_events("owner").unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "mission.closed");
    assert_eq!(events[0].payload["report"]["reason"], "Finished");
}

#[test]
fn a_proxies_project_and_flow_discovery_to_a_linked_environment() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let home = Home::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for (status, content_type, body) in [
            (200, "application/json", r#"[{"project_path":"/b/repo"}]"#),
            (200, "application/json", r#"[{"name":"ops/run"}]"#),
            (
                200,
                "application/json",
                r#"{"name":"ops/run","files":[{"name":"flow.md","content":"---\nid: run\n---\n"}]}"#,
            ),
            (
                404,
                "application/json",
                r#"{"detail":"Unknown flow: missing"}"#,
            ),
            (401, "application/json", r#"{"detail":"Unknown token."}"#),
            (403, "application/json", r#"{"detail":"Revoked token."}"#),
            (503, "application/json", r#"{"detail":"Peer is starting."}"#),
            (200, "text/plain", "all good"),
        ] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            seen.push(String::from_utf8_lossy(&buf[..n]).to_string());
            let response = format!(
                "HTTP/1.1 {status} Answer\r\nX-Spark-Environment-Id: env-b\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
        }
        seen
    });

    home.environments()
        .save_link(
            &EnvironmentLink {
                environment_id: "env-b".into(),
                origin: format!("http://127.0.0.1:{port}"),
                label: "B".into(),
                cert_sha256: None,
                created_at: String::new(),
            },
            "peer-secret",
        )
        .unwrap();

    // A flow name that would name another route is refused before any
    // request; the server sees only the three below.
    for bad in [
        ".",
        "..",
        "/../",
        "a/../b",
        "ops/./run",
        "ops//run",
        "a\\b",
        "a\u{7}b",
    ] {
        let refused = environments::link_flow_files(&home.settings, "env-b", bad, None);
        assert!(
            matches!(&refused, Err(WorkspaceError::Validation(_))),
            "{bad:?}: {refused:?}"
        );
    }
    let projects = environments::link_projects(&home.settings, "env-b").unwrap();
    assert_eq!(projects[0]["project_path"], "/b/repo");
    let flows = environments::link_flows(&home.settings, "env-b", Some("/b/repo")).unwrap();
    assert_eq!(flows[0]["name"], "ops/run");
    let files = environments::link_flow_files(
        &home.settings,
        "env-b",
        "software-development/implement-change",
        Some("/b/repo"),
    )
    .unwrap();
    assert_eq!(files["files"][0]["name"], "flow.md");

    // The peer's refusals keep their meaning; an outage or a success that is
    // not JSON is this environment's 503, naming the peer.
    let origin = format!("http://127.0.0.1:{port}");
    let flow = |name: &str| environments::link_flow_files(&home.settings, "env-b", name, None);
    match flow("missing") {
        Err(WorkspaceError::NotFound(detail)) => assert_eq!(detail, "Unknown flow: missing"),
        other => panic!("{other:?}"),
    }
    for (name, detail) in [
        ("unknown-token", "Unknown token."),
        ("revoked", "Revoked token."),
    ] {
        match flow(name) {
            Err(WorkspaceError::Forbidden(message)) => assert!(
                message.contains(detail) && message.contains("link it again"),
                "{message}"
            ),
            other => panic!("{name}: {other:?}"),
        }
    }
    match environments::link_flows(&home.settings, "env-b", None) {
        Err(WorkspaceError::ServiceUnavailable(message)) => assert!(
            message.starts_with(&origin) && message.contains("Peer is starting."),
            "{message}"
        ),
        other => panic!("{other:?}"),
    }
    match environments::link_projects(&home.settings, "env-b") {
        Err(WorkspaceError::ServiceUnavailable(message)) => assert!(
            message.starts_with(&origin)
                && message
                    .contains("/workspace/api/projects answered 200 with a body that is not JSON")
                && message.contains("all good"),
            "{message}"
        ),
        other => panic!("{other:?}"),
    }

    let seen = server.join().unwrap();
    assert!(seen[0].starts_with("GET /workspace/api/projects HTTP/"));
    assert!(seen[1].starts_with("GET /workspace/api/flows?project_path=%2Fb%2Frepo HTTP/"));
    assert!(seen[2].starts_with(
        "GET /workspace/api/flows/software-development%2Fimplement-change/files?project_path=%2Fb%2Frepo HTTP/"
    ));
    for request in &seen {
        let lower = request.to_ascii_lowercase();
        assert!(
            lower.contains("authorization: bearer peer-secret"),
            "{request}"
        );
    }

    assert!(matches!(
        environments::link_projects(&home.settings, "missing"),
        Err(WorkspaceError::NotFound(_))
    ));
}

mod tls_pinning_contracts {
    use super::*;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use spark_storage::environment::{
        ensure_environment_tls_identity, EnvironmentTlsIdentity, PROTOCOL_VERSION,
    };
    use spark_workspace::environments::LinkAddRequest;
    use std::sync::RwLock;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::TlsAcceptor;

    fn tls_acceptor(identity: &EnvironmentTlsIdentity) -> TlsAcceptor {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cert = CertificateDer::from(identity.cert_der.clone());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(identity.key_der.clone()));
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("tls versions")
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .expect("server cert");
        TlsAcceptor::from(Arc::new(config))
    }

    #[derive(Clone, Debug)]
    struct RecordedHttpRequest {
        method: String,
        path: String,
        authorization: Option<String>,
        body: Value,
    }

    struct TlsPeer {
        origin: String,
        acceptor: Arc<RwLock<TlsAcceptor>>,
        requests: Arc<Mutex<Vec<RecordedHttpRequest>>>,
        pair_code_consumed: Arc<AtomicBool>,
        shutdown: Option<tokio::sync::oneshot::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl TlsPeer {
        fn start(
            env_id: &str,
            pair_code: &str,
            issued_token: &str,
            identity: &EnvironmentTlsIdentity,
        ) -> Self {
            let acceptor = Arc::new(RwLock::new(tls_acceptor(identity)));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let pair_code_consumed = Arc::new(AtomicBool::new(false));
            let (ready_tx, ready_rx) = std::sync::mpsc::channel();
            let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel::<()>();

            let env_id = env_id.to_string();
            let pair_code = pair_code.to_string();
            let issued_token = issued_token.to_string();
            let acceptor_bg = acceptor.clone();
            let requests_bg = requests.clone();
            let consumed_bg = pair_code_consumed.clone();

            let thread = std::thread::spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("runtime");
                runtime.block_on(async move {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                        .await
                        .expect("bind");
                    let port = listener.local_addr().expect("addr").port();
                    ready_tx.send(format!("https://127.0.0.1:{port}")).unwrap();

                    loop {
                        let stream = tokio::select! {
                            _ = &mut shutdown_rx => break,
                            accepted = listener.accept() => match accepted {
                                Ok((stream, _)) => stream,
                                Err(_) => break,
                            }
                        };
                        let acceptor = acceptor_bg.read().unwrap().clone();
                        let requests = requests_bg.clone();
                        let consumed = consumed_bg.clone();
                        let env_id = env_id.clone();
                        let pair_code = pair_code.clone();
                        let issued_token = issued_token.clone();
                        tokio::spawn(async move {
                            let Ok(mut tls) = acceptor.accept(stream).await else {
                                return;
                            };
                            let mut buf = Vec::new();
                            let mut chunk = [0u8; 4096];
                            let header_end = loop {
                                match tls.read(&mut chunk).await {
                                    Ok(0) | Err(_) => return,
                                    Ok(n) => {
                                        buf.extend_from_slice(&chunk[..n]);
                                        if let Some(pos) =
                                            buf.windows(4).position(|window| window == b"\r\n\r\n")
                                        {
                                            break pos + 4;
                                        }
                                    }
                                }
                            };
                            let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
                            let mut lines = head.lines();
                            let first = lines.next().unwrap_or_default();
                            let mut parts = first.split_whitespace();
                            let method = parts.next().unwrap_or_default().to_string();
                            let path = parts.next().unwrap_or_default().to_string();
                            let mut content_length = 0usize;
                            let mut authorization = None;
                            for line in lines {
                                if let Some((name, value)) = line.split_once(':') {
                                    if name.eq_ignore_ascii_case("content-length") {
                                        content_length = value.trim().parse().unwrap_or(0);
                                    } else if name.eq_ignore_ascii_case("authorization") {
                                        authorization = Some(value.trim().to_string());
                                    }
                                }
                            }
                            while buf.len() < header_end + content_length {
                                match tls.read(&mut chunk).await {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                                }
                            }
                            let body_bytes = &buf[header_end..buf.len().min(header_end + content_length)];
                            let body_json: Value =
                                serde_json::from_slice(body_bytes).unwrap_or(Value::Null);
                            requests.lock().unwrap().push(RecordedHttpRequest {
                                method: method.clone(),
                                path: path.clone(),
                                authorization: authorization.clone(),
                                body: body_json.clone(),
                            });

                            let (status, payload) = match (method.as_str(), path.as_str()) {
                                ("GET", "/environment") => (
                                    200,
                                    json!({
                                        "environment_id": env_id,
                                        "display_name": format!("Peer {env_id}"),
                                        "protocol_version": PROTOCOL_VERSION,
                                    }),
                                ),
                                ("POST", "/environment/pair") => {
                                    let body: Value =
                                        serde_json::from_slice(body_bytes).unwrap_or_default();
                                    if body["code"].as_str() == Some(pair_code.as_str())
                                        && !consumed.swap(true, Ordering::SeqCst)
                                    {
                                        (
                                            200,
                                            json!({
                                                "environment_id": env_id,
                                                "token": issued_token,
                                            }),
                                        )
                                    } else {
                                        (403, json!({"detail": "Invalid or used pairing code."}))
                                    }
                                }
                                ("GET", "/workspace/api/projects") => {
                                    if authorization.as_deref()
                                        == Some(&format!("Bearer {issued_token}"))
                                    {
                                        (200, json!({"projects": [{"path": "/remote/proj"}]}))
                                    } else {
                                        (401, json!({"detail": "Unauthorized"}))
                                    }
                                }
                                ("POST", "/workspace/api/runs/launch")
                                    if authorization.as_deref() == Some(&format!("Bearer {issued_token}")) =>
                                {
                                    (200, json!({"run_id":"run-tls-1","ok":true}))
                                }
                                ("GET", "/workspace/api/runs/run-tls-1/report?project_path=%2Fremote%2Fproj") =>
                                {
                                    (200, json!({"target_id":"run-tls-1", "status":"completed",
                                        "questions":[], "result":{"status":"completed"}}))
                                }
                                _ => (404, json!({"detail": "Not found"})),
                            };
                            let response_body = payload.to_string();
                            let response = format!(
                                "HTTP/1.1 {status} OK\r\nX-Spark-Environment-Id: {env_id}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                                response_body.len()
                            );
                            let _ = tls.write_all(response.as_bytes()).await;
                            let _ = tls.shutdown().await;
                        });
                    }
                });
            });

            let origin = ready_rx.recv().expect("tls server origin");
            Self {
                origin,
                acceptor,
                requests,
                pair_code_consumed,
                shutdown: Some(shutdown_tx),
                thread: Some(thread),
            }
        }

        fn set_identity(&self, identity: &EnvironmentTlsIdentity) {
            *self.acceptor.write().unwrap() = tls_acceptor(identity);
        }

        fn requests(&self) -> Vec<RecordedHttpRequest> {
            self.requests.lock().unwrap().clone()
        }

        fn clear_requests(&self) {
            self.requests.lock().unwrap().clear();
        }
    }

    impl Drop for TlsPeer {
        fn drop(&mut self) {
            if let Some(tx) = self.shutdown.take() {
                let _ = tx.send(());
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn fresh_identity() -> (tempfile::TempDir, EnvironmentTlsIdentity) {
        let dir = tempfile::tempdir().expect("tempdir");
        let identity = ensure_environment_tls_identity(dir.path()).expect("tls identity");
        (dir, identity)
    }

    #[test]
    fn add_link_enforces_pin_before_pairing_and_supports_pinned_remote_launches() {
        let home = Home::new();
        let store = crate::shared_store(&home.settings.data_dir);
        let (_peer_dir, peer_id) = fresh_identity();
        let (_wrong_dir, wrong_id) = fresh_identity();
        let peer = TlsPeer::start("env-tls-b", "pair-code-once", "token-tls-b", &peer_id);

        // Reject http:// origin with cert_sha256 before making any network call.
        let http_err = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                origin: "http://127.0.0.1:9999".into(),
                expected_id: "env-tls-b".into(),
                code: "pair-code-once".into(),
                label: "B".into(),
                cert_sha256: Some(peer_id.cert_sha256.clone()),
                invite: None,
            },
        )
        .expect_err("http with pin must be rejected");
        assert!(
            matches!(http_err, WorkspaceError::Validation(_)),
            "{http_err}"
        );

        // Reject malformed cert_sha256 before making any network call.
        let bad_pin_err = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                origin: peer.origin.clone(),
                expected_id: "env-tls-b".into(),
                code: "pair-code-once".into(),
                label: "B".into(),
                cert_sha256: Some("not-a-sha256".into()),
                invite: None,
            },
        )
        .expect_err("malformed pin must be rejected");
        assert!(
            matches!(bad_pin_err, WorkspaceError::Validation(_)),
            "{bad_pin_err}"
        );
        assert!(peer.requests().is_empty());

        // Mismatched pin fails during TLS handshake BEFORE GET /environment or POST /environment/pair.
        let mismatch = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                origin: peer.origin.clone(),
                expected_id: "env-tls-b".into(),
                code: "pair-code-once".into(),
                label: "B".into(),
                cert_sha256: Some(wrong_id.cert_sha256.clone()),
                invite: None,
            },
        )
        .expect_err("mismatched pin must fail TLS handshake");
        assert!(
            matches!(mismatch, WorkspaceError::ServiceUnavailable(_)),
            "{mismatch}"
        );
        assert!(
            peer.requests().is_empty(),
            "no HTTP request may be sent before verifying the pinned certificate: {:?}",
            peer.requests()
        );
        assert!(
            !peer.pair_code_consumed.load(Ordering::SeqCst),
            "pairing code must remain unconsumed after pin mismatch"
        );

        // Matching pin (uppercase hex normalized to lowercase) succeeds with the still-unconsumed code.
        let linked = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                origin: peer.origin.clone(),
                expected_id: "env-tls-b".into(),
                code: "pair-code-once".into(),
                label: "Pinned B".into(),
                cert_sha256: Some(peer_id.cert_sha256.to_ascii_uppercase()),
                invite: None,
            },
        )
        .expect("add_link with matching pin");
        assert_eq!(
            linked.cert_sha256.as_deref(),
            Some(peer_id.cert_sha256.as_str())
        );
        assert!(peer.pair_code_consumed.load(Ordering::SeqCst));
        let stored = environments::links(&home.settings).expect("links");
        assert_eq!(stored.len(), 1);
        assert_eq!(
            stored[0].cert_sha256.as_deref(),
            Some(peer_id.cert_sha256.as_str())
        );

        // Subsequent authenticated RPCs and remote launch succeed over pinned TLS.
        peer.clear_requests();
        let projects =
            environments::link_projects(&home.settings, "env-tls-b").expect("link_projects");
        assert_eq!(projects["projects"][0]["path"], "/remote/proj");
        let seen = peer.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].path, "/workspace/api/projects");
        assert_eq!(seen[0].authorization.as_deref(), Some("Bearer token-tls-b"));

        let repo = spark_storage::ConversationRepository::new(store.clone());
        std::fs::create_dir_all(&home.settings.project_root).unwrap();
        let project = home.settings.project_root.to_str().unwrap();
        repo.touch_conversation("source", project).unwrap();
        let handle = repo.find_conversation_handle("source").unwrap().unwrap();
        let launched = environments::launch(
            &home.settings,
            &store,
            "env-tls-b",
            "/remote/proj",
            Some(&handle),
            None,
            json!({"flow_name":"ops/run","summary":"Pinned run"}),
        )
        .unwrap();
        assert_eq!(launched["run_id"], "run-tls-1");
        assert_eq!(
            peer.requests().last().unwrap().body["project_path"],
            "/remote/proj"
        );
        repo.delete_conversation("source", project).unwrap();
        assert_eq!(home.environments().pending_reports().unwrap().len(), 1);
        environments::Follower::default().tick(&home.settings, &store);
        assert!(home.environments().pending_reports().unwrap().is_empty());
    }

    #[test]
    fn tls_pins_are_isolated_per_link_and_reject_rotated_peer_certs_without_sending_token() {
        let home = Home::new();
        let store = crate::shared_store(&home.settings.data_dir);
        let (_b_dir, id_b) = fresh_identity();
        let (_c_dir, id_c) = fresh_identity();
        let (_rotated_dir, id_rotated) = fresh_identity();

        let peer_b = TlsPeer::start("env-b", "code-b", "secret-token-b", &id_b);
        let peer_c = TlsPeer::start("env-c", "code-c", "secret-token-c", &id_c);

        environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                origin: peer_b.origin.clone(),
                expected_id: "env-b".into(),
                code: "code-b".into(),
                label: "B".into(),
                cert_sha256: Some(id_b.cert_sha256.clone()),
                invite: None,
            },
        )
        .expect("link B");
        environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                origin: peer_c.origin.clone(),
                expected_id: "env-c".into(),
                code: "code-c".into(),
                label: "C".into(),
                cert_sha256: Some(id_c.cert_sha256.clone()),
                invite: None,
            },
        )
        .expect("link C");

        // Both links work initially.
        assert!(environments::link_projects(&home.settings, "env-b").is_ok());
        assert!(environments::link_projects(&home.settings, "env-c").is_ok());

        // Per-link isolation: Peer C presents Peer B's (trusted-for-B) certificate -> MUST be rejected!
        peer_c.clear_requests();
        peer_c.set_identity(&id_b);
        let err = environments::link_projects(&home.settings, "env-c")
            .expect_err("Peer B's cert must never be accepted for Peer C's link");
        assert!(
            matches!(err, WorkspaceError::ServiceUnavailable(_)),
            "{err}"
        );
        assert!(
            peer_c.requests().is_empty(),
            "bearer token must not be sent when Peer C presents Peer B's cert: {:?}",
            peer_c.requests()
        );
        // Peer B's own link still succeeds.
        assert!(environments::link_projects(&home.settings, "env-b").is_ok());

        // Rotating Peer B's TLS cert breaks subsequent link_projects and remote launch calls
        // without transmitting Peer B's bearer token.
        peer_b.clear_requests();
        peer_b.set_identity(&id_rotated);
        let err = environments::link_projects(&home.settings, "env-b")
            .expect_err("rotated cert must be rejected");
        assert!(
            matches!(err, WorkspaceError::ServiceUnavailable(_)),
            "{err}"
        );
        assert!(
            peer_b.requests().is_empty(),
            "bearer token must not be sent after peer cert rotation: {:?}",
            peer_b.requests()
        );

        assert!(environments::launch(
            &home.settings,
            &store,
            "env-b",
            "/remote/proj",
            None,
            None,
            json!({"flow_name":"ops/run","summary":"Should fail TLS"}),
        )
        .is_err());
        assert!(peer_b.requests().is_empty());
    }

    #[test]
    fn invite_encode_parse_and_redemption_enforce_pins_fallback_and_never_echo_secrets() {
        use spark_workspace::environments::{
            encode_invite, parse_invite, EnvironmentInvite, INVITE_PREFIX, INVITE_VERSION,
        };

        let home = Home::new();
        let store = crate::shared_store(&home.settings.data_dir);
        let (_b_dir, id_b) = fresh_identity();
        let (_wrong_dir, id_wrong) = fresh_identity();

        let secret_code = "super-secret-one-time-pair-code-xyz";
        let peer_b = TlsPeer::start("env-invite-b", secret_code, "token-invite-b", &id_b);

        // Bind and drop a TCP listener to obtain a guaranteed closed loopback port.
        let closed_port = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("bind ephemeral")
            .local_addr()
            .expect("addr")
            .port();
        let closed_origin = format!("https://127.0.0.1:{closed_port}");

        // 1. Encode/parse round-trip, normalization, and redaction in Debug.
        let raw_invite = encode_invite(&EnvironmentInvite {
            v: INVITE_VERSION,
            environment_id: "env-invite-b".into(),
            display_name: "Studio Mac".into(),
            cert_sha256: id_b.cert_sha256.to_ascii_uppercase(),
            code: secret_code.into(),
            origins: vec![
                format!("{closed_origin}/"),
                peer_b.origin.clone(),
                peer_b.origin.clone(),
            ],
        })
        .expect("encode invite");
        assert!(raw_invite.starts_with(INVITE_PREFIX));
        assert!(!raw_invite.starts_with("spark://"));
        assert!(!raw_invite.contains('='));

        let parsed = parse_invite(&raw_invite).expect("parse invite");
        assert_eq!(parsed.v, 1);
        assert_eq!(parsed.environment_id, "env-invite-b");
        assert_eq!(parsed.display_name, "Studio Mac");
        assert_eq!(parsed.cert_sha256, id_b.cert_sha256);
        assert_eq!(parsed.code, secret_code);
        assert_eq!(
            parsed.origins,
            vec![closed_origin.clone(), peer_b.origin.clone()]
        );
        let debug_text = format!("{parsed:?}");
        assert!(!debug_text.contains(secret_code));

        // 2. Reject invalid invite formats and http:// origins without echoing the input or secret.
        let bad_cases = [
            format!("spark://invite/{secret_code}"),
            format!("{INVITE_PREFIX}not-valid-base64!{secret_code}"),
            INVITE_PREFIX.to_string(),
        ];
        for bad in &bad_cases {
            let err = parse_invite(bad).expect_err("invalid invite must fail");
            let msg = err.to_string();
            assert!(!msg.contains(secret_code), "error leaked secret: {msg}");
            assert!(!msg.contains(bad), "error echoed invite: {msg}");
        }
        assert!(encode_invite(&EnvironmentInvite {
            v: INVITE_VERSION,
            environment_id: "env-invite-b".into(),
            display_name: "Studio Mac".into(),
            cert_sha256: id_b.cert_sha256.clone(),
            code: secret_code.into(),
            origins: vec!["http://127.0.0.1:8000".into()],
        })
        .is_err());

        // 2b. Reject oversized invites (> MAX_INVITE_BYTES) and > MAX_INVITE_ORIGINS
        // without echoing secrets or input.
        let oversized_invite = format!(
            "{INVITE_PREFIX}{}{secret_code}",
            "A".repeat(spark_workspace::environments::MAX_INVITE_BYTES + 32)
        );
        let oversized_err =
            parse_invite(&oversized_invite).expect_err("oversized invite must fail");
        let oversized_msg = oversized_err.to_string();
        assert!(matches!(oversized_err, WorkspaceError::Validation(_)));
        assert!(!oversized_msg.contains(secret_code));
        assert!(!oversized_msg.contains(&oversized_invite));

        let too_many_origins: Vec<String> = (1..=spark_workspace::environments::MAX_INVITE_ORIGINS
            + 1)
            .map(|i| format!("https://127.0.0.1:{}", 40000 + i))
            .collect();
        let too_many_err = encode_invite(&EnvironmentInvite {
            v: INVITE_VERSION,
            environment_id: "env-invite-b".into(),
            display_name: "Studio Mac".into(),
            cert_sha256: id_b.cert_sha256.clone(),
            code: secret_code.into(),
            origins: too_many_origins.clone(),
        })
        .expect_err(">8 origins must be rejected by encode_invite");
        assert!(matches!(too_many_err, WorkspaceError::Validation(_)));
        // Also ensure parse_invite rejects raw base64url JSON with >8 origins.
        let raw_too_many_json = serde_json::to_vec(&json!({
            "v": INVITE_VERSION,
            "environment_id": "env-invite-b",
            "display_name": "Studio Mac",
            "cert_sha256": id_b.cert_sha256,
            "code": secret_code,
            "origins": too_many_origins,
        }))
        .expect("json");
        let raw_too_many = format!("{INVITE_PREFIX}{}", base64url_no_pad(&raw_too_many_json));
        let raw_too_many_err =
            parse_invite(&raw_too_many).expect_err(">8 origins must be rejected by parse_invite");
        assert!(matches!(raw_too_many_err, WorkspaceError::Validation(_)));
        assert!(!raw_too_many_err.to_string().contains(secret_code));

        // 3. Reject self-linking and mixing invite with manual fields.
        let self_invite = encode_invite(&EnvironmentInvite {
            v: INVITE_VERSION,
            environment_id: store.environment_id().to_string(),
            display_name: "Self".into(),
            cert_sha256: id_b.cert_sha256.clone(),
            code: secret_code.into(),
            origins: vec![peer_b.origin.clone()],
        })
        .expect("self invite");
        let self_err = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                invite: Some(self_invite),
                ..Default::default()
            },
        )
        .expect_err("self-link must fail");
        assert!(matches!(self_err, WorkspaceError::Validation(_)));
        assert!(peer_b.requests().is_empty());

        let mixed_err = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                origin: peer_b.origin.clone(),
                invite: Some(raw_invite.clone()),
                ..Default::default()
            },
        )
        .expect_err("mixing invite and manual fields must fail");
        assert!(matches!(mixed_err, WorkspaceError::Validation(_)));

        // 4. When NO candidate matches the TLS pin, fails with security-identity error
        // without sending POST /environment/pair; pairing code stays unconsumed.
        let wrong_pin_invite = encode_invite(&EnvironmentInvite {
            v: INVITE_VERSION,
            environment_id: "env-invite-b".into(),
            display_name: "Studio Mac".into(),
            cert_sha256: id_wrong.cert_sha256.clone(),
            code: secret_code.into(),
            origins: vec![peer_b.origin.clone(), closed_origin.clone()],
        })
        .expect("wrong pin invite");
        let pin_err = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                invite: Some(wrong_pin_invite.clone()),
                ..Default::default()
            },
        )
        .expect_err("wrong pin on all reachable origins must fail");
        let pin_msg = pin_err.to_string();
        assert!(
            matches!(pin_err, WorkspaceError::Validation(_)),
            "{pin_msg}"
        );
        assert!(
            pin_msg.contains("security identity"),
            "expected security identity error: {pin_msg}"
        );
        assert!(!pin_msg.contains(secret_code));
        assert!(!pin_msg.contains(&wrong_pin_invite));
        assert!(peer_b.requests().is_empty());
        assert!(!peer_b.pair_code_consumed.load(Ordering::SeqCst));

        // 5. Wrong environment_id reported by GET /environment on all reachable origins
        // fails without pairing.
        let wrong_env_invite = encode_invite(&EnvironmentInvite {
            v: INVITE_VERSION,
            environment_id: "env-expected-different".into(),
            display_name: "Studio Mac".into(),
            cert_sha256: id_b.cert_sha256.clone(),
            code: secret_code.into(),
            origins: vec![peer_b.origin.clone()],
        })
        .expect("wrong env invite");
        let env_err = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                invite: Some(wrong_env_invite),
                ..Default::default()
            },
        )
        .expect_err("mismatched environment_id must fail");
        assert!(matches!(env_err, WorkspaceError::Validation(_)));
        assert!(env_err.to_string().contains("security identity"));
        assert!(!peer_b.pair_code_consumed.load(Ordering::SeqCst));

        // 6. All candidate origins unreachable yields clear LAN/firewall 503 error.
        let unreachable_invite = encode_invite(&EnvironmentInvite {
            v: INVITE_VERSION,
            environment_id: "env-invite-b".into(),
            display_name: "Studio Mac".into(),
            cert_sha256: id_b.cert_sha256.clone(),
            code: secret_code.into(),
            origins: vec![closed_origin.clone()],
        })
        .expect("unreachable invite");
        let net_err = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                invite: Some(unreachable_invite.clone()),
                ..Default::default()
            },
        )
        .expect_err("unreachable invite must fail");
        let net_msg = net_err.to_string();
        assert!(
            matches!(net_err, WorkspaceError::ServiceUnavailable(_)),
            "{net_msg}"
        );
        assert!(net_msg.contains("LAN") || net_msg.contains("firewall"));
        assert!(!net_msg.contains(secret_code));
        assert!(!net_msg.contains(&unreachable_invite));

        // 7. Concurrent probing succeeds when earlier candidates have a wrong TLS pin,
        // a wrong environment_id, or stall silently on TCP (blackhole), finishes well
        // within the shared deadline, never sends POST /environment/pair to mismatched
        // candidates, and sends this machine's friendly display name as peer label.
        let peer_wrong_pin =
            TlsPeer::start("env-invite-b", secret_code, "tok-wrong-pin", &id_wrong);
        let peer_wrong_env = TlsPeer::start("env-other", secret_code, "tok-wrong-env", &id_b);

        // Spawn 4 stalling TCP listeners that accept connections and hold them silent
        // (simulating multi-interface / Docker bridge blackholes). Sequential 5s probes
        // would take >20s; concurrent probing finishes almost immediately.
        let mut stall_guards = Vec::new();
        let mut stall_origins = Vec::new();
        for _ in 0..4 {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("stall listener");
            let port = listener.local_addr().expect("stall addr").port();
            stall_origins.push(format!("https://127.0.0.1:{port}"));
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = stop.clone();
            listener.set_nonblocking(true).expect("nonblocking");
            let handle = std::thread::spawn(move || {
                let mut held = Vec::new();
                while !stop_bg.load(Ordering::Relaxed) {
                    if let Ok((stream, _)) = listener.accept() {
                        held.push(stream);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            });
            stall_guards.push((stop, handle));
        }

        let mut concurrent_origins =
            vec![peer_wrong_pin.origin.clone(), peer_wrong_env.origin.clone()];
        concurrent_origins.extend(stall_origins);
        concurrent_origins.push(peer_b.origin.clone());
        let concurrent_invite = encode_invite(&EnvironmentInvite {
            v: INVITE_VERSION,
            environment_id: "env-invite-b".into(),
            display_name: "Studio Mac".into(),
            cert_sha256: id_b.cert_sha256.clone(),
            code: secret_code.into(),
            origins: concurrent_origins,
        })
        .expect("concurrent invite");

        let probe_started = std::time::Instant::now();
        let linked = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                invite: Some(concurrent_invite),
                ..Default::default()
            },
        )
        .expect("concurrent invite redemption should succeed");
        let probe_elapsed = probe_started.elapsed();
        for (stop, handle) in stall_guards {
            stop.store(true, Ordering::Relaxed);
            let _ = handle.join();
        }
        assert!(
            probe_elapsed < std::time::Duration::from_secs(4),
            "concurrent invite probing should not wait sequentially on stalling candidates ({probe_elapsed:?})"
        );
        assert_eq!(linked.environment_id, "env-invite-b");
        assert_eq!(linked.origin, peer_b.origin);
        assert_eq!(linked.label, "Studio Mac");
        assert_eq!(
            linked.cert_sha256.as_deref(),
            Some(id_b.cert_sha256.as_str())
        );
        assert!(peer_b.pair_code_consumed.load(Ordering::SeqCst));
        assert!(
            !peer_wrong_pin.pair_code_consumed.load(Ordering::SeqCst)
                && peer_wrong_pin.requests().is_empty(),
            "wrong-pin candidate must never receive any HTTP request or pair code"
        );
        assert!(
            !peer_wrong_env.pair_code_consumed.load(Ordering::SeqCst)
                && peer_wrong_env
                    .requests()
                    .iter()
                    .all(|req| req.path != "/environment/pair"),
            "wrong-env candidate must never receive POST /environment/pair"
        );
        let pair_req = peer_b
            .requests()
            .into_iter()
            .find(|req| req.method == "POST" && req.path == "/environment/pair")
            .expect("peer_b received POST /environment/pair");
        assert_eq!(
            pair_req.body["label"].as_str(),
            Some(spark_common::machine_display_name()),
            "pair label should default to the connecting machine's display name: {:?}",
            pair_req.body
        );
        assert!(
            !pair_req.body["label"]
                .as_str()
                .unwrap_or_default()
                .starts_with("Spark environment "),
            "pair label must not fall back to Spark environment <uuid>"
        );

        // 8. Reusing the already-consumed invite returns 403 Forbidden without echoing secret.
        let reused_err = environments::add_link(
            &home.settings,
            &store,
            LinkAddRequest {
                invite: Some(raw_invite.clone()),
                ..Default::default()
            },
        )
        .expect_err("reused invite must fail");
        let reused_msg = reused_err.to_string();
        assert!(
            matches!(reused_err, WorkspaceError::Forbidden(_)),
            "{reused_msg}"
        );
        assert!(reused_msg.contains("expired") || reused_msg.contains("already been used"));
        assert!(!reused_msg.contains(secret_code));
        assert!(!reused_msg.contains(&raw_invite));
    }

    fn base64url_no_pad(bytes: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let n = (u32::from(chunk[0]) << 16)
                | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
                | u32::from(*chunk.get(2).unwrap_or(&0));
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            if chunk.len() > 1 {
                out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            }
            if chunk.len() > 2 {
                out.push(TABLE[(n & 0x3f) as usize] as char);
            }
        }
        out
    }
}
