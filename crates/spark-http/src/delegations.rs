//! Routes under `/workspace/api` for links to other environments, the
//! delegations this environment sends, and the ones it admits.
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_storage::environment::EnvironmentRepository;
use spark_workspace::conversations::WorkspaceConversationService;
use spark_workspace::delegations::{
    self, DelegationAnswerRequest, DelegationListFilter, DelegationStartRequest, IncomingCancel,
    IncomingDelegation, LinkAddRequest, MAX_WAIT,
};
use spark_workspace::{WorkspaceError, WorkspaceResult};

use crate::workspace::{conversation_service, json_payload, optional_query_payload};
use crate::{HttpAppState, Principal, WorkspaceApiError};

type ApiResult<T> = Result<Json<T>, WorkspaceApiError>;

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
            "/environments/links/{environment_id}/flows",
            get(link_flows),
        )
        .route(
            "/environments/links/{environment_id}/flows/{*flow_path}",
            get(link_flow_files),
        )
        .route(
            "/environments/links/{environment_id}/proxy/{*rest}",
            any(proxy_linked_environment).layer(axum::middleware::map_response(sandboxed)),
        )
        .route("/environment", get(environment))
        .route("/delegations", get(list_delegations).post(start))
        .route("/delegations/{delegation_id}", get(get_delegation))
        .route("/delegations/{delegation_id}/wait", get(wait))
        .route("/delegations/{delegation_id}/cancel", post(cancel))
        .route(
            "/delegations/{delegation_id}/questions/{question_id}/answer",
            post(answer),
        )
        .route("/delegations/incoming", post(admit))
        .route("/delegations/incoming/{delegation_id}", get(incoming_state))
        .route(
            "/delegations/incoming/{delegation_id}/cancel",
            post(cancel_incoming),
        )
        .route(
            "/delegations/incoming/{delegation_id}/questions/{question_id}/answer",
            post(answer_incoming),
        )
}

/// Runs storage and network work off the async runtime.
async fn blocking<T: Serialize + Send + 'static>(
    work: impl FnOnce() -> WorkspaceResult<T> + Send + 'static,
) -> ApiResult<T> {
    crate::run_blocking_result(work).await.map(Json)
}

fn conversations(state: &HttpAppState) -> WorkspaceConversationService {
    conversation_service(
        &state.settings,
        &state.conversation_store,
        &state.runtime_handler_runner_factory,
        &state.agent_turn_backend,
    )
}

