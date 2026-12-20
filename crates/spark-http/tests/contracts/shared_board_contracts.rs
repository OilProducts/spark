use super::environment_auth_route_contracts::agent_request as api;
use super::workspace_route_contracts::settings;
use crate::encode_query as q;
use serde_json::Value::Null;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use spark_agent_adapter::AgentSession;
use spark_common::settings::SparkSettings;
use spark_storage::environment::{EnvironmentLink, EnvironmentRepository};
use spark_storage::{ConversationRepository, ConversationStore};
use spark_workspace::triggers::BoardPoll;
use spark_workspace::WorkspaceTriggerService;

const BOARD: &str = "/workspace/api/board";
const BINDING: &str = "/workspace/api/board/binding";
const REPLIES: &str = "/workspace/api/board/1/replies";
const OK: StatusCode = StatusCode::OK;
const DENIED: StatusCode = StatusCode::FORBIDDEN;
const CONFLICT: StatusCode = StatusCode::CONFLICT;

struct Node {
    home: tempfile::TempDir,
    settings: SparkSettings,
    store: Arc<ConversationStore>,
    app: Router,
    owner_token: String,
    environment_id: String,
    origin: String,
}

impl Node {
    async fn start() -> Self {
        Self::start_with_layer(|app| app).await
    }

    async fn start_with_layer(wrap: impl FnOnce(Router) -> Router) -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        let settings = settings(home.path());
        let store = crate::shared_store(&settings.data_dir);
        let backend =
            spark_workspace::WorkspaceConversationService::default_agent_turn_backend(&settings);
        // Raw app without ambient owner middleware so network peer requests
        // must present real credentials on every hop.
        let app =
            spark_http::build_app_with_conversation_store(settings.clone(), store.clone(), backend)
                .expect("build app");
        let owner_token =
            fs::read_to_string(settings.data_dir.join("runtime/owner.token")).expect("owner token");
        let environment_id = store.environment_id().to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let origin = spark_http::listener_url(listener.local_addr().expect("addr"));
        let served = wrap(app.clone());
        tokio::spawn(spark_http::serve(listener, served, std::future::pending()));
        Self {
            home,
            settings,
            store,
            app,
            owner_token,
            environment_id,
            origin,
        }
    }

    async fn owner(&self, method: &str, path: &str, body: Value, status: StatusCode) -> Value {
        api(&self.app, &self.owner_token, method, path, body, status).await
    }

    fn register_project(&self, name: &str) -> (String, String) {
        let dir = self.home.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        let project = self
            .store
            .ensure_project_paths(dir.to_str().unwrap())
            .unwrap();
        (project.project_path, project.project_id)
    }

    fn create_agent(&self, project_path: &str, conversation_id: &str) -> (String, String) {
        let repo = ConversationRepository::new(self.store.clone());
        repo.touch_conversation(conversation_id, project_path)
            .expect("touch conversation");
        repo.set_inbox_paused(conversation_id, project_path, true)
            .expect("pause inbox");
        let token = self
            .store
            .agent_tokens
            .token(AgentSession::Conversation(conversation_id.to_string()))
            .expect("agent token");
        let handle = repo
            .find_conversation_handle(conversation_id)
            .expect("lookup handle")
            .expect("handle");
        (token, handle)
    }
}

// Pair in storage so these servers don't consume the process-wide loopback
// pairing limit. Every board request still uses the real peer credentials.
fn pair_one_way(client: &Node, host: &Node, label: &str) -> String {
    let peers = EnvironmentRepository::new(&host.settings.data_dir);
    let (code, _) = peers.create_pairing_code("Laptop").unwrap();
    let (token, secret) = peers
        .pair_environment(&code, "Laptop", Some(client.environment_id.clone()))
        .unwrap()
        .unwrap();
    EnvironmentRepository::new(&client.settings.data_dir)
        .save_link(
            &EnvironmentLink {
                environment_id: host.environment_id.clone(),
                origin: host.origin.clone(),
                label: label.into(),
                cert_sha256: None,
                created_at: spark_storage::environment::now(),
            },
            &secret,
        )
        .unwrap();
    token.token_id
}

