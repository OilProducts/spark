//! Links to other environments, the UI proxy, and linked conversation actions.
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Extension, Json, Router};
use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_storage::environment::EnvironmentRepository;
use spark_workspace::environments::{self, LinkAddRequest};
use spark_workspace::{WorkspaceError, WorkspaceResult};

use crate::workspace::json_payload;
use crate::{HttpAppState, Principal, WorkspaceApiError};

type ApiResult<T> = Result<Json<T>, WorkspaceApiError>;

// Keep this outside workspace/api. Older proxies that lack the owner check
// must not be able to forward a peer's request with their own credential.
const DESKTOP_UPDATE: &str = "environment/desktop-update";

#[derive(Deserialize)]
pub(crate) struct DesktopUpdateRequest {
    environment_id: String,
    #[serde(flatten)]
    action: DesktopUpdateAction,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopUpdateAction {
    Status {},
    Check {},
    Install {
        expected_version: String,
        force_with_active_work: bool,
    },
}

#[derive(Debug)]
pub enum DesktopUpdateError {
    Busy,
    StaleVersion,
    Failed,
}

type UpdateFuture = Pin<Box<dyn Future<Output = Result<Value, DesktopUpdateError>> + Send>>;
pub type DesktopUpdater = Arc<dyn Fn(DesktopUpdateAction) -> UpdateFuture + Send + Sync>;

fn bound_peer(principal: &Principal) -> bool {
    matches!(
        principal,
        Principal::Peer {
            environment_id: Some(_),
            ..
        }
    )
}

pub(crate) async fn desktop_update(
    State(state): State<HttpAppState>,
    Extension(principal): Extension<Principal>,
    payload: Result<Json<DesktopUpdateRequest>, JsonRejection>,
) -> ApiResult<Value> {
    if !bound_peer(&principal) {
        return Err(crate::workspace::forbidden_caller().into());
    }
    let update = state.desktop_updater.ok_or_else(|| {
        WorkspaceError::NotFound("This machine does not support desktop updates.".into())
    })?;
    let request = json_payload(payload)?;
    if request.environment_id != state.conversation_store.environment_id() {
        return Err(
            WorkspaceError::Conflict("The target machine changed. Check the link.".into()).into(),
        );
    }
    if matches!(&request.action, DesktopUpdateAction::Install { expected_version, .. } if expected_version.trim().is_empty())
    {
        return Err(
            WorkspaceError::Validation("An expected update version is required.".into()).into(),
        );
    }
    let result = update(request.action).await.map_err(|error| match error {
        DesktopUpdateError::Busy => WorkspaceError::Conflict(
            "A desktop update operation is already in progress. Try again later.".into(),
        ),
        DesktopUpdateError::StaleVersion => WorkspaceError::Conflict(
            "The available version changed. Check for updates again.".into(),
        ),
        DesktopUpdateError::Failed => WorkspaceError::Internal(
            "Desktop update failed. Check Spark on the target machine for details.".into(),
        ),
    })?;
    Ok(Json(result))
}

pub(crate) fn router() -> Router<HttpAppState> {
    // Read at startup, before an upgrade can replace the binary.
    build_id();
    Router::new()
        .route("/environments/links", get(list_links).post(add_link))
        .route(
            "/environments/links/{environment_id}",
            axum::routing::delete(remove_link),
        )
        .route(
            "/environments/links/{environment_id}/projects",
            get(link_projects),
        )
        .route(
            "/environments/links/{environment_id}/proxy/{*rest}",
            any(proxy_linked_environment).layer(axum::middleware::map_response(sandboxed)),
        )
        .route("/environment", get(environment))
        .route(
            "/environments/links/{environment_id}/conversations/{conversation}/request-user-input/{question}/answer",
            post(answer_remote_conversation_question),
        )
}

/// Runs storage and network work off the async runtime.
async fn blocking<T: Serialize + Send + 'static>(
    work: impl FnOnce() -> WorkspaceResult<T> + Send + 'static,
) -> ApiResult<T> {
    crate::run_blocking_result(work).await.map(Json)
}

async fn list_links(State(state): State<HttpAppState>) -> ApiResult<Value> {
    blocking(move || {
        let environment_id = state.conversation_store.environment_id();
        let links = EnvironmentRepository::new(&state.settings.data_dir)
            .links_with_revisions(environment_id)?
            .into_iter()
            .map(|(link, revision)| {
                let mut row = json!(link);
                row["link_revision"] = json!(revision);
                row
            })
            .collect::<Vec<_>>();
        Ok(json!({ "environment_id": environment_id, "links": links }))
    })
    .await
}