async fn list_links(State(state): State<HttpAppState>) -> ApiResult<Value> {
    blocking(move || {
        Ok(json!({
            "environment_id": state.conversation_store.environment_id(),
            "links": delegations::links(&state.settings)?,
        }))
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
        let link = delegations::add_link(&state.settings, &state.conversation_store, request)?;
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
        delegations::remove_link(&state.settings, &environment_id)?;
        Ok(json!({"environment_id": environment_id, "removed": true}))
    })
    .await
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkFlowQuery {
    #[serde(default)]
    project_path: Option<String>,
}

async fn link_projects(
    State(state): State<HttpAppState>,
    Path(environment_id): Path<String>,
) -> ApiResult<Value> {
    blocking(move || delegations::link_projects(&state.settings, &environment_id)).await
}

async fn link_flows(
    State(state): State<HttpAppState>,
    Path(environment_id): Path<String>,
    query: Result<Query<LinkFlowQuery>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Value> {
    let query = optional_query_payload(query)?;
    blocking(move || {
        delegations::link_flows(
            &state.settings,
            &environment_id,
            query.project_path.as_deref(),
        )
    })
    .await
}

async fn link_flow_files(
    State(state): State<HttpAppState>,
    Path((environment_id, flow_path)): Path<(String, String)>,
    query: Result<Query<LinkFlowQuery>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Value> {
    let query = optional_query_payload(query)?;
    let flow_name = flow_path
        .trim_start_matches('/')
        .strip_suffix("/files")
        .ok_or_else(|| WorkspaceApiError(WorkspaceError::NotFound("Not Found".to_string())))?
        .to_string();
    blocking(move || {
        delegations::link_flow_files(
            &state.settings,
            &environment_id,
            &flow_name,
            query.project_path.as_deref(),
        )
    })
    .await
}

async fn list_delegations(
    State(state): State<HttpAppState>,
    query: Result<Query<DelegationListFilter>, axum::extract::rejection::QueryRejection>,
) -> ApiResult<Value> {
    let filter = optional_query_payload(query)?;
    blocking(move || {
        Ok(json!({
            "delegations": delegations::list(&state.settings, filter)?
        }))
    })
    .await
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
            let tls = delegations::pinned_tls_client_config(pin)?;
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
    /// Until the response headers arrive; longer than the longest a Spark
    /// route holds before answering, a delegation `wait` (`MAX_WAIT`).
    pub headers: Duration,
    /// Between body chunks; above the live stream's 15 s keepalive.
    pub idle: Duration,
}

impl Default for ProxyTimeouts {
    fn default() -> Self {
        Self {
            headers: MAX_WAIT + Duration::from_secs(15),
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
    let surface = raw == "environment"
        || raw == "workspace/api"
        || raw.starts_with("workspace/api/")
        || raw
            .strip_prefix("attractor/")
            .is_some_and(|rest| !rest.is_empty());
    surface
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
    let timeouts = request
        .extensions()
        .get::<ProxyTimeouts>()
        .copied()
        .unwrap_or_default();
    let data_dir = state.settings.data_dir.clone();
    let env_id = environment_id.clone();
    let link_and_token = crate::run_blocking_result(move || {
        EnvironmentRepository::new(&data_dir)
            .link(&env_id)
            .map_err(WorkspaceError::from)
    })
    .await?;
    let Some((link, token)) = link_and_token else {
        return Err(WorkspaceApiError(WorkspaceError::NotFound(format!(
            "No link to environment {environment_id:?}."
        ))));
    };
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
    if request.method() == Method::CONNECT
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
    let client = proxy_client(link.cert_sha256.as_deref()).map_err(WorkspaceApiError)?;
    let mut upstream = client
        .request(request.method().clone(), url)
        .bearer_auth(&token)
        // Marks the call as relayed, so even a loopback peer checks the token.
        .header(header::FORWARDED, "by=spark-proxy");
    for name in [
        header::CONTENT_TYPE,
        header::ACCEPT,
        header::IF_NONE_MATCH,
        header::IF_MODIFIED_SINCE,
        header::RANGE,
        HeaderName::from_static("last-event-id"),
    ] {
        if let Some(value) = request.headers().get(&name) {
            upstream = upstream.header(name, value.clone());
        }
    }
    let body_stream = request.into_body().into_data_stream();
    upstream = upstream.body(reqwest::Body::wrap_stream(body_stream));
    let response = match tokio::time::timeout(timeouts.headers, upstream.send()).await {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => {
            return Err(WorkspaceApiError(WorkspaceError::ServiceUnavailable(
                format!(
                    "{}: {}",
                    link.origin,
                    delegations::format_transport_error(&error)
                ),
            )))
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
async fn environment(State(state): State<HttpAppState>) -> ApiResult<Value> {
    let internal = |error: String| WorkspaceApiError(WorkspaceError::Internal(error));
    let descriptor = crate::environment_auth::environment_descriptor(State(state)).await;
    let bytes = axum::body::to_bytes(descriptor.into_body(), usize::MAX)
        .await
        .map_err(|error| internal(error.to_string()))?;
    let mut descriptor: Value =
        serde_json::from_slice(&bytes).map_err(|error| internal(error.to_string()))?;
    descriptor["build_id"] = json!(build_id());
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

async fn start(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    payload: Result<Json<DelegationStartRequest>, JsonRejection>,
) -> ApiResult<Value> {
    let request = json_payload(payload)?;
    blocking(move || {
        let mut request = request;
        match &principal {
            Principal::Conversation { .. } => {
                if request.run_id.is_some()
                    || request.conversation_handle.is_none()
                    || request.detached
                {
                    return Err(crate::workspace::forbidden_caller());
                }
                request.conversation_handle = principal.caller_handle(
                    &state.conversation_store,
                    request.conversation_handle.as_deref(),
                )?;
            }
            Principal::Run { run_id } => {
                if request.conversation_handle.is_some()
                    || request.run_id.as_ref() != Some(run_id)
                    || request.detached
                {
                    return Err(crate::workspace::forbidden_caller());
                }
                request.run_id = Some(run_id.clone());
            }
            _ => {}
        }
        let record = delegations::start(&state.settings, &state.conversation_store, request)?;
        Ok(json!(record))
    })
    .await
}

async fn get_delegation(
    State(state): State<HttpAppState>,
    Path(delegation_id): Path<String>,
) -> ApiResult<Value> {
    blocking(move || Ok(json!(delegations::get(&state.settings, &delegation_id)?))).await
}

#[derive(Deserialize)]
struct WaitQuery {
    timeout_ms: Option<u64>,
}

/// Holds until the delegation seals or the timeout (at most 30 s) passes;
/// returns the record with `timed_out`.
async fn wait(
    State(state): State<HttpAppState>,
    Path(delegation_id): Path<String>,
    Query(query): Query<WaitQuery>,
) -> ApiResult<Value> {
    let timeout = query
        .timeout_ms
        .map_or(MAX_WAIT, Duration::from_millis)
        .min(MAX_WAIT);
    let deadline = Instant::now() + timeout;
    loop {
        let (settings, id) = (state.settings.clone(), delegation_id.clone());
        let Json(record) = blocking(move || delegations::get(&settings, &id)).await?;
        let sealed = record.phase == "sealed";
        let now = Instant::now();
        if sealed || now >= deadline {
            let mut value = json!(record);
            value["timed_out"] = json!(!sealed);
            return Ok(Json(value));
        }
        tokio::time::sleep((deadline - now).min(Duration::from_millis(250))).await;
    }
}

fn authorize_intervention(
    principal: &Principal,
    state: &HttpAppState,
    id: &str,
) -> WorkspaceResult<()> {
    match principal {
        Principal::LocalOwner | Principal::Peer { .. } => Ok(()),
        Principal::Conversation { conversation_id }
            if delegations::get(&state.settings, id)?
                .owner_conversation_id
                .as_ref()
                == Some(conversation_id) =>
        {
            Ok(())
        }
        Principal::Run { run_id }
            if delegations::get(&state.settings, id)?.caller == format!("run:{run_id}") =>
        {
            Ok(())
        }
        _ => Err(crate::workspace::forbidden_caller()),
    }
}

async fn cancel(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    Path(delegation_id): Path<String>,
) -> ApiResult<Value> {
    blocking(move || {
        authorize_intervention(&principal, &state, &delegation_id)?;
        Ok(json!(delegations::cancel(
            &state.settings,
            &state.conversation_store,
            &delegation_id,
        )?))
    })
    .await
}

async fn answer(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    Path((delegation_id, question_id)): Path<(String, String)>,
    payload: Result<Json<DelegationAnswerRequest>, JsonRejection>,
) -> ApiResult<Value> {
    let request = json_payload(payload)?;
    blocking(move || {
        authorize_intervention(&principal, &state, &delegation_id)?;
        delegations::answer(&state.settings, &delegation_id, &question_id, request)
    })
    .await
}

async fn admit(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    payload: Result<Json<IncomingDelegation>, JsonRejection>,
) -> ApiResult<Value> {
    principal.reject_agent()?;
    let request = json_payload(payload)?;
    blocking(move || delegations::admit(&conversations(&state), request)).await
}

async fn incoming_state(
    State(state): State<HttpAppState>,
    Path(delegation_id): Path<String>,
) -> ApiResult<Value> {
    blocking(move || delegations::incoming_state(&conversations(&state), &delegation_id)).await
}

async fn cancel_incoming(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    Path(delegation_id): Path<String>,
    payload: Result<Json<IncomingCancel>, JsonRejection>,
) -> ApiResult<Value> {
    principal.reject_agent()?;
    let request = json_payload(payload)?;
    blocking(move || delegations::cancel_incoming(&conversations(&state), &delegation_id, request))
        .await
}

async fn answer_incoming(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
    Path((delegation_id, question_id)): Path<(String, String)>,
    payload: Result<Json<DelegationAnswerRequest>, JsonRejection>,
) -> ApiResult<Value> {
    principal.reject_agent()?;
    let request = json_payload(payload)?;
    blocking(move || {
        delegations::answer_incoming(
            &conversations(&state),
            &delegation_id,
            &question_id,
            request,
        )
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
