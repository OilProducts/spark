//! Who may call this server, and how another environment gets a token.
//!
//! Owner credentials are valid only on direct local connections.
//! Agent and paired environment credentials identify separate principals.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use hyper::body::{Body as _, Frame, SizeHint};
use serde::Deserialize;
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::environment::{EnvironmentRepository, PROTOCOL_VERSION, UI_API_VERSION};
use subtle::ConstantTimeEq;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::{HttpAppState, WorkspaceApiError};

/// Largest pairing request body read.
const PAIR_BODY_LIMIT: usize = 8 * 1024;
/// Pairing attempts one peer address may make per window.
const PAIR_ATTEMPTS: u32 = 10;
const PAIR_WINDOW: Duration = Duration::from_secs(60);

/// The address of the listener a request arrived on, which each serve site
/// attaches beside the connection's peer address.
#[derive(Clone, Copy, Debug)]
pub struct ListenerAddr(pub SocketAddr);

/// Marker extension attached to every request arriving on the LAN TLS
/// listener. Requests carrying this marker are never granted local-owner trust
/// (even from loopback) and must present an active peer token on all
/// non-exempt routes.
#[derive(Clone, Copy, Debug)]
pub struct RequirePeerToken;

/// Public routes and endpoints that check their own credentials.
fn is_exempt(method: &Method, path: &str) -> bool {
    path == "/"
        || (method == Method::GET && path == "/auth/bootstrap")
        || (method == Method::POST && path == "/auth/session")
        || path == "/favicon.ico"
        || path.starts_with("/assets/")
        || (method == Method::GET && path == "/environment")
        || (method == Method::POST
            && matches!(path, "/environment/pair" | "/workspace/api/webhooks"))
}

fn forwarded(headers: &HeaderMap) -> bool {
    headers.keys().any(|name| {
        let name = name.as_str();
        name == "forwarded" || name.starts_with("x-forwarded-")
    })
}

/// The one value of `name`; `Err` when it is repeated or not text.
fn single(headers: &HeaderMap, name: HeaderName) -> Result<Option<&str>, ()> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(value), None) => value.to_str().map(Some).map_err(|_| ()),
        _ => Err(()),
    }
}

/// A host as an origin compares it: a DNS name, an IPv4 literal and an IPv6
/// literal stay distinct, even an IPv6-mapped IPv4 one.
#[derive(PartialEq)]
enum Host {
    Name(String),
    Ip(IpAddr),
}

/// `host[:port]` with a bracketed IPv6 literal, and the port, 80 when
/// omitted. Anything else, such as user information, a path or a list,
/// is malformed.
fn authority(value: &str) -> Option<(Host, u16)> {
    let (host, port) = match value.strip_prefix('[') {
        Some(rest) => {
            let (ip, port) = rest.split_once(']')?;
            (Host::Ip(IpAddr::V6(ip.parse().ok()?)), port)
        }
        None => {
            let (name, port) = value.split_at(value.find(':').unwrap_or(value.len()));
            let host = match name.parse::<Ipv4Addr>() {
                Ok(ip) => Host::Ip(IpAddr::V4(ip)),
                Err(_)
                    if !name.is_empty()
                        && name
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"-.".contains(&byte)) =>
                {
                    Host::Name(name.to_ascii_lowercase())
                }
                Err(_) => return None,
            };
            (host, port)
        }
    };
    let port = match port.strip_prefix(':') {
        None if port.is_empty() => 80,
        Some(digits) if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            digits.parse().ok()?
        }
        _ => return None,
    };
    Some((host, port))
}

/// Whether `host` names the loopback or wildcard `listener` at its port. The
/// name `localhost` stands for the standard loopback addresses only.
fn names_listener((host, port): &(Host, u16), listener: SocketAddr) -> bool {
    let bound = listener.ip().to_canonical();
    *port == listener.port()
        && match host {
            Host::Ip(ip) if bound.is_unspecified() => ip.to_canonical().is_loopback(),
            Host::Ip(ip) => ip.to_canonical() == bound,
            Host::Name(name) => {
                name == "localhost"
                    && (bound.is_unspecified()
                        || bound == IpAddr::V4(Ipv4Addr::LOCALHOST)
                        || bound == IpAddr::V6(Ipv6Addr::LOCALHOST))
            }
        }
}