async fn add_link(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    payload: Result<Json<LinkAddRequest>, JsonRejection>,
) -> ApiResult<Value> {
    principal.reject_agent()?;
    let request = json_payload(payload)?;
    blocking(move || {
        let link = environments::add_link(&state.settings, &state.conversation_store, request)?;
        Ok(json!(link))
    })
    .await
}

async fn remove_link(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    Path(environment_id): Path<String>,
) -> ApiResult<Value> {
    principal.reject_agent()?;
    blocking(move || {
        environments::remove_link(&state.settings, &environment_id)?;
        Ok(json!({"environment_id": environment_id, "removed": true}))
    })
    .await
}

async fn link_projects(
    State(state): State<HttpAppState>,
    Path(environment_id): Path<String>,
) -> ApiResult<Value> {
    blocking(move || environments::link_projects(&state.settings, &environment_id)).await
}

fn proxy_client(cert_sha256: Option<&str>) -> Result<reqwest::Client, WorkspaceError> {
    match cert_sha256 {
        None => {
            static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
            CLIENT
                .get_or_init(|| {
                    reqwest::Client::builder()
                        // No ambient `HTTP_PROXY`/`ALL_PROXY` may relay a peer's token.
                        .no_proxy()
                        .redirect(reqwest::redirect::Policy::none())
                        .connect_timeout(Duration::from_secs(10))
                        .build()
                        .map_err(|error| error.to_string())
                })
                .as_ref()
                .map_err(|error| WorkspaceError::Internal(error.clone()))
                .cloned()
        }
        Some(pin) => {
            let tls = environments::pinned_tls_client_config(pin)?;
            // ponytail: fresh async client per pinned proxy request avoids
            // cross-link or stale-socket reuse; cache per link if proxy RPS
            // ever makes TLS handshakes hot.
            reqwest::Client::builder()
                // No ambient `HTTP_PROXY`/`ALL_PROXY` may relay a peer's token.
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .pool_max_idle_per_host(0)
                .use_preconfigured_tls(tls)
                .build()
                .map_err(|error| WorkspaceError::Internal(error.to_string()))
        }
    }
}

/// How long the linked-environment proxy waits on its upstream. Tests insert
/// one as a request extension to shorten them; a network client cannot.
#[derive(Clone, Copy, Debug)]
pub struct ProxyTimeouts {
    /// Until the response headers arrive.
    pub headers: Duration,
    /// Between body chunks; above the live stream's 15 s keepalive.
    pub idle: Duration,
}

impl Default for ProxyTimeouts {
    fn default() -> Self {
        Self {
            headers: Duration::from_secs(45),
            idle: Duration::from_secs(45),
        }
    }
}

/// The proxied path as the client sent it, still percent-encoded, so `%2F`,
/// `%23` and `%3F` reach the peer unchanged.
fn raw_proxy_path(uri: &Uri) -> Option<&str> {
    uri.path()
        .strip_prefix("/environments/links/")?
        .split_once('/')?
        .1
        .strip_prefix("proxy/")
}

fn percent_decoded(segment: &str) -> Option<Vec<u8>> {
    let mut bytes = segment.bytes();
    let mut decoded = Vec::with_capacity(segment.len());
    let hex = |byte: Option<u8>| char::from(byte?).to_digit(16);
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            (hex(bytes.next())? * 16 + hex(bytes.next())?) as u8
        } else {
            byte
        });
    }
    Some(decoded)
}

// Reject retired routes before forwarding, even when a link points to an older server.
// Match route positions so a chat ID or attachment named "flow-run-requests" still works.
fn is_legacy_workspace_path(rest: &str) -> bool {
    let mut segments = rest.split('/').map(|segment| {
        percent_decoded(segment)
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(|value| value.to_ascii_lowercase())
    });
    let Some(Some(surface)) = segments.next() else {
        return true;
    };
    match surface.split('/').next() {
        Some(
            "definitions" | "flows" | "runs" | "model-profiles" | "missions" | "roles"
            | "playbooks",
        ) => true,
        Some("conversations") => {
            if segments.next().flatten().as_deref() == Some("by-handle") {
                segments.next();
            }
            segments.next().flatten().as_deref() == Some("flow-run-requests")
        }
        _ => false,
    }
}

