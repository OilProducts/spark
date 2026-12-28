//! Workspace API shared by the native window and browser.
use crate::actions::{Action as Change, Target};
use crate::auth::{Action, Provider};
use anyhow::{Context, Result, bail, ensure};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::{Client, RequestBuilder, Url};
use serde_json::Value;

#[derive(Clone, Copy)]
pub enum LinkedRead<'a> {
    Environment,
    Chats,
    Live {
        id: &'a str,
        project: &'a str,
        generation: &'a str,
        revision: u64,
    },
    Transcript {
        id: &'a str,
        project: &'a str,
        before: Option<&'a str>,
    },
}

#[derive(Clone)]
pub struct Api {
    client: Client,
    base: Url,
    #[cfg(not(target_family = "wasm"))]
    pub(super) home: Option<std::path::PathBuf>,
    #[cfg(not(target_family = "wasm"))]
    pub(super) sharing: Option<std::sync::Arc<tokio::sync::Mutex<spark_http::LanShareRuntime>>>,
}

#[cfg(not(target_family = "wasm"))]
impl Api {
    pub fn local(home: &std::path::Path, addr: std::net::SocketAddr) -> Result<Self> {
        use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};

        let token = std::fs::read_to_string(home.join("runtime/owner.token"))
            .context("Could not read SPARK_HOME/runtime/owner.token. Is the server running?")?;
        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", token.trim()))?;
        bearer.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, bearer);
        Ok(Self {
            home: Some(home.to_owned()),
            sharing: None,
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .default_headers(headers)
                .build()?,
            base: Url::parse(&format!("http://{addr}/workspace/api/"))?,
        })
    }
}

fn valid_segment(id: &str) -> bool {
    !matches!(id.trim(), "" | "." | "..") && !id.contains(char::is_control)
}

fn conversation_feed(
    mut request: RequestBuilder,
    id: &str,
    project: &str,
    cursor: Option<(&str, u64)>,
) -> RequestBuilder {
    request = request.query(&[
        ("conversation_id", id),
        ("conversation_project_path", project),
    ]);
    if let Some((generation, revision)) = cursor {
        request = request.query(&[
            ("conversation_generation", generation),
            ("conversation_revision", &revision.to_string()),
        ]);
    }
    request
}

impl Api {
    #[cfg(test)]
    pub fn offline() -> Self {
        Self {
            home: None,
            sharing: None,
            client: Client::new(),
            base: Url::parse("http://127.0.0.1:0/").unwrap(),
        }
    }

    #[cfg(target_family = "wasm")]
    pub fn browser() -> Self {
        let origin = web_sys::window().unwrap().location().origin().unwrap();
        Self {
            client: Client::new(),
            base: Url::parse(&format!("{origin}/workspace/api/")).unwrap(),
        }
    }

    pub fn live(
        &self,
        active: Option<(&str, &str)>,
        conversation_cursor: Option<(&str, u64)>,
        summary_cursor: Option<(&str, u64)>,
    ) -> RequestBuilder {
        let mut request = self
            .client
            .get(self.base.join("live/events").unwrap())
            .query(&[
                ("include_conversations", "true"),
                ("include_projects", "true"),
                ("include_peers", "true"),
                ("include_settings", "true"),
                ("include_triggers", "true"),
            ]);
        if let Some((id, project)) = active {
            request = conversation_feed(request, id, project, conversation_cursor);
        }
        if let Some((generation, revision)) = summary_cursor {
            request = request.query(&[
                ("conversations_generation", generation),
                ("conversations_revision", &revision.to_string()),
            ]);
        }
        request
    }

    fn conversation(&self, id: &str) -> Url {
        let mut url = self.base.join("conversations").unwrap();
        url.path_segments_mut().unwrap().push(id);
        url
    }

    pub fn tool_output(&self, id: &str, project: &str, segment: &str) -> RequestBuilder {
        let mut url = self.conversation(id);
        url.path_segments_mut()
            .unwrap()
            .extend(["tool-output", segment]);
        self.client.get(url).query(&[("project_path", project)])
    }

    pub fn latest(&self, id: &str, project: &str) -> RequestBuilder {
        self.client
            .get(self.conversation(id))
            .query(&[("project_path", project), ("limit", "1")])
    }