/// Owner credentials require a direct loopback connection to a
/// loopback or wildcard listener, with one `Host` naming that listener at
/// its actual port. Browser sessions also require same-origin metadata.
fn direct_local(request: &Request, check_origin: bool) -> bool {
    let extensions = request.extensions();
    let (Some(ListenerAddr(listener)), Some(ConnectInfo(peer))) = (
        extensions.get::<ListenerAddr>(),
        extensions.get::<ConnectInfo<SocketAddr>>(),
    ) else {
        return false;
    };
    let bound = listener.ip().to_canonical();
    let headers = request.headers();
    if extensions.get::<RequirePeerToken>().is_some()
        || !(bound.is_loopback() || bound.is_unspecified())
        || !peer.ip().to_canonical().is_loopback()
        || forwarded(headers)
    {
        return false;
    }
    let Ok(Some(host)) = single(headers, header::HOST) else {
        return false;
    };
    let Some(host) = authority(host).filter(|host| names_listener(host, *listener)) else {
        return false;
    };
    let uri = request.uri();
    if uri.scheme().is_some_and(|scheme| scheme.as_str() != "http")
        || uri
            .authority()
            .is_some_and(|target| authority(target.as_str()).as_ref() != Some(&host))
    {
        return false;
    }
    if !check_origin {
        return true;
    }
    let origin_matches = match single(headers, header::ORIGIN) {
        Ok(None) => true,
        Ok(Some(origin)) => origin
            .strip_prefix("http://")
            .and_then(authority)
            .is_some_and(|origin| origin == host),
        Err(()) => false,
    };
    origin_matches
        && matches!(
            single(headers, HeaderName::from_static("sec-fetch-site")),
            Ok(None | Some("same-origin" | "same-site" | "none"))
        )
}

pub(crate) struct OwnerCredentials {
    token: String,
    session: String,
    bootstrap: Mutex<Option<String>>,
}

fn matches_secret(expected: &str, supplied: &str) -> bool {
    expected.as_bytes().ct_eq(supplied.as_bytes()).into()
}

impl OwnerCredentials {
    pub(crate) fn new(
        home: &std::path::Path,
    ) -> Result<(Self, String), spark_storage::StorageError> {
        use spark_storage::environment::secret;
        let runtime = home.join("runtime");
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            std::fs::DirBuilder::new()
                .mode(0o700)
                .recursive(true)
                .create(&runtime)
                .and_then(|_| {
                    std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700))
                })
                .map_err(|source| spark_storage::StorageError::Io {
                    action: "secure runtime directory",
                    path: runtime.clone(),
                    source,
                })?;
        }
        #[cfg(windows)]
        let _private_runtime = spark_storage::private::create_dir(&runtime)?;
        let token = secret();
        // write_atomic persists a private (0600) tempfile in the destination directory.
        let path = runtime.join("owner.token");
        spark_storage::write_atomic(&path, &token)?;
        #[cfg(windows)]
        spark_storage::private::restrict(&[&path])?;
        let bootstrap = secret();
        Ok((
            Self {
                token,
                session: secret(),
                bootstrap: Mutex::new(Some(bootstrap.clone())),
            },
            bootstrap,
        ))
    }

    fn session_response(&self, response: impl IntoResponse) -> Response {
        let mut response = response.into_response();
        response.headers_mut().insert(
            header::SET_COOKIE,
            HeaderValue::from_str(&format!(
                "spark_owner_session={}; HttpOnly; SameSite=Strict; Path=/",
                self.session
            ))
            .expect("hex session"),
        );
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }

    fn has_session(&self, headers: &HeaderMap) -> bool {
        let mut cookies = headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(';'))
            .filter_map(|pair| pair.trim().strip_prefix("spark_owner_session="));
        cookies
            .next()
            .is_some_and(|value| matches_secret(&self.session, value))
            && cookies.next().is_none()
    }
}