/// Only Spark's own API surfaces may be proxied through a link. The raw path
/// and each decoded segment are checked, so no encoding smuggles in a
/// traversal, backslash or control byte.
///
/// A literal `#fragment` on the wire never reaches Spark code: hyper builds
/// the request's `Uri` from the raw request-line bytes (hyper 1.11
/// src/proto/h1/role.rs:222-224), and `PathAndQuery::from_shared` truncates
/// at `#` (http 1.5 src/uri/path.rs:28-30). So no path seen here holds a raw
/// `#` or `?`, the URL built from it carries no fragment to the peer, and
/// this check and the URL check below keep that true for whatever the parser
/// hands over.
/// ponytail: the fragment is dropped, not refused; refusing it would need an
/// HTTP/1 framing scanner on the TCP listener, ahead of hyper, for all routes.
fn allowed_proxy_path(raw: &str) -> bool {
    let surface = matches!(raw, "environment" | DESKTOP_UPDATE | "workspace/api")
        || raw.starts_with("workspace/api/");
    let legacy = raw
        .strip_prefix("workspace/api/")
        .is_some_and(is_legacy_workspace_path);
    surface
        && !legacy
        && !raw
            .bytes()
            .any(|byte| matches!(byte, b'?' | b'#' | b'\\') || byte.is_ascii_control())
        && raw.split('/').all(|segment| {
            percent_decoded(segment).is_some_and(|decoded| {
                !decoded
                    .iter()
                    .any(|byte| *byte == b'\\' || byte.is_ascii_control())
                    && !decoded
                        .split(|byte| *byte == b'/')
                        .any(|part| part == b"." || part == b"..")
            })
        })
}

fn header_bytes(value: Option<&HeaderValue>) -> &[u8] {
    value.map_or(b"", HeaderValue::as_bytes)
}

/// The part before any `;` parameters, lowercased, with only HTTP
/// whitespace (space and tab) trimmed, as a browser trims. Read from bytes,
/// since a parameter may hold non-ASCII bytes.
fn essence(value: &[u8]) -> String {
    let essence = value.split(|&byte| byte == b';').next().unwrap_or_default();
    String::from_utf8_lossy(essence)
        .trim_matches([' ', '\t'])
        .to_ascii_lowercase()
}

/// A header's comma-separated items, split only at commas outside quoted
/// strings, as a browser splits them (Fetch "get, decode, and split").
fn list_items(value: &[u8]) -> impl Iterator<Item = &[u8]> {
    let (mut quoted, mut escaped) = (false, false);
    value.split(move |&byte| {
        match (quoted, escaped, byte) {
            (_, true, _) => escaped = false,
            (true, _, b'\\') => escaped = true,
            (_, _, b'"') => quoted = !quoted,
            (false, _, b',') => return true,
            _ => {}
        }
        false
    })
}

/// Types a browser renders as a document that can run script: HTML, XML,
/// SVG, every `+html` or `+xml` type, and every `multipart/*` type, whose
/// parts (`x-mixed-replace`) it renders by their own types. A browser uses
/// the last valid type of a comma-separated list, so any listed one in any
/// of the values counts.
fn renders_as_markup<'a>(content_types: impl IntoIterator<Item = &'a HeaderValue>) -> bool {
    content_types
        .into_iter()
        .flat_map(|value| list_items(value.as_bytes()))
        .map(essence)
        .any(|essence| {
            matches!(
                essence.as_str(),
                "text/html" | "text/xml" | "application/xml"
            ) || essence.ends_with("+html")
                || essence.ends_with("+xml")
                || essence.starts_with("multipart/")
        })
}

/// A disposition every browser reads as an attachment: visible ASCII only,
/// and after optional HTTP whitespace, `attachment` followed at once by the
/// end of the value or `;`.
fn is_attachment(disposition: Option<&HeaderValue>) -> bool {
    let value = header_bytes(disposition);
    let ows = value
        .iter()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .count();
    let (kind, rest) = value[ows..].split_at(value[ows..].len().min(10));
    value
        .iter()
        .all(|byte| byte.is_ascii() && !byte.is_ascii_control())
        && kind.eq_ignore_ascii_case(b"attachment")
        && matches!(rest.first(), None | Some(b';'))
}