    pub async fn read_chat(&self, id: &str, path: &str) -> Option<(String, crate::Chat)> {
        let batch: crate::Batch =
            serde_json::from_value(json(self.latest(id, path)).await.ok()?).ok()?;
        Some((
            batch.generation.clone(),
            serde_json::from_value(batch.conversation(id)?).ok()?,
        ))
    }

    pub fn chat_mode(
        &self,
        id: &str,
        path: &str,
        revision: i64,
        mode: crate::mode::Mode,
    ) -> RequestBuilder {
        let mut url = self.conversation(id);
        url.path_segments_mut().unwrap().push("settings");
        self.client.put(url).json(&serde_json::json!({
            "project_path":path, "expected_revision":revision.to_string(), "chat_mode":mode
        }))
    }

    pub fn instructions(&self, id: &str, text: &str) -> RequestBuilder {
        let mut url = self.conversation(id);
        url.path_segments_mut().unwrap().push("instructions");
        self.client
            .put(url)
            .json(&serde_json::json!({"instructions":text}))
    }

    pub fn interrupt(&self, id: &str, project: &str) -> RequestBuilder {
        self.post(
            id,
            &["interrupt"],
            serde_json::json!({"project_path":project}),
        )
    }

    pub fn pause_inbox(&self, id: &str, paused: bool) -> RequestBuilder {
        let mut url = self.conversation(id);
        url.path_segments_mut().unwrap().push("inbox");
        self.client
            .put(url)
            .json(&serde_json::json!({"paused":paused}))
    }

    pub fn older(&self, id: &str, project: &str, before: &str) -> RequestBuilder {
        self.client
            .get(self.conversation(id))
            .query(&[("project_path", project), ("before", before)])
    }

    pub fn board_binding(&self, project: &str) -> RequestBuilder {
        self.client
            .get(self.base.join("board/binding").unwrap())
            .query(&[("project_path", project)])
    }

    pub fn peer_tokens(&self) -> RequestBuilder {
        self.client
            .get(self.base.join("environment/tokens").unwrap())
    }

    pub fn revoke_peer_token(&self, id: &str) -> RequestBuilder {
        let mut url = self.base.join("environment/tokens").unwrap();
        url.path_segments_mut().unwrap().extend([id, "revoke"]);
        self.client.post(url)
    }

    pub fn environment_links(&self) -> RequestBuilder {
        self.client
            .get(self.base.join("environments/links").unwrap())
    }

    pub fn connect_machine(&self, invite: &str) -> RequestBuilder {
        self.client
            .post(self.base.join("environments/links").unwrap())
            .json(&serde_json::json!({"invite": invite}))
    }

    pub fn sharing_status(&self) -> RequestBuilder {
        self.client
            .get(self.base.join("/environment/sharing").unwrap())
            .header("Cache-Control", "no-cache")
    }

    pub fn create_invite(&self, label: &str) -> RequestBuilder {
        self.client
            .post(self.base.join("/environment/invites").unwrap())
            .json(&serde_json::json!({"label":label}))
    }

    pub async fn set_sharing(&self, enabled: bool) -> Result<Value> {
        #[cfg(not(target_family = "wasm"))]
        if let Some(runtime) = &self.sharing {
            // The window stops polling at quit. Reserve the change before spawning
            // so shutdown waits for it even if Tokio hasn't started the task yet.
            let runtime = runtime.clone().try_lock_owned()?;
            let status = tokio::spawn(async move {
                if enabled {
                    runtime.enable(None).await
                } else {
                    runtime.disable().await
                }
            })
            .await?
            .map_err(|error| HttpError {
                status: reqwest::StatusCode::from_u16(error.0.status_code()).unwrap(),
                detail: "Sharing change failed".into(),
            })?;
            return Ok(serde_json::to_value(status)?);
        }
        let body = if enabled {
            serde_json::json!({"enabled":true,"confirmed":true})
        } else {
            serde_json::json!({"enabled":false})
        };
        json(
            self.client
                .put(self.base.join("/environment/sharing").unwrap())
                .json(&body),
        )
        .await
    }

    pub fn environment(&self) -> RequestBuilder {
        self.client.get(self.base.join("environment").unwrap())
    }

    fn linked_base(&self, machine: &str) -> Result<Url> {
        ensure!(valid_segment(machine));
        let mut url = self.base.join("environments/links")?;
        url.path_segments_mut()
            .unwrap()
            .extend([machine, "proxy", "workspace", "api", ""]);
        Ok(url)
    }