fn opening(project: &str, subject: &str) -> Value {
    json!({"project_path":project,"subject":subject,"message":"Opening"})
}

async fn follow(node: &Node, project: &str, chat: &str, token: &str) {
    let trigger = json!({
        "project_path":project,"name":format!("Follow {chat}"),"source_type":"board_reply",
        "source":{"topic_id":1},"action":{"mode":"conversation","conversation_id":chat},"enabled":true
    });
    let result = api(
        &node.app,
        token,
        "POST",
        "/workspace/api/triggers",
        trigger,
        OK,
    )
    .await;
    assert_eq!(result["enabled"], true, "{result}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_board_join_read_write_idempotency_and_leave_across_two_servers() {
    let host = Node::start().await;
    let client = Node::start().await;
    pair_one_way(&client, &host, "workstation");
    let (remote, remote_id) = host.register_project("work-alpha");
    let (local, _) = client.register_project("laptop-alpha");
    let (other, _) = client.register_project("other");
    let (agent, handle) = client.create_agent(&local, "writer");
    let (outsider, _) = client.create_agent(&other, "outsider");
    let (watcher, _) = host.create_agent(&remote, "watcher");
    let host_inbox = ConversationRepository::new(host.store.clone());

    // Both installations already have a topic #1.
    let local_post = opening(&local, "Local before join");
    assert_eq!(
        client.owner("POST", BOARD, local_post.clone(), OK).await["id"],
        1
    );
    assert_eq!(
        host.owner("POST", BOARD, opening(&remote, "Host opening"), OK)
            .await["id"],
        1
    );
    follow(&host, &remote, "watcher", &watcher).await;

    let status = format!("{BINDING}?project_path={}", q(&local));
    let list = format!("{BOARD}?project_path={}", q(&local));
    let before = client.owner("GET", &status, Null, OK).await;
    assert!(before["binding"].is_null());
    assert_eq!(before["can_post"], true);

    let join = json!({"project_path":local,"environment":"workstation","project":"work-alpha"});
    api(&client.app, &agent, "PUT", BINDING, join.clone(), DENIED).await;
    let joined = client.owner("PUT", BINDING, join.clone(), OK).await;
    let binding = json!({"environment_id":host.environment_id,"project_path":remote});
    assert_eq!(joined["binding"], binding);
    assert_ne!(joined["board_key"], before["board_key"]);
    client.owner("PUT", BINDING, join, CONFLICT).await;
    api(&client.app, &agent, "DELETE", &status, Null, DENIED).await;

    let topics = client.owner("GET", &list, Null, OK).await;
    let search = client
        .owner("GET", &format!("{list}&q=opening"), Null, OK)
        .await;
    assert_eq!(search["topics"], topics["topics"]);
    assert_eq!(topics["topics"].as_array().unwrap().len(), 1);
    assert_eq!(topics["topics"][0]["subject"], "Host opening");
    let thread = format!("{BOARD}/1?project_path={}", q(&local));
    let read = api(&client.app, &agent, "GET", &thread, Null, OK).await;
    assert_eq!(read["topic"]["subject"], "Host opening");
    for page in [topics, read] {
        assert_eq!(page["binding"], binding);
        assert_eq!(page["can_post"], true);
        assert_eq!(page["board_key"], joined["board_key"]);
    }

    let mut post = opening(&local, "From laptop owner");
    post["board_key"] = before["board_key"].clone();
    client.owner("POST", BOARD, post.clone(), CONFLICT).await;
    let mut reply =
        json!({"project_path":local,"message":"Writer reply","board_key":before["board_key"]});
    client.owner("POST", REPLIES, reply.clone(), CONFLICT).await;
    for bad in ["", "has space", &"a".repeat(129)] {
        let mut invalid = local_post.clone();
        invalid["client_post_id"] = json!(bad);
        client
            .owner("POST", BOARD, invalid, StatusCode::BAD_REQUEST)
            .await;
    }

    // Retrying a topic or a reply never inserts twice or wakes the host twice.
    post["client_post_id"] = json!("topic.retry-1_ok");
    reply["client_post_id"] = json!("reply-1");
    for (path, body, token) in [
        (BOARD, &mut post, &client.owner_token),
        (REPLIES, &mut reply, &agent),
    ] {
        body["board_key"] = joined["board_key"].clone();
        let created = api(&client.app, token, "POST", path, body.clone(), OK).await;
        assert_ne!(created["duplicate"], true);
        let again = api(&client.app, token, "POST", path, body.clone(), OK).await;
        assert_eq!(again["id"], created["id"]);
        assert_eq!(again["duplicate"], true);
        if path == REPLIES {
            assert_eq!(created["notification_errors"], json!([]));
            assert_eq!(again["notification_errors"], json!([]));
        }
        let mut changed = body.clone();
        changed["message"] = json!("Different");
        api(&client.app, token, "POST", path, changed, CONFLICT).await;
    }
    assert_eq!(host_inbox.pending_inbox_events("watcher").unwrap().len(), 1);

    // A forward cursor older than the topic must also work for an empty thread.
    let empty_path = format!("{BOARD}/2?project_path={}&after=1", q(&local));
    let empty = client.owner("GET", &empty_path, Null, OK).await;
    assert_eq!(
        empty["topic"]["author"],
        format!("user@{}", client.environment_id)
    );
    assert_eq!(empty["replies"], json!([]));
    assert_eq!(empty["has_more"], false);

    let mut spoof = reply.clone();
    spoof["sender_handle"] = json!("fake-author");
    api(&client.app, &agent, "POST", REPLIES, spoof, DENIED).await;
    api(&client.app, &outsider, "POST", BOARD, post.clone(), DENIED).await;
    api(&client.app, &outsider, "POST", REPLIES, reply, DENIED).await;

    // A human can also post directly in the linked tab without changing its binding.
    let proxy = format!(
        "/workspace/api/environments/links/{}/proxy",
        host.environment_id
    );
    let host_status = format!("{proxy}{BINDING}?project_path={}", q(&remote));
    let direct = client.owner("GET", &host_status, Null, OK).await;
    assert_eq!(direct["can_post"], true);
    assert!(direct["binding"].is_null());
    let direct_post = json!({"project_path":remote,"message":"Via proxy"});
    let proxy_replies = format!("{proxy}{REPLIES}");
    api(
        &client.app,
        &agent,
        "POST",
        &proxy_replies,
        direct_post.clone(),
        DENIED,
    )
    .await;
    client.owner("POST", &proxy_replies, direct_post, OK).await;
    client.owner("DELETE", &host_status, Null, DENIED).await;
    let page = host
        .owner(
            "GET",
            &format!("{BOARD}/1?project_path={}", q(&remote)),
            Null,
            OK,
        )
        .await;
    let replies = page["replies"].as_array().unwrap();
    assert_eq!(replies.len(), 2);
    assert_eq!(
        replies[0]["author"],
        format!("{handle}@{}", client.environment_id)
    );
    assert_eq!(
        replies[1]["author"],
        format!("user@{}", client.environment_id)
    );

    let left = client.owner("DELETE", &status, Null, OK).await;
    assert_eq!(left, before);
    let restored = client.owner("GET", &list, Null, OK).await;
    assert_eq!(restored["topics"].as_array().unwrap().len(), 1);
    assert_eq!(restored["topics"][0]["subject"], "Local before join");
    client.owner("POST", BOARD, post, CONFLICT).await;
    let by_id = json!({"project_path":local,"environment":host.environment_id,"project":remote_id});
    assert_eq!(
        client.owner("PUT", BINDING, by_id, OK).await["binding"],
        binding
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_board_never_relays_peer_and_fails_closed_on_link_loss() {
    let host = Node::start().await;
    let client = Node::start().await;
    let third = Node::start().await;
    let token = pair_one_way(&client, &host, "host");
    pair_one_way(&third, &client, "client");
    let (remote, _) = host.register_project("origin");
    let (local, _) = client.register_project("joined");
    let (third_project, _) = third.register_project("third");
    let local_post = opening(&local, "Local topic");
    client.owner("POST", BOARD, local_post.clone(), OK).await;
    host.owner("POST", BOARD, opening(&remote, "Host topic"), OK)
        .await;
    let join = json!({"project_path":local,"environment":"host","project":remote});
    client.owner("PUT", BINDING, join, OK).await;
    let chain = json!({"project_path":third_project,"environment":"client","project":local});
    third.owner("PUT", BINDING, chain, CONFLICT).await;

    // The third machine cannot use its bearer directly on the client's proxy.
    let (_, secret) = EnvironmentRepository::new(&third.settings.data_dir)
        .link(&client.environment_id)
        .unwrap()
        .unwrap();
    let proxy = format!(
        "/workspace/api/environments/links/{}/proxy{BOARD}",
        host.environment_id
    );
    let get = format!("{proxy}?project_path={}", q(&remote));
    api(&client.app, &secret, "GET", &get, Null, DENIED).await;
    api(
        &client.app,
        &secret,
        "POST",
        &proxy,
        opening(&remote, "Relay"),
        DENIED,
    )
    .await;

    // Nor can the third machine read or post through the joined project.
    let proxy = format!(
        "/workspace/api/environments/links/{}/proxy",
        client.environment_id
    );
    let status = format!("{BINDING}?project_path={}", q(&local));
    let list = format!("{BOARD}?project_path={}", q(&local));
    let access = third
        .owner("GET", &format!("{proxy}{status}"), Null, OK)
        .await;
    assert_eq!(access["can_post"], false);
    for (method, path, body, expected) in [
        ("GET", list.clone(), Null, CONFLICT),
        (
            "GET",
            format!("{BOARD}/1?project_path={}", q(&local)),
            Null,
            CONFLICT,
        ),
        ("POST", BOARD.into(), local_post.clone(), CONFLICT),
        (
            "POST",
            REPLIES.into(),
            json!({"project_path":local,"message":"Relay"}),
            CONFLICT,
        ),
        (
            "PUT",
            BINDING.into(),
            json!({"project_path":local,"environment":"host","project":remote}),
            DENIED,
        ),
        ("DELETE", status.clone(), Null, DENIED),
    ] {
        third
            .owner(method, &format!("{proxy}{path}"), body, expected)
            .await;
    }

    for denied in [DENIED, StatusCode::NOT_FOUND] {
        if denied == DENIED {
            let revoke = format!("/workspace/api/environment/tokens/{token}/revoke");
            host.owner("POST", &revoke, Null, OK).await;
        } else {
            let unlink = format!("/workspace/api/environments/links/{}", host.environment_id);
            client.owner("DELETE", &unlink, Null, OK).await;
        }
        client.owner("GET", &list, Null, denied).await;
        client
            .owner("POST", BOARD, local_post.clone(), denied)
            .await;
        let access = client.owner("GET", &status, Null, OK).await;
        assert_eq!(access["binding"]["environment_id"], host.environment_id);
    }
    client.owner("DELETE", &status, Null, OK).await;
    let recovered = client.owner("GET", &list, Null, OK).await;
    assert_eq!(recovered["topics"][0]["subject"], "Local topic");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_board_follows_catch_up_coalesce_skip_self_and_disarm_on_leave() {
    let host_thread_fetches = Arc::new(AtomicUsize::new(0));
    let counter = host_thread_fetches.clone();
    let host = Node::start_with_layer(move |app| {
        app.layer(axum::middleware::map_request(move |req: Request<Body>| {
            let path = req.uri().path();
            if req.method() == axum::http::Method::GET
                && path.starts_with("/workspace/api/board/")
                && path != "/workspace/api/board/binding"
            {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            async move { req }
        }))
    })
    .await;
    let client = Node::start().await;
    // One-way link only: client -> host, no reverse link on host.
    pair_one_way(&client, &host, "workstation");

    let (host_proj, _) = host.register_project("host-work");
    let (client_proj, _) = client.register_project("client-work");
    client
        .owner("POST", BOARD, opening(&client_proj, "Local"), OK)
        .await;
    host.owner("POST", BOARD, opening(&host_proj, "Shared"), OK)
        .await;
    let earlier = json!({"project_path":host_proj,"message":"Earlier history"});
    host.owner("POST", REPLIES, earlier, OK).await;
    let join = json!({"project_path":client_proj,"environment":"workstation","project":host_proj});
    client.owner("PUT", BINDING, join, OK).await;
    let readers = ["reader-a", "reader-b"];
    for name in readers {
        let (token, _) = client.create_agent(&client_proj, name);
        follow(&client, &client_proj, name, &token).await;
    }
    let (writer, handle) = client.create_agent(&client_proj, "writer");
    follow(&client, &client_proj, "writer", &writer).await;

    let poll = || {
        let cfg = client.settings.clone();
        let store = client.store.clone();
        let counter = host_thread_fetches.clone();
        tokio::task::spawn_blocking(move || {
            counter.store(0, Ordering::SeqCst);
            let mut polls = BoardPoll::pending(&cfg).unwrap();
            assert_eq!(polls.len(), 1);
            let item = polls.pop().unwrap();
            let page = item.fetch(&cfg).unwrap();
            let service = WorkspaceTriggerService::new(cfg, store);
            service.finish_board_poll(item, Ok(page)).unwrap();
            assert_eq!(
                counter.load(Ordering::SeqCst),
                1,
                "one host fetch for all followers"
            );
        })
    };
    let repo = ConversationRepository::new(client.store.clone());
    let inbox = |id: &str| repo.pending_inbox_events(id).unwrap();
    poll().await.unwrap();
    for name in readers {
        assert!(inbox(name).is_empty());
    }
    let reply = json!({"project_path":client_proj,"message":"Self update"});
    api(&client.app, &writer, "POST", REPLIES, reply.clone(), OK).await;
    poll().await.unwrap();
    assert!(inbox("writer").is_empty());
    for name in readers {
        let events = inbox(name);
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].payload["source_payload"]["author"],
            format!("{handle}@{}", client.environment_id)
        );
    }

    // Simulate a sleeping follower. One wake per page, no duplicated or missed tail.
    let mut ids = Vec::new();
    for _ in 0..150 {
        let id = host
            .store
            .database()
            .reply_to_board_topic(&host_proj, 1, "user", "Update")
            .unwrap()
            .unwrap();
        ids.push(id);
    }
    for (wakes, last) in [(1, ids[99]), (2, ids[149]), (2, ids[149])] {
        poll().await.unwrap();
        let events = inbox("writer");
        assert_eq!(events.len(), wakes);
        assert_eq!(
            events.last().unwrap().payload["source_payload"]["reply_id"],
            last
        );
        for name in readers {
            assert_eq!(inbox(name).len(), wakes + 1);
        }
    }
    let status = format!("{BINDING}?project_path={}", q(&client_proj));
    client.owner("DELETE", &status, Null, OK).await;
    let triggers = client
        .owner(
            "GET",
            &format!("/workspace/api/triggers?project_path={}", q(&client_proj)),
            Null,
            OK,
        )
        .await;
    let rows = triggers.as_array().unwrap();
    assert_eq!(rows.len(), 3);
    for trigger in rows {
        assert_eq!(trigger["enabled"], false);
        assert!(trigger["state"]["activation_error"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));
    }
    client.owner("POST", REPLIES, reply, OK).await;
    assert_eq!(inbox("writer").len(), 2);
}