/// Everything the proxy answers, the peer's content and the proxy's own
/// errors, is sandboxed and never sniffed into another type.
async fn sandboxed(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

fn detail(status: StatusCode, detail: String) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

/// Streams HTTP, binary, and SSE requests to a linked environment, injecting
/// the stored bearer token on A's server so the token never reaches a client.
/// The peer must answer as the linked environment, and its responses are
/// sandboxed so nothing it serves runs as this origin.
async fn proxy_linked_environment(
    State(state): State<HttpAppState>,
    Extension(principal): Extension<Principal>,
    Path((environment_id, _)): Path<(String, String)>,
    request: Request,
) -> Result<Response, WorkspaceApiError> {
    if request.method() != Method::GET {
        principal.reject_agent()?;
    }
    let not_found = || WorkspaceApiError(WorkspaceError::NotFound("Not Found".to_string()));
    let path = raw_proxy_path(request.uri())
        .filter(|path| allowed_proxy_path(path))
        .ok_or_else(not_found)?
        .to_string();
    if path == DESKTOP_UPDATE
        && (principal != Principal::LocalOwner || request.method() != Method::POST)
    {
        return Err(crate::workspace::forbidden_caller().into());
    }
    // A direct peer token may only access boards hosted here. Forwarding
    // through our proxy would attribute the other machine's posts to us.
    if matches!(principal, Principal::Peer { .. })
        && (path == "workspace/api/board" || path.starts_with("workspace/api/board/"))
    {
        return Err(crate::workspace::forbidden_caller().into());
    }
    // The linked server sees our peer token, not the agent's identity.
    if path == "workspace/api/environment/tokens"
        || path.starts_with("workspace/api/environment/tokens/")
    {
        principal.reject_agent()?;
    }
    if path
        .strip_prefix("workspace/api/environments/links/")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(_, path)| path.starts_with("proxy/"))
    {
        return Err(crate::workspace::forbidden_caller().into());
    }
    let query = request.uri().query().map(str::to_string);
    let mut timeouts = request
        .extensions()
        .get::<ProxyTimeouts>()
        .copied()
        .unwrap_or_default();
    if path == DESKTOP_UPDATE {
        // The workstation can download and verify the whole installer before replying.
        timeouts.headers = Duration::from_secs(600);
    }
    let data_dir = state.settings.data_dir.clone();
    let env_id = environment_id.clone();
    let link_and_token = crate::run_blocking_result(move || {
        EnvironmentRepository::new(&data_dir)
            .link(&env_id)
            .map_err(WorkspaceError::from)
    })
    .await?;
    let Some((mut link, token)) = link_and_token else {
        return Err(WorkspaceApiError(WorkspaceError::NotFound(format!(
            "No link to environment {environment_id:?}."
        ))));
    };
    let existing_turn = request.method() == Method::POST
        && path
            .strip_prefix("workspace/api/conversations/")
            .and_then(|rest| rest.strip_suffix("/turns/existing"))
            .is_some_and(|id| !id.contains('/'));
    // Check the same pairing we'll forward with, before even probing a new address.
    let mut revisions = request.headers().get_all("x-spark-link-revision").iter();
    let expected = revisions.next();
    if existing_turn || expected.is_some() {
        let revision = link.revision(state.conversation_store.environment_id(), &token);
        if header_bytes(expected) != revision.as_bytes() || revisions.next().is_some() {
            return Err(
                WorkspaceError::Conflict("The saved link changed. Check the link.".into()).into(),
            );
        }
    }
    let client = proxy_client(link.cert_sha256.as_deref()).map_err(WorkspaceApiError)?;
    let (parts, body) = request.into_parts();
    let body = Arc::new(Mutex::new(Some(body)));
    let deadline = tokio::time::Instant::now() + timeouts.headers;
    let mut repaired = false;
    let response = loop {
        let origin = reqwest::Url::parse(&link.origin).map_err(|error| {
            WorkspaceApiError(WorkspaceError::Internal(format!(
                "Stored origin {:?} is invalid: {error}",
                link.origin
            )))
        })?;
        let mut url = origin.clone();
        url.set_path(&format!("/{path}"));
        url.set_query(query.as_deref());
        // The token goes only to the linked origin, for exactly the target sent.
        // The client sends a CONNECT in authority form, without the path
        // (hyper-util client/legacy/client.rs, `authority_form`).
        if parts.method == Method::CONNECT
            || url.scheme() != origin.scheme()
            || url.host_str() != origin.host_str()
            || url.port_or_known_default() != origin.port_or_known_default()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.path().strip_prefix('/') != Some(path.as_str())
            || url.query() != query.as_deref()
        {
            return Err(WorkspaceApiError(WorkspaceError::Validation(
                "The proxied request cannot be forwarded exactly as sent.".to_string(),
            )));
        }
        if link.cert_sha256.is_some() && origin.scheme() != "https" {
            return Err(WorkspaceApiError(WorkspaceError::Validation(
                "A link with cert_sha256 must use an https:// origin.".to_string(),
            )));
        }
        let mut upstream = client
            .request(parts.method.clone(), url)
            .bearer_auth(&token)
            // Marks the call as relayed, so even a loopback peer checks the token.
            .header(header::FORWARDED, "by=spark-proxy");
        if existing_turn {
            // Older proxies never send this header. Bind the body to the checked link's target.
            upstream = upstream.header("x-spark-link-target", &environment_id);
        }
        for name in [
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::IF_NONE_MATCH,
            header::IF_MODIFIED_SINCE,
            header::RANGE,
            HeaderName::from_static("last-event-id"),
        ] {
            if let Some(value) = parts.headers.get(&name) {
                upstream = upstream.header(name, value.clone());
            }
        }
        // Defer taking the single-use stream until the connection is ready. A failed
        // handshake leaves it intact. Never buffer or replay an upload.
        let pending = body.clone();
        let body_stream = stream::once(async move {
            pending
                .lock()
                .unwrap()
                .take()
                .expect("unconsumed proxy body")
                .into_data_stream()
        })
        .flatten();
        upstream = upstream.body(reqwest::Body::wrap_stream(body_stream));
        match tokio::time::timeout_at(deadline, upstream.send()).await {
            Ok(Ok(response)) => break response,
            Ok(Err(error)) => {
                if !repaired
                    && link.cert_sha256.is_some()
                    && error.is_connect()
                    && body.lock().unwrap().is_some()
                {
                    let repo = EnvironmentRepository::new(&state.settings.data_dir);
                    let prior = link.clone();
                    let secret = token.clone();
                    if let Some(origin) = crate::run_blocking_result(move || {
                        environments::repair_link(&repo, &prior, &secret)
                    })
                    .await?
                    {
                        link.origin = origin;
                        repaired = true;
                        continue;
                    }
                }
                return Err(WorkspaceApiError(WorkspaceError::ServiceUnavailable(
                    format!(
                        "{}: {}",
                        link.origin,
                        environments::format_transport_error(&error)
                    ),
                )));
            }
            Err(_) => {
                let waited = timeouts.headers;
                return Ok(detail(
                    StatusCode::GATEWAY_TIMEOUT,
                    format!(
                        "{} sent no response within {waited:?}; check that it is running and reachable.",
                        link.origin
                    ),
                ));
            }
        }
    };
    let answered_as = response.headers().get(&crate::ENVIRONMENT_ID_HEADER);
    let public = path == "environment";
    let verified = answered_as.map_or(public, |id| id.as_bytes() == link.environment_id.as_bytes())
        || (!public && response.status() == StatusCode::UNAUTHORIZED);
    if !verified {
        let answered_as = answered_as.map(|id| String::from_utf8_lossy(id.as_bytes()).into_owned());
        let detail = format!(
            "{} answered as environment {:?}, not the linked {:?}; link it again if it moved.",
            link.origin, answered_as, link.environment_id
        );
        // `answered_as` names another environment, which only pairing again fixes, apart
        // from an answer naming none, such as a gateway's while the peer is down.
        return Ok((
            StatusCode::BAD_GATEWAY,
            Json(json!({ "detail": detail, "answered_as": answered_as })),
        )
            .into_response());
    }
    let status = response.status();
    let mut headers = HeaderMap::new();
    for name in [
        header::CONTENT_TYPE,
        header::CACHE_CONTROL,
        header::CONTENT_DISPOSITION,
        header::ETAG,
        header::CONTENT_LENGTH,
        HeaderName::from_static("x-accel-buffering"),
    ] {
        if let Some(value) = response.headers().get(&name) {
            headers.insert(name, value.clone());
        }
    }
    if renders_as_markup(response.headers().get_all(header::CONTENT_TYPE))
        && !is_attachment(headers.get(header::CONTENT_DISPOSITION))
    {
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
    }
    // Dropping the body (a client disconnect) drops `response`, which closes
    // the upstream connection.
    let idle = timeouts.idle;
    let body = async_stream::stream! {
        let mut response = response;
        loop {
            match tokio::time::timeout(idle, response.chunk()).await {
                Ok(Ok(Some(chunk))) => yield Ok::<_, std::io::Error>(chunk),
                Ok(Ok(None)) => break,
                Ok(Err(error)) => {
                    yield Err(std::io::Error::other(error));
                    break;
                }
                Err(_) => {
                    yield Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("{} sent nothing for {idle:?}.", link.origin),
                    ));
                    break;
                }
            }
        }
    };
    Ok((status, headers, Body::from_stream(body)).into_response())
}