    pub fn linked_turn(
        &self,
        machine: &str,
        id: &str,
        revision: &str,
        body: Value,
    ) -> Result<RequestBuilder> {
        ensure!(valid_segment(id) && !revision.is_empty());
        let mut url = self.linked_base(machine)?.join("conversations")?;
        url.path_segments_mut()
            .unwrap()
            .extend([id, "turns", "existing"]);
        Ok(self
            .client
            .post(url)
            .header("X-Spark-Link-Revision", revision)
            .json(&body))
    }

    pub fn linked_read(
        &self,
        link: &crate::board::Link,
        read: LinkedRead,
    ) -> Result<RequestBuilder> {
        let url = self.linked_base(&link.environment_id)?;
        let request = match read {
            LinkedRead::Environment => self.client.get(url.join("environment")?),
            LinkedRead::Chats => self.client.get(url.join("projects/conversations")?),
            LinkedRead::Live {
                id,
                project,
                generation,
                revision,
            } => {
                ensure!(valid_segment(id));
                conversation_feed(
                    self.client.get(url.join("live/events")?),
                    id,
                    project,
                    Some((generation, revision)),
                )
            }
            LinkedRead::Transcript {
                id,
                project,
                before,
            } => {
                ensure!(valid_segment(id));
                let mut url = url.join("conversations")?;
                url.path_segments_mut().unwrap().push(id);
                self.client
                    .get(url)
                    .query(&[("project_path", project)])
                    .query(&[("before", before)])
            }
        };
        Ok(match &link.link_revision {
            Some(revision) => request.header("X-Spark-Link-Revision", revision),
            None => request,
        })
    }

    pub fn remove_link(&self, id: &str) -> RequestBuilder {
        let mut url = self.base.join("environments/links").unwrap();
        url.path_segments_mut().unwrap().push(id);
        self.client.delete(url)
    }

    pub fn link_projects(&self, id: &str) -> Result<RequestBuilder> {
        ensure!(!matches!(id, "" | "." | ".."), "Invalid machine ID.");
        let mut url = self.base.join("environments/links").unwrap();
        url.path_segments_mut().unwrap().extend([id, "projects"]);
        Ok(self.client.get(url))
    }

    pub fn change_board(
        &self,
        path: &str,
        key: &str,
        join: Option<(&str, &str)>,
    ) -> RequestBuilder {
        let url = self.base.join("board/binding").unwrap();
        match join {
            Some((environment, project)) => self.client.put(url).json(&serde_json::json!({
                "project_path":path, "environment":environment, "project":project
            })),
            None => self
                .client
                .delete(url)
                .query(&[("project_path", path), ("board_key", key)]),
        }
    }

    pub fn board_page(
        &self,
        project: &str,
        topic: Option<u64>,
        query: &str,
        before: Option<u64>,
    ) -> RequestBuilder {
        let mut request = match topic {
            Some(id) => self
                .client
                .get(self.base.join(&format!("board/{id}")).unwrap()),
            None => self
                .client
                .get(self.base.join("board").unwrap())
                .query(&[("q", query)]),
        };
        if let Some(cursor) = before {
            request = request.query(&[("before", cursor)]);
        }
        request.query(&[("project_path", project)])
    }

    pub fn publish(&self, topic: Option<u64>, body: &Value) -> RequestBuilder {
        let url = match topic {
            Some(id) => self.base.join(&format!("board/{id}/replies")),
            None => self.base.join("board"),
        };
        self.client.post(url.unwrap()).json(body)
    }

    pub fn peer_links(&self) -> RequestBuilder {
        self.client
            .get(self.base.join("conversation-peer-links").unwrap())
    }

    pub fn peer_requests(&self) -> RequestBuilder {
        self.client
            .get(self.base.join("conversation-requests").unwrap())
    }

    pub fn trigger_issues(&self) -> RequestBuilder {
        self.client.get(self.base.join("trigger-issues").unwrap())
    }

    pub fn triggers(&self) -> RequestBuilder {
        self.client.get(self.base.join("triggers").unwrap())
    }

    pub fn schedule(&self, method: reqwest::Method, path: &str, id: &str) -> RequestBuilder {
        let mut url = self.base.join("triggers").unwrap();
        url.path_segments_mut().unwrap().push(id);
        self.client
            .request(method, url)
            .query(&[("project_path", path)])
    }