pub(crate) async fn bootstrap(State(state): State<HttpAppState>, request: Request) -> Response {
    if !direct_local(&request, false) {
        return unauthorized();
    }
    let Some(token) = request
        .uri()
        .query()
        .and_then(|query| query.strip_prefix("token="))
    else {
        return unauthorized();
    };
    let mut pending = state.owner.bootstrap.lock().expect("bootstrap lock");
    if pending
        .take_if(|expected| matches_secret(expected, token))
        .is_none()
    {
        return unauthorized();
    }
    state.owner.session_response((
        [(header::REFERRER_POLICY, "no-referrer")],
        axum::response::Redirect::to("/"),
    ))
}

#[derive(Deserialize)]
struct SignIn {
    token: String,
}

pub(crate) async fn session(State(state): State<HttpAppState>, request: Request) -> Response {
    if !direct_local(&request, true) {
        return unauthorized();
    }
    let valid = if request.headers().contains_key(header::AUTHORIZATION) {
        bearer(request.headers()).is_some_and(|token| matches_secret(&state.owner.token, token))
    } else {
        if !crate::is_json_content_type(request.headers()) {
            return unauthorized();
        }
        let Ok(body) = axum::body::to_bytes(request.into_body(), PAIR_BODY_LIMIT).await else {
            return unauthorized();
        };
        serde_json::from_slice::<SignIn>(&body)
            .is_ok_and(|input| matches_secret(&state.owner.token, &input.token))
    };
    if !valid {
        return unauthorized();
    }
    state.owner.session_response(StatusCode::NO_CONTENT)
}

/// The token of an `Authorization: Bearer <token>` header; the scheme name
/// is case-insensitive.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = single(headers, header::AUTHORIZATION)
        .ok()??
        .split_once(' ')?;
    let token = token.trim_matches(' ');
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// Authenticated identity only. Session attributes are resolved live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Principal {
    LocalOwner,
    Peer {
        token_id: String,
        environment_id: Option<String>,
        label: String,
    },
    Conversation {
        conversation_id: String,
    },
}

impl Principal {
    pub fn from_agent_token(
        tokens: &spark_agent_adapter::AgentTokens,
        secret: &str,
    ) -> Option<Self> {
        use spark_agent_adapter::AgentSession;
        let AgentSession::Conversation(conversation_id) = tokens.resolve(secret)?;
        Some(Self::Conversation { conversation_id })
    }

    fn peer_token_id(&self) -> Option<&str> {
        match self {
            Self::Peer { token_id, .. } => Some(token_id),
            _ => None,
        }
    }
}

/// Check provider sign-in routes before extracting their JSON bodies.
pub(crate) async fn guard_login(
    Extension(principal): Extension<Principal>,
    request: Request,
) -> Result<Request, WorkspaceApiError> {
    principal.reject_agent()?;
    Ok(request)
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({"detail": "Authentication is required."})),
    )
        .into_response()
}

/// Tracks live responses authenticated by each peer `token_id` so revoking a
/// token immediately terminates its open streams without affecting other peers
/// or the local owner.
#[derive(Default)]
struct PeerTokenStreamsInner {
    active: HashMap<String, Weak<CancellationToken>>,
    // ponytail: process-lifetime set of explicitly revoked token UUIDs so a
    // revoke racing between DB lookup and stream subscription still cancels.
    revoked: HashSet<String>,
}

#[derive(Default)]
pub(crate) struct PeerTokenStreams {
    inner: Mutex<PeerTokenStreamsInner>,
}

impl PeerTokenStreams {
    pub(crate) fn subscribe(&self, token_id: &str) -> Arc<CancellationToken> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if inner.revoked.contains(token_id) {
            let token = CancellationToken::new();
            token.cancel();
            return Arc::new(token);
        }
        if let Some(existing) = inner.active.get(token_id).and_then(Weak::upgrade) {
            return existing;
        }
        if inner.active.len() >= 64 {
            inner.active.retain(|_, weak| weak.strong_count() > 0);
        }
        let token = Arc::new(CancellationToken::new());
        inner
            .active
            .insert(token_id.to_string(), Arc::downgrade(&token));
        token
    }

    pub(crate) fn revoke(&self, token_id: &str) {
        let cancel = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            inner.revoked.insert(token_id.to_string());
            inner
                .active
                .remove(token_id)
                .and_then(|weak| weak.upgrade())
        };
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }
}