/// `GET /workspace/api/environment`: the public descriptor plus this build's
/// id, for a caller holding a token.
async fn environment(
    State(state): State<HttpAppState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Value> {
    let can_update = state.desktop_updater.is_some() && bound_peer(&principal);
    let internal = |error: String| WorkspaceApiError(WorkspaceError::Internal(error));
    let descriptor = crate::environment_auth::environment_descriptor(State(state)).await;
    let bytes = axum::body::to_bytes(descriptor.into_body(), usize::MAX)
        .await
        .map_err(|error| internal(error.to_string()))?;
    let mut descriptor: Value =
        serde_json::from_slice(&bytes).map_err(|error| internal(error.to_string()))?;
    descriptor["build_id"] = json!(build_id());
    descriptor["existing_chat_turns"] = json!(true);
    // A workspace needs revision checks on the proxy and composer turns on the peer.
    descriptor["linked_workspace"] = json!(true);
    if can_update {
        descriptor["desktop_updates"] = json!(true);
    }
    Ok(Json(descriptor))
}

/// Tells apart two builds that share `CARGO_PKG_VERSION`: a hash of the
/// running executable's bytes, read once when the routes are built. An
/// executable it cannot read announces `STAMPED_BUILD_ID` instead.
// ponytail: reads the whole executable once at startup; use STAMPED_BUILD_ID
// alone if that ever shows up in startup time.
fn build_id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| match executable_hash() {
        Ok(hash) => format!("{}+{hash:016x}", env!("CARGO_PKG_VERSION")),
        Err(error) => {
            eprintln!("Unable to hash the executable for the build id: {error}");
            STAMPED_BUILD_ID.to_string()
        }
    })
}