    pub fn create_schedule(&self) -> RequestBuilder {
        self.client.post(self.base.join("triggers").unwrap())
    }

    pub fn attention(&self) -> RequestBuilder {
        self.client.get(self.base.join("attention").unwrap())
    }

    pub fn resolve_request(&self, id: &str, message: &str) -> RequestBuilder {
        let mut url = self.base.join("conversation-requests").unwrap();
        url.path_segments_mut().unwrap().push(id);
        self.client.post(url).json(&serde_json::json!({
            "conversation_handle":"user","status":"resolved","message":message
        }))
    }

    pub fn projects(&self) -> RequestBuilder {
        self.client.get(self.base.join("projects").unwrap())
    }

    pub fn summaries(&self, path: &str) -> RequestBuilder {
        self.client
            .get(self.base.join("projects/conversations").unwrap())
            .query(&[("project_path", path)])
    }

    pub fn management_request(
        &self,
        target: &Target,
        path: &str,
        action: &Change,
    ) -> Option<RequestBuilder> {
        use serde_json::json;
        Some(match (target, action) {
            (Target::Chat(id), Change::Rename(title)) => {
                let mut url = self.conversation(id);
                url.path_segments_mut().unwrap().push("title");
                self.client
                    .put(url)
                    .json(&json!({"project_path":path,"title":title}))
            }
            (Target::Chat(id), Change::Fork) => {
                self.post(id, &["fork"], json!({"project_path":path}))
            }
            (Target::Chat(id), Change::Delete) => self
                .client
                .delete(self.conversation(id))
                .query(&[("project_path", path)]),
            (Target::Project(..), Change::Pin(pin)) => self
                .client
                .patch(self.base.join("projects/state").unwrap())
                .json(&json!({"project_path":path, "is_favorite":pin})),
            (Target::Project(..), Change::Remove) => self
                .client
                .delete(self.base.join("projects").unwrap())
                .query(&[("project_path", path)]),
            _ => return None,
        })
    }

    pub fn browse(&self, path: Option<&str>) -> RequestBuilder {
        self.client
            .get(self.base.join("projects/browse").unwrap())
            .query(&[("path", path)])
    }

    pub fn register(&self, path: &str) -> RequestBuilder {
        self.client
            .post(self.base.join("projects/register").unwrap())
            .json(&serde_json::json!({"project_path":path}))
    }

    pub async fn list_projects(&self) -> Result<Vec<crate::Project>> {
        let projects: Vec<crate::Project> = serde_json::from_value(json(self.projects()).await?)?;
        ensure!(
            projects.iter().any(|p| p.is_default),
            "Missing Home project."
        );
        Ok(projects)
    }

    pub async fn check_project(&self, path: &str, registered: &str) -> Result<()> {
        let projects = self.list_projects().await?;
        ensure!(
            projects.iter().any(|p| p.matches(path, registered)),
            "The project registration changed."
        );
        Ok(())
    }

    pub fn usage(&self, harness: &str) -> RequestBuilder {
        self.client
            .get(self.base.join(&format!("{harness}/usage")).unwrap())
    }

    pub fn connection(&self, provider: Provider, action: &Action) -> RequestBuilder {
        let base = self
            .base
            .join(match provider {
                Provider::Codex => "codex/",
                Provider::Claude => "claude/",
            })
            .unwrap();
        let login = base.join("login").unwrap();
        match action {
            Action::Status => self.client.get(base.join("connection").unwrap()),
            Action::Cancel => self.client.delete(login),
            Action::Code(code) => self
                .client
                .post(base.join("login/code").unwrap())
                .json(&serde_json::json!({"code":code.trim()})),
            Action::Browser if provider == Provider::Claude => self.client.post(login),
            Action::Browser | Action::Device => {
                let method = if matches!(action, Action::Device) {
                    "device"
                } else {
                    "browser"
                };
                self.client
                    .post(login)
                    .json(&serde_json::json!({"method":method}))
            }
        }
    }

    pub async fn acp_sign_in(&self, id: &str, method: &str) -> Result<Value> {
        // The server waits up to three minutes for an interactive method.
        let url = self.base.join("projects/acp-sign-in")?;
        let request = self
            .client
            .post(url)
            .json(&serde_json::json!({"harness_id":id, "method_id":method}));
        json_with_timeout(request, 200).await
    }