struct RevocableBody {
    inner: Option<Body>,
    _token: Arc<CancellationToken>,
    cancelled: Pin<Box<WaitForCancellationFutureOwned>>,
}

impl hyper::body::Body for RevocableBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.cancelled.as_mut().poll(cx).is_ready() {
            let truncated = self
                .inner
                .as_ref()
                .is_some_and(|body| body.size_hint().exact().is_some());
            self.inner = None;
            return if truncated {
                Poll::Ready(Some(Err(axum::Error::new(std::io::Error::new(
                    std::io::ErrorKind::ConnectionAborted,
                    "peer token revoked",
                )))))
            } else {
                Poll::Ready(None)
            };
        }
        let Some(inner) = self.inner.as_mut() else {
            return Poll::Ready(None);
        };
        Pin::new(inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner
            .as_ref()
            .is_none_or(hyper::body::Body::is_end_stream)
    }

    fn size_hint(&self) -> SizeHint {
        self.inner
            .as_ref()
            .map_or_else(SizeHint::default, hyper::body::Body::size_hint)
    }
}

fn revoke_body_on_cancel(response: Response, cancel: Arc<CancellationToken>) -> Response {
    let (parts, body) = response.into_parts();
    if body.is_end_stream() {
        return Response::from_parts(parts, body);
    }
    let cancelled = Box::pin((*cancel).clone().cancelled_owned());
    Response::from_parts(
        parts,
        Body::new(RevocableBody {
            inner: Some(body),
            _token: cancel,
            cancelled,
        }),
    )
}

/// The trust rule, applied before any handler reads the request body.
pub(crate) async fn require_trust(
    State(state): State<HttpAppState>,
    mut request: Request,
    next: Next,
) -> Response {
    if is_exempt(request.method(), request.uri().path()) {
        return next.run(request).await;
    }
    let path = request.uri().path();
    let remote = path == "/workspace/api/conversations/remote"
        || (path.starts_with("/workspace/api/conversations/by-handle/")
            && path.ends_with("/messages/remote"));
    let lan_peer = request
        .extensions()
        .get::<RequirePeerToken>()
        .and_then(|_| {
            request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(peer)| peer.ip().to_canonical())
        });
    if remote {
        request.extensions_mut().insert(RequirePeerToken);
    }
    let require_peer_token = request.extensions().get::<RequirePeerToken>().is_some();
    if !request.headers().contains_key(header::AUTHORIZATION) {
        if !direct_local(&request, true) || !state.owner.has_session(request.headers()) {
            return unauthorized();
        }
        request.extensions_mut().insert(Principal::LocalOwner);
        return next.run(request).await;
    }

    let Some(secret) = bearer(request.headers()) else {
        return unauthorized();
    };
    if let Some(principal) =
        Principal::from_agent_token(&state.conversation_store.agent_tokens, secret)
    {
        if require_peer_token {
            return unauthorized();
        }
        request.extensions_mut().insert(principal);
        return next.run(request).await;
    }

    if matches_secret(&state.owner.token, secret) {
        if !direct_local(&request, false) {
            return unauthorized();
        }
        request.extensions_mut().insert(Principal::LocalOwner);
        return next.run(request).await;
    }
    let secret = secret.to_owned();
    let data_dir = state.settings.data_dir.clone();
    let token = match crate::run_blocking(move || {
        let repo = EnvironmentRepository::new(&data_dir);
        let status = repo.peer_token_status(&secret)?;
        if let (Some(ip), spark_storage::environment::PeerTokenStatus::Active(peer)) =
            (lan_peer, &status)
        {
            if let Some(id) = &peer.environment_id {
                repo.observe_peer_ip(id, ip)?;
            }
        }
        Ok::<_, spark_storage::StorageError>(status)
    })
    .await
    {
        Ok(Ok(spark_storage::environment::PeerTokenStatus::Active(token))) => token,
        Ok(Ok(_)) => return unauthorized(),
        Ok(Err(error)) => return WorkspaceApiError(error.into()).into_response(),
        Err(error) => return error.into_response(),
    };
    if remote {
        let Some(id) = token.environment_id.clone() else {
            return unauthorized();
        };
        request
            .extensions_mut()
            .insert(spark_workspace::inbox::RemotePeer {
                environment_id: id,
                label: token.label.clone(),
            });
    }
    let cancel = state.peer_streams.subscribe(&token.token_id);
    if cancel.is_cancelled() {
        return unauthorized();
    }
    request.extensions_mut().insert(Principal::Peer {
        token_id: token.token_id,
        environment_id: token.environment_id,
        label: token.label,
    });
    let response = next.run(request).await;
    revoke_body_on_cancel(response, cancel)
}