/// Fixed when this crate compiles (see build.rs), so the same on every start
/// of one binary.
const STAMPED_BUILD_ID: &str =
    concat!(env!("CARGO_PKG_VERSION"), "+build.", env!("SPARK_BUILD_ID"));

/// `DefaultHasher` (fixed keys) may change between Rust releases, but then so
/// does every executable built with them.
fn executable_hash() -> std::io::Result<u64> {
    use std::hash::Hasher;
    use std::io::Read;
    let mut file = std::fs::File::open(std::env::current_exe()?)?;
    let mut hasher = std::hash::DefaultHasher::new();
    let mut chunk = vec![0; 1 << 20];
    loop {
        match file.read(&mut chunk)? {
            0 => return Ok(hasher.finish()),
            read => hasher.write(&chunk[..read]),
        }
    }
}

#[derive(Deserialize)]
struct RemoteConversationQuestion {
    environment_id: String,
    conversation: String,
    question: String,
}

/// Agent credentials cannot write through linked environment controls.
async fn answer_remote_conversation_question(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    Path(target): Path<RemoteConversationQuestion>,
    payload: Option<Json<Value>>,
) -> ApiResult<Value> {
    principal.reject_agent()?;
    blocking(move || {
        let id = environments::route_id("conversation", &target.conversation)?;
        let question = environments::route_id("question", &target.question)?;
        let path =
            format!("/workspace/api/conversations/{id}/request-user-input/{question}/answer");
        let body = payload
            .map(|Json(value)| value)
            .unwrap_or_else(|| json!({}));
        environments::linked_request(&state.settings, &target.environment_id, &path, Some(&body))
    })
    .await
}

#[cfg(test)]
mod tests {
    #[test]
    fn fallback_build_id_is_a_nonempty_compile_time_stamp() {
        // A `const`, so the same on every start of this binary.
        const ID: &str = super::STAMPED_BUILD_ID;
        let stamp = ID
            .strip_prefix(concat!(env!("CARGO_PKG_VERSION"), "+build."))
            .expect("version prefix");
        assert!(!stamp.is_empty(), "{ID}");
    }
}