    pub fn cancel_acp_sign_in(&self, id: &str) -> RequestBuilder {
        self.client
            .delete(self.base.join("projects/acp-sign-in").unwrap())
            .query(&[("harness_id", id)])
    }

    pub fn models(&self, path: Option<&str>, refresh: bool) -> RequestBuilder {
        let request = self
            .client
            .get(self.base.join("projects/chat-models").unwrap())
            .query(&[("refresh", refresh)]);
        match path {
            Some(path) => request.query(&[("project_path", path)]),
            None => request,
        }
    }

    pub fn settings(&self, chat: Option<(&str, &str)>) -> RequestBuilder {
        let request = self.client.get(self.base.join("settings").unwrap());
        match chat {
            Some((id, path)) => request.query(&[("conversation_id", id), ("project_path", path)]),
            None => request,
        }
    }

    pub fn patch_settings(&self, patch: Value) -> RequestBuilder {
        self.client
            .patch(self.base.join("settings").unwrap())
            .json(&patch)
    }

    pub fn upload(
        &self,
        id: &str,
        project: &str,
        filename: &str,
        bytes: Vec<u8>,
    ) -> RequestBuilder {
        let mut url = self.conversation(id);
        url.path_segments_mut().unwrap().push("attachments");
        self.client
            .post(url)
            .query(&[("project_path", project), ("filename", filename)])
            .header("Content-Type", "application/octet-stream")
            .body(bytes)
    }

    pub fn attachment(
        &self,
        method: reqwest::Method,
        id: &str,
        project: &str,
        attachment: &str,
    ) -> RequestBuilder {
        let mut url = self.conversation(id);
        url.path_segments_mut()
            .unwrap()
            .extend(["attachments", attachment]);
        self.client
            .request(method, url)
            .query(&[("project_path", project)])
    }

    pub fn post(&self, id: &str, segments: &[&str], body: Value) -> RequestBuilder {
        let mut url = self.conversation(id);
        url.path_segments_mut().unwrap().extend(segments);
        self.client.post(url).json(&body)
    }
}

#[derive(Debug)]
pub struct HttpError {
    pub status: reqwest::StatusCode,
    pub detail: String,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.status, self.detail)
    }
}

impl std::error::Error for HttpError {}

pub fn http_error(error: &anyhow::Error) -> Option<&HttpError> {
    error.downcast_ref::<HttpError>()
}

pub fn parse_tool_output(data: Value) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct Output {
        output: String,
        output_size: usize,
    }
    let result: Output = serde_json::from_value(data)?;
    ensure!(
        result.output_size == result.output.len(),
        "Incomplete tool output"
    );
    Ok(result.output)
}

pub async fn json(request: RequestBuilder) -> Result<Value> {
    json_with_timeout(request, 30).await
}

pub(super) async fn json_with_timeout(request: RequestBuilder, seconds: u64) -> Result<Value> {
    let response = request
        .timeout(std::time::Duration::from_secs(seconds))
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let detail = response
            .json::<Value>()
            .await
            .ok()
            .and_then(|data| data["detail"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "Request failed".into());
        return Err(HttpError { status, detail }.into());
    }
    response
        .json()
        .await
        .with_context(|| format!("{status} — invalid JSON response"))
}

pub async fn listen(request: RequestBuilder, apply: impl FnMut(Value) -> Result<()>) -> Result<()> {
    read_events(request.send().await?.error_for_status()?, apply).await
}

pub async fn read_events(
    response: reqwest::Response,
    mut apply: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let mut events = response.bytes_stream().eventsource();
    while let Some(event) = events.next().await {
        apply(serde_json::from_str(&event?.data)?)?;
    }
    bail!("Live connection closed")
}

#[test]
fn tool_output_uses_scoped_segment_and_utf8_byte_count() {
    let request = Api::offline()
        .tool_output("chat", "/trail maps", "s/1")
        .build()
        .unwrap();
    assert_eq!(request.method(), reqwest::Method::GET);
    assert_eq!(
        request.url().path(),
        "/conversations/chat/tool-output/s%2F1"
    );
    assert_eq!(request.url().query(), Some("project_path=%2Ftrail+maps"));
    let read = |size| parse_tool_output(serde_json::json!({"output":"café","output_size":size}));
    assert_eq!(read(5).unwrap(), "café");
    assert!(read(4).is_err());
}
