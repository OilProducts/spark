use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{to_bytes, Body, Bytes};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderValue, Request, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{json, Value};
use spark_agent_adapter::AgentSession;
use spark_common::settings::SparkSettings;
use spark_http::{Principal, ProxyTimeouts};
use spark_storage::environment::{EnvironmentLink, EnvironmentRepository};
use tokio::sync::oneshot;
use tower::ServiceExt;

const REMOTE: &str = "10.1.2.3:40000";
const LOCAL: &str = "127.0.0.1:40000";

/// Requests that must be refused even with a valid session cookie: a
/// remote peer, a loopback peer relaying for someone else, a request without
/// a peer, and a loopback peer whose Host, Origin or fetch metadata do not
/// name this listener from the same origin.
const UNTRUSTED: &[(Option<&str>, &[(&str, &str)])] = &[
    (Some(REMOTE), &[]),
    (Some("[2001:db8::1]:40000"), &[]),
    (Some(LOCAL), &[("x-forwarded-for", "203.0.113.9")]),
    (Some(LOCAL), &[("X-Forwarded-Proto", "https")]),
    (Some("[::1]:40000"), &[("forwarded", "for=203.0.113.9")]),
    (None, &[]),
    (Some(LOCAL), &[("host", "testserver")]),
    (Some(LOCAL), &[("host", "127.0.0.1:8001")]),
    (Some(LOCAL), &[("host", "127.0.0.1")]),
    (Some(LOCAL), &[("host", "127.0.0.2:8000")]),
    (Some(LOCAL), &[("host", "[::1]:8000")]),
    (Some(LOCAL), &[("host", "user@127.0.0.1:8000")]),
    (Some(LOCAL), &[("host", "localhost.:8000")]),
    (Some(LOCAL), &[("host", "127.0.0.1:8000, 127.0.0.1:8000")]),
    (
        Some(LOCAL),
        &[("host", "127.0.0.1:8000"), ("host", "127.0.0.1:8000")],
    ),
    (Some(LOCAL), &[("origin", "http://evil.example")]),
    (Some(LOCAL), &[("origin", "null")]),
    (Some(LOCAL), &[("origin", "https://127.0.0.1:8000")]),
    (Some(LOCAL), &[("origin", "http://127.0.0.1:8001")]),
    (Some(LOCAL), &[("origin", "http://127.0.0.1:8000/")]),
    (Some(LOCAL), &[("origin", "http://localhost:8000")]),
    (
        Some(LOCAL),
        &[
            ("origin", "http://127.0.0.1:8000"),
            ("origin", "http://127.0.0.1:8000"),
        ],
    ),
    (Some(LOCAL), &[("sec-fetch-site", "cross-site")]),
    (Some(LOCAL), &[("sec-fetch-site", "same-origin, none")]),
    (
        Some(LOCAL),
        &[("sec-fetch-site", "none"), ("sec-fetch-site", "none")],
    ),
];

/// One route of each protected kind: workspace API, owner routes, the
/// live stream, attachments, and non-exempt methods on public routes.
const PROTECTED: &[(&str, &str, Option<&str>)] = &[
    ("GET", "/workspace/api/projects", None),
    ("GET", "/workspace/api/settings", None),
    // Refused before the body is read: a local caller gets a 400 for this.
    ("POST", "/workspace/api/conversations", Some("{")),
    (
        "GET",
        "/workspace/api/live/events?include_settings=true",
        None,
    ),
    (
        "POST",
        "/workspace/api/conversations/conversation-1/attachments",
        None,
    ),
    (
        "GET",
        "/workspace/api/conversations/conversation-1/attachments/attachment-1",
        None,
    ),
    (
        "POST",
        "/workspace/api/environment/pairing-codes",
        Some("{}"),
    ),
    ("GET", "/workspace/api/environment/tokens", None),
    ("POST", "/environment/desktop-update", Some("{}")),
    ("GET", "/workspace", None),
    // Only the listed methods of the public routes are exempt.
    ("DELETE", "/environment", None),
    ("GET", "/environment/pair", None),
];