pub(crate) async fn display_name_async() -> Result<&'static str, WorkspaceApiError> {
    if let Some(name) = spark_common::cached_machine_display_name() {
        return Ok(name);
    }
    crate::run_blocking(spark_common::machine_display_name).await
}

/// `GET /environment`: public, readable from any page, so a client can check
/// a saved origin is the environment it expects before opening it.
pub(crate) async fn environment_descriptor(State(state): State<HttpAppState>) -> Response {
    let display_name = match display_name_async().await {
        Ok(name) => name,
        Err(error) => return error.into_response(),
    };
    let mut response = Json(json!({
        "environment_id": state.conversation_store.environment_id(),
        "display_name": display_name,
        "protocol_version": PROTOCOL_VERSION,
        "ui_api_version": UI_API_VERSION,
        "spark_version": crate::SPARK_VERSION,
    }))
    .into_response();
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    response
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PairRequest {
    environment_id: Option<String>,
    code: String,
    #[serde(default)]
    label: String,
}

/// Whether `peer` may make another pairing attempt now.
fn pairing_allowed(peer: Option<IpAddr>) -> bool {
    static ATTEMPTS: OnceLock<Mutex<HashMap<Option<IpAddr>, (Instant, u32)>>> = OnceLock::new();
    let mut attempts = ATTEMPTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let now = Instant::now();
    attempts.retain(|_, (started, _)| now.duration_since(*started) < PAIR_WINDOW);
    let (_, count) = attempts.entry(peer).or_insert((now, 0));
    *count += 1;
    *count <= PAIR_ATTEMPTS
}

fn detail(status: StatusCode, detail: &str) -> Response {
    (status, Json(json!({"detail": detail}))).into_response()
}

/// `POST /environment/pair {code, label, environment_id?}`: public. Consumes the code and
/// issues a token in one transaction; the token is returned only here.
pub(crate) async fn pair(State(state): State<HttpAppState>, request: Request) -> Response {
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(peer)| peer.ip().to_canonical());
    if !pairing_allowed(peer) {
        return detail(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many pairing attempts; wait a minute.",
        );
    }
    if !crate::is_json_content_type(request.headers()) {
        return crate::unsupported_media_type();
    }
    let Ok(body) = axum::body::to_bytes(request.into_body(), PAIR_BODY_LIMIT).await else {
        return detail(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large.");
    };
    let Ok(request) = serde_json::from_slice::<PairRequest>(&body) else {
        return detail(StatusCode::BAD_REQUEST, "Expected {\"code\", \"label\"}.");
    };
    let environment_id = match request.environment_id {
        None => None,
        Some(id) => match spark_storage::environment::canonical_environment_id(&id) {
            Some(id) if id != state.conversation_store.environment_id() => Some(id),
            _ => {
                return detail(
                    StatusCode::BAD_REQUEST,
                    "Expected another environment's UUID.",
                )
            }
        },
    };
    let data_dir = state.settings.data_dir.clone();
    let paired = match crate::run_blocking(move || {
        EnvironmentRepository::new(&data_dir).pair_environment(
            request.code.trim(),
            &request.label,
            environment_id,
        )
    })
    .await
    {
        Ok(result) => result,
        Err(error) => return error.into_response(),
    };
    match paired {
        Ok(Some((token, secret))) => Json(json!({
            "environment_id": state.conversation_store.environment_id(),
            "token_id": token.token_id,
            "label": token.label,
            "token": secret,
        }))
        .into_response(),
        Ok(None) => detail(
            StatusCode::FORBIDDEN,
            "The pairing code is unknown, used or expired.",
        ),
        Err(error) => WorkspaceApiError(error.into()).into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateLanSharingRequest {
    enabled: bool,
    #[serde(default)]
    confirmed: Option<bool>,
    #[serde(default)]
    port: Option<u16>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateInviteRequest {
    #[serde(default)]
    label: String,
}

/// `GET /environment/sharing`: returns this home's current LAN sharing status
/// and candidate `https://` LAN origins when active.
pub(crate) async fn get_sharing(
    Extension(principal): Extension<Principal>,
    State(state): State<HttpAppState>,
) -> Result<Json<Value>, WorkspaceApiError> {
    if principal != Principal::LocalOwner {
        return Err(crate::workspace::forbidden_caller().into());
    }
    let status = state.lan_share.status().await?;
    Ok(Json(json!(status)))
}

/// `PUT /environment/sharing`: local-owner only. Toggles LAN sharing live,
/// persisting state and bound port.
pub(crate) async fn put_sharing(
    State(state): State<HttpAppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, WorkspaceApiError> {
    if principal != Principal::LocalOwner {
        return Err(spark_workspace::WorkspaceError::Forbidden(
            "Only the local machine owner can change LAN sharing settings.".to_string(),
        )
        .into());
    }
    if !crate::is_json_content_type(&headers) {
        return Ok(crate::unsupported_media_type());
    }
    let request = serde_json::from_slice::<UpdateLanSharingRequest>(&body).map_err(|error| {
        spark_workspace::WorkspaceError::Validation(format!("Invalid request: {error}"))
    })?;
    if request.enabled && state.lan_share.require_native_enable() {
        return Err(spark_workspace::WorkspaceError::Forbidden(
            "Enabling LAN sharing in Spark Desktop requires confirming in the Spark Desktop app."
                .to_string(),
        )
        .into());
    }
    if request.enabled && request.confirmed != Some(true) {
        return Err(spark_workspace::WorkspaceError::Validation(
            "Enabling LAN sharing requires explicit confirmation (confirmed: true).".to_string(),
        )
        .into());
    }
    let status = if request.enabled {
        let lan_router = crate::app::router_from_state(state.clone());
        state.lan_share.enable(lan_router, request.port).await?
    } else {
        state.lan_share.disable().await?
    };
    Ok(Json(json!(status)).into_response())
}

/// `POST /environment/invites`: local-owner only. Creates a single-use opaque
/// `spark-invite-v1:...` invite string while LAN sharing is active.
pub(crate) async fn create_invite(
    State(state): State<HttpAppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, WorkspaceApiError> {
    if principal != Principal::LocalOwner {
        return Err(spark_workspace::WorkspaceError::Forbidden(
            "Only the local machine owner can create LAN sharing invites.".to_string(),
        )
        .into());
    }
    let request = if body.is_empty() {
        CreateInviteRequest::default()
    } else if !crate::is_json_content_type(&headers) {
        return Ok(crate::unsupported_media_type());
    } else {
        serde_json::from_slice::<CreateInviteRequest>(&body).map_err(|error| {
            spark_workspace::WorkspaceError::Validation(format!("Invalid request: {error}"))
        })?
    };
    let Some((origins, cert_sha256)) = state.lan_share.active_invite_info().await? else {
        return Err(spark_workspace::WorkspaceError::Validation(
            "LAN sharing is not active on this machine. Enable sharing on this machine first before creating an invite."
                .to_string(),
        )
        .into());
    };
    if origins.is_empty() {
        return Err(spark_workspace::WorkspaceError::Validation(
            "No reachable local network address was found for this machine.".to_string(),
        )
        .into());
    }
    let display_name = display_name_async().await?.to_string();
    let environment_id = state.conversation_store.environment_id().to_string();
    let label = request.label.trim().to_string();
    let data_dir = state.settings.data_dir.clone();
    let label_for_db = label.clone();
    let (code, expires_at) = crate::run_blocking_result(move || {
        EnvironmentRepository::new(&data_dir)
            .create_pairing_code(&label_for_db)
            .map_err(spark_workspace::WorkspaceError::from)
    })
    .await?;
    let invite = spark_workspace::environments::encode_invite(
        &spark_workspace::environments::EnvironmentInvite {
            v: spark_workspace::environments::INVITE_VERSION,
            environment_id: environment_id.clone(),
            display_name: display_name.clone(),
            cert_sha256,
            code,
            origins: origins.clone(),
        },
    )?;
    Ok(Json(json!({
        "invite": invite,
        "environment_id": environment_id,
        "display_name": display_name,
        "label": label,
        "expires_at": expires_at,
        "origins": origins,
    }))
    .into_response())
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PairingCodeRequest {
    #[serde(default)]
    label: String,
}

/// Token management allows paired peers. Only the local owner can issue pairing codes.
pub(crate) fn workspace_router() -> Router<HttpAppState> {
    Router::new()
        .route("/environment/pairing-codes", post(create_pairing_code))
        .route("/environment/tokens", get(list_tokens))
        .route("/environment/tokens/{token_id}/revoke", post(revoke_token))
}

async fn create_pairing_code(
    State(state): State<HttpAppState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, WorkspaceApiError> {
    if principal != Principal::LocalOwner {
        return Err(spark_workspace::WorkspaceError::Forbidden(
            "Only the local machine owner can create pairing codes.".to_string(),
        )
        .into());
    }
    let request = if body.is_empty() {
        PairingCodeRequest::default()
    } else if !crate::is_json_content_type(&headers) {
        return Ok(crate::unsupported_media_type());
    } else {
        serde_json::from_slice::<PairingCodeRequest>(&body).map_err(|error| {
            spark_workspace::WorkspaceError::Validation(format!("Invalid request: {error}"))
        })?
    };
    let data_dir = state.settings.data_dir.clone();
    let (code, expires_at) = crate::run_blocking_result(move || {
        EnvironmentRepository::new(&data_dir)
            .create_pairing_code(request.label.trim())
            .map_err(spark_workspace::WorkspaceError::from)
    })
    .await?;
    Ok(Json(json!({
        "environment_id": state.conversation_store.environment_id(),
        "code": code,
        "expires_at": expires_at,
    }))
    .into_response())
}

/// Each token says whether it is the one authenticating this request.
async fn list_tokens(
    State(settings): State<Arc<SparkSettings>>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Value>, WorkspaceApiError> {
    principal.reject_agent()?;
    let tokens = crate::run_blocking_result(move || {
        EnvironmentRepository::new(&settings.data_dir)
            .tokens()
            .map_err(spark_workspace::WorkspaceError::from)
    })
    .await?
    .into_iter()
    .map(|token| {
        let is_current = principal.peer_token_id() == Some(token.token_id.as_str());
        let mut token = json!(token);
        token["is_current"] = json!(is_current);
        token
    })
    .collect::<Vec<_>>();
    Ok(Json(json!({"tokens": tokens})))
}

/// A peer cannot revoke the token its own connection uses; the owner, or
/// another peer, can.
async fn revoke_token(
    State(state): State<HttpAppState>,
    Extension(principal): Extension<Principal>,
    Path(token_id): Path<String>,
) -> Result<Json<Value>, WorkspaceApiError> {
    principal.reject_agent()?;
    if principal.peer_token_id() == Some(token_id.as_str()) {
        return Err(spark_workspace::WorkspaceError::Conflict(
            "Cannot revoke the peer token authenticating this connection.".into(),
        )
        .into());
    }
    let data_dir = state.settings.data_dir.clone();
    let token_id_for_work = token_id.clone();
    crate::run_blocking_result(move || {
        let repository = EnvironmentRepository::new(&data_dir);
        let revoked = repository
            .revoke_token(&token_id_for_work)
            .map_err(spark_workspace::WorkspaceError::from)?;
        if !revoked
            && !repository
                .tokens()
                .map_err(spark_workspace::WorkspaceError::from)?
                .iter()
                .any(|token| token.token_id == token_id_for_work)
        {
            return Err(spark_workspace::WorkspaceError::NotFound(format!(
                "Unknown token: {token_id_for_work}"
            )));
        }
        Ok(())
    })
    .await?;
    state.peer_streams.revoke(&token_id);
    Ok(Json(json!({"token_id": token_id, "revoked": true})))
}