async fn browser(settings: SparkSettings) -> Router {
    let app = spark_http::build_app(settings.clone()).unwrap();
    let token = fs::read_to_string(settings.data_dir.join("runtime/owner.token")).unwrap();
    let response = send(
        &app,
        "POST",
        "/auth/session",
        Some(LOCAL),
        &[],
        Some(&json!({"token":token}).to_string()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let cookie = HeaderValue::from_str(
        response.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap(),
    )
    .unwrap();
    app.layer(axum::middleware::map_request(
        move |mut req: Request<Body>| {
            req.headers_mut().insert("cookie", cookie.clone());
            async move { req }
        },
    ))
}

#[cfg(windows)]
#[tokio::test]
async fn private_state_replaces_inherited_and_explicit_grants() {
    use spark_storage::environment::{
        ensure_environment_tls_identity, ENVIRONMENT_TLS_CERT_FILE_NAME,
        ENVIRONMENT_TLS_KEY_FILE_NAME,
    };
    let temp = tempfile::tempdir().unwrap();
    let cfg = settings(temp.path());
    let home = &cfg.data_dir;
    fs::create_dir(home).unwrap();
    let grant = |path: &Path, rights: &str| {
        assert!(spark_common::background_command("icacls.exe")
            .arg(path)
            .args(["/grant", rights])
            .status()
            .unwrap()
            .success());
    };
    grant(home, "*S-1-5-32-545:(OI)(CI)M");
    fs::create_dir(&cfg.runtime_dir).unwrap();
    grant(&cfg.runtime_dir, "*S-1-1-0:R");
    let db = home.join("state.sqlite3");
    fs::write(&db, []).unwrap();
    grant(&db, "*S-1-1-0:R");
    let journal = home.join("state.sqlite3-journal");
    fs::write(&journal, []).unwrap();
    let _app = spark_http::build_app(cfg.clone()).unwrap();
    ensure_environment_tls_identity(home).unwrap();
    let key = home.join(ENVIRONMENT_TLS_KEY_FILE_NAME);
    grant(&key, "*S-1-1-0:R");
    ensure_environment_tls_identity(home).unwrap();

    let mut paths = vec![
        cfg.runtime_dir.clone(),
        cfg.runtime_dir.join("owner.token"),
        db,
        home.join("state.sqlite3-wal"),
        home.join("state.sqlite3-shm"),
        key,
        home.join(ENVIRONMENT_TLS_CERT_FILE_NAME),
    ];
    if journal.exists() {
        paths.push(journal);
    }
    for path in paths {
        let output = spark_common::background_command("icacls.exe")
            .arg(&path)
            .output()
            .unwrap();
        let acl = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{path:?}: {acl}");
        assert_eq!(acl.matches(":(").count(), 1, "{acl}");
        assert!(!acl.contains("(I)") && acl.contains("(F)"), "{acl}");
        if path.is_dir() {
            fs::write(path.join("probe"), []).unwrap();
        } else {
            fs::File::options()
                .read(true)
                .write(true)
                .open(path)
                .unwrap();
        }
    }
}

#[tokio::test]
async fn owner_credentials_require_direct_local_access_and_rotate_on_restart() {
    let temp = tempfile::tempdir().unwrap();
    let cfg = settings(temp.path());
    let listener = crate::LISTENER.parse().unwrap();
    let (app, _, lan, url) =
        spark_http::build_served_app(cfg.clone(), listener, None, false, None, |_| Ok(())).unwrap();
    let file = cfg.data_dir.join("runtime/owner.token");
    let token = fs::read_to_string(&file).unwrap();
    assert_eq!(token.len(), 64);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(
            file.parent()
                .unwrap()
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    let auth = format!("Bearer {token}");
    let bearer = ("authorization", auth.as_str());
    let bootstrap = url.strip_prefix(&format!("http://{listener}")).unwrap();
    assert!(bootstrap.starts_with("/auth/bootstrap?token="));
    let projects = "/workspace/api/projects";
    for &(method, path, body) in PROTECTED {
        assert_eq!(
            send(&app, method, path, Some(LOCAL), &[], body)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for (method, path, headers) in [
        ("GET", projects, vec![bearer]),
        ("GET", bootstrap, vec![]),
        ("POST", "/auth/session", vec![bearer]),
    ] {
        let mut lan_request = request(method, path, Some(LOCAL), &headers, None);
        lan_request
            .extensions_mut()
            .insert(spark_http::RequirePeerToken);
        assert_eq!(
            app.clone().oneshot(lan_request).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(&app, method, path, Some(REMOTE), &headers, None)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        for header in [
            ("forwarded", "for=localhost"),
            ("x-forwarded-host", "localhost"),
            ("host", "evil.example"),
        ] {
            let mut forwarded = headers.clone();
            forwarded.push(header);
            assert_eq!(
                send(&app, method, path, Some(LOCAL), &forwarded, None)
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
    }
    assert_eq!(
        send(&app, "GET", projects, Some(LOCAL), &[bearer], None)
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        send(
            &app,
            "POST",
            "/workspace/api/conversations/remote",
            Some(LOCAL),
            &[bearer],
            None
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(
            &app,
            "GET",
            "/auth/bootstrap?token=bad",
            Some(LOCAL),
            &[],
            None
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
    let response = send(&app, "GET", bootstrap, Some(LOCAL), &[], None).await;
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    let headers = response.headers();
    assert_eq!(headers["location"], "/");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    let set_cookie = headers["set-cookie"].to_str().unwrap();
    assert!(set_cookie.ends_with("; HttpOnly; SameSite=Strict; Path=/"));
    let cookie = ("cookie", set_cookie.split(';').next().unwrap());
    assert!(cookie.1.starts_with("spark_owner_session="));
    assert!(!cookie.1.contains(&token));
    let mut lan_request = request("GET", projects, Some(LOCAL), &[cookie], None);
    lan_request
        .extensions_mut()
        .insert(spark_http::RequirePeerToken);
    assert_eq!(
        app.clone().oneshot(lan_request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&app, "GET", bootstrap, Some(LOCAL), &[], None)
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let session = "/auth/session";
    let valid = json!({"token":token}).to_string();
    let login = send(&app, "POST", session, Some(LOCAL), &[bearer], None).await;
    assert_eq!(login.status(), StatusCode::NO_CONTENT);
    assert_eq!(login.headers()["set-cookie"], set_cookie);
    for &(peer, headers) in UNTRUSTED {
        assert_eq!(
            send(&app, "POST", session, peer, headers, Some(&valid))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for bad in ["", "Basic bad", "Bearer unknown"] {
        let headers = [cookie, ("authorization", bad)];
        assert_eq!(
            send(&app, "GET", projects, Some(LOCAL), &headers, None)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            send(&app, "POST", session, Some(LOCAL), &headers, Some(&valid))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for body in [None, Some(r#"{"token":"bad"}"#)] {
        assert_eq!(
            send(&app, "POST", session, Some(LOCAL), &[], body)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for (method, path, body, expected) in [
        ("GET", projects, None, StatusCode::OK),
        (
            "GET",
            "/workspace/api/live/events?include_settings=true",
            None,
            StatusCode::OK,
        ),
        (
            "POST",
            "/workspace/api/environment/pairing-codes",
            None,
            StatusCode::OK,
        ),
        (
            "PUT",
            "/environment/sharing",
            Some(r#"{"enabled":false}"#),
            StatusCode::OK,
        ),
        (
            "POST",
            "/environment/invites",
            None,
            StatusCode::BAD_REQUEST,
        ),
    ] {
        assert_eq!(
            send(&app, method, path, Some(LOCAL), &[cookie], body)
                .await
                .status(),
            expected,
            "{path}"
        );
    }
    drop(app);
    drop(lan);
    let restarted = spark_http::build_app(cfg).unwrap();
    assert_ne!(fs::read_to_string(file).unwrap(), token);
    for credential in [cookie, bearer] {
        assert_eq!(
            send(
                &restarted,
                "GET",
                projects,
                Some(LOCAL),
                &[credential],
                None
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn untrusted_requests_cannot_use_the_owner_cookie() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = browser(settings(temp.path())).await;

    for &(peer, headers) in UNTRUSTED {
        for &(method, uri, body) in PROTECTED {
            let response = send(&app, method, uri, peer, headers, body).await;
            let status = response.status();
            assert_eq!(
                (status, json(response).await),
                (
                    StatusCode::UNAUTHORIZED,
                    json!({"detail": "Authentication is required."})
                ),
                "{method} {uri} from {peer:?} {headers:?}"
            );
        }
    }
    // Without the listener it arrived on, a request cannot name it.
    let mut unlisted = request("GET", "/workspace/api/projects", Some(LOCAL), &[], None);
    unlisted
        .extensions_mut()
        .remove::<spark_http::ListenerAddr>();
    let unlisted = app.clone().oneshot(unlisted).await.expect("response");
    assert_eq!(unlisted.status(), StatusCode::UNAUTHORIZED);
    // Nor can a request whose target names another authority or scheme.
    for uri in [
        "http://127.0.0.1:9000/workspace/api/projects",
        "https://127.0.0.1:8000/workspace/api/projects",
    ] {
        let status = send(&app, "GET", uri, Some(LOCAL), &[], None)
            .await
            .status();
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}");
    }
}

#[tokio::test]
async fn agent_principals_are_distinct_and_never_owner_or_peer() {
    let temp = tempfile::tempdir().unwrap();
    let settings = settings(temp.path());
    let app = crate::store_app_default(settings.clone());
    let projects = "/workspace/api/projects";
    let store = crate::shared_store(&settings.data_dir);
    let other_home = tempfile::tempdir().unwrap();
    let other = crate::store_app_default(self::settings(other_home.path()));
    let conversation = |id: &str| AgentSession::Conversation(id.into());
    for session in [conversation("one"), conversation("two")] {
        let secret = store.agent_tokens.token(session.clone()).unwrap();
        assert_eq!(
            store.agent_tokens.token(session.clone()).as_ref(),
            Some(&secret)
        );
        let AgentSession::Conversation(conversation_id) = session;
        let expected = Principal::Conversation { conversation_id };
        assert_eq!(
            Principal::from_agent_token(&store.agent_tokens, &secret),
            Some(expected)
        );
        assert!(EnvironmentRepository::new(&settings.data_dir)
            .token_for_secret(&secret)
            .unwrap()
            .is_none());
        let bearer = format!("Bearer {secret}");
        let headers = [("authorization", bearer.as_str())];
        assert_eq!(
            send(&app, "GET", projects, Some(LOCAL), &headers, None)
                .await
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            send(&other, "GET", projects, Some(LOCAL), &headers, None)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let mut lan = request("GET", projects, Some(LOCAL), &headers, None);
        lan.extensions_mut().insert(spark_http::RequirePeerToken);
        assert_eq!(
            app.clone().oneshot(lan).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        for (method, path, status) in [
            (
                "POST",
                "/workspace/api/conversations/remote",
                StatusCode::UNAUTHORIZED,
            ),
            (
                "POST",
                "/workspace/api/conversations/by-handle/amber-fox/messages/remote",
                StatusCode::UNAUTHORIZED,
            ),
            (
                "POST",
                "/workspace/api/environment/pairing-codes",
                StatusCode::FORBIDDEN,
            ),
            ("PUT", "/environment/sharing", StatusCode::FORBIDDEN),
            ("POST", "/environment/invites", StatusCode::FORBIDDEN),
        ] {
            assert_eq!(
                send(&app, method, path, Some(LOCAL), &headers, None)
                    .await
                    .status(),
                status,
                "{path}"
            );
        }
        let duplicate = [headers[0], headers[0]];
        assert_eq!(
            send(&app, "GET", projects, Some(LOCAL), &duplicate, None)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    for bad in ["", "Basic abc", "Bearer", "Bearer ", "Bearer unknown"] {
        assert_eq!(
            send(
                &app,
                "GET",
                projects,
                Some(LOCAL),
                &[("authorization", bad)],
                None
            )
            .await
            .status(),
            StatusCode::UNAUTHORIZED
        );
    }
}

#[tokio::test]
async fn direct_loopback_and_same_origin_requests_are_trusted() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = browser(settings(temp.path())).await;

    let same_origin: &[&[(&str, &str)]] = &[
        &[],
        &[
            ("origin", "http://127.0.0.1:8000"),
            ("sec-fetch-site", "same-origin"),
        ],
        &[("sec-fetch-site", "none")],
        &[("sec-fetch-site", "same-site")],
        &[
            ("host", "LocalHost:8000"),
            ("origin", "http://localhost:8000"),
        ],
    ];
    for peer in [
        "127.0.0.1:40000",
        "127.8.9.10:40000",
        "[::1]:40000",
        "[::ffff:127.0.0.1]:40000",
    ] {
        for headers in same_origin {
            for (method, uri, expected) in [
                ("GET", "/workspace/api/projects", StatusCode::OK),
                ("GET", "/workspace/api/environment/tokens", StatusCode::OK),
                (
                    "GET",
                    "/workspace/api/live/events?include_settings=true",
                    StatusCode::OK,
                ),
                (
                    "GET",
                    "/workspace/api/conversations/conversation-1/attachments/attachment-1",
                    StatusCode::NOT_FOUND,
                ),
            ] {
                // The live stream stays open; only its status is read.
                let status = send(&app, method, uri, Some(peer), headers, None)
                    .await
                    .status();
                assert_eq!(status, expected, "{method} {uri} from {peer} {headers:?}");
            }
        }
        // A request target naming the listener agrees with its Host.
        let absolute = send(
            &app,
            "GET",
            "http://127.0.0.1:8000/workspace/api/projects",
            Some(peer),
            &[],
            None,
        )
        .await;
        assert_eq!(absolute.status(), StatusCode::OK);
        let invalid_json = send(
            &app,
            "POST",
            "/workspace/api/conversations",
            Some(peer),
            &[],
            Some("{"),
        )
        .await;
        assert_eq!(invalid_json.status(), StatusCode::BAD_REQUEST);
        let upload = send(
            &app,
            "POST",
            "/workspace/api/conversations/conversation-1/attachments?project_path=/missing",
            Some(peer),
            &[("content-type", "application/octet-stream")],
            Some("bytes"),
        )
        .await;
        assert_ne!(upload.status(), StatusCode::UNAUTHORIZED);
        assert_ne!(upload.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
}

/// Host names the listener by its canonical address: IPv6 literals in any
/// spelling, mapped IPv4, and on a wildcard bind any loopback literal or
/// `localhost`. Origin keeps names and literal families apart.
#[tokio::test]
async fn host_and_origin_name_the_listener_by_its_canonical_address() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = browser(settings(temp.path())).await;
    let cases: &[(&str, &str, &[(&str, &str)], StatusCode)] = &[
        (
            "[::1]:8000",
            "[::1]:40000",
            &[
                ("host", "[0:0:0:0:0:0:0:1]:8000"),
                ("origin", "http://[::1]:8000"),
            ],
            StatusCode::OK,
        ),
        (
            "[::1]:8000",
            "[::1]:40000",
            &[("host", "localhost:8000")],
            StatusCode::OK,
        ),
        (
            "[::1]:8000",
            "[::1]:40000",
            &[("host", "127.0.0.1:8000")],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "[::ffff:127.0.0.1]:8000",
            "[::ffff:127.0.0.1]:40000",
            &[("host", "[::ffff:127.0.0.1]:8000")],
            StatusCode::OK,
        ),
        (
            "[::ffff:127.0.0.1]:8000",
            "[::ffff:127.0.0.1]:40000",
            &[
                ("host", "[::ffff:127.0.0.1]:8000"),
                ("origin", "http://127.0.0.1:8000"),
            ],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "127.0.0.1:8000",
            LOCAL,
            &[("host", "127.0.0.2:8000")],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "127.0.0.2:8000",
            LOCAL,
            &[("host", "127.0.0.2:8000")],
            StatusCode::OK,
        ),
        (
            "127.0.0.2:8000",
            LOCAL,
            &[("host", "localhost:8000")],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "0.0.0.0:8000",
            LOCAL,
            &[("host", "127.0.0.2:8000")],
            StatusCode::OK,
        ),
        (
            "0.0.0.0:8000",
            LOCAL,
            &[("host", "localhost:8000")],
            StatusCode::OK,
        ),
        (
            "0.0.0.0:8000",
            LOCAL,
            &[("host", "10.1.2.3:8000")],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "0.0.0.0:8000",
            REMOTE,
            &[("host", "127.0.0.1:8000")],
            StatusCode::UNAUTHORIZED,
        ),
        (
            "127.0.0.1:80",
            LOCAL,
            &[("host", "127.0.0.1"), ("origin", "http://127.0.0.1")],
            StatusCode::OK,
        ),
        (
            "127.0.0.1:80",
            LOCAL,
            &[("host", "127.0.0.1:80"), ("origin", "http://127.0.0.1")],
            StatusCode::OK,
        ),
    ];
    for &(listener, peer, headers, expected) in cases {
        let response = send_to(
            &app,
            Some(listener),
            "GET",
            "/workspace/api/projects",
            Some(peer),
            headers,
            None,
        )
        .await;
        assert_eq!(response.status(), expected, "{listener} {peer} {headers:?}");
    }
}

/// A peer at the IP the server bound, such as a local agent calling the
/// advertised non-loopback URL, needs a token like any other remote peer.
#[tokio::test]
async fn a_non_loopback_listener_requires_a_bearer_even_from_its_own_ip() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let app = crate::store_app_default(settings.clone());
    let listener = Some("10.1.2.3:8000");
    let host = [("host", "10.1.2.3:8000")];

    for peer in [REMOTE, LOCAL] {
        let refused = send_to(
            &app,
            listener,
            "GET",
            "/workspace/api/projects",
            Some(peer),
            &host,
            None,
        )
        .await;
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED, "{peer}");
    }
    let shell = send_to(&app, listener, "GET", "/", Some(REMOTE), &host, None).await;
    assert_eq!(shell.status(), StatusCode::OK);

    let secret = crate::shared_store(&settings.data_dir)
        .agent_tokens
        .token(AgentSession::Conversation("non-loopback".into()))
        .unwrap();
    let bearer = format!("Bearer {secret}");
    let authorized = [host[0], ("authorization", bearer.as_str())];
    let status = send_to(
        &app,
        listener,
        "GET",
        "/workspace/api/projects",
        Some(REMOTE),
        &authorized,
        None,
    )
    .await
    .status();
    assert_eq!(status, StatusCode::OK);
    let tokens = send(
        &app,
        "GET",
        "/workspace/api/environment/tokens",
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    assert_eq!(json(tokens).await, json!({"tokens": []}));
    let tokens = text(
        send_to(
            &app,
            listener,
            "GET",
            "/workspace/api/environment/tokens",
            Some(REMOTE),
            &authorized,
            None,
        )
        .await,
    )
    .await;
    assert!(!tokens.contains(&secret));
    let revoke = send(
        &app,
        "POST",
        "/workspace/api/environment/tokens/spark-agent/revoke",
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    assert_eq!(revoke.status(), StatusCode::NOT_FOUND);
    let still = send_to(
        &app,
        listener,
        "GET",
        "/workspace/api/projects",
        Some(REMOTE),
        &authorized,
        None,
    )
    .await;
    assert_eq!(still.status(), StatusCode::OK);
}

/// A served listener attaches itself and the peer to each request.
#[tokio::test]
async fn a_served_listener_trusts_only_requests_naming_it() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let temp = tempfile::tempdir().expect("tempdir");
    let app = browser(settings(temp.path())).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("address");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(spark_http::serve(listener, app, async {
        let _ = stopped.await;
    }));

    let own = format!("Host: {addr}\r\n");
    let other_port = format!("Host: 127.0.0.1:{}\r\n", addr.port() + 1);
    for (headers, expected) in [
        (own.clone(), "200"),
        ("Host: testserver\r\n".to_string(), "401"),
        (other_port, "401"),
        (format!("{own}Origin: http://evil.example\r\n"), "401"),
        (format!("{own}X-Forwarded-For: 203.0.113.9\r\n"), "401"),
    ] {
        let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
        let head =
            format!("GET /workspace/api/projects HTTP/1.1\r\n{headers}Connection: close\r\n\r\n");
        stream.write_all(head.as_bytes()).await.expect("write");
        let mut response = String::new();
        stream.read_to_string(&mut response).await.expect("read");
        assert!(
            response.starts_with(&format!("HTTP/1.1 {expected} ")),
            "{headers:?}: {response}"
        );
    }
    stop.send(()).expect("server running");
    server.await.expect("server task").expect("served");
}

/// A JSON body needs one JSON media type, checked before the body is read.
#[tokio::test]
async fn json_bodies_need_a_json_media_type() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = crate::store_app_default(settings(temp.path()));
    let codes = "/workspace/api/environment/pairing-codes";
    let body = Some(r#"{"label": "laptop"}"#);

    for content_type in [
        "application/json",
        "Application/JSON",
        "application/json; charset=utf-8",
        "application/json ;\tcharset=utf-8",
        r#"application/json;charset=utf-8; profile="a, b; c""#,
        "application/vnd.spark+json",
    ] {
        let status = send(
            &app,
            "POST",
            codes,
            Some(LOCAL),
            &[("content-type", content_type)],
            body,
        )
        .await
        .status();
        assert_eq!(status, StatusCode::OK, "{content_type}");
    }
    let refused: &[&[(&str, &str)]] = &[
        &[("content-type", "text/plain")],
        &[("content-type", "application/x-www-form-urlencoded")],
        &[("content-type", "text/vnd.spark+json")],
        &[("content-type", "application/json+xml")],
        &[("content-type", "application/+json")],
        &[("content-type", "application/json; charset=")],
        &[("content-type", r#"application/json; profile="a\""#)],
        &[("content-type", "application/json, text/plain")],
        &[
            ("content-type", "application/json"),
            ("content-type", "application/json"),
        ],
    ];
    for headers in refused {
        let response = send(&app, "POST", codes, Some(LOCAL), headers, body).await;
        let status = response.status();
        assert_eq!(
            (status, json(response).await),
            (
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                json!({"detail": "Expected Content-Type: application/json."})
            ),
            "{headers:?}"
        );
    }
    let mut untyped = request("POST", codes, Some(LOCAL), &[], body);
    untyped.headers_mut().remove("content-type");
    let untyped = app.clone().oneshot(untyped).await.expect("response");
    assert_eq!(untyped.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    // A JSON media type still needs a valid JSON body.
    let malformed = send(&app, "POST", codes, Some(LOCAL), &[], Some("{")).await;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
    // An empty body still asks for a code with the defaults.
    let empty = send(&app, "POST", codes, Some(LOCAL), &[], None).await;
    assert_eq!(empty.status(), StatusCode::OK);

    let pair = send(
        &app,
        "POST",
        "/environment/pair",
        Some(REMOTE),
        &[("content-type", "text/plain")],
        Some(r#"{"code": "x"}"#),
    )
    .await;
    assert_eq!(pair.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
}

#[tokio::test]
async fn public_routes_serve_untrusted_requests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let app = crate::store_app_default(settings.clone());
    let environment_id = crate::shared_store(&settings.data_dir)
        .environment_id()
        .to_string();

    for &(peer, headers) in UNTRUSTED {
        let index = send(&app, "GET", "/", peer, headers, None).await;
        assert_eq!(index.status(), StatusCode::OK);
        assert!(text(index).await.contains("environment ui"));
        let asset = send(&app, "GET", "/assets/app.js", peer, headers, None).await;
        assert_eq!(asset.status(), StatusCode::OK);
        let favicon = send(&app, "GET", "/favicon.ico", peer, headers, None).await;
        assert_eq!(favicon.status(), StatusCode::OK);
        let missing = send(&app, "GET", "/assets/missing.js", peer, headers, None).await;
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
        assert_eq!(json(missing).await, json!({"detail": "Asset not found"}));

        let descriptor = send(&app, "GET", "/environment", peer, headers, None).await;
        assert_eq!(descriptor.status(), StatusCode::OK);
        assert_eq!(
            descriptor
                .headers()
                .get("access-control-allow-origin")
                .and_then(|value| value.to_str().ok()),
            Some("*")
        );
        let descriptor = json(descriptor).await;
        assert_eq!(descriptor["environment_id"], environment_id.as_str());
        assert_eq!(
            descriptor["protocol_version"],
            spark_storage::environment::PROTOCOL_VERSION
        );
        assert_eq!(
            descriptor["ui_api_version"],
            spark_storage::environment::UI_API_VERSION
        );
        assert!(!descriptor["spark_version"]
            .as_str()
            .expect("spark version")
            .is_empty());
        assert!(!descriptor["display_name"]
            .as_str()
            .expect("display name")
            .is_empty());
    }
}

#[tokio::test]
async fn webhook_route_keeps_its_own_credentials_for_untrusted_requests() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = crate::store_app_default(settings(temp.path()));

    for &(peer, headers) in UNTRUSTED {
        let missing = send(
            &app,
            "POST",
            "/workspace/api/webhooks",
            peer,
            headers,
            Some("{}"),
        )
        .await;
        assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            json(missing).await,
            json!({"detail": "Webhook key and secret headers are required."})
        );

        let credentials = [
            headers,
            &[
                ("X-Spark-Webhook-Key", "missing-key"),
                ("X-Spark-Webhook-Secret", "secret"),
            ][..],
        ]
        .concat();
        let unknown = send(
            &app,
            "POST",
            "/workspace/api/webhooks",
            peer,
            &credentials,
            Some("{}"),
        )
        .await;
        assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            json(unknown).await,
            json!({"detail": "Unknown webhook key."})
        );
    }
}

#[tokio::test]
async fn paired_token_is_accepted_until_revoked() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let app = crate::store_app_default(settings.clone());
    let peer = "10.0.0.20:40000";

    let code = send(
        &app,
        "POST",
        "/workspace/api/environment/pairing-codes",
        Some(LOCAL),
        &[],
        Some(r#"{"label": "laptop"}"#),
    )
    .await;
    assert_eq!(code.status(), StatusCode::OK);
    let code_payload = json(code).await;
    assert_eq!(
        code_payload["environment_id"],
        crate::shared_store(&settings.data_dir).environment_id()
    );
    let code = code_payload["code"].as_str().expect("code").to_string();
    let paired = send(
        &app,
        "POST",
        "/environment/pair",
        Some(peer),
        &[],
        Some(&json!({"code": code, "label": "ignored"}).to_string()),
    )
    .await;
    assert_eq!(paired.status(), StatusCode::OK);
    let paired = json(paired).await;
    assert_eq!(
        paired["environment_id"],
        crate::shared_store(&settings.data_dir).environment_id()
    );
    assert_eq!(paired["label"], "laptop");
    let token_id = paired["token_id"].as_str().expect("token id").to_string();
    let secret = paired["token"].as_str().expect("token").to_string();
    let bearer = format!("Bearer {secret}");

    for &(peer, headers) in UNTRUSTED {
        let headers = [headers, &[("authorization", bearer.as_str())][..]].concat();
        for uri in ["/workspace/api/projects", "/workspace/api/settings"] {
            let status = send(&app, "GET", uri, peer, &headers, None).await.status();
            assert_eq!(status, StatusCode::OK, "{uri} from {peer:?} {headers:?}");
        }
    }
    for authorization in [
        "Bearer not-a-token".to_string(),
        format!("Basic {secret}"),
        "Bearer ".to_string(),
        secret.clone(),
    ] {
        let status = send(
            &app,
            "GET",
            "/workspace/api/projects",
            Some(peer),
            &[("authorization", authorization.as_str())],
            None,
        )
        .await
        .status();
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{authorization}");
    }

    let listed = send(
        &app,
        "GET",
        "/workspace/api/environment/tokens",
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    let listed = text(listed).await;
    assert!(listed.contains(&token_id));
    assert!(!listed.contains(&secret));

    let revoke_uri = format!("/workspace/api/environment/tokens/{token_id}/revoke");
    let revoked = send(&app, "POST", &revoke_uri, Some(LOCAL), &[], None).await;
    assert_eq!(revoked.status(), StatusCode::OK);
    assert_eq!(
        json(revoked).await,
        json!({"token_id": token_id, "revoked": true})
    );
    let refused = send(
        &app,
        "GET",
        "/workspace/api/projects",
        Some(peer),
        &[("authorization", bearer.as_str())],
        None,
    )
    .await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        json(refused).await,
        json!({"detail": "Authentication is required."})
    );
    // A revoked peer token must not fall back to local-owner access even over direct loopback,
    // and any relayed loopback call with an unknown bearer is also rejected.
    let local_revoked = send(
        &app,
        "GET",
        "/workspace/api/projects",
        Some(LOCAL),
        &[("authorization", bearer.as_str())],
        None,
    )
    .await;
    assert_eq!(local_revoked.status(), StatusCode::UNAUTHORIZED);
    let relayed_unknown = send(
        &app,
        "GET",
        "/workspace/api/projects",
        Some(LOCAL),
        &[
            ("authorization", "Bearer spark_peer_unknown"),
            ("forwarded", "by=spark-peer"),
        ],
        None,
    )
    .await;
    assert_eq!(relayed_unknown.status(), StatusCode::UNAUTHORIZED);
    let unknown = send(
        &app,
        "POST",
        "/workspace/api/environment/tokens/unknown/revoke",
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn bearer_peer_sees_its_current_token_and_cannot_revoke_it() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = crate::store_app_default(settings(temp.path()));
    let (self_id, self_secret) = pair_token(&app, "laptop").await;
    let (other_id, other_secret) = pair_token(&app, "ci").await;
    let bearer = format!("Bearer {self_secret}");
    let auth = [("authorization", bearer.as_str())];
    let tokens_uri = "/workspace/api/environment/tokens";
    let self_revoke = format!("/workspace/api/environment/tokens/{self_id}/revoke");
    let loopback = "127.0.0.1:40000";
    // Token ID to the listed field, whatever order tokens come in.
    let field = |listed: &Value, name: &str| {
        listed["tokens"]
            .as_array()
            .expect("tokens")
            .iter()
            .map(|token| (token["token_id"].to_string(), token[name].clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let ids = [json!(self_id).to_string(), json!(other_id).to_string()];

    // A peer paired over loopback or the bound host arrives from a local
    // address, still presenting its token.
    for peer in [REMOTE, loopback] {
        let listed = send(&app, "GET", tokens_uri, Some(peer), &auth, None).await;
        assert_eq!(listed.status(), StatusCode::OK, "{peer}");
        let listed = text(listed).await;
        assert!(!listed.contains(&self_secret) && !listed.contains(&other_secret));
        assert_eq!(
            field(&serde_json::from_str(&listed).expect("json"), "is_current"),
            BTreeMap::from([
                (ids[0].clone(), json!(true)),
                (ids[1].clone(), json!(false))
            ]),
            "{peer}"
        );

        let refused = send(&app, "POST", &self_revoke, Some(peer), &auth, None).await;
        assert_eq!(refused.status(), StatusCode::CONFLICT, "{peer}");
        assert_eq!(
            json(refused).await,
            json!({"detail": "Cannot revoke the peer token authenticating this connection."})
        );
        let still = send(&app, "GET", tokens_uri, Some(peer), &auth, None).await;
        assert_eq!(still.status(), StatusCode::OK, "{peer}");
        assert_eq!(
            field(&json(still).await, "revoked_at")[&ids[0]],
            Value::Null,
            "{peer}"
        );
    }

    // The owner's requests use a separate credential, so the owner may revoke it.
    let local = json(send(&app, "GET", tokens_uri, Some(loopback), &[], None).await).await;
    assert_eq!(
        field(&local, "is_current"),
        BTreeMap::from([
            (ids[0].clone(), json!(false)),
            (ids[1].clone(), json!(false))
        ])
    );
    let revoked = send(&app, "POST", &self_revoke, Some(loopback), &[], None).await;
    assert_eq!(revoked.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_bearer_peer_revokes_other_tokens_and_the_owner_revokes_its_token() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = crate::store_app_default(settings(temp.path()));
    let (self_id, self_secret) = pair_token(&app, "laptop").await;
    let (other_id, other_secret) = pair_token(&app, "ci").await;
    let bearer = format!("Bearer {self_secret}");
    let other_bearer = format!("Bearer {other_secret}");
    let tokens_uri = "/workspace/api/environment/tokens";

    let other_revoke = format!("/workspace/api/environment/tokens/{other_id}/revoke");
    let revoked = send(
        &app,
        "POST",
        &other_revoke,
        Some(REMOTE),
        &[("authorization", bearer.as_str())],
        None,
    )
    .await;
    assert_eq!(revoked.status(), StatusCode::OK);
    assert_eq!(
        json(revoked).await,
        json!({"token_id": other_id, "revoked": true})
    );
    let refused = send(
        &app,
        "GET",
        tokens_uri,
        Some(REMOTE),
        &[("authorization", other_bearer.as_str())],
        None,
    )
    .await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

    let self_revoke = format!("/workspace/api/environment/tokens/{self_id}/revoke");
    let revoked = send(&app, "POST", &self_revoke, Some(LOCAL), &[], None).await;
    assert_eq!(revoked.status(), StatusCode::OK);
    let refused = send(
        &app,
        "GET",
        tokens_uri,
        Some(REMOTE),
        &[("authorization", bearer.as_str())],
        None,
    )
    .await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_token_lookup_failure_is_an_error_not_local_owner_trust() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let app = crate::store_app_default(settings.clone());
    let (_, secret) = pair_token(&app, "laptop").await;
    let bearer = format!("Bearer {secret}");
    // The token lookup now fails. Dropped over SQL, not by deleting the file,
    // which Windows refuses while the live store holds it open.
    rusqlite::Connection::open(settings.data_dir.join("state.sqlite3"))
        .and_then(|connection| connection.execute_batch("DROP TABLE peer_tokens"))
        .expect("drop peer tokens");

    let response = send(
        &app,
        "GET",
        "/workspace/api/projects",
        Some("127.0.0.1:40000"),
        &[("authorization", bearer.as_str())],
        None,
    )
    .await;
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
}

/// Pairs a token labelled `label` and returns its ID and secret.
pub(super) async fn pair_token(app: &Router, label: &str) -> (String, String) {
    let code = send(
        app,
        "POST",
        "/workspace/api/environment/pairing-codes",
        Some(LOCAL),
        &[],
        Some(&json!({"label": label}).to_string()),
    )
    .await;
    let code = json(code).await["code"].as_str().expect("code").to_string();
    // A peer address no other test pairs from, under the per-peer limit.
    let paired = send(
        app,
        "POST",
        "/environment/pair",
        Some("10.0.0.50:40000"),
        &[],
        Some(&json!({"code": code}).to_string()),
    )
    .await;
    assert_eq!(paired.status(), StatusCode::OK);
    let paired = json(paired).await;
    (
        paired["token_id"].as_str().expect("token id").to_string(),
        paired["token"].as_str().expect("token").to_string(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_pairs_consume_a_code_exactly_once() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = crate::store_app_default(settings(temp.path()));
    let code = send(
        &app,
        "POST",
        "/workspace/api/environment/pairing-codes",
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    let code = json(code).await["code"].as_str().expect("code").to_string();
    let body = json!({"code": code, "label": "racer"}).to_string();

    // Under the per-peer limit of ten attempts.
    let attempts = (0..8)
        .map(|_| {
            let request = request(
                "POST",
                "/environment/pair",
                Some("10.0.0.30:40000"),
                &[],
                Some(&body),
            );
            tokio::spawn(app.clone().oneshot(request))
        })
        .collect::<Vec<_>>();
    let mut statuses = Vec::new();
    for attempt in attempts {
        statuses.push(attempt.await.expect("task").expect("response").status());
    }
    statuses.sort();
    let mut expected = vec![StatusCode::FORBIDDEN; 7];
    expected.insert(0, StatusCode::OK);
    assert_eq!(statuses, expected);

    let tokens = send(
        &app,
        "GET",
        "/workspace/api/environment/tokens",
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    assert_eq!(
        json(tokens).await["tokens"].as_array().map(Vec::len),
        Some(1)
    );
}

#[tokio::test]
async fn pairing_is_rate_limited_per_peer_and_caps_its_body() {
    let temp = tempfile::tempdir().expect("tempdir");
    let app = crate::store_app_default(settings(temp.path()));
    let wrong = r#"{"code": "wrong", "label": ""}"#;

    for _ in 0..10 {
        let response = send(
            &app,
            "POST",
            "/environment/pair",
            Some("10.0.0.40:40000"),
            &[],
            Some(wrong),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            json(response).await,
            json!({"detail": "The pairing code is unknown, used or expired."})
        );
    }
    let limited = send(
        &app,
        "POST",
        "/environment/pair",
        Some("10.0.0.40:40001"),
        &[],
        Some(wrong),
    )
    .await;
    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
    let other_peer = send(
        &app,
        "POST",
        "/environment/pair",
        Some("10.0.0.41:40000"),
        &[],
        Some(wrong),
    )
    .await;
    assert_eq!(other_peer.status(), StatusCode::FORBIDDEN);

    let oversized = format!(r#"{{"code": "{}", "label": ""}}"#, "x".repeat(8 * 1024));
    let too_large = send(
        &app,
        "POST",
        "/environment/pair",
        Some("10.0.0.42:40000"),
        &[],
        Some(&oversized),
    )
    .await;
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let malformed = send(
        &app,
        "POST",
        "/environment/pair",
        Some("10.0.0.42:40000"),
        &[],
        Some(r#"{"code": "x", "extra": true}"#),
    )
    .await;
    assert_eq!(malformed.status(), StatusCode::BAD_REQUEST);
}

/// A linked environment's project discovery route, as `env-b` answers it: each
/// request is recorded with its bearer, and sequential replies exercise error
/// mapping.
async fn discovery_peer(
    State(seen): State<Arc<Mutex<Vec<(String, Option<String>)>>>>,
    request: Request<Body>,
) -> Response {
    let bearer = request
        .headers()
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let call_index = {
        let mut seen = seen.lock().expect("seen");
        let index = seen.len();
        seen.push((request.uri().to_string(), bearer));
        index
    };
    let answer = |status: StatusCode, body: Value| (status, Json(body)).into_response();
    let detail = |status: StatusCode, detail: &str| answer(status, json!({"detail": detail}));
    let mut response = match (request.uri().path(), call_index) {
        ("/workspace/api/projects", 0) => {
            answer(StatusCode::OK, json!([{"project_path": "/b/repo"}]))
        }
        ("/workspace/api/projects", 1) => detail(StatusCode::NOT_FOUND, "Not found."),
        ("/workspace/api/projects", 2) => detail(StatusCode::UNAUTHORIZED, "Unknown token."),
        ("/workspace/api/projects", 3) => detail(StatusCode::FORBIDDEN, "Revoked token."),
        ("/workspace/api/projects", 4) => {
            detail(StatusCode::SERVICE_UNAVAILABLE, "Peer is starting.")
        }
        ("/workspace/api/projects", 5) => "all good".into_response(),
        (path, _) => detail(StatusCode::IM_A_TEAPOT, path),
    };
    response
        .headers_mut()
        .insert("x-spark-environment-id", HeaderValue::from_static("env-b"));
    response
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn linked_discovery_routes_forward_to_a_populated_peer_and_map_its_errors() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let app = crate::store_app_default(settings.clone());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let peer = serve(
        Router::new()
            .fallback(discovery_peer)
            .with_state(seen.clone()),
    )
    .await;
    link(&settings, "env-b", &peer, "stored-peer-token");
    let links = "/workspace/api/environments/links";
    let get = |uri: String| {
        let app = app.clone();
        async move { send(&app, "GET", &uri, Some(LOCAL), &[], None).await }
    };

    let projects = get(format!("{links}/env-b/projects")).await;
    assert_eq!(projects.status(), StatusCode::OK);
    assert_eq!(json(projects).await, json!([{"project_path": "/b/repo"}]));

    // Legacy flow discovery routes are retired and never reach the peer.
    for retired in [
        format!("{links}/env-b/flows?project_path=%2Fb%2Frepo"),
        format!("{links}/env-b/flows/ops/run/files"),
    ] {
        assert_eq!(
            get(retired.clone()).await.status(),
            StatusCode::NOT_FOUND,
            "{retired}"
        );
    }

    // The peer's refusals keep their meaning; its outage, or a success that
    // is not JSON, is Spark's 503 naming the peer.
    for (case, status, says) in [
        ("missing", StatusCode::NOT_FOUND, "Not found."),
        ("unknown-token", StatusCode::FORBIDDEN, "Unknown token."),
        ("revoked", StatusCode::FORBIDDEN, "Revoked token."),
        (
            "starting",
            StatusCode::SERVICE_UNAVAILABLE,
            "Peer is starting.",
        ),
        (
            "plain",
            StatusCode::SERVICE_UNAVAILABLE,
            "/workspace/api/projects answered 200 with a body that is not JSON",
        ),
    ] {
        let response = get(format!("{links}/env-b/projects")).await;
        assert_eq!(response.status(), status, "{case}");
        let detail = json(response).await["detail"]
            .as_str()
            .expect("detail")
            .to_string();
        assert!(detail.contains(says), "{case}: {detail}");
        if status == StatusCode::SERVICE_UNAVAILABLE {
            assert!(detail.starts_with(&peer), "{case}: {detail}");
        }
        if case.ends_with("token") || case == "revoked" {
            assert!(detail.contains("link it again"), "{case}: {detail}");
        }
    }

    let seen = seen.lock().expect("seen").clone();
    assert_eq!(seen.len(), 6);
    assert!(seen
        .iter()
        .all(|(target, bearer)| target == "/workspace/api/projects"
            && bearer.as_deref() == Some("Bearer stored-peer-token")));

    let missing_link = get(format!("{links}/env-missing/projects")).await;
    assert_eq!(missing_link.status(), StatusCode::NOT_FOUND);
    for uri in [
        "/workspace/api/environments/links/env-b/projects",
        "/workspace/api/environments/links/env-b/proxy/environment",
        "/workspace/api/environments/links/env-b/proxy/workspace/api/projects",
    ] {
        let remote = send(&app, "GET", uri, Some(REMOTE), &[], None).await;
        assert_eq!(remote.status(), StatusCode::UNAUTHORIZED, "{uri}");
    }
    assert_eq!(seen.len(), 6, "refused requests never reach the peer");
}

const PROXY: &str = "/workspace/api/environments/links/env-b/proxy/";

/// What the fake peer saw of one request.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    target: String,
    authorization: Option<String>,
    forwarded: Option<String>,
    link_revision: Option<String>,
    body: Vec<u8>,
}

#[derive(Clone)]
struct FakePeer {
    seen: Arc<Mutex<Vec<Seen>>>,
    /// Dropped with the live stream's body, when the proxy hangs up.
    stream_closed: Arc<Mutex<Option<oneshot::Sender<()>>>>,
}

impl FakePeer {
    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("seen").clone()
    }
}

/// A real HTTP server answering as `env-b`, linked as `env-b` from
/// `settings`' home. The receiver resolves when its live stream is dropped.
async fn fake_peer(settings: &SparkSettings) -> (FakePeer, oneshot::Receiver<()>) {
    let (closed, stream_closed) = oneshot::channel();
    let peer = FakePeer {
        seen: Default::default(),
        stream_closed: Arc::new(Mutex::new(Some(closed))),
    };
    let app = Router::new()
        .fallback(fake_peer_route)
        .with_state(peer.clone());
    let origin = serve(app).await;
    link(settings, "env-b", &origin, "stored-peer-token");
    (peer, stream_closed)
}

async fn fake_peer_route(State(peer): State<FakePeer>, request: Request<Body>) -> Response {
    use axum::http::header;
    let (parts, body) = request.into_parts();
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    };
    let (method, target) = (parts.method.to_string(), parts.uri.to_string());
    let (authorization, forwarded) = (header("authorization"), header("forwarded"));
    let path = parts.uri.path().to_string();
    let body = to_bytes(body, usize::MAX)
        .await
        .expect("peer body")
        .to_vec();
    peer.seen.lock().expect("seen").push(Seen {
        method,
        target,
        authorization,
        forwarded,
        link_revision: header("x-spark-link-revision"),
        body: body.clone(),
    });
    let page = |content_type: &'static str| {
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_DISPOSITION, "inline"),
            (header::CONTENT_SECURITY_POLICY, "default-src *"),
            (header::X_CONTENT_TYPE_OPTIONS, "sniff"),
            (header::SET_COOKIE, "session=peer"),
        ]
    };
    let typed = |content_types: &[&'static [u8]], disposition: &'static [u8]| {
        let mut response = "typed".into_response();
        let headers = response.headers_mut();
        headers.remove(header::CONTENT_TYPE);
        for value in content_types {
            headers.append(
                header::CONTENT_TYPE,
                HeaderValue::from_bytes(value).expect("type"),
            );
        }
        if !disposition.is_empty() {
            headers.insert(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_bytes(disposition).expect("disposition"),
            );
        }
        response
    };
    let chunk = |text: String| Ok::<_, std::io::Error>(Bytes::from(text));
    let mut response = match path.as_str() {
        "/environment" | "/workspace/api/anonymous" => {
            return Json(json!({"environment_id": "env-b"})).into_response()
        }
        "/workspace/api/denied" => {
            return (StatusCode::UNAUTHORIZED, Json(json!({"detail": "denied"}))).into_response()
        }
        "/workspace/api/page.html" => {
            (page("text/html; charset=utf-8"), "<p>hi</p>").into_response()
        }
        "/workspace/api/badge.svg" => (page("image/svg+xml"), "<svg/>").into_response(),
        "/workspace/api/latin1.html" => {
            let mut response = (page("text/html"), "<p>hi</p>").into_response();
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_bytes(b"text/plain, TEXT/HTML ; charset=\xe9").expect("obs-text"),
            );
            response
        }
        "/workspace/api/nbsp.html" => typed(&[b"text/html"], b"\xc2\xa0attachment"),
        "/workspace/api/named.html" => {
            typed(&[b"text/html"], br#"Attachment; filename="page.html""#)
        }
        "/workspace/api/spaced.html" => {
            typed(&[b"text/html"], br#"attachment ; filename="page.html""#)
        }
        "/workspace/api/frames" => typed(&[b"multipart/x-mixed-replace; boundary=frame"], b""),
        "/workspace/api/quoted.png" => typed(&[br#"image/png; note="a, text/html""#], b""),
        "/workspace/api/escaped.png" => {
            typed(&[br#"image/png; note="a\", text/html; b=\"c""#], b"")
        }
        "/workspace/api/listed.png" => typed(&[b"image/png, text/html"], b""),
        "/workspace/api/doubled.png" => typed(&[b"image/png", b"text/html"], b""),
        "/workspace/api/pixel.png" => (
            [(header::CONTENT_TYPE, "image/png")],
            b"\x89PNG\r\n\x1a\n".to_vec(),
        )
            .into_response(),
        "/workspace/api/echo" => (
            [
                (header::CONTENT_TYPE, "application/octet-stream"),
                (
                    header::CONTENT_DISPOSITION,
                    r#"attachment; filename="echo.bin""#,
                ),
            ],
            body,
        )
            .into_response(),
        "/workspace/api/moved" => (
            StatusCode::FOUND,
            [(header::LOCATION, "/workspace/api/projects")],
        )
            .into_response(),
        "/workspace/api/broken" => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": "peer broke"})),
        )
            .into_response(),
        "/workspace/api/silent" => std::future::pending().await,
        "/workspace/api/stalled" => Body::from_stream(async_stream::stream! {
            yield chunk("partial".into());
            std::future::pending::<()>().await;
        })
        .into_response(),
        "/workspace/api/trickle" => Body::from_stream(async_stream::stream! {
            for index in 0..15 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                yield chunk(format!("{index};"));
            }
        })
        .into_response(),
        "/workspace/api/live/events" => {
            let closed = peer.stream_closed.lock().expect("closed").take();
            let events = async_stream::stream! {
                let _closed = closed;
                yield chunk("data: first\n\n".into());
                // Silent from here: only a hang-up can end the stream soon.
                std::future::pending::<()>().await;
            };
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(events),
            )
                .into_response()
        }
        _ => Json(json!({"ok": true})).into_response(),
    };
    response
        .headers_mut()
        .insert("x-spark-environment-id", HeaderValue::from_static("env-b"));
    response
}

/// Serves `app` on a loopback port as Spark does; returns its origin.
async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let origin = spark_http::listener_url(listener.local_addr().expect("address"));
    tokio::spawn(spark_http::serve(listener, app, std::future::pending()));
    origin
}

fn link(settings: &SparkSettings, environment_id: &str, origin: &str, token: &str) {
    EnvironmentRepository::new(&settings.data_dir)
        .save_link(
            &EnvironmentLink {
                environment_id: environment_id.into(),
                origin: origin.into(),
                label: environment_id.into(),
                cert_sha256: None,
                created_at: spark_storage::environment::now(),
            },
            token,
        )
        .expect("save link");
}

async fn proxy_with(
    app: &Router,
    method: &str,
    target: &str,
    body: Vec<u8>,
    timeouts: ProxyTimeouts,
) -> Response {
    let (mut parts, _) =
        request(method, &format!("{PROXY}{target}"), Some(LOCAL), &[], None).into_parts();
    parts.extensions.insert(timeouts);
    let request = Request::from_parts(parts, Body::from(body));
    app.clone().oneshot(request).await.expect("response")
}

async fn proxy(app: &Router, target: &str) -> Response {
    proxy_with(app, "GET", target, Vec::new(), ProxyTimeouts::default()).await
}

fn header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
}

/// The proxy's own headers, on everything it answers.
#[track_caller]
fn assert_sandboxed(response: &Response) {
    assert_eq!(
        (
            header(response, "content-security-policy"),
            header(response, "x-content-type-options")
        ),
        (Some("sandbox; default-src 'none'"), Some("nosniff"))
    );
}

async fn bytes(response: Response) -> Vec<u8> {
    to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body")
        .to_vec()
}

#[tokio::test]
async fn linked_environment_proxy_forwards_raw_targets_and_refuses_unsafe_paths() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg = settings(temp.path());
    let app = crate::store_app_default(cfg.clone());
    let (peer, _) = fake_peer(&cfg).await;

    // Refused before any upstream request: other surfaces, legacy workflow/mission
    // paths, prefix look-alikes, traversal in any encoding, and bad escapes.
    for bad in [
        "",
        "assets/app.js",
        "etc/passwd",
        "attractor",
        "attractor/",
        "attractor/status",
        "attractor/runs",
        "attractor/pipelines/run-1/artifacts/notes.txt",
        "attractorx/status",
        "environmentx",
        "environment/pair",
        "workspace/apix",
        "workspace/apis/projects",
        "workspace",
        "workspace/api/flows",
        "workspace/api/definitions",
        "workspace/api/flows/team%2Fops/files",
        "workspace/api/fl%6fws",
        "workspace/api/runs",
        "workspace/api/runs/launch",
        "workspace/api/model-profiles",
        "workspace/api/missions",
        "workspace/api/roles",
        "workspace/api/playbooks",
        "workspace/api/conversations/c1/flow-run-requests",
        "workspace/api/conversations/by-handle/h/flow-run-requests",
        "workspace/api/../environment",
        "workspace/api/./projects",
        "workspace/api/%2e%2e/environment",
        "workspace/api/%2E%2E/environment",
        "workspace/api/%2e/projects",
        "workspace/api/..%2Fenvironment",
        "workspace/api/conversations/x%2F..%2F..%2Fenvironment",
        "attractor/pipelines/%2e%2e%2f%2e%2e%2fenvironment",
        "workspace/api/a%5Cb",
        "workspace/api/a%00b",
        "workspace/api/a%0Ab",
        "workspace/api/a%7Fb",
        "workspace/api/%zz",
        "workspace/api/%4",
        "workspace/api/%+1",
    ] {
        let refused = proxy(&app, bad).await;
        assert_eq!(refused.status(), StatusCode::NOT_FOUND, "{bad:?}");
        // An empty path never reaches the proxy route.
        if !bad.is_empty() {
            assert_sandboxed(&refused);
        }
    }
    let missing = send(
        &app,
        "GET",
        "/workspace/api/environments/links/env-missing/proxy/environment",
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    // A target the URL would re-encode is refused rather than altered.
    for drifting in ["workspace/api/a{b}", "workspace/api/projects?q=it's"] {
        let refused = proxy(&app, drifting).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST, "{drifting}");
    }
    // The client would send a CONNECT to the peer's authority, not the path.
    let connect = proxy_with(
        &app,
        "CONNECT",
        "workspace/api/projects",
        Vec::new(),
        ProxyTimeouts::default(),
    )
    .await;
    assert_eq!(connect.status(), StatusCode::BAD_REQUEST);
    assert_sandboxed(&connect);
    assert!(peer.seen().is_empty(), "{:?}", peer.seen());

    // The peer gets exactly the raw target: encoded slashes, `#` and `?`
    // in names, and encoded query values, unchanged.
    let targets = [
        "workspace/api/conversations/flow-run-requests",
        "workspace/api/conversations/by-handle/flow-run-requests",
        "workspace/api/conversations/conv%2F1/attachments/notes%23draft%3F.txt",
        "workspace/api/conversations/by-handle/team%2fops?project_path=%2Fsrv%2Fmy%20repo&q=a%26b%3Dc%23d",
        "workspace/api/projects?",
        "workspace/api",
        "environment",
    ];
    let caller = crate::shared_store(&cfg.data_dir)
        .agent_tokens
        .token(AgentSession::Conversation("proxy-caller".into()))
        .unwrap();
    for target in targets {
        let response = send(
            &app,
            "GET",
            &format!("{PROXY}{target}"),
            Some(LOCAL),
            &[("authorization", &format!("Bearer {caller}"))],
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "{target}");
    }
    let seen = peer.seen();
    assert_eq!(
        seen.iter()
            .map(|seen| seen.target.as_str())
            .collect::<Vec<_>>(),
        targets.map(|target| format!("/{target}"))
    );
    for seen in seen {
        assert_eq!(
            seen.authorization.as_deref(),
            Some("Bearer stored-peer-token")
        );
        assert_eq!(seen.forwarded.as_deref(), Some("by=spark-proxy"));
    }
}

#[tokio::test]
async fn linked_environment_proxy_never_sends_a_literal_fragment_over_the_wire() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let temp = tempfile::tempdir().expect("tempdir");
    let cfg = settings(temp.path());
    let origin = serve(crate::store_app_default(cfg.clone())).await;
    let (peer, _) = fake_peer(&cfg).await;
    let address = origin.trim_start_matches("http://");

    // The HTTP parser drops `#…` from the request line before routing (see
    // `allowed_proxy_path`), so the proxy cannot see it to refuse it. The
    // fragment never reaches the peer; encoded `%23` and `%3F` pass unchanged.
    for target in [
        "workspace/api/projects#../../environment",
        "workspace/api/conversations/c1/attachments/notes%23draft%3F.txt#x",
    ] {
        let mut socket = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect");
        socket
            .write_all(
                format!(
                    "GET {PROXY}{target} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .expect("request");
        let mut response = Vec::new();
        socket.read_to_end(&mut response).await.expect("response");
        assert!(
            response.starts_with(b"HTTP/1.1 200 "),
            "{}",
            String::from_utf8_lossy(&response)
        );
    }
    assert_eq!(
        peer.seen()
            .iter()
            .map(|seen| seen.target.as_str())
            .collect::<Vec<_>>(),
        [
            "/workspace/api/projects",
            "/workspace/api/conversations/c1/attachments/notes%23draft%3F.txt"
        ]
    );
}

#[tokio::test]
async fn linked_environment_proxy_keeps_methods_bodies_redirects_and_errors() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg = settings(temp.path());
    let app = crate::store_app_default(cfg.clone());
    let (peer, _) = fake_peer(&cfg).await;
    let binary = (0..=255u8).cycle().take(70_000).collect::<Vec<_>>();

    for method in ["GET", "POST", "PATCH", "PUT", "DELETE"] {
        let body = if method == "GET" {
            Vec::new()
        } else {
            binary.clone()
        };
        let response = proxy_with(
            &app,
            method,
            "workspace/api/echo",
            body.clone(),
            ProxyTimeouts::default(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK, "{method}");
        assert_eq!(
            header(&response, "content-disposition"),
            Some(r#"attachment; filename="echo.bin""#)
        );
        assert_eq!(bytes(response).await, body, "{method}");
        let seen = peer.seen().pop().expect("seen");
        assert_eq!((seen.method.as_str(), seen.body == body), (method, true));
    }

    // A redirect comes back as is; the proxy does not follow it.
    let before = peer.seen().len();
    let moved = proxy(&app, "workspace/api/moved").await;
    assert_eq!(moved.status(), StatusCode::FOUND);
    assert_eq!(peer.seen().len(), before + 1);

    let broken = proxy(&app, "workspace/api/broken").await;
    assert_eq!(broken.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(json(broken).await, json!({"detail": "peer broke"}));
}

#[tokio::test]
async fn linked_environment_proxy_sandboxes_what_the_peer_serves() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg = settings(temp.path());
    let app = crate::store_app_default(cfg.clone());
    let _peer = fake_peer(&cfg).await;

    for (target, content_type, disposition, body) in [
        (
            "workspace/api/page.html",
            &b"text/html; charset=utf-8"[..],
            Some("attachment"),
            &b"<p>hi</p>"[..],
        ),
        (
            "workspace/api/latin1.html",
            b"text/plain, TEXT/HTML ; charset=\xe9",
            Some("attachment"),
            b"<p>hi</p>",
        ),
        (
            "workspace/api/badge.svg",
            b"image/svg+xml",
            Some("attachment"),
            b"<svg/>",
        ),
        // Only a plain ASCII `attachment` followed at once by `;` or the end
        // survives on markup; anything else is replaced by the proxy's own.
        (
            "workspace/api/nbsp.html",
            b"text/html",
            Some("attachment"),
            b"typed",
        ),
        (
            "workspace/api/spaced.html",
            b"text/html",
            Some("attachment"),
            b"typed",
        ),
        (
            "workspace/api/named.html",
            b"text/html",
            Some(r#"Attachment; filename="page.html""#),
            b"typed",
        ),
        // A browser renders each part of a multipart stream by its own type.
        (
            "workspace/api/frames",
            b"multipart/x-mixed-replace; boundary=frame",
            Some("attachment"),
            b"typed",
        ),
        // A comma in a quoted parameter does not start another type; a
        // listed or repeated markup type counts.
        (
            "workspace/api/quoted.png",
            br#"image/png; note="a, text/html""#,
            None,
            b"typed",
        ),
        (
            "workspace/api/escaped.png",
            br#"image/png; note="a\", text/html; b=\"c""#,
            None,
            b"typed",
        ),
        (
            "workspace/api/listed.png",
            b"image/png, text/html",
            Some("attachment"),
            b"typed",
        ),
        (
            "workspace/api/doubled.png",
            b"image/png",
            Some("attachment"),
            b"typed",
        ),
        (
            "workspace/api/pixel.png",
            b"image/png",
            None,
            b"\x89PNG\r\n\x1a\n",
        ),
        (
            "workspace/api/projects",
            b"application/json",
            None,
            br#"{"ok":true}"#,
        ),
    ] {
        let response = proxy(&app, target).await;
        assert_eq!(response.status(), StatusCode::OK, "{target}");
        assert_eq!(
            response
                .headers()
                .get("content-type")
                .map(HeaderValue::as_bytes),
            Some(content_type),
            "{target}"
        );
        assert_eq!(
            header(&response, "content-disposition"),
            disposition,
            "{target}"
        );
        assert_sandboxed(&response);
        assert_eq!(header(&response, "set-cookie"), None);
        assert_eq!(bytes(response).await, body, "{target}");
    }
}

/// A forward proxy set in the environment never sees a linked peer's token:
/// a child test process runs the proxy with every proxy variable pointing at
/// a listener that must stay undialed.
#[tokio::test]
async fn linked_environment_proxy_ignores_ambient_forward_proxies() {
    const CHILD: &str = "SPARK_AMBIENT_PROXY_TEST";
    if std::env::var_os(CHILD).is_none() {
        let forward = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        forward.set_nonblocking(true).expect("nonblocking");
        let url = format!("http://{}", forward.local_addr().expect("address"));
        let names = [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ];
        let mut child = std::process::Command::new(std::env::current_exe().expect("executable"));
        child.env_clear();
        #[cfg(windows)]
        child
            .env("TMP", std::env::temp_dir())
            .env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
        let output = child
            .args([
                "--exact",
                "environment_auth_route_contracts::linked_environment_proxy_ignores_ambient_forward_proxies",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .envs(names.map(|name| (name, &url)))
            .output()
            .expect("child test");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            forward.accept().err().map(|error| error.kind()),
            Some(std::io::ErrorKind::WouldBlock),
            "the forward proxy was dialed"
        );
        return;
    }
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg = settings(temp.path());
    let app = crate::store_app_default(cfg.clone());
    let (peer, _) = fake_peer(&cfg).await;
    let quick = ProxyTimeouts {
        headers: Duration::from_secs(5),
        idle: Duration::from_secs(5),
    };
    let response = proxy_with(&app, "GET", "workspace/api/projects", Vec::new(), quick).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        peer.seen()
            .iter()
            .map(|seen| seen.authorization.as_deref())
            .collect::<Vec<_>>(),
        [Some("Bearer stored-peer-token")]
    );
}

#[tokio::test]
async fn linked_environment_proxy_requires_the_peer_to_answer_as_the_link() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg = settings(temp.path());
    let app = crate::store_app_default(cfg.clone());
    let _peer = fake_peer(&cfg).await;

    // The public descriptor may omit the header; a protected route may not,
    // except to refuse the token.
    let descriptor = proxy(&app, "environment").await;
    assert_eq!(descriptor.status(), StatusCode::OK);
    let anonymous = proxy(&app, "workspace/api/anonymous").await;
    assert_eq!(anonymous.status(), StatusCode::BAD_GATEWAY);
    assert_sandboxed(&anonymous);
    let anonymous = json(anonymous).await;
    assert!(anonymous["detail"]
        .as_str()
        .expect("detail")
        .contains("not the linked \"env-b\""));
    assert_eq!(anonymous["answered_as"], Value::Null);
    let denied = proxy(&app, "workspace/api/denied").await;
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

    // The same peer under another environment's link is refused.
    let origin = EnvironmentRepository::new(&cfg.data_dir)
        .link("env-b")
        .expect("link")
        .expect("env-b")
        .0
        .origin;
    link(&cfg, "env-c", &origin, "stored-peer-token");
    for target in ["workspace/api/projects", "workspace/api/environment"] {
        let swapped = send(
            &app,
            "GET",
            &format!("/workspace/api/environments/links/env-c/proxy/{target}"),
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(swapped.status(), StatusCode::BAD_GATEWAY, "{target}");
        assert_sandboxed(&swapped);
    }
}

#[tokio::test]
async fn linked_environment_proxy_times_out_silent_and_stalled_peers() {
    use futures_util::StreamExt;

    let temp = tempfile::tempdir().expect("tempdir");
    let cfg = settings(temp.path());
    let app = crate::store_app_default(cfg.clone());
    let _peer = fake_peer(&cfg).await;
    assert!(ProxyTimeouts::default().headers > spark_workspace::environments::PEER_TIMEOUT);
    let short = ProxyTimeouts {
        headers: Duration::from_millis(200),
        idle: Duration::from_millis(200),
    };

    let started = Instant::now();
    let silent = proxy_with(&app, "GET", "workspace/api/silent", Vec::new(), short).await;
    assert_eq!(silent.status(), StatusCode::GATEWAY_TIMEOUT);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_sandboxed(&silent);
    assert!(json(silent).await["detail"]
        .as_str()
        .expect("detail")
        .contains("sent no response within 200ms"));

    let stalled = proxy_with(&app, "GET", "workspace/api/stalled", Vec::new(), short).await;
    assert_eq!(stalled.status(), StatusCode::OK);
    let mut stream = stalled.into_body().into_data_stream();
    let first = stream.next().await.expect("chunk").expect("bytes");
    assert_eq!(&first[..], b"partial");
    let stalled_at = Instant::now();
    let ended = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("the stalled stream ends");
    assert!(matches!(ended, Some(Err(_)) | None), "{ended:?}");
    assert!(stalled_at.elapsed() >= short.idle);

    // Chunks closer together than the idle deadline keep the stream open
    // well past it.
    let steady = ProxyTimeouts {
        idle: Duration::from_millis(300),
        ..short
    };
    let started = Instant::now();
    let trickle = proxy_with(&app, "GET", "workspace/api/trickle", Vec::new(), steady).await;
    assert_eq!(trickle.status(), StatusCode::OK);
    let body = String::from_utf8(bytes(trickle).await).expect("utf-8");
    assert_eq!(
        body,
        (0..15).map(|index| format!("{index};")).collect::<String>()
    );
    assert!(started.elapsed() > steady.idle * 2);
}

#[tokio::test]
async fn linked_environment_proxy_checks_the_selected_pairing_before_reads() {
    use futures_util::StreamExt;

    let temp = tempfile::tempdir().unwrap();
    let cfg = settings(temp.path());
    let app = crate::store_app_default(cfg.clone());
    let (peer, _) = fake_peer(&cfg).await;
    let links = EnvironmentRepository::new(&cfg.data_dir);
    let (saved, token) = links.link("env-b").unwrap().unwrap();
    let store = crate::shared_store(&cfg.data_dir);
    let stale = saved.revision(store.environment_id(), &token);
    // Replace only the credential between selecting the link and dispatch.
    links.save_link(&saved, "replacement").unwrap();
    let current = saved.revision(store.environment_id(), "replacement");

    let read = async |path: &str, headers: &[(&str, &str)]| {
        let uri = format!("{PROXY}workspace/api/{path}");
        send(&app, "GET", &uri, Some(LOCAL), headers, None).await
    };
    let revision = "x-spark-link-revision";
    let paths = [
        "environment",
        "projects/conversations",
        "conversations/chat?project_path=/demo&before=2",
        "live/events?conversation_id=chat",
    ];
    let mut statuses = Vec::new();
    for path in paths {
        statuses.push(read(path, &[(revision, &stale)]).await.status());
    }
    assert!(
        peer.seen().is_empty(),
        "stale reads reached the peer: {statuses:?}"
    );
    assert_eq!(statuses, [StatusCode::CONFLICT; 4]);
    for headers in [
        &[(revision, "")][..],
        &[(revision, current.as_str()), (revision, &stale)],
    ] {
        assert_eq!(
            read("environment", headers).await.status(),
            StatusCode::CONFLICT
        );
    }
    assert!(peer.seen().is_empty());

    for path in paths {
        let response = read(path, &[(revision, &current)]).await;
        assert_eq!(response.status(), StatusCode::OK);
        if path.starts_with("live/events") {
            let mut stream = response.into_body().into_data_stream();
            let first = tokio::time::timeout(Duration::from_secs(5), stream.next())
                .await
                .unwrap();
            assert_eq!(first.unwrap().unwrap(), "data: first\n\n");
        }
    }
    // Older clients omit the precondition on reads.
    assert_eq!(read("environment", &[]).await.status(), StatusCode::OK);
    let seen = peer.seen();
    assert_eq!(seen.len(), paths.len() + 1);
    for request in seen {
        assert_eq!(request.authorization.as_deref(), Some("Bearer replacement"));
        assert_eq!(request.link_revision, None);
    }
}

#[tokio::test]
async fn linked_environment_proxy_streams_sse_and_hangs_up_with_the_client() {
    let temp = tempfile::tempdir().expect("tempdir");
    let cfg = settings(temp.path());
    let origin = serve(crate::store_app_default(cfg.clone())).await;
    let (peer, stream_closed) = fake_peer(&cfg).await;

    // A real HTTP client on a served Spark router: the event arrives while
    // the peer's stream is still open.
    let client = reqwest::Client::new();
    let mut sse = client
        .get(format!("{origin}{PROXY}workspace/api/live/events"))
        .header("accept", "text/event-stream")
        .send()
        .await
        .expect("connect");
    assert_eq!(sse.status(), StatusCode::OK);
    assert_eq!(
        sse.headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
    let first = tokio::time::timeout(Duration::from_secs(5), sse.chunk())
        .await
        .expect("first event")
        .expect("read")
        .expect("chunk");
    assert_eq!(&first[..], b"data: first\n\n");

    // Closing the client's socket drops the upstream connection right away,
    // though the peer has nothing more to send.
    drop((sse, client));
    tokio::time::timeout(Duration::from_secs(2), stream_closed)
        .await
        .expect("the peer's stream is dropped promptly")
        .expect_err("dropped, not sent");
    let seen = peer.seen().pop().expect("seen");
    assert_eq!(seen.target, "/workspace/api/live/events");
}

/// Pairs with `app` the way another environment would; returns the token
/// id and secret.
async fn pair(app: &Router) -> (String, String) {
    let code = send(
        app,
        "POST",
        "/workspace/api/environment/pairing-codes",
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    let code = json(code).await["code"].as_str().expect("code").to_string();
    let paired = send(
        app,
        "POST",
        "/environment/pair",
        Some(LOCAL),
        &[],
        Some(&json!({"code": code}).to_string()),
    )
    .await;
    let paired = json(paired).await;
    (
        paired["token_id"].as_str().expect("token id").to_string(),
        paired["token"].as_str().expect("token").to_string(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_desktop_updates_require_an_owner_and_a_direct_bound_link() {
    use spark_http::{DesktopUpdateAction::*, DesktopUpdateError, DesktopUpdater};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const UPDATE: &str = "/environment/desktop-update";
    let homes = [(); 2].map(|()| tempfile::tempdir().unwrap());
    let [a, b] = homes.each_ref().map(|home| settings(home.path()));
    let client = crate::store_app_default(a.clone());
    let store = crate::shared_store(&a.data_dir);
    let a_id = store.environment_id();
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let updater: DesktopUpdater = Arc::new(move |action| {
        count.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            match action {
                Status {} => Ok(json!({"current_version":"1.0.0","state":{"kind":"idle"}})),
                Check {} => Ok(
                    json!({"current_version":"1.0.0","state":{"kind":"available","version":"1.1.0"}}),
                ),
                Install {
                    expected_version,
                    force_with_active_work,
                } => match expected_version.as_str() {
                    "1.1.0" if force_with_active_work => Ok(json!({"kind":"restarting"})),
                    "1.1.0" => Ok(
                        json!({"kind":"blocked_by_active_work","active_work":{"active_sessions":2}}),
                    ),
                    "1.2.0" => Err(DesktopUpdateError::Busy),
                    "1.3.0" => Err(DesktopUpdateError::Failed),
                    _ => Err(DesktopUpdateError::StaleVersion),
                },
            }
        })
    });
    let mut target_agent = None;
    let (target, _, _, _) = spark_http::build_served_app(
        b.clone(),
        crate::LISTENER.parse().unwrap(),
        None,
        false,
        Some(updater),
        |api| {
            target_agent = api
                .tokens
                .upgrade()
                .unwrap()
                .token(AgentSession::Conversation("target".into()));
            Ok(())
        },
    )
    .unwrap();
    let b_id = spark_storage::environment::ensure_environment_id(&b.data_dir).unwrap();
    let pair_to = |cfg: &SparkSettings, id: Option<String>| {
        let peers = EnvironmentRepository::new(&cfg.data_dir);
        let (code, _) = peers.create_pairing_code("desktop").unwrap();
        peers
            .pair_environment(&code, "desktop", id)
            .unwrap()
            .unwrap()
    };
    let (peer, token) = pair_to(&b, Some(a_id.to_owned()));
    let origin = serve(target.clone()).await;
    link(&a, &b_id, &origin, &token);
    let prefix = format!("/workspace/api/environments/links/{b_id}/proxy");
    let path = format!("{prefix}{UPDATE}");
    let owner =
        |cfg: &SparkSettings| fs::read_to_string(cfg.data_dir.join("runtime/owner.token")).unwrap();
    let (a_owner, b_owner) = (owner(&a), owner(&b));
    let checked = async |response: Response, expected: StatusCode| {
        assert_sandboxed(&response);
        assert_eq!(response.status(), expected);
        let headers = response.headers().clone();
        let body = text(response).await;
        for secret in [&token, &a_owner, &b_owner] {
            assert!(!body.contains(secret));
            assert!(headers
                .values()
                .all(|v| !v.to_str().unwrap().contains(secret)));
        }
        let payload: Value = serde_json::from_str(&body).unwrap();
        if expected != StatusCode::OK {
            assert!(payload["detail"].as_str().is_some_and(|s| !s.is_empty()));
        }
        payload
    };
    let descriptor = format!("{prefix}/workspace/api/environment");
    let response = send(&client, "GET", &descriptor, Some(LOCAL), &[], None).await;
    let identity = checked(response, StatusCode::OK).await;
    assert_eq!(identity["environment_id"], b_id);
    assert_eq!(identity["desktop_updates"], true);
    for url in ["/environment", "/workspace/api/environment"] {
        let identity =
            agent_request(&target, &b_owner, "GET", url, Value::Null, StatusCode::OK).await;
        assert!(identity.get("desktop_updates").is_none());
    }

    // Even a valid peer of A must not act as A's owner through A's link to B.
    let (_, indirect) = pair_to(&a, Some(b_id.clone()));
    let (_, unbound) = pair_to(&b, None);
    let agent = store
        .agent_tokens
        .token(AgentSession::Conversation("client".into()))
        .unwrap();
    let install = |version: &str, force: bool| {
        json!({
            "environment_id":b_id, "action":"install", "expected_version":version, "force_with_active_work":force
        })
    };
    let target_agent = target_agent.unwrap();
    for (app, bearer, url) in [
        (&client, &indirect, path.as_str()),
        (&client, &agent, &path),
        (&target, &b_owner, UPDATE),
        (&target, &target_agent, UPDATE),
        (&target, &unbound, UPDATE),
    ] {
        let body = install("1.1.0", true);
        agent_request(app, bearer, "POST", url, body, StatusCode::FORBIDDEN).await;
    }
    // A has no native updater, even when reached by a bound peer.
    let headless = agent_request(
        &client,
        &indirect,
        "GET",
        "/workspace/api/environment",
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(headless.get("desktop_updates").is_none());
    agent_request(
        &client,
        &indirect,
        "POST",
        UPDATE,
        json!({"environment_id":a_id,"action":"status"}),
        StatusCode::NOT_FOUND,
    )
    .await;

    let post = async |payload: Value, expected: StatusCode| {
        let body = payload.to_string();
        let response = send(&client, "POST", &path, Some(LOCAL), &[], Some(&body)).await;
        checked(response, expected).await
    };
    let mut stale = install("1.1.0", true);
    stale["environment_id"] = json!(a_id);
    post(stale, StatusCode::CONFLICT).await;
    // A saved address now serves another identity. Even with a valid bearer,
    // the target must reject the install before the proxy checks its reply.
    link(&a, "old-id", &origin, &token);
    let old_path = path.replace(&b_id, "old-id");
    let mut moved = install("1.1.0", true);
    moved["environment_id"] = json!("old-id");
    let body = moved.to_string();
    let response = send(&client, "POST", &old_path, Some(LOCAL), &[], Some(&body)).await;
    assert_eq!(
        checked(response, StatusCode::BAD_GATEWAY).await["answered_as"],
        b_id
    );
    for bad in [
        json!({"action":"check"}),
        json!({"environment_id":b_id, "action":"unknown"}),
        json!({"environment_id":b_id, "action":"check","force_with_active_work":true}),
        json!({"environment_id":b_id, "action":"install","expected_version":"1.1.0"}),
        json!({"environment_id":b_id, "action":"install","force_with_active_work":true}),
        json!({"environment_id":b_id, "action":"install","expected_version":"1.1.0","force_with_active_work":"true"}),
        install("  ", true),
    ] {
        post(bad, StatusCode::BAD_REQUEST).await;
    }
    assert_eq!(calls.load(Ordering::Relaxed), 0);

    // Browser session and owner bearer both reach the linked updater.
    let session = send(&client, "POST", "/auth/session", Some(LOCAL), &[], None).await;
    let cookie = header(&session, "set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let status = json!({"environment_id":b_id,"action":"status"});
    let response = send(
        &client,
        "POST",
        &path,
        Some(LOCAL),
        &[("cookie", cookie)],
        Some(&status.to_string()),
    )
    .await;
    assert_eq!(
        checked(response, StatusCode::OK).await["state"]["kind"],
        "idle"
    );
    let check = post(
        json!({"environment_id":b_id,"action":"check"}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(check["state"]["version"], "1.1.0");
    for (version, expected) in [
        ("1.0.1", StatusCode::CONFLICT),
        ("1.2.0", StatusCode::CONFLICT),
        ("1.3.0", StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        post(install(version, false), expected).await;
    }
    assert_eq!(
        post(install("1.1.0", false), StatusCode::OK).await,
        json!({"kind":"blocked_by_active_work","active_work":{"active_sessions":2}})
    );
    assert_eq!(
        post(install("1.1.0", true), StatusCode::OK).await,
        json!({"kind":"restarting"})
    );
    assert!(EnvironmentRepository::new(&b.data_dir)
        .revoke_token(&peer.token_id)
        .unwrap());
    post(install("1.1.0", true), StatusCode::UNAUTHORIZED).await;
    assert_eq!(calls.load(Ordering::Relaxed), 7);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn linked_spark_environments_check_identity_and_tokens_over_loopback() {
    let homes = [(); 3].map(|()| tempfile::tempdir().expect("tempdir"));
    let [a, b, c] = homes.each_ref().map(|home| settings(home.path()));
    let [app_a, app_b, app_c] = [&a, &b, &c].map(|cfg| crate::store_app_default(cfg.clone()));
    let b_id = crate::shared_store(&b.data_dir)
        .environment_id()
        .to_string();
    let c_id = crate::shared_store(&c.data_dir)
        .environment_id()
        .to_string();
    let (b_origin, c_origin) = (serve(app_b.clone()).await, serve(app_c.clone()).await);
    let (b_token_id, b_token) = pair(&app_b).await;
    let (_, c_token) = pair(&app_c).await;
    link(&a, &b_id, &b_origin, &b_token);
    let via = |target: &str| format!("/workspace/api/environments/links/{b_id}/proxy/{target}");

    // Every response names its environment; the identity route needs a token.
    let direct = send(
        &app_b,
        "GET",
        "/workspace/api/projects",
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    assert_eq!(
        header(&direct, "x-spark-environment-id"),
        Some(b_id.as_str())
    );
    let remote = send(
        &app_b,
        "GET",
        "/workspace/api/environment",
        Some(REMOTE),
        &[],
        None,
    )
    .await;
    assert_eq!(remote.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        header(&remote, "x-spark-environment-id"),
        Some(b_id.as_str())
    );

    let identity = send(
        &app_a,
        "GET",
        &via("workspace/api/environment"),
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    assert_eq!(identity.status(), StatusCode::OK);
    let identity = json(identity).await;
    assert_eq!(identity["environment_id"], b_id.as_str());
    assert_eq!(
        identity["protocol_version"],
        spark_storage::environment::PROTOCOL_VERSION
    );
    assert_eq!(
        identity["ui_api_version"],
        spark_storage::environment::UI_API_VERSION
    );
    for field in ["display_name", "spark_version"] {
        assert!(
            !identity[field].as_str().expect(field).is_empty(),
            "{field}"
        );
    }
    // The build id is the version plus a hash of the running executable's
    // bytes, so two builds that differ in any byte announce different ids.
    let mut executable = std::hash::DefaultHasher::new();
    std::hash::Hasher::write(
        &mut executable,
        &std::fs::read(std::env::current_exe().expect("executable")).expect("read executable"),
    );
    assert_eq!(
        identity["build_id"],
        format!(
            "{}+{:016x}",
            env!("CARGO_PKG_VERSION"),
            std::hash::Hasher::finish(&executable)
        )
    );
    let projects = send(
        &app_a,
        "GET",
        &via("workspace/api/projects"),
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    assert_eq!(projects.status(), StatusCode::OK);

    // Remote Settings sees the paired token in use and cannot revoke it.
    let tokens = via("workspace/api/environment/tokens");
    let listed = send(&app_a, "GET", &tokens, Some(LOCAL), &[], None).await;
    assert_eq!(listed.status(), StatusCode::OK);
    let listed = json(listed).await;
    assert_eq!(listed["tokens"][0]["token_id"], b_token_id);
    assert_eq!(listed["tokens"][0]["is_current"], true);
    let revoke = format!("{tokens}/{b_token_id}/revoke");
    let denied = send(&app_a, "POST", &revoke, Some(LOCAL), &[], None).await;
    assert_eq!(denied.status(), StatusCode::CONFLICT);

    // Provider cancellation is safe without an active sign-in. Invalid
    // sign-in requests should reach the provider routes' JSON validation.
    for (method, path, status) in [
        ("DELETE", "claude/login", StatusCode::OK),
        ("DELETE", "codex/login", StatusCode::OK),
        (
            "POST",
            "claude/login/code",
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        ("POST", "codex/login", StatusCode::UNPROCESSABLE_ENTITY),
        ("POST", "environments/links", StatusCode::BAD_REQUEST),
    ] {
        let uri = via(&format!("workspace/api/{path}"));
        let response = send(&app_a, method, &uri, Some(LOCAL), &[], Some("{}")).await;
        assert_eq!(response.status(), status, "{method} {path}");
    }
    link(&b, &c_id, &c_origin, &c_token);
    let unlink = via(&format!("workspace/api/environments/links/{c_id}"));
    let removed = send(&app_a, "DELETE", &unlink, Some(LOCAL), &[], None).await;
    assert_eq!(removed.status(), StatusCode::OK);

    fs::create_dir_all(&b.project_root).unwrap();
    let project_path = b.project_root.to_str().unwrap();
    let registered = session_post(
        &app_a,
        &via("workspace/api/projects/register"),
        json!({"project_path": project_path}),
    )
    .await;
    assert_eq!(registered["is_favorite"], false);
    let changed = send(
        &app_a,
        "PATCH",
        &via("workspace/api/projects/state"),
        Some(LOCAL),
        &[],
        Some(&json!({"project_path": project_path, "is_favorite": true}).to_string()),
    )
    .await;
    assert_eq!(changed.status(), StatusCode::OK);
    assert_eq!(json(changed).await["is_favorite"], true);

    // Another environment now at B's link cannot answer for B.
    link(&a, &b_id, &c_origin, &c_token);
    for target in [
        "workspace/api/projects",
        "workspace/api/environment",
        "environment",
    ] {
        let swapped = send(&app_a, "GET", &via(target), Some(LOCAL), &[], None).await;
        assert_eq!(swapped.status(), StatusCode::BAD_GATEWAY, "{target}");
        let swapped = json(swapped).await;
        let detail = swapped["detail"].as_str().expect("detail").to_string();
        assert!(detail.contains(&c_id), "{detail}");
        assert_eq!(swapped["answered_as"], json!(c_id), "{target}");
    }

    // A loopback peer still checks the token the proxy relays.
    link(&a, &b_id, &b_origin, &b_token);
    let revoke = format!("/workspace/api/environment/tokens/{b_token_id}/revoke");
    let revoked = send(&app_b, "POST", &revoke, Some(LOCAL), &[], None).await;
    assert_eq!(revoked.status(), StatusCode::OK);
    let refused = send(
        &app_a,
        "GET",
        &via("workspace/api/projects"),
        Some(LOCAL),
        &[],
        None,
    )
    .await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        json(refused).await,
        json!({"detail": "Authentication is required."})
    );
}

#[tokio::test]
async fn remote_control_refuses_dot_segments_before_contacting_a_peer() {
    let temp = tempfile::tempdir().unwrap();
    let cfg = settings(temp.path());
    let app = crate::store_app_default(cfg);
    for segment in [".", "..", "%2e%2e", "a%2f..%2fb"] {
        for path in [
            format!("/workspace/api/environments/links/env-b/conversations/{segment}/request-user-input/q1/answer"),
            format!("/workspace/api/environments/links/env-b/conversations/conv-1/request-user-input/{segment}/answer"),
        ] {
            let response = send(&app, "POST", &path, Some(LOCAL), &[], Some("{}")).await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        }
    }
}

fn request(
    method: &str,
    uri: &str,
    peer: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Request<Body> {
    request_to(Some(crate::LISTENER), method, uri, peer, headers, body)
}

/// A request arriving on `listener` from `peer`, as a served app sees it.
/// It names the listener in `Host` unless `headers` give one.
fn request_to(
    listener: Option<&str>,
    method: &str,
    uri: &str,
    peer: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(listener) = listener {
        builder = builder.extension(spark_http::ListenerAddr(
            listener.parse().expect("listener"),
        ));
        if !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("host"))
        {
            builder = builder.header("host", listener);
        }
    }
    if let Some(peer) = peer {
        builder = builder.extension(ConnectInfo(peer.parse::<SocketAddr>().expect("peer")));
    }
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    if body.is_some()
        && !headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("content-type"))
    {
        builder = builder.header("content-type", "application/json");
    }
    builder
        .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
        .expect("request")
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
    peer: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Response {
    send_to(app, Some(crate::LISTENER), method, uri, peer, headers, body).await
}

async fn send_to(
    app: &Router,
    listener: Option<&str>,
    method: &str,
    uri: &str,
    peer: Option<&str>,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Response {
    app.clone()
        .oneshot(request_to(listener, method, uri, peer, headers, body))
        .await
        .expect("response")
}

async fn text(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    String::from_utf8(bytes.to_vec()).expect("utf-8 body")
}

async fn json(response: Response) -> Value {
    serde_json::from_str(&text(response).await).expect("json body")
}

fn settings(root: &Path) -> SparkSettings {
    crate::isolate_home();
    let ui_dir = root.join("ui");
    fs::create_dir_all(ui_dir.join("assets")).expect("ui assets");
    fs::write(ui_dir.join("index.html"), "<main>environment ui</main>\n").expect("index");
    fs::write(ui_dir.join("assets/app.js"), "// app\n").expect("script");
    fs::write(ui_dir.join("assets/spark-app-icon.png"), b"icon").expect("icon");
    SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        agents: Default::default(),
        project_root: root.join("project"),
        data_dir: root.join("spark-home"),
        config_dir: root.join("spark-home/config"),
        runtime_dir: root.join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: Some(ui_dir),
        project_roots: Vec::<PathBuf>::new(),
    }
}

mod tls_proxy_pinning_contracts {
    use super::*;
    use hyper_util::rt::TokioIo;
    use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use spark_storage::environment::{ensure_environment_tls_identity, EnvironmentTlsIdentity};
    use std::sync::RwLock;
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

    struct TlsAppServer {
        origin: String,
        acceptor: Arc<RwLock<TlsAcceptor>>,
        seen_paths: Arc<Mutex<Vec<String>>>,
        shutdown: Option<oneshot::Sender<()>>,
    }

    impl TlsAppServer {
        async fn start(app: Router, identity: &EnvironmentTlsIdentity) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let local_addr = listener.local_addr().expect("addr");
            let origin = format!("https://127.0.0.1:{}", local_addr.port());
            let acceptor = Arc::new(RwLock::new(tls_acceptor(identity)));
            let seen_paths = Arc::new(Mutex::new(Vec::new()));
            let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

            let app = app.layer(axum::Extension(spark_http::ListenerAddr(local_addr)));
            let acceptor_bg = acceptor.clone();
            let seen_bg = seen_paths.clone();
            tokio::spawn(async move {
                loop {
                    let (stream, peer_addr) = tokio::select! {
                        _ = &mut shutdown_rx => break,
                        accepted = listener.accept() => match accepted {
                            Ok(pair) => pair,
                            Err(_) => break,
                        }
                    };
                    let acceptor = acceptor_bg.read().unwrap().clone();
                    let app = app.clone();
                    let seen = seen_bg.clone();
                    tokio::spawn(async move {
                        let Ok(tls) = acceptor.accept(stream).await else {
                            return;
                        };
                        let service = hyper::service::service_fn(
                            move |req: hyper::Request<hyper::body::Incoming>| {
                                let app = app.clone();
                                let seen = seen.clone();
                                async move {
                                    seen.lock().unwrap().push(format!(
                                        "{} {}",
                                        req.method(),
                                        req.uri().path()
                                    ));
                                    let (mut parts, incoming) = req.into_parts();
                                    parts.extensions.insert(ConnectInfo(peer_addr));
                                    let axum_req = Request::from_parts(parts, Body::new(incoming));
                                    Ok::<_, std::convert::Infallible>(
                                        app.oneshot(axum_req).await.expect("app response"),
                                    )
                                }
                            },
                        );
                        let _ = hyper::server::conn::http1::Builder::new()
                            .serve_connection(TokioIo::new(tls), service)
                            .await;
                    });
                }
            });

            Self {
                origin,
                acceptor,
                seen_paths,
                shutdown: Some(shutdown_tx),
            }
        }

        fn set_identity(&self, identity: &EnvironmentTlsIdentity) {
            *self.acceptor.write().unwrap() = tls_acceptor(identity);
        }

        fn seen_paths(&self) -> Vec<String> {
            self.seen_paths.lock().unwrap().clone()
        }

        fn clear_seen(&self) {
            self.seen_paths.lock().unwrap().clear();
        }
    }

    impl Drop for TlsAppServer {
        fn drop(&mut self) {
            if let Some(tx) = self.shutdown.take() {
                let _ = tx.send(());
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn legacy_pinned_link_finds_the_authenticated_caller_at_its_socket_ip() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let cfg_a = settings(a.path());
        let cfg_b = settings(b.path());
        let client = crate::store_app_default(cfg_a.clone());
        let peer = crate::store_app_default(cfg_b.clone());
        let id = spark_storage::environment::ensure_environment_id(&cfg_b.data_dir).unwrap();
        let tls = ensure_environment_tls_identity(&cfg_b.data_dir).unwrap();
        let server = TlsAppServer::start(peer, &tls).await;
        let links = EnvironmentRepository::new(&cfg_a.data_dir);
        let (code, _) = EnvironmentRepository::new(&cfg_b.data_dir)
            .create_pairing_code("Desk")
            .unwrap();
        let (_, secret) = EnvironmentRepository::new(&cfg_b.data_dir)
            .pair(&code, "Desk")
            .unwrap()
            .unwrap();
        let link = EnvironmentLink {
            environment_id: id.clone(),
            origin: server.origin.replace("127.0.0.1", "127.0.0.2"),
            label: "Old laptop".into(),
            cert_sha256: Some(tls.cert_sha256),
            created_at: "then".into(),
        };
        links.save_link(&link, &secret).unwrap();
        let (code, _) = links.create_pairing_code("Studio").unwrap();
        let (_, incoming) = links
            .pair_environment(&code, "Studio", Some(id.clone()))
            .unwrap()
            .unwrap();
        for (bearer, status) in [
            ("invalid", StatusCode::UNAUTHORIZED),
            (incoming.as_str(), StatusCode::OK),
        ] {
            let mut req = request(
                "GET",
                "/workspace/api/projects",
                Some(LOCAL),
                &[
                    ("authorization", &format!("Bearer {bearer}")),
                    ("x-forwarded-for", "192.0.2.9"),
                ],
                None,
            );
            req.extensions_mut().insert(spark_http::RequirePeerToken);
            assert_eq!(client.clone().oneshot(req).await.unwrap().status(), status);
            if status == StatusCode::UNAUTHORIZED {
                assert_eq!(links.link_hints(&id).unwrap().1, None);
            }
        }
        // Inbound traffic supplies a hint only. The next call must verify it first.
        assert_eq!(links.link(&id).unwrap().unwrap().0, link);
        let reply = send(
            &client,
            "GET",
            &format!("/workspace/api/environments/links/{id}/projects"),
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(reply.status(), StatusCode::OK);
        assert_eq!(
            server.seen_paths(),
            ["GET /environment", "GET /workspace/api/projects"]
        );
        assert_eq!(links.link(&id).unwrap().unwrap().0.origin, server.origin);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn linked_existing_turn_checks_the_pairing_and_selected_chat_before_dispatch() {
        use crate::workspace_conversation_turn_route_contracts::{
            project_settings, wait_for_conversation_snapshot, ScriptedAgentTurnBackend,
        };
        use spark_storage::{conversation::ConversationMetadataPatch, ConversationRepository};

        let homes = [(); 2].map(|_| tempfile::tempdir().unwrap());
        let folder = tempfile::tempdir().unwrap();
        let project = folder.path().to_str().unwrap();
        let [a, b] = homes
            .each_ref()
            .map(|home| project_settings(home.path(), project));
        let [sa, sb] = [&a, &b].map(|cfg| crate::shared_store(&cfg.data_dir));
        let [ra, rb] = [sa.clone(), sb.clone()].map(ConversationRepository::new);
        let [links, peers] = [&a, &b].map(|cfg| EnvironmentRepository::new(&cfg.data_dir));
        let client = crate::store_app(a.clone(), Arc::new(ScriptedAgentTurnBackend::new(vec![])));
        let backend = ScriptedAgentTurnBackend::new(vec![
            spark_agent_adapter::AgentTurnOutput {
                final_assistant_text: Some("Done".into()),
                ..Default::default()
            };
            3
        ]);
        let calls = backend.requests();
        let target = crate::store_app(b.clone(), Arc::new(backend));
        let pin = ensure_environment_tls_identity(&b.data_dir).unwrap();
        let other = ensure_environment_tls_identity(&a.data_dir).unwrap();
        let old = TlsAppServer::start(target.clone(), &pin).await;
        let new = TlsAppServer::start(target.clone(), &other).await;
        let b_id = sb.environment_id();
        let saved = EnvironmentLink {
            environment_id: b_id.into(),
            origin: old.origin.clone(),
            label: "Remote".into(),
            cert_sha256: Some(pin.cert_sha256.clone()),
            created_at: "2026-01-01T00:00:00Z".into(),
        };
        let pair = || {
            let (code, _) = peers.create_pairing_code("A").unwrap();
            let (peer, token) = peers
                .pair_environment(&code, "A", Some(sa.environment_id().into()))
                .unwrap()
                .unwrap();
            links
                .save_link_with_origins(&saved, &token, std::slice::from_ref(&new.origin))
                .unwrap();
            (peer.token_id, token)
        };
        let listing = || async {
            let response = send(
                &client,
                "GET",
                "/workspace/api/environments/links",
                Some(LOCAL),
                &[],
                None,
            )
            .await;
            let row = json(response).await["links"][0].clone();
            assert!(row.get("token").is_none());
            row["link_revision"].as_str().unwrap().to_string()
        };
        let (_, secret) = pair();
        let stale = listing().await;
        assert_ne!(stale, secret);
        assert_ne!(stale, spark_common::project::sha256_hex(secret.as_bytes()));
        let (peer_id, token) = pair();
        let revision = listing().await;
        assert_ne!(stale, revision);
        assert_ne!(revision, saved.revision("another-home", &token));

        let mut changed = saved.clone();
        changed.cert_sha256 = Some(other.cert_sha256.clone());
        assert_ne!(revision, changed.revision(sa.environment_id(), &token));
        changed.cert_sha256 = None;
        let unpinned = changed.revision(sa.environment_id(), &token);
        changed.origin.clone_from(&new.origin);
        assert_ne!(unpinned, changed.revision(sa.environment_id(), &token));

        let chat = "same-id";
        ra.touch_conversation(chat, project).unwrap();
        rb.create_conversation(
            chat,
            project,
            ConversationMetadataPatch {
                model_settings: Some(Some(spark_common::settings::ModelSettings {
                    provider: Some("codex".into()),
                    model: Some("chat-model".into()),
                    reasoning_effort: Some("high".into()),
                    ..Default::default()
                })),
                ..Default::default()
            },
        )
        .unwrap();
        let snapshot = crate::stored_snapshot(&b.data_dir, chat);
        let prefix = format!("/workspace/api/environments/links/{b_id}/proxy/workspace/api");
        let get = async |path: &str| {
            json(
                send(
                    &client,
                    "GET",
                    &format!("{prefix}/{path}"),
                    Some(LOCAL),
                    &[],
                    None,
                )
                .await,
            )
            .await
        };
        let descriptor = get("environment").await;
        assert_eq!(descriptor["existing_chat_turns"], true);
        assert_eq!(descriptor["linked_workspace"], true);
        let local = send(
            &client,
            "GET",
            "/workspace/api/environment",
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(json(local).await["linked_workspace"], true);
        let chats = get("projects/conversations").await;
        let selected = &crate::summary_entries(&chats)[0];
        assert_eq!(selected["conversation_id"], chat);
        let body = json!({
            "environment_id": descriptor["environment_id"], "generation": chats["generation"],
            "project_path": selected["project_path"], "handle": selected["handle"],
            "created_at": selected["created_at"], "message": "Send to B", "client_turn_id": "client-1"
        });
        let post = async |id: &str, revision: &str, body: &Value| {
            send(
                &client,
                "POST",
                &format!("{prefix}/conversations/{id}/turns/existing"),
                Some(LOCAL),
                &[("x-spark-link-revision", revision)],
                Some(&body.to_string()),
            )
            .await
        };
        old.clear_seen();
        let missing = send(
            &client,
            "POST",
            &format!("{prefix}/conversations/{chat}/turns/existing"),
            Some(LOCAL),
            &[],
            Some(&body.to_string()),
        )
        .await;
        assert_eq!(missing.status(), StatusCode::CONFLICT);
        for previous in ["", stale.as_str()] {
            assert_eq!(
                post(chat, previous, &body).await.status(),
                StatusCode::CONFLICT
            );
        }
        assert!(old.seen_paths().is_empty());
        // An older proxy forwards the body and bearer without the checked target.
        let unchecked = send(
            &target,
            "POST",
            "/workspace/api/conversations/same-id/turns/existing",
            Some(REMOTE),
            &[("authorization", &format!("Bearer {token}"))],
            Some(&body.to_string()),
        )
        .await;
        assert_eq!(unchecked.status(), StatusCode::CONFLICT);

        assert_eq!(
            post("absent", &revision, &body).await.status(),
            StatusCode::NOT_FOUND
        );
        assert!(rb.read_head("absent", None).unwrap().is_none());
        rb.create_attachment("draft", project, "note.txt", b"draft")
            .unwrap();
        let draft = crate::stored_snapshot(&b.data_dir, "draft");
        let mut unlisted = body.clone();
        unlisted["handle"] = draft["conversation_handle"].clone();
        unlisted["created_at"] = draft["created_at"].clone();
        assert_eq!(
            post("draft", &revision, &unlisted).await.status(),
            StatusCode::CONFLICT
        );
        for (key, other) in [
            ("environment_id", sa.environment_id()),
            ("generation", "older"),
            ("project_path", "/projects/other"),
            ("project_path", " "),
            ("handle", "other-chat"),
            ("created_at", "2020-01-01T00:00:00Z"),
            ("message", " /compact"),
            ("model", "override"),
        ] {
            let mut changed = body.clone();
            changed[key] = json!(other);
            let response = post(chat, &revision, &changed).await;
            assert!(response.status().is_client_error(), "{key}");
        }
        for extras in [
            json!({"chat_mode": "plan"}),
            json!({"attachment_ids": []}),
            json!({"chat_mode": null}),
            json!({"attachment_ids": null}),
            json!({"workspace": false, "message": "/example"}),
            json!({"workspace": true, "model": "other"}),
            json!({"workspace": true, "provider": "codex"}),
            json!({"workspace": true, "reasoning_effort": "low"}),
            json!({"workspace": true, "chat_mode": "invalid"}),
        ] {
            let mut changed = body.clone();
            changed
                .as_object_mut()
                .unwrap()
                .extend(extras.as_object().unwrap().clone());
            assert_eq!(
                post(chat, &revision, &changed).await.status(),
                StatusCode::BAD_REQUEST,
                "{extras}"
            );
        }
        assert_eq!(crate::stored_snapshot(&b.data_dir, chat), snapshot);
        assert!(calls.lock().unwrap().is_empty());

        // B moved. The first send repairs the address and a retry uses the original draft.
        old.set_identity(&other);
        new.set_identity(&pin);
        let response = post(chat, &revision, &body).await;
        assert_eq!(response.status(), StatusCode::OK);
        let accepted = json(response).await;
        assert_eq!(accepted["generation"], body["generation"]);
        assert_eq!(accepted["client_turn_id"], body["client_turn_id"]);
        assert_eq!(accepted["status"], "accepted");
        let answer = wait_for_conversation_snapshot(&b, chat, project, |state| {
            state["turns"][1]["content"] == "Done" && state["turns"][1]["status"] == "complete"
        })
        .await;
        assert_eq!(answer["turns"][0]["content"], body["message"]);
        assert_eq!(links.link(b_id).unwrap().unwrap().0.origin, new.origin);
        // A verified move keeps the original pairing valid for reads too.
        let read = send(
            &client,
            "GET",
            &format!("{prefix}/environment"),
            Some(LOCAL),
            &[("x-spark-link-revision", &revision)],
            None,
        )
        .await;
        assert_eq!(read.status(), StatusCode::OK);
        let replay = post(chat, &revision, &body).await;
        assert_eq!(replay.status(), StatusCode::OK);
        assert_eq!(listing().await, revision);
        let replay = json(replay).await;
        assert_eq!(replay["client_turn_id"], accepted["client_turn_id"]);
        assert_eq!(replay["assistant_turn_id"], accepted["assistant_turn_id"]);
        let mut changed = body.clone();
        changed["handle"] = json!("other-chat");
        assert_eq!(
            post(chat, &revision, &changed).await.status(),
            StatusCode::CONFLICT
        );
        changed = body.clone();
        changed["message"] = json!("Something different");
        assert_eq!(
            json(post(chat, &revision, &changed).await).await["code"],
            "turn_id_conflict"
        );

        // The workspace uses the same checked send with B's own upload and mode.
        let file = rb
            .create_attachment(chat, project, "note.txt", b"notes")
            .unwrap();
        let mut workspace = body.clone();
        workspace["workspace"] = json!(true);
        workspace["client_turn_id"] = json!("client-2");
        workspace["message"] = json!("/example notes");
        workspace["attachment_ids"] = json!([file.id]);
        workspace["chat_mode"] = json!("plan");
        assert_eq!(
            post(chat, &stale, &workspace).await.status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            post("absent", &revision, &workspace).await.status(),
            StatusCode::NOT_FOUND
        );
        assert!(rb.read_head("absent", None).unwrap().is_none());
        let sent = post(chat, &revision, &workspace).await;
        assert_eq!(sent.status(), StatusCode::OK);
        let sent = json(sent).await;
        let answer = wait_for_conversation_snapshot(&b, chat, project, |state| {
            state["turns"][4]["status"] == "complete"
        })
        .await;
        assert_eq!(answer["turns"][2]["kind"], "mode_change");
        assert_eq!(answer["turns"][3]["content"], workspace["message"]);
        assert_eq!(answer["turns"][3]["attachments"][0]["id"], file.id);
        let replay = json(post(chat, &revision, &workspace).await).await;
        assert_eq!(replay["assistant_turn_id"], sent["assistant_turn_id"]);
        workspace["chat_mode"] = json!("chat");
        assert_eq!(
            json(post(chat, &revision, &workspace).await).await["code"],
            "turn_id_conflict"
        );

        let mut compact = body.clone();
        compact["workspace"] = json!(true);
        compact["client_turn_id"] = json!("client-3");
        compact["message"] = json!("/compact");
        assert_eq!(
            post("absent", &revision, &compact).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            post(chat, &revision, &compact).await.status(),
            StatusCode::OK
        );
        let summary = wait_for_conversation_snapshot(&b, chat, project, |state| {
            state["turns"][6]["status"] == "complete"
        })
        .await;
        assert_eq!(summary["turns"][6]["checkpoint"], true);

        assert!(peers.revoke_token(&peer_id).unwrap());
        assert_eq!(
            post(chat, &revision, &body).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(links.remove_link(b_id).unwrap());
        assert_eq!(
            post(chat, &revision, &body).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            crate::stored_snapshot(&a.data_dir, chat)["turns"],
            json!([])
        );
        assert_eq!(
            crate::stored_snapshot(&b.data_dir, chat)["turns"]
                .as_array()
                .unwrap()
                .len(),
            7
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[1].prompt, "/example notes");
        assert_eq!(calls[1].chat_mode.as_deref(), Some("plan"));
        assert_eq!(
            calls[1].metadata[spark_agent_adapter::AGENT_ATTACHMENTS_METADATA_KEY][0]["id"],
            file.id
        );
        assert_eq!(
            calls[2].metadata["spark.execution.settings"]["compact"],
            true
        );
        assert_eq!(calls[0].conversation_id, chat);
        assert_eq!(calls[0].model.as_deref(), Some("chat-model"));
        assert_eq!(calls[0].reasoning_effort.as_deref(), Some("high"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pinned_link_recovers_after_address_change_for_proxy_and_rpc() {
        use spark_workspace::environments::{encode_invite, EnvironmentInvite, INVITE_VERSION};
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let cfg_a = settings(a.path());
        let cfg_b = settings(b.path());
        let client = crate::store_app_default(cfg_a.clone());
        let peer = crate::store_app_default(cfg_b.clone());
        let id = spark_storage::environment::ensure_environment_id(&cfg_b.data_dir).unwrap();
        let tls = ensure_environment_tls_identity(&cfg_b.data_dir).unwrap();
        let other = ensure_environment_tls_identity(&cfg_a.data_dir).unwrap();
        let old = TlsAppServer::start(peer.clone(), &tls).await;
        let new = TlsAppServer::start(peer, &other).await;
        let links = EnvironmentRepository::new(&cfg_a.data_dir);
        let (code, _) = EnvironmentRepository::new(&cfg_b.data_dir)
            .create_pairing_code("Desk")
            .unwrap();
        let invite = encode_invite(&EnvironmentInvite {
            v: INVITE_VERSION,
            environment_id: id.clone(),
            display_name: "Studio Mac".into(),
            cert_sha256: tls.cert_sha256.clone(),
            code,
            origins: vec![old.origin.clone(), new.origin.clone()],
        })
        .unwrap();
        let paired = send(
            &client,
            "POST",
            "/workspace/api/environments/links",
            Some(LOCAL),
            &[],
            Some(&json!({"invite": invite}).to_string()),
        )
        .await;
        assert_eq!(paired.status(), StatusCode::OK);
        let (mut expected, token) = links.link(&id).unwrap().unwrap();
        assert_eq!(expected.origin, old.origin);

        // The old address now serves a different certificate. Deliver a streamed write once.
        old.set_identity(&other);
        new.set_identity(&tls);
        old.clear_seen();
        let path = format!("/workspace/api/environments/links/{id}");
        let project = b.path().join("studio");
        fs::create_dir(&project).unwrap();
        let registered = send(
            &client,
            "POST",
            &format!("{path}/proxy/workspace/api/projects/register"),
            Some(LOCAL),
            &[],
            Some(&json!({"project_path": project}).to_string()),
        )
        .await;
        assert_eq!(
            registered.status(),
            StatusCode::OK,
            "{}",
            text(registered).await
        );
        assert!(old.seen_paths().is_empty());
        assert_eq!(
            new.seen_paths(),
            ["GET /environment", "POST /workspace/api/projects/register"]
        );
        expected.origin.clone_from(&new.origin);
        assert_eq!(
            links.link(&id).unwrap().unwrap(),
            (expected.clone(), token.clone())
        );

        // Moving back must also work through the blocking client, without a new invite.
        old.set_identity(&tls);
        new.set_identity(&other);
        new.clear_seen();
        let projects = send(
            &client,
            "GET",
            &format!("{path}/projects"),
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(projects.status(), StatusCode::OK);
        assert!(json(projects)
            .await
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["display_name"] == "studio"));
        assert!(new.seen_paths().is_empty());
        expected.origin.clone_from(&old.origin);
        assert_eq!(links.link(&id).unwrap().unwrap(), (expected, token));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pinned_tls_linking_and_http_proxy_enforce_per_link_pins_and_reject_cert_rotation() {
        let temp_a = tempfile::tempdir().expect("temp a");
        let temp_b = tempfile::tempdir().expect("temp b");
        let temp_c = tempfile::tempdir().expect("temp c");
        let temp_rot = tempfile::tempdir().expect("temp rotated");

        let cfg_a = settings(temp_a.path());
        let cfg_b = settings(temp_b.path());
        let cfg_c = settings(temp_c.path());

        let app_a = crate::store_app_default(cfg_a.clone());
        let app_b = crate::store_app_default(cfg_b.clone());
        let app_c = crate::store_app_default(cfg_c.clone());

        let env_b =
            spark_storage::environment::ensure_environment_id(&cfg_b.data_dir).expect("env b id");
        let env_c =
            spark_storage::environment::ensure_environment_id(&cfg_c.data_dir).expect("env c id");
        let tls_b = ensure_environment_tls_identity(&cfg_b.data_dir).expect("tls b");
        let tls_c = ensure_environment_tls_identity(&cfg_c.data_dir).expect("tls c");
        let tls_rotated = ensure_environment_tls_identity(temp_rot.path()).expect("tls rotated");

        let server_b = TlsAppServer::start(app_b, &tls_b).await;
        let server_c = TlsAppServer::start(app_c, &tls_c).await;

        let (code_b, _) = EnvironmentRepository::new(&cfg_b.data_dir)
            .create_pairing_code("from-a-to-b")
            .expect("code b");
        let (code_c, _) = EnvironmentRepository::new(&cfg_c.data_dir)
            .create_pairing_code("from-a-to-c")
            .expect("code c");

        // 1. Mismatched pin fails during TLS handshake before POST /environment/pair,
        // leaving Peer B's pairing code unconsumed.
        let bad_body = json!({
            "origin": server_b.origin,
            "expected_id": env_b,
            "code": code_b,
            "label": "Peer B",
            "cert_sha256": tls_c.cert_sha256,
        })
        .to_string();
        let bad_resp = send(
            &app_a,
            "POST",
            "/workspace/api/environments/links",
            Some(LOCAL),
            &[],
            Some(&bad_body),
        )
        .await;
        assert_eq!(bad_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            server_b.seen_paths().is_empty(),
            "no HTTP request may reach Peer B on pin mismatch: {:?}",
            server_b.seen_paths()
        );

        // 2. Matching pin succeeds with the exact same (still-unconsumed) pairing code,
        // persists cert_sha256, and never leaks the bearer token.
        let link_b_body = json!({
            "origin": server_b.origin,
            "expected_id": env_b,
            "code": code_b,
            "label": "Peer B",
            "cert_sha256": tls_b.cert_sha256,
        })
        .to_string();
        let ok_b = send(
            &app_a,
            "POST",
            "/workspace/api/environments/links",
            Some(LOCAL),
            &[],
            Some(&link_b_body),
        )
        .await;
        assert_eq!(ok_b.status(), StatusCode::OK);
        let ok_b_json = json(ok_b).await;
        assert_eq!(ok_b_json["cert_sha256"], tls_b.cert_sha256);
        assert_eq!(
            EnvironmentRepository::new(&cfg_b.data_dir)
                .tokens()
                .unwrap()[0]
                .environment_id
                .as_deref(),
            Some(crate::shared_store(&cfg_a.data_dir).environment_id())
        );

        let listed = send(
            &app_a,
            "GET",
            "/workspace/api/environments/links",
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(listed.status(), StatusCode::OK);
        let listed_json = json(listed).await;
        assert_eq!(listed_json["links"][0]["cert_sha256"], tls_b.cert_sha256);
        assert!(listed_json["links"][0].get("token").is_none());

        // Link Peer C with Peer C's own pin.
        let link_c_body = json!({
            "origin": server_c.origin,
            "expected_id": env_c,
            "code": code_c,
            "label": "Peer C",
            "cert_sha256": tls_c.cert_sha256,
        })
        .to_string();
        let ok_c = send(
            &app_a,
            "POST",
            "/workspace/api/environments/links",
            Some(LOCAL),
            &[],
            Some(&link_c_body),
        )
        .await;
        assert_eq!(ok_c.status(), StatusCode::OK);

        // 3. Both blocking link_projects and async HTTP proxy succeed over pinned self-signed TLS.
        let projects_b = send(
            &app_a,
            "GET",
            &format!("/workspace/api/environments/links/{env_b}/projects"),
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(projects_b.status(), StatusCode::OK);

        let proxied_b = send(
            &app_a,
            "GET",
            &format!("/workspace/api/environments/links/{env_b}/proxy/workspace/api/projects"),
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(proxied_b.status(), StatusCode::OK);
        assert_sandboxed(&proxied_b);

        let proxied_c = send(
            &app_a,
            "GET",
            &format!("/workspace/api/environments/links/{env_c}/proxy/workspace/api/projects"),
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(proxied_c.status(), StatusCode::OK);
        assert_sandboxed(&proxied_c);

        // 4. Per-link isolation on the async proxy client:
        // Peer C presenting Peer B's cert is rejected without sending Peer C's bearer token.
        server_c.clear_seen();
        server_c.set_identity(&tls_b);
        let isolated = send(
            &app_a,
            "GET",
            &format!("/workspace/api/environments/links/{env_c}/proxy/workspace/api/projects"),
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(isolated.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            server_c.seen_paths().is_empty(),
            "proxy must not send bearer token when Peer C presents Peer B's cert: {:?}",
            server_c.seen_paths()
        );
        // Peer B's own proxy still works.
        let still_ok_b = send(
            &app_a,
            "GET",
            &format!("/workspace/api/environments/links/{env_b}/proxy/workspace/api/projects"),
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(still_ok_b.status(), StatusCode::OK);

        // 5. Replacing Peer B's TLS cert causes subsequent proxy and RPC calls to fail
        // without transmitting the bearer token.
        server_b.clear_seen();
        server_b.set_identity(&tls_rotated);
        let rotated_proxy = send(
            &app_a,
            "GET",
            &format!("/workspace/api/environments/links/{env_b}/proxy/workspace/api/projects"),
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(rotated_proxy.status(), StatusCode::SERVICE_UNAVAILABLE);
        let rotated_rpc = send(
            &app_a,
            "GET",
            &format!("/workspace/api/environments/links/{env_b}/projects"),
            Some(LOCAL),
            &[],
            None,
        )
        .await;
        assert_eq!(rotated_rpc.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            server_b.seen_paths().is_empty(),
            "no bearer-authenticated HTTP request may reach Peer B after cert replacement: {:?}",
            server_b.seen_paths()
        );
    }

    async fn start_loopback_server(
        settings: &SparkSettings,
    ) -> (
        String,
        spark_http::LanShareRuntime,
        oneshot::Sender<()>,
        tokio::task::JoinHandle<()>,
    ) {
        // Rebuild the HTTP and LAN listeners on the test home's store.
        let store = crate::shared_store(&settings.data_dir);
        let backend =
            spark_workspace::WorkspaceConversationService::default_agent_turn_backend(settings);
        let (app, lan_share) = spark_http::build_app_with_lan_share(
            settings.clone(),
            store,
            backend,
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        )
        .expect("build app with lan share");
        lan_share.start_if_enabled().await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let base_url = spark_http::listener_url(listener.local_addr().expect("addr"));
        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = spark_http::serve(listener, app, async move {
                let _ = shutdown_rx.await;
            })
            .await;
        });
        (base_url, lan_share, shutdown_tx, handle)
    }

    fn pinned_async_client(cert_sha256: &str) -> reqwest::Client {
        let tls = spark_workspace::environments::pinned_tls_client_config(cert_sha256)
            .expect("pinned tls config");
        reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(0)
            .use_preconfigured_tls(tls)
            .build()
            .expect("pinned async client")
    }

    fn owner_client(cfg: &SparkSettings) -> reqwest::Client {
        let token = fs::read_to_string(cfg.data_dir.join("runtime/owner.token")).unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        reqwest::Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .build()
            .expect("owner client")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn lan_sharing_end_to_end_lifecycle_auth_invites_proxy_remote_launch_restart_abort_and_revoke(
    ) {
        use spark_workspace::environments::{encode_invite, parse_invite};

        let temp_a = tempfile::tempdir().expect("temp a");
        let temp_b = tempfile::tempdir().expect("temp b");
        let temp_other = tempfile::tempdir().expect("temp other");

        let cfg_a = settings(temp_a.path());
        let cfg_b = settings(temp_b.path());
        let wrong_tls = ensure_environment_tls_identity(temp_other.path()).expect("wrong tls");

        // Configure a real project on B for remote discovery and launch.
        let project_b = temp_b.path().join("remote-project");
        fs::create_dir_all(&project_b).expect("project b dir");
        let project_b =
            spark_common::paths::canonicalize_clean(&project_b).expect("canonical project b");
        fs::create_dir_all(&cfg_b.config_dir).expect("cfg b dir");
        fs::write(
            cfg_b.config_dir.join("spark.toml"),
            "[models]\nprovider = \"codex\"\nmodel = \"test-model\"\n",
        )
        .expect("spark.toml");

        let (base_a, lan_a, stop_a, task_a) = start_loopback_server(&cfg_a).await;
        let http_a = owner_client(&cfg_a);
        let (base_b, lan_b, stop_b, task_b) = start_loopback_server(&cfg_b).await;
        let http = owner_client(&cfg_b);

        let desc_b: Value = http
            .get(format!("{base_b}/environment"))
            .send()
            .await
            .expect("desc b")
            .json()
            .await
            .expect("desc b json");
        let env_b = desc_b["environment_id"]
            .as_str()
            .expect("env_b")
            .to_string();
        let display_name_b = desc_b["display_name"]
            .as_str()
            .expect("display_name")
            .to_string();

        // Register a project on B so discovery and proxy have data.
        let reg = http
            .post(format!("{base_b}/workspace/api/projects/register"))
            .json(&json!({"project_path": project_b}))
            .send()
            .await
            .expect("register project b");
        assert_eq!(reg.status(), reqwest::StatusCode::OK);

        // 1. Initial GET /environment/sharing reports disabled & inactive.
        let initial_sharing: Value = http
            .get(format!("{base_b}/environment/sharing"))
            .send()
            .await
            .expect("initial sharing")
            .json()
            .await
            .expect("initial sharing json");
        assert_eq!(initial_sharing["enabled"], false);
        assert_eq!(initial_sharing["active"], false);
        assert!(initial_sharing["port"].is_null());
        assert_eq!(initial_sharing["origins"], json!([]));
        assert!(initial_sharing["error"].is_null());
        assert_eq!(initial_sharing["display_name"], display_name_b);
        let cert_b = initial_sharing["cert_sha256"]
            .as_str()
            .expect("cert_sha256")
            .to_string();
        assert_eq!(cert_b.len(), 64);

        // 2. Enabling without confirmed: true is rejected (400), and POST /environment/invites
        // while disabled fails cleanly (400).
        let unconfirmed = http
            .put(format!("{base_b}/environment/sharing"))
            .json(&json!({"enabled": true}))
            .send()
            .await
            .expect("unconfirmed enable");
        assert_eq!(unconfirmed.status(), reqwest::StatusCode::BAD_REQUEST);

        let invite_disabled = http
            .post(format!("{base_b}/environment/invites"))
            .json(&json!({}))
            .send()
            .await
            .expect("invite while disabled");
        assert_eq!(invite_disabled.status(), reqwest::StatusCode::BAD_REQUEST);
        let disabled_detail = invite_disabled
            .json::<Value>()
            .await
            .expect("disabled json")["detail"]
            .as_str()
            .expect("detail")
            .to_string();
        assert!(
            disabled_detail.to_ascii_lowercase().contains("enable"),
            "{disabled_detail}"
        );

        // 3. Enabling sharing live-starts the TLS LAN listener without restart and persists port.
        let enabled_resp = http
            .put(format!("{base_b}/environment/sharing"))
            .json(&json!({"enabled": true, "confirmed": true}))
            .send()
            .await
            .expect("enable sharing");
        assert_eq!(enabled_resp.status(), reqwest::StatusCode::OK);
        let enabled_json: Value = enabled_resp.json().await.expect("enabled json");
        assert_eq!(enabled_json["enabled"], true);
        assert_eq!(enabled_json["active"], true);
        assert!(enabled_json["error"].is_null());
        assert_eq!(enabled_json["cert_sha256"], cert_b);
        let saved_port = enabled_json["port"].as_u64().expect("port") as u16;
        assert!(saved_port > 0);
        let lan_origin_b = format!("https://127.0.0.1:{saved_port}");
        assert_eq!(enabled_json["origins"], json!([lan_origin_b]));

        // 4. Requests on the LAN TLS listener without a bearer token are ALWAYS rejected (401)
        // even from 127.0.0.1 with matching Host and no Forwarded header.
        let pinned_b = pinned_async_client(&cert_b);
        let unauth_lan = pinned_b
            .get(format!("{lan_origin_b}/workspace/api/projects"))
            .send()
            .await
            .expect("unauth lan request");
        assert_eq!(unauth_lan.status(), reqwest::StatusCode::UNAUTHORIZED);
        let unauth_sharing = pinned_b
            .get(format!("{lan_origin_b}/environment/sharing"))
            .send()
            .await
            .expect("unauth lan sharing");
        assert_eq!(unauth_sharing.status(), reqwest::StatusCode::UNAUTHORIZED);
        // Public exempt route /environment still succeeds on the LAN TLS listener.
        let pub_lan = pinned_b
            .get(format!("{lan_origin_b}/environment"))
            .send()
            .await
            .expect("public lan descriptor");
        assert_eq!(pub_lan.status(), reqwest::StatusCode::OK);

        // 5. Create invite on B, verify wrong pin fails before pairing (leaving code unconsumed),
        // then redeem multi-origin invite (unreachable first origin + real origin) on A.
        let invite_resp = http
            .post(format!("{base_b}/environment/invites"))
            .json(&json!({"label": "Machine A"}))
            .send()
            .await
            .expect("create invite");
        assert_eq!(invite_resp.status(), reqwest::StatusCode::OK);
        let invite_json: Value = invite_resp.json().await.expect("invite json");
        let raw_invite = invite_json["invite"]
            .as_str()
            .expect("invite string")
            .to_string();
        assert!(raw_invite.starts_with("spark-invite-v1:"));
        assert_eq!(invite_json["environment_id"], env_b);
        assert_eq!(invite_json["display_name"], display_name_b);
        assert_eq!(invite_json["label"], "Machine A");
        assert_eq!(invite_json["origins"], json!([lan_origin_b]));
        let parsed_invite = parse_invite(&raw_invite).expect("parse generated invite");

        // Wrong pin fails before consuming B's pairing code and never echoes the code.
        let mut wrong_pin_payload = parsed_invite.clone();
        wrong_pin_payload.cert_sha256 = wrong_tls.cert_sha256.clone();
        let wrong_pin_invite = encode_invite(&wrong_pin_payload).expect("wrong pin invite");
        let wrong_pin_resp = http_a
            .post(format!("{base_a}/workspace/api/environments/links"))
            .json(&json!({"invite": wrong_pin_invite}))
            .send()
            .await
            .expect("wrong pin redeem");
        assert_eq!(wrong_pin_resp.status(), reqwest::StatusCode::BAD_REQUEST);
        let wrong_pin_text = wrong_pin_resp.text().await.expect("wrong pin body");
        assert!(
            wrong_pin_text.contains("security identity"),
            "{wrong_pin_text}"
        );
        assert!(!wrong_pin_text.contains(&parsed_invite.code));
        assert!(!wrong_pin_text.contains(&wrong_pin_invite));

        // Prepend a guaranteed-unreachable first origin to verify multi-origin fallback.
        let closed_port = std::net::TcpListener::bind("127.0.0.1:0")
            .expect("closed port")
            .local_addr()
            .expect("addr")
            .port();
        let mut fallback_payload = parsed_invite.clone();
        fallback_payload.origins = vec![
            format!("https://127.0.0.1:{closed_port}"),
            lan_origin_b.clone(),
        ];
        let fallback_invite = encode_invite(&fallback_payload).expect("fallback invite");

        let link_resp = http_a
            .post(format!("{base_a}/workspace/api/environments/links"))
            .json(&json!({"invite": fallback_invite}))
            .send()
            .await
            .expect("redeem invite");
        assert_eq!(link_resp.status(), reqwest::StatusCode::OK);
        let linked: Value = link_resp.json().await.expect("linked json");
        assert_eq!(linked["environment_id"], env_b);
        assert_eq!(linked["origin"], lan_origin_b);
        assert_eq!(linked["cert_sha256"], cert_b);
        assert_eq!(linked["label"], display_name_b);

        // Reusing the already-consumed invite returns 403 without echoing secret/invite.
        let reused_resp = http_a
            .post(format!("{base_a}/workspace/api/environments/links"))
            .json(&json!({"invite": raw_invite}))
            .send()
            .await
            .expect("reused invite");
        assert_eq!(reused_resp.status(), reqwest::StatusCode::FORBIDDEN);
        let reused_text = reused_resp.text().await.expect("reused text");
        assert!(!reused_text.contains(&parsed_invite.code));
        assert!(!reused_text.contains(&raw_invite));

        // 6. Remote peer token cannot call PUT /environment/sharing or POST /environment/invites (403).
        let (_, peer_token) = EnvironmentRepository::new(&cfg_a.data_dir)
            .link(&env_b)
            .expect("read saved link")
            .expect("saved link");
        for (url_base, client) in [(lan_origin_b.as_str(), &pinned_b), (base_b.as_str(), &http)] {
            let forbidden_put = client
                .put(format!("{url_base}/environment/sharing"))
                .bearer_auth(&peer_token)
                .json(&json!({"enabled": false}))
                .send()
                .await
                .expect("peer put sharing");
            assert_eq!(forbidden_put.status(), reqwest::StatusCode::FORBIDDEN);

            let forbidden_invite = client
                .post(format!("{url_base}/environment/invites"))
                .bearer_auth(&peer_token)
                .json(&json!({}))
                .send()
                .await
                .expect("peer create invite");
            assert_eq!(forbidden_invite.status(), reqwest::StatusCode::FORBIDDEN);
        }

        // 7. UI proxy requests and remote conversation actions reach B from A over the live LAN TLS listener.
        let proxy_projects = http_a
            .get(format!(
                "{base_a}/workspace/api/environments/links/{env_b}/proxy/workspace/api/projects"
            ))
            .send()
            .await
            .expect("proxy projects");
        assert_eq!(proxy_projects.status(), reqwest::StatusCode::OK);
        let projects_json: Value = proxy_projects.json().await.expect("projects json");
        assert!(projects_json
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| {
                row["project_path"].as_str() == Some(project_b.to_string_lossy().as_ref())
            })));

        // Legacy remote run launch is retired; linked remote conversation creation succeeds over LAN TLS.
        let retired = http_a
            .post(format!(
                "{base_a}/workspace/api/environments/links/{env_b}/runs/launch"
            ))
            .query(&[("project_path", project_b.to_string_lossy().as_ref())])
            .json(&json!({"flow_name":"missing/lan-test-flow","summary":"Verify LAN TLS"}))
            .send()
            .await
            .unwrap();
        assert_eq!(retired.status(), reqwest::StatusCode::NOT_FOUND);

        let created = http_a
            .post(format!("{base_a}/workspace/api/conversations"))
            .json(&json!({
                "environment": env_b,
                "project_path": project_b.to_string_lossy(),
            }))
            .send()
            .await
            .expect("remote conversation create over LAN TLS");
        assert_eq!(created.status(), reqwest::StatusCode::OK);
        let created_json: Value = created.json().await.expect("created json");
        assert_eq!(
            created_json["environment_id"].as_str(),
            Some(env_b.as_str())
        );

        // 8. Restart server B: reuses persisted sharing port and A reconnects without re-pairing.
        let _ = stop_b.send(());
        let _ = task_b.await;
        lan_b.shutdown().await;
        drop(lan_b);

        let (base_b2, lan_b2, stop_b2, task_b2) = start_loopback_server(&cfg_b).await;
        let http = owner_client(&cfg_b);
        let restarted_sharing: Value = http
            .get(format!("{base_b2}/environment/sharing"))
            .send()
            .await
            .expect("restarted sharing")
            .json()
            .await
            .expect("restarted sharing json");
        assert_eq!(restarted_sharing["enabled"], true);
        assert_eq!(restarted_sharing["active"], true);
        assert_eq!(restarted_sharing["port"], saved_port);
        assert_eq!(restarted_sharing["origins"], json!([lan_origin_b]));

        let reconnected = http_a
            .get(format!(
                "{base_a}/workspace/api/environments/links/{env_b}/proxy/workspace/api/projects"
            ))
            .send()
            .await
            .expect("proxy after restart");
        assert_eq!(reconnected.status(), reqwest::StatusCode::OK);

        // 9. Disabling sharing on B immediately closes an active remote SSE proxy stream and
        // rejects new LAN connections, while local loopback HTTP on B keeps working normally.
        let mut sse_stream = http_a
            .get(format!(
                "{base_a}/workspace/api/environments/links/{env_b}/proxy/workspace/api/live/events"
            ))
            .send()
            .await
            .expect("open proxied sse stream");
        assert_eq!(sse_stream.status(), reqwest::StatusCode::OK);
        let initial_chunk = tokio::time::timeout(Duration::from_secs(5), sse_stream.chunk())
            .await
            .expect("initial sse chunk timeout")
            .expect("initial sse chunk ok")
            .expect("initial sse bytes");
        assert!(
            !initial_chunk.is_empty(),
            "expected initial SSE event frame"
        );

        let disabled_resp = http
            .put(format!("{base_b2}/environment/sharing"))
            .json(&json!({"enabled": false}))
            .send()
            .await
            .expect("disable sharing");
        assert_eq!(disabled_resp.status(), reqwest::StatusCode::OK);
        let disabled_json: Value = disabled_resp.json().await.expect("disabled json");
        assert_eq!(disabled_json["enabled"], false);
        assert_eq!(disabled_json["active"], false);
        assert_eq!(disabled_json["port"], saved_port);
        assert_eq!(disabled_json["origins"], json!([]));

        // The active proxied SSE stream MUST close immediately (not wait for 45s idle timeout).
        let close_started = Instant::now();
        let closed = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match sse_stream.chunk().await {
                    Ok(Some(_)) => continue,
                    Ok(None) | Err(_) => break,
                }
            }
        })
        .await;
        assert!(
            closed.is_ok(),
            "active remote SSE stream did not close immediately after disabling sharing ({:?})",
            close_started.elapsed()
        );

        // New LAN connections are rejected immediately.
        assert!(
            pinned_b
                .get(format!("{lan_origin_b}/environment"))
                .send()
                .await
                .is_err(),
            "disabled LAN listener must reject new connections"
        );
        // Local loopback HTTP on B continues working normally.
        let local_still_ok = http
            .get(format!("{base_b2}/workspace/api/projects"))
            .send()
            .await
            .expect("local loopback still works");
        assert_eq!(local_still_ok.status(), reqwest::StatusCode::OK);

        // 10. Re-enable sharing (reuses saved port), then revoke A's peer token on B and
        // verify subsequent requests from A are rejected.
        let reenabled: Value = http
            .put(format!("{base_b2}/environment/sharing"))
            .json(&json!({"enabled": true, "confirmed": true}))
            .send()
            .await
            .expect("re-enable sharing")
            .json()
            .await
            .expect("re-enable json");
        assert_eq!(reenabled["active"], true);
        assert_eq!(reenabled["port"], saved_port);

        let ok_again = http_a
            .get(format!(
                "{base_a}/workspace/api/environments/links/{env_b}/proxy/workspace/api/projects"
            ))
            .send()
            .await
            .expect("proxy after re-enable");
        assert_eq!(ok_again.status(), reqwest::StatusCode::OK);

        let tokens_json: Value = http
            .get(format!("{base_b2}/workspace/api/environment/tokens"))
            .send()
            .await
            .expect("list tokens")
            .json()
            .await
            .expect("tokens json");
        let token_id = tokens_json["tokens"][0]["token_id"]
            .as_str()
            .expect("token_id")
            .to_string();
        let revoke = http
            .post(format!(
                "{base_b2}/workspace/api/environment/tokens/{token_id}/revoke"
            ))
            .send()
            .await
            .expect("revoke token");
        assert_eq!(revoke.status(), reqwest::StatusCode::OK);

        let after_revoke_proxy = http_a
            .get(format!(
                "{base_a}/workspace/api/environments/links/{env_b}/proxy/workspace/api/projects"
            ))
            .send()
            .await
            .expect("proxy after revoke");
        assert_eq!(
            after_revoke_proxy.status(),
            reqwest::StatusCode::UNAUTHORIZED
        );
        let after_revoke_rpc = http_a
            .get(format!(
                "{base_a}/workspace/api/environments/links/{env_b}/projects"
            ))
            .send()
            .await
            .expect("rpc after revoke");
        assert_eq!(after_revoke_rpc.status(), reqwest::StatusCode::FORBIDDEN);

        // 11. Startup bind conflict records error in status without crashing local startup.
        let _ = stop_b2.send(());
        let _ = task_b2.await;
        lan_b2.shutdown().await;
        drop(lan_b2);

        let _occupied =
            std::net::TcpListener::bind(("127.0.0.1", saved_port)).expect("occupy saved lan port");
        let (base_b3, lan_b3, stop_b3, task_b3) = start_loopback_server(&cfg_b).await;
        let http = owner_client(&cfg_b);
        let errored_sharing: Value = http
            .get(format!("{base_b3}/environment/sharing"))
            .send()
            .await
            .expect("errored sharing status")
            .json()
            .await
            .expect("errored sharing json");
        assert_eq!(errored_sharing["enabled"], true);
        assert_eq!(errored_sharing["active"], false);
        assert_eq!(errored_sharing["port"], saved_port);
        assert_eq!(errored_sharing["origins"], json!([]));
        assert!(
            errored_sharing["error"]
                .as_str()
                .is_some_and(|message| !message.is_empty()),
            "expected startup bind error in status: {errored_sharing}"
        );

        let _ = stop_b3.send(());
        let _ = task_b3.await;
        lan_b3.shutdown().await;
        let _ = stop_a.send(());
        let _ = task_a.await;
        lan_a.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn revoking_peer_token_closes_only_its_open_sse_streams_and_pairing_codes_are_owner_only()
    {
        let temp = tempfile::tempdir().expect("temp");
        let cfg = settings(temp.path());
        let (base, lan_share, stop, task) = start_loopback_server(&cfg).await;
        let http = owner_client(&cfg);

        let enabled: Value = http
            .put(format!("{base}/environment/sharing"))
            .json(&json!({"enabled": true, "confirmed": true}))
            .send()
            .await
            .expect("enable sharing")
            .json()
            .await
            .expect("enabled json");
        let cert = enabled["cert_sha256"].as_str().expect("cert").to_string();
        let lan_origin = enabled["origins"][0]
            .as_str()
            .expect("lan origin")
            .to_string();
        let pinned = pinned_async_client(&cert);

        // Pair two independent peer tokens (A and B).
        let pair_peer = |label: &'static str| {
            let http = http.clone();
            let base = base.clone();
            async move {
                let code: Value = http
                    .post(format!("{base}/workspace/api/environment/pairing-codes"))
                    .json(&json!({"label": label}))
                    .send()
                    .await
                    .expect("create code")
                    .json()
                    .await
                    .expect("code json");
                let paired: Value = http
                    .post(format!("{base}/environment/pair"))
                    .json(&json!({"code": code["code"]}))
                    .send()
                    .await
                    .expect("pair")
                    .json()
                    .await
                    .expect("paired json");
                (
                    paired["token_id"].as_str().expect("token_id").to_string(),
                    paired["token"].as_str().expect("token").to_string(),
                )
            }
        };
        let (token_a_id, token_a_secret) = pair_peer("peer-a").await;
        let (_token_b_id, token_b_secret) = pair_peer("peer-b").await;

        // Peer tokens cannot create pairing codes (403 Forbidden), whether on LAN TLS or loopback.
        for (url_base, client) in [(lan_origin.as_str(), &pinned), (base.as_str(), &http)] {
            let resp = client
                .post(format!(
                    "{url_base}/workspace/api/environment/pairing-codes"
                ))
                .bearer_auth(&token_a_secret)
                .json(&json!({"label": "unauthorized-escalation"}))
                .send()
                .await
                .expect("peer pairing-code request");
            assert_eq!(resp.status(), reqwest::StatusCode::FORBIDDEN);
            let body: Value = resp.json().await.expect("403 json");
            assert_eq!(
                body["detail"],
                "Only the local machine owner can create pairing codes."
            );
        }

        // Open 3 live SSE streams: Token A (LAN TLS), Token B (LAN TLS), and local owner (HTTP).
        let sse_query = "/workspace/api/live/events?include_projects=true";
        let mut stream_a = pinned
            .get(format!("{lan_origin}{sse_query}"))
            .bearer_auth(&token_a_secret)
            .send()
            .await
            .expect("open stream A");
        assert_eq!(stream_a.status(), reqwest::StatusCode::OK);
        let mut stream_b = pinned
            .get(format!("{lan_origin}{sse_query}"))
            .bearer_auth(&token_b_secret)
            .send()
            .await
            .expect("open stream B");
        assert_eq!(stream_b.status(), reqwest::StatusCode::OK);
        let mut stream_owner = http
            .get(format!("{base}{sse_query}"))
            .send()
            .await
            .expect("open owner stream");
        assert_eq!(stream_owner.status(), reqwest::StatusCode::OK);

        // Drain initial snapshot frame from all three streams so all three are actively streaming.
        for (name, stream) in [
            ("token A", &mut stream_a),
            ("token B", &mut stream_b),
            ("owner", &mut stream_owner),
        ] {
            let initial = tokio::time::timeout(Duration::from_secs(5), stream.chunk())
                .await
                .unwrap_or_else(|_| panic!("{name} initial chunk timed out"))
                .unwrap_or_else(|e| panic!("{name} initial chunk error: {e}"))
                .unwrap_or_else(|| panic!("{name} stream closed prematurely"));
            assert!(!initial.is_empty(), "{name} initial frame empty");
        }

        // Revoke Token A.
        let revoke = http
            .post(format!(
                "{base}/workspace/api/environment/tokens/{token_a_id}/revoke"
            ))
            .send()
            .await
            .expect("revoke token A");
        assert_eq!(revoke.status(), reqwest::StatusCode::OK);

        // Token A's open SSE stream MUST close immediately (well below the 15s keepalive).
        let started = Instant::now();
        let closed_a = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                match stream_a.chunk().await {
                    Ok(Some(_)) => continue,
                    Ok(None) | Err(_) => break,
                }
            }
        })
        .await;
        assert!(
            closed_a.is_ok(),
            "revoked token A SSE stream did not close immediately ({:?})",
            started.elapsed()
        );

        // Trigger a live projects update and verify both Token B's and local owner's open SSE
        // streams remain alive and receive the new event frame.
        let project_dir = temp.path().join("live-project");
        fs::create_dir_all(&project_dir).expect("project dir");
        let reg = http
            .post(format!("{base}/workspace/api/projects/register"))
            .json(&json!({"project_path": project_dir}))
            .send()
            .await
            .expect("register project");
        assert_eq!(reg.status(), reqwest::StatusCode::OK);

        for (name, stream) in [("token B", &mut stream_b), ("owner", &mut stream_owner)] {
            let next_chunk = tokio::time::timeout(Duration::from_secs(5), stream.chunk())
                .await
                .unwrap_or_else(|_| {
                    panic!("{name} did not receive live event after token A revoke")
                })
                .unwrap_or_else(|e| panic!("{name} stream error after token A revoke: {e}"))
                .unwrap_or_else(|| {
                    panic!("{name} stream closed unexpectedly after token A revoke")
                });
            let text = String::from_utf8_lossy(&next_chunk);
            assert!(
                text.contains("projects"),
                "{name} expected live projects event, got: {text}"
            );
        }

        drop(stream_b);
        drop(stream_owner);
        let _ = stop.send(());
        let _ = task.await;
        lan_share.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn wildcard_lan_bind_without_lan_address_fails_invite_creation_cleanly() {
        let temp = tempfile::tempdir().expect("temp");
        let cfg = settings(temp.path());
        let store = spark_storage::ConversationStore::open(&cfg.data_dir).expect("open store");
        let backend =
            spark_workspace::WorkspaceConversationService::default_agent_turn_backend(&cfg);
        let (app, lan_share) = spark_http::build_app_with_lan_share(
            cfg.clone(),
            store,
            backend,
            std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        )
        .expect("build app with wildcard lan share");
        lan_share
            .controller()
            .set_origin_resolver_for_tests(|addr| {
                spark_http::collect_lan_origins(
                    addr,
                    Some("localhost"),
                    &[std::net::Ipv4Addr::LOCALHOST],
                )
            })
            .await;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let base = spark_http::listener_url(listener.local_addr().expect("addr"));
        let (stop, stop_rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = spark_http::serve(listener, app, async move {
                let _ = stop_rx.await;
            })
            .await;
        });

        let http = owner_client(&cfg);
        let enabled: Value = http
            .put(format!("{base}/environment/sharing"))
            .json(&json!({"enabled": true, "confirmed": true}))
            .send()
            .await
            .expect("enable sharing")
            .json()
            .await
            .expect("enabled json");
        assert_eq!(enabled["enabled"], true);
        assert_eq!(enabled["active"], true);
        assert_eq!(
            enabled["origins"],
            json!([]),
            "wildcard bind with no LAN address must not fall back to 127.0.0.1"
        );

        let invite_resp = http
            .post(format!("{base}/environment/invites"))
            .json(&json!({}))
            .send()
            .await
            .expect("create invite");
        assert_eq!(invite_resp.status(), reqwest::StatusCode::BAD_REQUEST);
        let detail: Value = invite_resp.json().await.expect("invite error json");
        assert_eq!(
            detail["detail"],
            "No reachable local network address was found for this machine."
        );

        let _ = stop.send(());
        let _ = task.await;
        lan_share.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unlabeled_invite_redemption_defaults_peer_token_label_to_connecting_display_name() {
        let temp_a = tempfile::tempdir().expect("temp a");
        let temp_b = tempfile::tempdir().expect("temp b");
        let cfg_a = settings(temp_a.path());
        let cfg_b = settings(temp_b.path());
        let (base_a, lan_a, stop_a, task_a) = start_loopback_server(&cfg_a).await;
        let http_a = owner_client(&cfg_a);
        let (base_b, lan_b, stop_b, task_b) = start_loopback_server(&cfg_b).await;
        let http = owner_client(&cfg_b);

        let enabled = http
            .put(format!("{base_b}/environment/sharing"))
            .json(&json!({"enabled": true, "confirmed": true}))
            .send()
            .await
            .expect("enable sharing on B");
        assert_eq!(enabled.status(), reqwest::StatusCode::OK);

        // Create invite on B WITHOUT setting a label.
        let invite_json: Value = http
            .post(format!("{base_b}/environment/invites"))
            .json(&json!({}))
            .send()
            .await
            .expect("create unlabeled invite")
            .json()
            .await
            .expect("invite json");
        let raw_invite = invite_json["invite"].as_str().expect("invite string");

        // Redeem on A without --label.
        let link_resp = http_a
            .post(format!("{base_a}/workspace/api/environments/links"))
            .json(&json!({"invite": raw_invite}))
            .send()
            .await
            .expect("redeem invite");
        assert_eq!(link_resp.status(), reqwest::StatusCode::OK);

        let tokens_json: Value = http
            .get(format!("{base_b}/workspace/api/environment/tokens"))
            .send()
            .await
            .expect("list tokens on B")
            .json()
            .await
            .expect("tokens json");
        assert_eq!(
            tokens_json["tokens"][0]["environment_id"],
            spark_storage::environment::ensure_environment_id(&cfg_a.data_dir).unwrap()
        );
        let label = tokens_json["tokens"][0]["label"]
            .as_str()
            .expect("token label");
        assert_eq!(label, spark_common::machine_display_name());
        assert!(!label.starts_with("Spark environment "));

        let _ = stop_b.send(());
        let _ = task_b.await;
        lan_b.shutdown().await;
        let _ = stop_a.send(());
        let _ = task_a.await;
        lan_a.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_sessions_bind_tokens_and_reject_spoofing_before_delivery() {
    let home = tempfile::tempdir().unwrap();
    let cfg = settings(home.path());
    let app = crate::store_app_default(cfg.clone());
    let repo = EnvironmentRepository::new(&cfg.data_dir);
    let (code, _) = repo.create_pairing_code("caller").unwrap();
    let caller = "11c0768b-65cc-4467-bbda-ddeb379289a9";
    let pair_body = |id: &str| json!({"code":code,"environment_id":id}).to_string();
    let peer = Some("10.45.51.2:8000");
    for id in [" ", "bad@id"] {
        let resp = send(
            &app,
            "POST",
            "/environment/pair",
            peer,
            &[],
            Some(&pair_body(id)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
    let resp = send(
        &app,
        "POST",
        "/environment/pair",
        peer,
        &[],
        Some(&pair_body(caller)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = json(resp).await;
    let token = body["token"].as_str().unwrap();
    assert_eq!(
        repo.tokens().unwrap()[0].environment_id.as_deref(),
        Some(caller)
    );
    let (other, _) = repo.create_pairing_code("").unwrap();
    let (_, unbound) = repo.pair(&other, "").unwrap().unwrap();
    let agent = crate::shared_store(&cfg.data_dir)
        .agent_tokens
        .token(AgentSession::Conversation("remote".into()))
        .unwrap();
    let create = "/workspace/api/conversations/remote";
    let message = "/workspace/api/conversations/by-handle/amber-fox/messages/remote";
    let auth = format!("Bearer {token}");
    for path in [create, message] {
        for bearer in [None, Some(&unbound), Some(&agent)] {
            let headers = bearer.map(|token| ("authorization", format!("Bearer {token}")));
            let headers: Vec<_> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
            assert_eq!(
                send(&app, "POST", path, Some(LOCAL), &headers, Some("{"))
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let valid = json!({"sender":{"conversation_id":"peer","conversation_handle":"amber-fox","project_path":"/peer","conversation_kind":"chat"},"message":"hello"});
        for (key, value) in [
            ("environment_id", json!(caller)),
            ("conversation_handle", json!("bad-fox@hop")),
            ("conversation_handle", json!("bad-fox; echo")),
            ("title", json!("x".repeat(513))),
        ] {
            let mut invalid = valid.clone();
            invalid["sender"][key] = value;
            let response = send(
                &app,
                "POST",
                path,
                Some(LOCAL),
                &[("authorization", &auth)],
                Some(&invalid.to_string()),
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path} {key}");
        }
    }
    for (path, body) in [
        (create, json!({"environment":"third"})),
        (create, json!({"source":"fake"})),
        (
            create,
            json!({"message":"impersonate","from_conversation_handle":"amber-fox"}),
        ),
        (
            "/workspace/api/conversations/by-handle/amber-fox@hop/messages/remote",
            json!({"sender":{"conversation_id":"peer","conversation_handle":"amber-fox","project_path":"/peer","conversation_kind":"chat"},"message":"hi"}),
        ),
    ] {
        assert_eq!(
            send(
                &app,
                "POST",
                path,
                Some(LOCAL),
                &[("authorization", &auth)],
                Some(&body.to_string())
            )
            .await
            .status(),
            StatusCode::BAD_REQUEST
        );
    }
    repo.revoke_token(body["token_id"].as_str().unwrap())
        .unwrap();
    assert_eq!(
        send(
            &app,
            "POST",
            create,
            Some(LOCAL),
            &[("authorization", &auth)],
            Some("{}")
        )
        .await
        .status(),
        StatusCode::UNAUTHORIZED
    );
}

async fn session_post(app: &Router, path: &str, body: Value) -> Value {
    let response = send(app, "POST", path, Some(LOCAL), &[], Some(&body.to_string())).await;
    let status = response.status();
    let payload = json(response).await;
    assert!(status.is_success(), "{path} {status}: {payload}");
    payload
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_sessions_cross_identical_handles_and_create_in_all_modes() {
    use super::workspace_conversation_turn_route_contracts::ScriptedAgentTurnBackend;
    use spark_storage::ConversationRepository;
    let homes = [(); 2].map(|_| tempfile::tempdir().unwrap());
    let [a, b] = homes.each_ref().map(|home| settings(home.path()));
    let [app_a, app_b] = [&a, &b].map(|cfg| {
        fs::create_dir_all(&cfg.config_dir).unwrap();
        fs::create_dir_all(&cfg.project_root).unwrap();
        crate::shared_store(&cfg.data_dir)
            .ensure_project_paths(cfg.project_root.to_str().unwrap())
            .unwrap();
        fs::write(
            cfg.config_dir.join("spark.toml"),
            "[models]\nprovider='codex'\nmodel='test-model'\n",
        )
        .unwrap();
        crate::store_app(
            cfg.clone(),
            Arc::new(ScriptedAgentTurnBackend::new(vec![
                    spark_agent_adapter::AgentTurnOutput {
                        final_assistant_text: Some("Done".into()),
                        ..Default::default()
                    };
                    10
                ])),
        )
    });
    let [sa, sb] = [&a, &b].map(|cfg| crate::shared_store(&cfg.data_dir));
    let (aid, bid) = (sa.environment_id(), sb.environment_id());
    let [ra, rb] = [sa.clone(), sb.clone()].map(ConversationRepository::new);
    let [ea, eb] = [&a, &b].map(|cfg| EnvironmentRepository::new(&cfg.data_dir));
    let handle = "amber-fox";
    for (repo, cfg, id) in [(&ra, &a, "local-chat"), (&rb, &b, "remote-chat")] {
        repo.conversation_handle(id, Some(handle)).unwrap();
        repo.touch_conversation(id, cfg.project_root.to_str().unwrap())
            .unwrap();
    }
    let (oa, ob) = (serve(app_a.clone()).await, serve(app_b.clone()).await);
    // Pair in storage so this test doesn't exhaust the process-wide loopback pairing limit.
    let pair_link = |from: &EnvironmentRepository,
                     to: &EnvironmentRepository,
                     caller: &str,
                     target: &str,
                     origin: &str,
                     label: &str| {
        let (code, _) = to.create_pairing_code("").unwrap();
        let (_, token) = to
            .pair_environment(&code, "Home A", Some(caller.into()))
            .unwrap()
            .unwrap();
        from.save_link(
            &EnvironmentLink {
                environment_id: target.into(),
                origin: origin.into(),
                label: label.into(),
                cert_sha256: None,
                created_at: spark_storage::environment::now(),
            },
            &token,
        )
        .unwrap();
    };
    pair_link(&ea, &eb, aid, bid, &ob, "Home B");
    let path =
        |env: &str| format!("/workspace/api/conversations/by-handle/{handle}@{env}/messages");
    let body = json!({"conversation_handle":handle,"message":"first"});
    let token = sa
        .agent_tokens
        .token(AgentSession::Conversation("local-chat".into()))
        .unwrap();
    agent_request(
        &app_a,
        &token,
        "POST",
        &path(bid),
        json!({"conversation_handle":"blue-bird","message":"forged"}),
        StatusCode::FORBIDDEN,
    )
    .await;
    agent_request(
        &app_a,
        &token,
        "POST",
        "/workspace/api/conversations",
        json!({"environment":bid,"from_conversation_handle":"blue-bird","message":"forged"}),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(rb.inbox_events("remote-chat").unwrap().is_empty());
    let sent = agent_request(
        &app_a,
        &token,
        "POST",
        &path("home%20b"),
        body.clone(),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(sent["conversation_handle"], format!("{handle}@{bid}"));
    assert_eq!(sent["can_reply"], false);
    // Even without a reverse link, B can show the authenticated sender as unavailable.
    let incoming = json(
        send(
            &app_b,
            "GET",
            "/workspace/api/conversation-peer-links",
            Some(LOCAL),
            &[],
            None,
        )
        .await,
    )
    .await;
    assert_eq!(incoming["remote_links"][0]["source_handle"], handle);
    assert_eq!(
        incoming["remote_links"][0]["source_environment_label"],
        "Home A"
    );
    assert!(ra.inbox_events("local-chat").unwrap().is_empty());
    let event = &rb.inbox_events("remote-chat").unwrap()[0];
    assert_eq!(event.payload["sender"]["environment_id"], aid);
    assert_eq!(event.payload["sender"]["conversation_id"], "local-chat");
    assert_eq!(
        event.payload["sender"]["conversation_handle"],
        format!("{handle}@{aid}")
    );
    let snapshot = |repo: &ConversationRepository, id: &str| {
        repo.read_snapshot(id, None).unwrap().unwrap().to_string()
    };
    let first = snapshot(&rb, "remote-chat");
    assert!(
        first.contains("remote project") && first.contains(&format!("no link to Home A ({aid})")),
        "{first}"
    );
    pair_link(&eb, &ea, bid, aid, &oa, "A");
    let reply = session_post(
        &app_b,
        &path(&aid[..10]),
        json!({"conversation_handle":handle,"message":"reply"}),
    )
    .await;
    assert_eq!(reply["can_reply"], true);
    assert_eq!(
        ra.inbox_events("local-chat").unwrap()[0].payload["sender"]["environment_id"],
        bid
    );
    let local = snapshot(&ra, "local-chat");
    assert!(
        local.contains(&format!("spark send --to {handle}@{bid} --message -")),
        "{local}"
    );
    let create = "/workspace/api/conversations";
    for mut request in [
        json!({}),
        json!({"detached":true,"message":"human opening"}),
        json!({"from_conversation_handle":handle,"message":"peer opening"}),
    ] {
        request["environment"] = json!(bid);
        request["project_path"] = json!(b.project_root);
        let result = if request["from_conversation_handle"].is_string() {
            let result = agent_request(
                &app_a,
                &token,
                "POST",
                create,
                request.clone(),
                StatusCode::OK,
            )
            .await;
            let id = result["conversation_id"].as_str().unwrap();
            let head = rb.read_head(id, None).unwrap().unwrap();
            assert_eq!(head["created_by_conversation_id"], "local-chat");
            assert_eq!(head["created_by_environment_id"], aid);
            let graph = json(send(&app_a, "GET", &format!(
                "/workspace/api/environments/links/{bid}/proxy/workspace/api/conversation-peer-links?include_chats=true"
            ), Some(LOCAL), &[], None).await).await;
            assert_eq!(graph["environment_id"], bid, "{graph}");
            assert_eq!(graph["links"], json!([]));
            let incoming = graph["remote_links"].as_array().unwrap();
            assert_eq!(incoming.len(), 2);
            for target in ["remote-chat", id] {
                assert!(incoming.iter().any(|link| link["target"] == target
                    && link["source_environment_id"] == aid
                    && link["source"] == "local-chat"
                    && link["count"] == 1));
            }
            let child = graph["rows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["id"] == id)
                .unwrap();
            assert_eq!(
                child["payload"]["metadata"]["created_by_environment_id"],
                aid
            );
            assert_eq!(
                child["payload"]["metadata"]["created_by_conversation_id"],
                "local-chat"
            );
            assert_eq!(
                rb.inbox_events(id).unwrap()[0].payload["sender"]["conversation_id"],
                "local-chat"
            );
            result
        } else {
            session_post(&app_a, create, request.clone()).await
        };
        assert!(result["conversation_handle"]
            .as_str()
            .unwrap()
            .ends_with(&format!("@{bid}")));
        assert_eq!(result["can_reply"], true);
        assert_eq!(result["environment_label"], "Home B");
        let id = result["conversation_id"].as_str().unwrap();
        let events = rb.inbox_events(id).unwrap();
        assert_eq!(
            events.len(),
            usize::from(request["from_conversation_handle"].is_string())
        );
        if let Some(message) = request["message"].as_str() {
            assert_eq!(result["message_accepted"], true);
            assert!(snapshot(&rb, id).contains(message));
        } else {
            assert!(result.get("message_accepted").is_none())
        }
    }
    let outgoing = || {
        let spark_workspace::live::ConversationReadOutcome::Rows(page) =
            spark_workspace::live::read_conversation_page(
                &a,
                &sa,
                "local-chat",
                a.project_root.to_str().unwrap(),
                50,
                None,
            )
            .unwrap()
        else {
            panic!("unexpected reset")
        };
        page["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["payload"]["kind"] == "peer_message")
            .cloned()
            .collect::<Vec<_>>()
    };
    assert!(
        outgoing()
            .iter()
            .any(|row| row["payload"]["content"] == "peer opening"),
        "{:?}",
        snapshot(&ra, "local-chat")
    );
    let sent = session_post(&app_a, &path(bid), body.clone()).await;
    assert_eq!(sent["can_reply"], true);
    let recorded = json!(outgoing()).to_string();
    assert!(recorded.contains("peer_message") && recorded.contains(&format!("{handle}@{bid}")));
    let (_, token) = ea.link(bid).unwrap().unwrap();
    link(&a, "mismatch", &ob, &token);
    let failed = send(
        &app_a,
        "POST",
        &path("mismatch"),
        Some(LOCAL),
        &[],
        Some(&json!({"conversation_handle":handle,"message":"unverified"}).to_string()),
    )
    .await;
    assert!(!failed.status().is_success());
    assert!(text(failed).await.contains("identity"));
    assert_eq!(recorded, json!(outgoing()).to_string());
    link(&a, "missing", &ob, &token);
    for selector in ["mi", "unknown", "a@b", ""] {
        let failed = send(
            &app_a,
            "POST",
            &path(selector),
            Some(LOCAL),
            &[],
            Some(&body.to_string()),
        )
        .await;
        assert!(!failed.status().is_success());
    }
}

pub(super) async fn agent_request(
    app: &Router,
    token: &str,
    method: &str,
    path: &str,
    body: Value,
    expected: StatusCode,
) -> Value {
    let response = send(
        app,
        method,
        path,
        Some(LOCAL),
        &[("authorization", &format!("Bearer {token}"))],
        (!body.is_null()).then(|| body.to_string()).as_deref(),
    )
    .await;
    let status = response.status();
    let payload = json(response).await;
    assert_eq!(status, expected, "{method} {path} {body}: {payload}");
    payload
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_attribution_rejects_forgery_before_writing_and_preserves_peer_access() {
    use super::workspace_conversation_turn_route_contracts::ScriptedAgentTurnBackend;
    let home = tempfile::tempdir().unwrap();
    let cfg = settings(home.path());
    let other = home.path().join("other");
    for dir in [&cfg.project_root, &other, &cfg.config_dir] {
        fs::create_dir_all(dir).unwrap();
    }
    crate::shared_store(&cfg.data_dir)
        .ensure_project_paths(other.to_str().unwrap())
        .unwrap();
    crate::shared_store(&cfg.data_dir)
        .ensure_project_paths(cfg.project_root.to_str().unwrap())
        .unwrap();
    fs::write(
        cfg.config_dir.join("spark.toml"),
        "[models]\nprovider='codex'\nmodel='test-model'\n",
    )
    .unwrap();
    let app = crate::store_app(
        cfg.clone(),
        Arc::new(ScriptedAgentTurnBackend::new(vec![
                spark_agent_adapter::AgentTurnOutput {
                    final_assistant_text: Some("Done".into()),
                    ..Default::default()
                };
                8
            ])),
    );
    let store = crate::shared_store(&cfg.data_dir);
    let repo = spark_storage::ConversationRepository::new(store.clone());
    let [alice, bob] = [("alice", "amber-fox"), ("bob", "blue-bird")].map(|(id, handle)| {
        repo.conversation_handle(id, Some(handle)).unwrap();
        crate::conversations(cfg.clone())
            .start_turn(
                id,
                spark_workspace::ConversationTurnRequest {
                    project_path: cfg.project_root.to_str().unwrap().into(),
                    message: "Ready".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        store
            .agent_tokens
            .token(AgentSession::Conversation(id.into()))
            .unwrap()
    });
    let create = "/workspace/api/conversations";
    let messages = "/workspace/api/conversations/by-handle/blue-bird/messages";
    let before = || ["alice", "bob"].map(|id| repo.read_snapshot(id, None).unwrap().unwrap());
    let snapshots = before();
    agent_request(
        &app,
        &alice,
        "POST",
        create,
        json!({"created_by_conversation_id":"bob"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    for from in ["blue-bird", "never-known"] {
        for (route, body) in [
            (
                messages,
                json!({"conversation_handle":from,"message":"forged"}),
            ),
            (
                create,
                json!({"from_conversation_handle":from,"message":"forged","project_path":other}),
            ),
        ] {
            agent_request(&app, &alice, "POST", route, body, StatusCode::FORBIDDEN).await;
        }
    }
    for (route, body) in [
        (create, json!({"detached":true,"message":"human"})),
        (
            "/workspace/api/conversations/bob/turns",
            json!({"message":"human"}),
        ),
        (
            "/workspace/api/conversations/bob/turns/t/retry",
            json!({"project_path":cfg.project_root}),
        ),
    ] {
        agent_request(&app, &alice, "POST", route, body, StatusCode::FORBIDDEN).await;
    }
    assert_eq!(snapshots, before());
    for id in ["alice", "bob"] {
        assert!(repo.inbox_events(id).unwrap().is_empty());
    }

    agent_request(
        &app,
        &alice,
        "POST",
        messages,
        json!({"conversation_handle":"Amber-Fox","message":"local"}),
        StatusCode::ACCEPTED,
    )
    .await;
    assert_eq!(
        repo.inbox_events("bob").unwrap()[0].payload["sender"]["conversation_id"],
        "alice"
    );
    for project in [&cfg.project_root, &other] {
        let child = agent_request(
            &app,
            &alice,
            "POST",
            create,
            json!({"project_path":project,"message":"opening"}),
            StatusCode::OK,
        )
        .await;
        let id = child["conversation_id"].as_str().unwrap();
        let path = format!(
            "{create}/by-handle/{}",
            child["conversation_handle"].as_str().unwrap()
        );
        let page = agent_request(&app, &bob, "GET", &path, Value::Null, StatusCode::OK).await;
        assert_eq!(
            crate::row_payloads(&page, "conversation")[0]["metadata"]["created_by_conversation_id"],
            "alice"
        );
        agent_request(
            &app,
            &bob,
            "POST",
            &format!("{path}/messages"),
            json!({"conversation_handle":"blue-bird","message":"peer"}),
            StatusCode::ACCEPTED,
        )
        .await;
        let events = repo.inbox_events(id).unwrap();
        assert_eq!(events[0].payload["sender"]["conversation_id"], "alice");
        assert_eq!(events[1].payload["sender"]["conversation_id"], "bob");
        assert_eq!(
            repo.read_snapshot(id, None).unwrap().unwrap()["created_by_conversation_id"],
            "alice"
        );
    }
    let [a, b] = before();
    for (snapshot, count) in [(a, 3), (b, 2)] {
        assert_eq!(
            snapshot["segments"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|s| s["kind"] == "peer_message")
                .count(),
            count
        );
    }
}

#[tokio::test]
async fn retired_linked_environment_workflow_endpoints_return_not_found() {
    let home = tempfile::tempdir().unwrap();
    let cfg = settings(home.path());
    let app = crate::store_app_default(cfg.clone());
    link(&cfg, "remote", "http://127.0.0.1:1", "token");

    for (method, path) in [
        ("GET", "/workspace/api/environments/links/remote/flows"),
        (
            "GET",
            "/workspace/api/environments/links/remote/flows/ops/run/files",
        ),
        (
            "POST",
            "/workspace/api/environments/links/remote/runs/launch?project_path=/remote",
        ),
        (
            "POST",
            "/workspace/api/environments/links/remote/attractor/pipelines/run-1/cancel",
        ),
        (
            "POST",
            "/workspace/api/environments/links/remote/attractor/pipelines/run-1/questions/q1/answer",
        ),
        ("GET", "/workspace/api/runs/run-1/report"),
        (
            "POST",
            "/workspace/api/environments/links/remote/missions?project_path=/remote",
        ),
        (
            "POST",
            "/workspace/api/environments/links/remote/missions/m/start?project_path=/remote",
        ),
        ("GET", "/workspace/api/missions/m/report"),
    ] {
        let body = (method == "POST").then_some("{}");
        let response = send(&app, method, path, Some(LOCAL), &[], body).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{method} {path}");
    }
}

#[tokio::test]
async fn agent_controls_and_proxy() {
    let home = tempfile::tempdir().unwrap();
    let cfg = settings(home.path());
    fs::create_dir_all(&cfg.project_root).unwrap();
    let app = crate::store_app_default(cfg.clone());
    spark_storage::ProjectRegistry::new(&cfg.data_dir)
        .ensure_project_paths(cfg.project_root.to_str().unwrap())
        .unwrap();
    let (peer, _) = fake_peer(&cfg).await;
    let store = crate::shared_store(&cfg.data_dir);
    spark_storage::ConversationRepository::new(store.clone())
        .touch_conversation("caller", cfg.project_root.to_str().unwrap())
        .unwrap();
    let chat = store
        .agent_tokens
        .token(AgentSession::Conversation("caller".into()))
        .unwrap();
    let target = format!("{PROXY}workspace/api/projects");
    let (_, paired) = pair_token(&app, "laptop").await;
    for (method, path, body) in [
        ("GET", target.as_str(), Value::Null),
        ("POST", &target, json!({})),
        ("GET", "/environment/sharing", Value::Null),
        (
            "POST",
            "/workspace/api/conversations",
            json!({"environment":"env-b"}),
        ),
        (
            "POST",
            "/workspace/api/conversations/by-handle/blue-bird@env-b/messages",
            json!({"conversation_handle":"caller","message":"hello"}),
        ),
    ] {
        agent_request(&app, &paired, method, path, body, StatusCode::FORBIDDEN).await;
    }
    for (method, path, body, expected) in [
        (
            "POST",
            "/workspace/api/projects/acp-sign-in",
            json!({"harness_id":"missing","method_id":"browser"}),
            StatusCode::NOT_FOUND,
        ),
        (
            "DELETE",
            "/workspace/api/projects/acp-sign-in?harness_id=missing",
            Value::Null,
            StatusCode::OK,
        ),
    ] {
        agent_request(
            &app,
            &chat,
            method,
            path,
            body.clone(),
            StatusCode::FORBIDDEN,
        )
        .await;
        agent_request(&app, &paired, method, path, body, expected).await;
    }
    agent_request(&app, &chat, "GET", &target, Value::Null, StatusCode::OK).await;
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        agent_request(
            &app,
            &chat,
            method,
            &target,
            json!({}),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    for path in [
        "environment/tokens",
        "environment/tokens?all=true",
        "environment/tokens/x",
        "environments/links/back/proxy/workspace/api/projects",
    ] {
        agent_request(
            &app,
            &chat,
            "GET",
            &format!("{PROXY}workspace/api/{path}"),
            Value::Null,
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    for (method, path) in [
        ("POST", "environments/links"),
        ("DELETE", "environments/links/env-b"),
        ("GET", "environment/tokens"),
        ("POST", "environment/tokens/x/revoke"),
        ("POST", "claude/login"),
        ("POST", "claude/login/code"),
        ("DELETE", "claude/login"),
        ("POST", "codex/login"),
        ("DELETE", "codex/login"),
        ("PUT", "conversations/other/settings"),
    ] {
        agent_request(
            &app,
            &chat,
            method,
            &format!("/workspace/api/{path}"),
            json!({}),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    assert_eq!(peer.seen.lock().unwrap().len(), 1);
    agent_request(
        &app,
        &chat,
        "POST",
        "/workspace/api/triggers",
        json!({
            "project_path": cfg.project_root,
            "name": "Notify",
            "source_type": "webhook",
            "action": {"mode": "conversation", "conversation_id": "caller", "message": "Ping"},
            "source": {}
        }),
        StatusCode::OK,
    )
    .await;
}

#[tokio::test]
async fn agent_plan_mode_is_live_and_allows_messages_and_plan_children() {
    let home = tempfile::tempdir().unwrap();
    let cfg = settings(home.path());
    fs::create_dir_all(&cfg.project_root).unwrap();
    crate::shared_store(&cfg.data_dir)
        .ensure_project_paths(cfg.project_root.to_str().unwrap())
        .unwrap();
    let app = crate::store_app_default(cfg.clone());
    let store = crate::shared_store(&cfg.data_dir);
    let create = "/workspace/api/conversations";
    let plan = json!({"project_path":cfg.project_root,"chat_mode":"plan"});
    let parent = json(
        send(
            &app,
            "POST",
            create,
            Some(LOCAL),
            &[],
            Some(&plan.to_string()),
        )
        .await,
    )
    .await;
    let id = parent["conversation_id"].as_str().unwrap();
    let token = store
        .agent_tokens
        .token(AgentSession::Conversation(id.into()))
        .unwrap();
    let path = format!("{create}/{id}/settings");
    let chat = json!({"project_path":cfg.project_root,"chat_mode":" CHAT "});
    agent_request(
        &app,
        &token,
        "PUT",
        &path,
        chat.clone(),
        StatusCode::FORBIDDEN,
    )
    .await;
    for body in [chat, json!({"project_path":cfg.project_root})] {
        agent_request(&app, &token, "POST", create, body, StatusCode::FORBIDDEN).await;
    }
    let child = agent_request(&app, &token, "POST", create, plan, StatusCode::OK).await;
    assert_eq!(child["chat_mode"], "plan");
    let messages = format!(
        "{create}/by-handle/{}/messages",
        child["conversation_handle"].as_str().unwrap()
    );
    agent_request(
        &app,
        &token,
        "POST",
        &messages,
        json!({"conversation_handle":parent["conversation_handle"],"message":"hello"}),
        StatusCode::ACCEPTED,
    )
    .await;
    let update = json!({"project_path":cfg.project_root,"chat_mode":"chat","expected_revision":parent["settings"]["models"]["revision"]});
    let changed = send(
        &app,
        "PUT",
        &path,
        Some(LOCAL),
        &[],
        Some(&update.to_string()),
    )
    .await;
    assert_eq!(changed.status(), StatusCode::OK, "{}", text(changed).await);
    agent_request(
        &app,
        &token,
        "POST",
        create,
        json!({"project_path":cfg.project_root}),
        StatusCode::OK,
    )
    .await;
}

#[tokio::test]
async fn remote_conversation_question_answers_require_owner_and_reject_agents() {
    let home = tempfile::tempdir().unwrap();
    let cfg = settings(home.path());
    fs::create_dir_all(&cfg.project_root).unwrap();
    crate::shared_store(&cfg.data_dir)
        .ensure_project_paths(cfg.project_root.to_str().unwrap())
        .unwrap();
    let app = crate::store_app_default(cfg.clone());
    let store = crate::shared_store(&cfg.data_dir);
    let repo = spark_storage::ConversationRepository::new(store.clone());
    let project = cfg.project_root.to_str().unwrap();
    let [owner, other] = [("owner", "amber-fox"), ("other", "blue-bird")].map(|(id, handle)| {
        repo.conversation_handle(id, Some(handle)).unwrap();
        repo.touch_conversation(id, project).unwrap();
        store
            .agent_tokens
            .token(AgentSession::Conversation(id.into()))
            .unwrap()
    });
    let (peer, _) = fake_peer(&cfg).await;

    let (_, paired) = pair_token(&app, "laptop").await;
    let remote_conv_answer =
        "/workspace/api/environments/links/env-b/conversations/chat-1/request-user-input/req-1/answer";
    for token in [&other, &owner, &paired] {
        agent_request(
            &app,
            token,
            "POST",
            remote_conv_answer,
            json!({"answers":{"q1":"yes"}}),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    let owner_answer = send(
        &app,
        "POST",
        remote_conv_answer,
        Some(LOCAL),
        &[],
        Some(&json!({"answers":{"q1":"yes"}}).to_string()),
    )
    .await;
    assert_eq!(owner_answer.status(), StatusCode::OK);

    let writes: Vec<_> = peer
        .seen()
        .into_iter()
        .filter(|r| r.method == "POST")
        .map(|r| r.target)
        .collect();
    assert_eq!(
        writes,
        ["/workspace/api/conversations/chat-1/request-user-input/req-1/answer"]
    );
}
