//! Linked environments, invites, and authenticated peer requests.
use std::collections::HashMap;
use std::io::Read;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::{WorkspaceError, WorkspaceResult};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::environment::{
    normalize_cert_sha256, now, EnvironmentLink, EnvironmentRepository, PROTOCOL_VERSION,
};
use spark_storage::ConversationStore;

/// Shared wall-clock deadline across all concurrent candidate origin probes during invite redemption.
const INVITE_PROBE_DEADLINE: Duration = Duration::from_secs(10);
/// Maximum length in bytes of an encoded invite string.
pub const MAX_INVITE_BYTES: usize = 4096;
/// Maximum number of candidate origins permitted in an invite.
pub const MAX_INVITE_ORIGINS: usize = 8;
/// Prefix for opaque copyable LAN invite strings.
pub const INVITE_PREFIX: &str = "spark-invite-v1:";
/// Supported invite payload schema version.
pub const INVITE_VERSION: u32 = 1;
/// The longest one request to another environment takes, answer included:
/// under the `spark` CLI's 30 s request limit, so a stalled peer's error,
/// naming it, reaches the CLI before the CLI gives up on this server.
pub const PEER_TIMEOUT: Duration = Duration::from_secs(20);
/// The most a linked environment's answer may hold; a larger one is refused
/// as it streams in, before it is decoded.
// ponytail: one cap for every answer; a result that outgrows it retries until
// it is raised, so raise it or page results if real ones get near it.
pub const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

fn validation(message: impl Into<String>) -> WorkspaceError {
    WorkspaceError::Validation(message.into())
}

fn internal(error: impl std::fmt::Display) -> WorkspaceError {
    WorkspaceError::Internal(error.to_string())
}

fn environments(settings: &SparkSettings) -> EnvironmentRepository {
    EnvironmentRepository::new(&settings.data_dir)
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

// ---- Invites & Links --------------------------------------------------------

/// Payload encoded inside a `spark-invite-v1:<base64url>` invite string.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentInvite {
    pub v: u32,
    pub environment_id: String,
    pub display_name: String,
    pub cert_sha256: String,
    pub code: String,
    pub origins: Vec<String>,
}

impl std::fmt::Debug for EnvironmentInvite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnvironmentInvite")
            .field("v", &self.v)
            .field("environment_id", &self.environment_id)
            .field("display_name", &self.display_name)
            .field("cert_sha256", &self.cert_sha256)
            .field("code", &"<redacted>")
            .field("origins", &self.origins)
            .finish()
    }
}

fn validate_and_normalize_invite(invite: &EnvironmentInvite) -> WorkspaceResult<EnvironmentInvite> {
    if invite.v != INVITE_VERSION {
        return Err(validation(format!(
            "Unsupported invite version {}; expected {INVITE_VERSION}.",
            invite.v
        )));
    }
    let environment_id = invite.environment_id.trim().to_string();
    if environment_id.is_empty() {
        return Err(validation("Invite is missing environment_id."));
    }
    let display_name = invite.display_name.trim().to_string();
    if display_name.is_empty() {
        return Err(validation("Invite is missing display_name."));
    }
    let cert_sha256 = normalize_cert_sha256(&invite.cert_sha256)
        .map_err(|_| validation("Invite has an invalid TLS certificate fingerprint."))?;
    let code = invite.code.trim().to_string();
    if code.is_empty() {
        return Err(validation("Invite is missing a pairing code."));
    }
    if invite.origins.len() > MAX_INVITE_ORIGINS {
        return Err(validation(format!(
            "Invite contains too many origins; at most {MAX_INVITE_ORIGINS} are allowed."
        )));
    }
    let mut origins = Vec::with_capacity(invite.origins.len());
    for raw_origin in &invite.origins {
        let normalized = normalize_origin(raw_origin).map_err(|_| {
            validation(
                "Invite contains an invalid origin; every origin must be an https:// address.",
            )
        })?;
        if !normalized.starts_with("https://") {
            return Err(validation("Invite origins must use https://."));
        }
        if !origins.contains(&normalized) {
            origins.push(normalized);
        }
    }
    if origins.is_empty() {
        return Err(validation(
            "Invite must contain at least one https:// origin.",
        ));
    }
    Ok(EnvironmentInvite {
        v: INVITE_VERSION,
        environment_id,
        display_name,
        cert_sha256,
        code,
        origins,
    })
}

/// Validates and encodes an invite into the opaque copyable
/// `spark-invite-v1:<base64url_no_pad(json)>` string format.
pub fn encode_invite(invite: &EnvironmentInvite) -> WorkspaceResult<String> {
    let normalized = validate_and_normalize_invite(invite)?;
    let json = serde_json::to_vec(&normalized)
        .map_err(|_| WorkspaceError::Internal("Failed to serialize invite.".to_string()))?;
    let encoded = format!("{INVITE_PREFIX}{}", crate::live::base64url_encode(&json));
    if encoded.len() > MAX_INVITE_BYTES {
        return Err(validation(format!(
            "Invite exceeds maximum size of {MAX_INVITE_BYTES} bytes."
        )));
    }
    Ok(encoded)
}

/// Parses and validates an opaque `spark-invite-v1:<base64url_no_pad(json)>`
/// string. Error messages never echo the invite string or pairing code.
pub fn parse_invite(raw: &str) -> WorkspaceResult<EnvironmentInvite> {
    let trimmed = raw.trim();
    if trimmed.len() > MAX_INVITE_BYTES {
        return Err(validation(format!(
            "Invalid invite: exceeds maximum size of {MAX_INVITE_BYTES} bytes."
        )));
    }
    let Some(encoded) = trimmed.strip_prefix(INVITE_PREFIX) else {
        return Err(validation(
            "Invalid invite format; expected a spark-invite-v1 invite string.",
        ));
    };
    if encoded.is_empty() {
        return Err(validation("Invalid invite: payload is empty."));
    }
    let bytes = crate::live::base64url_decode(encoded)
        .ok_or_else(|| validation("Invalid invite: payload is not valid base64url."))?;
    let parsed: EnvironmentInvite = serde_json::from_slice(&bytes)
        .map_err(|_| validation("Invalid invite: payload is malformed."))?;
    validate_and_normalize_invite(&parsed)
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkAddRequest {
    #[serde(default)]
    pub origin: String,
    #[serde(default)]
    pub expected_id: String,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub cert_sha256: Option<String>,
    #[serde(default)]
    pub invite: Option<String>,
}

impl std::fmt::Debug for LinkAddRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkAddRequest")
            .field("origin", &self.origin)
            .field("expected_id", &self.expected_id)
            .field("code", &"<redacted>")
            .field("label", &self.label)
            .field("cert_sha256", &self.cert_sha256)
            .field("invite", &self.invite.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// An origin A may call: `https://host[:port]`, or `http://` to a literal
/// loopback address (an SSH forward), with nothing after the authority.
pub fn normalize_origin(origin: &str) -> WorkspaceResult<String> {
    let url = reqwest::Url::parse(origin.trim())
        .map_err(|error| validation(format!("Invalid origin {origin:?}: {error}.")))?;
    let loopback = url
        .host_str()
        .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
        .and_then(|host| host.parse::<IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback());
    match url.scheme() {
        "https" => {}
        "http" if loopback => {}
        "http" => {
            return Err(validation(
                "An http origin must be a literal loopback address, such as an SSH forward; use https otherwise.",
            ))
        }
        scheme => return Err(validation(format!("Unsupported origin scheme {scheme:?}."))),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(validation("An origin carries no user name or password."));
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(validation(
            "An origin is a scheme, host and port only, with no path, query or fragment.",
        ));
    }
    Ok(url.origin().ascii_serialization())
}

/// Checks `origin` is the expected environment (or redeems a single-string
/// `invite` across its candidate origins), exchanges the pairing code for a
/// token, and saves the link.
pub fn add_link(
    settings: &SparkSettings,
    store: &ConversationStore,
    request: LinkAddRequest,
) -> WorkspaceResult<EnvironmentLink> {
    if let Some(raw_invite) = request.invite.as_deref() {
        if !request.origin.trim().is_empty()
            || !request.expected_id.trim().is_empty()
            || !request.code.trim().is_empty()
            || request.cert_sha256.is_some()
        {
            return Err(validation(
                "Provide either an invite or manual origin, expected_id, and code fields, not both.",
            ));
        }
        return add_link_from_invite(settings, store, raw_invite, &request.label);
    }
    let origin = normalize_origin(&request.origin)?;
    let cert_sha256 = request
        .cert_sha256
        .as_deref()
        .map(normalize_cert_sha256)
        .transpose()
        .map_err(validation)?;
    if cert_sha256.is_some() && !origin.starts_with("https://") {
        return Err(validation(
            "A link with cert_sha256 must use an https:// origin.",
        ));
    }
    let expected = request.expected_id.trim();
    let code = request.code.trim();
    if expected.is_empty() || code.is_empty() {
        return Err(validation(
            "A link needs the expected environment ID and a pairing code.",
        ));
    }
    if expected == store.environment_id() {
        return Err(validation(
            "That is this environment's own ID; an environment cannot link to itself.",
        ));
    }
    let unreachable = |error: PeerError| match error {
        PeerError::Status(403, detail) => WorkspaceError::Forbidden(detail),
        error => WorkspaceError::ServiceUnavailable(format!("{origin}: {error}")),
    };
    let descriptor = call(
        Method::GET,
        &origin,
        "/environment",
        None,
        None,
        cert_sha256.as_deref(),
    )
    .map_err(unreachable)?;
    let found = descriptor["environment_id"].as_str().unwrap_or_default();
    if found != expected {
        return Err(validation(format!(
            "{origin} is environment {found:?}, not {expected:?}."
        )));
    }
    if descriptor["protocol_version"] != json!(PROTOCOL_VERSION) {
        return Err(validation(format!(
            "{origin} speaks protocol {}, this environment {PROTOCOL_VERSION}; upgrade both together.",
            descriptor["protocol_version"]
        )));
    }
    let pair = json!({"environment_id":store.environment_id(),"code": code, "label": spark_common::machine_display_name()});
    let paired = call(
        Method::POST,
        &origin,
        "/environment/pair",
        None,
        Some(&pair),
        cert_sha256.as_deref(),
    )
    .map_err(unreachable)?;
    let token = paired["token"].as_str().unwrap_or_default();
    if paired["environment_id"].as_str() != Some(expected) || token.is_empty() {
        return Err(internal(format!(
            "{origin} answered pairing without its token."
        )));
    }
    let link = EnvironmentLink {
        environment_id: expected.to_string(),
        origin,
        label: non_empty(Some(&request.label))
            .or_else(|| non_empty(descriptor["display_name"].as_str()))
            .unwrap_or_else(|| expected.to_string()),
        cert_sha256,
        created_at: now(),
    };
    environments(settings).save_link(&link, token)?;
    Ok(link)
}

enum ProbeOutcome {
    Matched(String, Value),
    IdentityMismatch(String),
    ProtocolMismatch(String),
    Unreachable,
}

fn probe_origins(
    origins: &[String],
    environment_id: &str,
    pin: &str,
    display_name: &str,
    timeout: Duration,
) -> WorkspaceResult<(String, Value)> {
    let client = peer_client(Some(pin))
        .map_err(|error| WorkspaceError::ServiceUnavailable(error.to_string()))?;
    let deadline = Instant::now() + timeout;
    let (tx, rx) = std::sync::mpsc::channel::<(usize, ProbeOutcome)>();
    let total = origins.len();
    for (index, origin) in origins.iter().cloned().enumerate() {
        let client = client.clone();
        let expected_id = environment_id.to_owned();
        let tx = tx.clone();
        std::thread::spawn(move || {
            let outcome = match execute_peer_request(
                &client,
                Method::GET,
                &origin,
                "/environment",
                None,
                None,
                timeout,
                deadline,
                None,
            ) {
                Ok(descriptor) => {
                    let found = descriptor["environment_id"].as_str().unwrap_or_default();
                    if found != expected_id {
                        ProbeOutcome::IdentityMismatch(format!(
                            "The machine at {origin} did not match the invite's security identity \
                             (answered as environment {found:?}, expected {expected_id:?}). Verify \
                             you are connecting to the right machine and request a fresh invite."
                        ))
                    } else if descriptor["protocol_version"] != json!(PROTOCOL_VERSION) {
                        ProbeOutcome::ProtocolMismatch(format!(
                            "{origin} speaks protocol {}, this environment {PROTOCOL_VERSION}; upgrade both together.",
                            descriptor["protocol_version"]
                        ))
                    } else {
                        ProbeOutcome::Matched(origin, descriptor)
                    }
                }
                Err(PeerError::TlsPinMismatch(_)) => ProbeOutcome::IdentityMismatch(format!(
                    "The machine at {origin} did not match the invite's security identity \
                     (TLS certificate verification failed). Verify you are connecting to the \
                     right machine and request a fresh invite."
                )),
                Err(
                    PeerError::Network(_) | PeerError::Unreachable(_) | PeerError::Status(_, _),
                ) => ProbeOutcome::Unreachable,
            };
            let _ = tx.send((index, outcome));
        });
    }
    drop(tx);

    let mut remaining = total;
    let mut protocol_mismatch: Option<(usize, String)> = None;
    let mut identity_mismatch: Option<(usize, String)> = None;
    while remaining > 0 {
        let wait = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok((_, ProbeOutcome::Matched(origin, descriptor))) => {
                return Ok((origin, descriptor));
            }
            Ok((index, ProbeOutcome::ProtocolMismatch(message))) => {
                if protocol_mismatch
                    .as_ref()
                    .is_none_or(|(best, _)| index < *best)
                {
                    protocol_mismatch = Some((index, message));
                }
                remaining -= 1;
            }
            Ok((index, ProbeOutcome::IdentityMismatch(message))) => {
                if identity_mismatch
                    .as_ref()
                    .is_none_or(|(best, _)| index < *best)
                {
                    identity_mismatch = Some((index, message));
                }
                remaining -= 1;
            }
            Ok((_, ProbeOutcome::Unreachable)) => {
                remaining -= 1;
            }
            Err(
                std::sync::mpsc::RecvTimeoutError::Timeout
                | std::sync::mpsc::RecvTimeoutError::Disconnected,
            ) => break,
        }
    }

    if let Some((_, message)) = protocol_mismatch {
        return Err(validation(message));
    }
    if let Some((_, message)) = identity_mismatch {
        return Err(validation(message));
    }
    Err(WorkspaceError::ServiceUnavailable(format!(
        "Could not reach {} over the local network (tried {}). Check that both machines are \
         on the same LAN, LAN sharing is enabled on that machine, and no firewall is blocking \
         the port.",
        display_name,
        origins.join(", ")
    )))
}

fn add_link_from_invite(
    settings: &SparkSettings,
    store: &ConversationStore,
    raw_invite: &str,
    label_override: &str,
) -> WorkspaceResult<EnvironmentLink> {
    let invite = parse_invite(raw_invite)?;
    if invite.environment_id == store.environment_id() {
        return Err(validation(
            "That is this environment's own ID; an environment cannot link to itself.",
        ));
    }
    let (origin, descriptor) = probe_origins(
        &invite.origins,
        &invite.environment_id,
        &invite.cert_sha256,
        &invite.display_name,
        INVITE_PROBE_DEADLINE,
    )?;
    let pair = json!({
        "code": invite.code,
        "environment_id":store.environment_id(),
        "label": spark_common::machine_display_name(),
    });
    let paired = call(
        Method::POST,
        &origin,
        "/environment/pair",
        None,
        Some(&pair),
        Some(&invite.cert_sha256),
    )
    .map_err(|error| match error {
        PeerError::Status(403, _) => WorkspaceError::Forbidden(
            "This invite has expired or has already been used. Create a new invite on the other machine and try again."
                .to_string(),
        ),
        PeerError::TlsPinMismatch(_) => validation(format!(
            "The machine at {origin} did not match the invite's security identity \
             (TLS certificate verification failed). Verify you are connecting to the \
             right machine and request a fresh invite."
        )),
        PeerError::Status(429, detail) => WorkspaceError::ServiceUnavailable(detail),
        error => WorkspaceError::ServiceUnavailable(format!("{origin}: {error}")),
    })?;
    let token = paired["token"].as_str().unwrap_or_default();
    if paired["environment_id"].as_str() != Some(invite.environment_id.as_str()) || token.is_empty()
    {
        return Err(internal(format!(
            "{origin} answered pairing without its token."
        )));
    }
    let label = non_empty(Some(label_override))
        .or_else(|| non_empty(Some(&invite.display_name)))
        .or_else(|| non_empty(descriptor["display_name"].as_str()))
        .unwrap_or_else(|| invite.environment_id.clone());
    let link = EnvironmentLink {
        environment_id: invite.environment_id,
        origin,
        label,
        cert_sha256: Some(invite.cert_sha256),
        created_at: now(),
    };
    environments(settings).save_link_with_origins(&link, token, &invite.origins)?;
    Ok(link)
}

pub fn links(settings: &SparkSettings) -> WorkspaceResult<Vec<EnvironmentLink>> {
    Ok(environments(settings).links()?)
}

pub fn remove_link(settings: &SparkSettings, environment_id: &str) -> WorkspaceResult<()> {
    if environments(settings).remove_link(environment_id)? {
        Ok(())
    } else {
        Err(WorkspaceError::NotFound(format!(
            "No link to environment {environment_id}."
        )))
    }
}

pub(crate) fn resolve_environment(
    settings: &SparkSettings,
    store: &ConversationStore,
    selector: &str,
) -> WorkspaceResult<Option<EnvironmentLink>> {
    if selector.trim() == store.environment_id() {
        return Ok(None);
    }
    let links = links(settings)?;
    let id = spark_storage::environment::resolve_link_id(
        selector,
        links
            .iter()
            .map(|link| (link.environment_id.as_str(), link.label.as_str())),
    )
    .map_err(validation)?;
    Ok(links.iter().find(|link| link.environment_id == id).cloned())
}

/// Issues a read-only GET to a linked environment using its stored bearer token.
fn linked_get(
    settings: &SparkSettings,
    environment_id: &str,
    path: &str,
) -> WorkspaceResult<Value> {
    linked_request(settings, environment_id, path, None)
}

pub fn valid_mdns_label(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return None;
    }
    let without_local = trimmed
        .strip_suffix(".local")
        .or_else(|| trimmed.strip_suffix(".LOCAL"))
        .unwrap_or(trimmed);
    let label = without_local
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if label.is_empty()
        || label.len() > 63
        || label == "localhost"
        || label.starts_with('-')
        || label.ends_with('-')
        || !label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return None;
    }
    Some(label)
}

/// A pre-invite-list link may still have the original hostname as its display label.
/// Never look up arbitrary display text or send it to a public DNS domain.
fn legacy_local_name(label: &str) -> Option<String> {
    let label = label.trim().trim_end_matches('.').to_ascii_lowercase();
    let host = label.strip_suffix(".local").unwrap_or(&label);
    if host.contains('.') {
        return None;
    }
    valid_mdns_label(host).map(|name| format!("{name}.local"))
}

/// Called only after connect/TLS failure. Read-only probes can race, but never
/// forward a token or the caller's request until the pinned peer identifies itself.
pub fn repair_link(
    repo: &EnvironmentRepository,
    link: &EnvironmentLink,
    token: &str,
) -> WorkspaceResult<Option<String>> {
    let Some(pin) = link.cert_sha256.as_deref() else {
        return Ok(None);
    };
    let (mut origins, peer_ip) = repo.link_hints(&link.environment_id)?;
    let mut url = reqwest::Url::parse(&link.origin).map_err(internal)?;
    // Without an invite list the configured hostname may be the only durable route.
    let keep_hostname = origins.is_empty() && url.domain().is_some();
    if origins.is_empty() {
        if let Some(name) = legacy_local_name(&link.label) {
            url.set_host(Some(&name)).map_err(internal)?;
            origins.push(url.origin().ascii_serialization());
        }
    }
    if let Some(ip) = peer_ip {
        url.set_ip_host(ip.parse().map_err(internal)?)
            .map_err(|_| internal("Invalid peer address"))?;
        let origin = url.origin().ascii_serialization();
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    origins.retain(|origin| *origin != link.origin && origin.starts_with("https://"));
    if origins.is_empty() {
        return Ok(None);
    }
    let Ok((origin, _)) = probe_origins(
        &origins,
        &link.environment_id,
        pin,
        &link.label,
        Duration::from_secs(4),
    ) else {
        // No verified alternative. Report the transport failure at the saved address.
        return Ok(None);
    };
    if repo.move_link(link, token, &origin, keep_hostname)? {
        return Ok(Some(origin));
    }
    // A concurrent repair may have won. Never revive a removed or replaced link.
    Ok(repo
        .link(&link.environment_id)?
        .and_then(|(current, secret)| {
            (secret == token && current.cert_sha256 == link.cert_sha256).then_some(current.origin)
        }))
}

pub fn linked_request(
    settings: &SparkSettings,
    environment_id: &str,
    path: &str,
    body: Option<&Value>,
) -> WorkspaceResult<Value> {
    let repo = environments(settings);
    let (mut link, token) = repo.link(environment_id)?.ok_or_else(|| {
        WorkspaceError::NotFound(format!(
            "No link to environment {environment_id:?}; add one with spark environment link add."
        ))
    })?;
    check_route(&link.origin, path)?;
    let deadline = Instant::now() + PEER_TIMEOUT;
    let send = |origin: &str, timeout| {
        call_with_timeout(
            if body.is_some() {
                Method::POST
            } else {
                Method::GET
            },
            origin,
            path,
            Some(&token),
            body,
            link.cert_sha256.as_deref(),
            timeout,
            Some(environment_id),
        )
    };
    let mut result = send(&link.origin, PEER_TIMEOUT);
    if matches!(
        result,
        Err(PeerError::Unreachable(_) | PeerError::TlsPinMismatch(_))
    ) {
        if let Some(origin) = repair_link(&repo, &link, &token)? {
            check_route(&origin, path)?;
            link.origin = origin;
            if let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
                result = send(&link.origin, remaining);
            }
        }
    }
    result.map_err(|error| match error {
        PeerError::Status(404, detail) => WorkspaceError::NotFound(detail),
        PeerError::Status(409, detail) => WorkspaceError::Conflict(detail),
        PeerError::Status(400 | 422, detail) => WorkspaceError::Validation(detail),
        PeerError::Status(401 | 403, detail) => WorkspaceError::Forbidden(format!(
            "The environment refused this link's token ({detail}); link it again to refresh it."
        )),
        PeerError::Network(error) if body.is_some() => WorkspaceError::ServiceUnavailable(format!(
            "Could not confirm acceptance on {environment_id}: {error}. Check the remote before resubmitting. Nothing was queued."
        )),
        error => WorkspaceError::ServiceUnavailable(format!("{}: {error}", link.origin)),
    })
}

/// Lists the projects registered on a linked environment.
pub fn link_projects(settings: &SparkSettings, environment_id: &str) -> WorkspaceResult<Value> {
    linked_get(settings, environment_id, "/workspace/api/projects")
}

// ---- Calls to another environment --------------------------------------------

#[derive(Debug)]
struct PinMismatchError {
    expected: String,
    actual: String,
}

impl std::fmt::Display for PinMismatchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "peer TLS certificate SHA-256 {} does not match pinned {}",
            self.actual, self.expected
        )
    }
}

impl std::error::Error for PinMismatchError {}

#[derive(Debug)]
struct PinnedCertVerifier {
    expected_sha256: [u8; 32],
    expected_hex: String,
    supported_schemes: rustls::crypto::WebPkiSupportedAlgorithms,
}

fn decode_sha256_hex(hex: &str) -> Result<[u8; 32], String> {
    let normalized = normalize_cert_sha256(hex)?;
    let bytes = normalized.as_bytes();
    let mut out = [0u8; 32];
    for (index, slot) in out.iter_mut().enumerate() {
        let hi = (bytes[index * 2] as char).to_digit(16).unwrap_or(0) as u8;
        let lo = (bytes[index * 2 + 1] as char).to_digit(16).unwrap_or(0) as u8;
        *slot = (hi << 4) | lo;
    }
    Ok(out)
}

impl rustls::client::danger::ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls_pki_types::CertificateDer<'_>,
        _intermediates: &[rustls_pki_types::CertificateDer<'_>],
        _server_name: &rustls_pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let actual_hex = spark_common::project::sha256_hex(end_entity.as_ref());
        let actual_bytes = decode_sha256_hex(&actual_hex).map_err(|_| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)
        })?;
        let mut diff = 0u8;
        for (a, b) in actual_bytes.iter().zip(self.expected_sha256.iter()) {
            diff |= a ^ b;
        }
        if diff != 0 {
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::Other(rustls::OtherError(Arc::new(PinMismatchError {
                    expected: self.expected_hex.clone(),
                    actual: actual_hex,
                }))),
            ));
        }
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.supported_schemes)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.supported_schemes)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.supported_schemes.supported_schemes()
    }
}

/// Builds a strict per-pin `rustls::ClientConfig` that accepts only the leaf
/// certificate whose DER SHA-256 matches `cert_sha256` and verifies TLS
/// handshake signatures via `rustls`'s `ring` crypto provider.
pub fn pinned_tls_client_config(cert_sha256: &str) -> WorkspaceResult<rustls::ClientConfig> {
    let expected_hex = normalize_cert_sha256(cert_sha256).map_err(validation)?;
    let expected_sha256 = decode_sha256_hex(&expected_hex).map_err(validation)?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = Arc::new(PinnedCertVerifier {
        expected_sha256,
        expected_hex,
        supported_schemes: provider.signature_verification_algorithms,
    });
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(internal)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    config.resumption = rustls::client::Resumption::disabled();
    Ok(config)
}

/// Formats an error with its causal source chain so TLS verification failures
/// remain visible instead of collapsing to a generic transport message.
pub fn format_transport_error(error: &dyn std::error::Error) -> String {
    let mut out = error.to_string();
    let mut current = error.source();
    while let Some(source) = current {
        out.push_str(": ");
        out.push_str(&source.to_string());
        current = source.source();
    }
    out
}

fn peer_client(cert_sha256: Option<&str>) -> Result<reqwest::blocking::Client, PeerError> {
    match cert_sha256 {
        None => {
            static CLIENT: OnceLock<Result<reqwest::blocking::Client, String>> = OnceLock::new();
            CLIENT
                .get_or_init(|| {
                    reqwest::blocking::Client::builder()
                        .no_proxy()
                        .redirect(reqwest::redirect::Policy::none())
                        .connect_timeout(Duration::from_secs(10))
                        .build()
                        .map_err(|error| error.to_string())
                })
                .as_ref()
                .map_err(|error| PeerError::Network(error.clone()))
                .cloned()
        }
        Some(pin) => {
            let pin = normalize_cert_sha256(pin).map_err(PeerError::Network)?;
            static PINNED_CLIENTS: OnceLock<Mutex<HashMap<String, reqwest::blocking::Client>>> =
                OnceLock::new();
            let cache = PINNED_CLIENTS.get_or_init(|| Mutex::new(HashMap::new()));
            if let Some(client) = cache
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .get(&pin)
                .cloned()
            {
                return Ok(client);
            }
            let tls = pinned_tls_client_config(&pin)
                .map_err(|error| PeerError::Network(error.to_string()))?;
            let client = reqwest::blocking::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .pool_max_idle_per_host(0)
                .use_preconfigured_tls(tls)
                .build()
                .map_err(|error| PeerError::Network(error.to_string()))?;
            let mut guard = cache.lock().unwrap_or_else(|poison| poison.into_inner());
            // ponytail: small bounded cache keyed strictly by normalized pin;
            // evict all entries if a long-lived process ever cycles many pins.
            if guard.len() >= 64 {
                guard.clear();
            }
            Ok(guard.entry(pin).or_insert(client).clone())
        }
    }
}

#[derive(Debug)]
enum PeerError {
    /// No usable answer: the request may or may not have taken effect.
    Unreachable(String),
    Network(String),
    /// Peer TLS certificate verification failed (pin mismatch or invalid cert).
    TlsPinMismatch(String),
    Status(u16, String),
}

impl std::fmt::Display for PeerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(error) | Self::Network(error) | Self::TlsPinMismatch(error) => {
                write!(f, "{error}")
            }
            Self::Status(status, detail) => write!(f, "answered {status}: {detail}"),
        }
    }
}

fn is_tls_pin_mismatch(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = current {
        if err.downcast_ref::<PinMismatchError>().is_some() {
            return true;
        }
        if let Some(rustls::Error::InvalidCertificate(rustls::CertificateError::Other(other))) =
            err.downcast_ref::<rustls::Error>()
        {
            if other.0.downcast_ref::<PinMismatchError>().is_some() {
                return true;
            }
        }
        if let Some(io_err) = err.downcast_ref::<std::io::Error>() {
            if let Some(inner) = io_err.get_ref() {
                if is_tls_pin_mismatch(inner) {
                    return true;
                }
            }
        }
        current = err.source();
    }
    false
}

/// One JSON request to another environment. Redirects are not followed, ambient
/// proxies are bypassed, and the entire round-trip (headers plus body) shares
/// one wall-clock deadline.
fn call(
    method: Method,
    origin: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
    cert_sha256: Option<&str>,
) -> Result<Value, PeerError> {
    call_with_timeout(
        method,
        origin,
        path,
        token,
        body,
        cert_sha256,
        PEER_TIMEOUT,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_peer_request(
    client: &reqwest::blocking::Client,
    method: Method,
    origin: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
    timeout: Duration,
    deadline: Instant,
    expected: Option<&str>,
) -> Result<Value, PeerError> {
    let url = format!("{origin}{path}");
    let mut request = client.request(method, url).timeout(timeout);
    if let Some(token) = token {
        request = request
            .bearer_auth(token)
            // Marks the call as relayed so a loopback peer always checks the token.
            .header(
                reqwest::header::FORWARDED,
                if expected.is_some() {
                    "by=spark-proxy"
                } else {
                    "by=spark-peer"
                },
            );
    }
    if let Some(body) = body {
        request = request.json(body);
    }
    let mut response = request.send().map_err(|error| {
        if is_tls_pin_mismatch(&error) {
            PeerError::TlsPinMismatch(format_transport_error(&error))
        } else if error.is_connect() {
            PeerError::Unreachable(format!(
                "Cannot connect to {origin}: {}",
                format_transport_error(&error)
            ))
        } else if error.is_timeout() {
            PeerError::Network(format!("{path} did not answer within {timeout:?}."))
        } else {
            PeerError::Network(format_transport_error(&error))
        }
    })?;
    if let Some(id) = expected {
        let mut ids = response.headers().get_all("x-spark-environment-id").iter();
        if ids.next().and_then(|v| v.to_str().ok()) != Some(id) || ids.next().is_some() {
            return Err(PeerError::Network(format!(
                "Response environment identity did not match {id}."
            )));
        }
    }
    let status = response.status().as_u16();
    let too_large = || {
        PeerError::Network(format!(
            "{origin}{path} answered with more than {MAX_RESPONSE_BYTES} bytes; the answer was refused."
        ))
    };
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES)
    {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        if Instant::now() >= deadline {
            return Err(PeerError::Network(format!(
                "{path} did not answer within {timeout:?}."
            )));
        }
        let read = response.read(&mut chunk).map_err(|error| {
            if error.kind() == std::io::ErrorKind::TimedOut || Instant::now() >= deadline {
                PeerError::Network(format!("{path} did not answer within {timeout:?}."))
            } else {
                PeerError::Network(error.to_string())
            }
        })?;
        if read == 0 {
            break;
        }
        if (bytes.len() as u64).saturating_add(read as u64) > MAX_RESPONSE_BYTES {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    let text = String::from_utf8_lossy(&bytes);
    let value = serde_json::from_str::<Value>(&text);
    if (200..300).contains(&status) {
        // Every Spark route answers JSON: any other success is no answer.
        return value.map_err(|_| {
            PeerError::Network(format!(
                "{path} answered {status} with a body that is not JSON: {:?}",
                text.chars().take(200).collect::<String>()
            ))
        });
    }
    let detail = value
        .ok()
        .and_then(|value| value["detail"].as_str().map(str::to_string))
        .unwrap_or_else(|| text.chars().take(500).collect());
    Err(PeerError::Status(status, detail))
}

#[allow(clippy::too_many_arguments)]
fn call_with_timeout(
    method: Method,
    origin: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&Value>,
    cert_sha256: Option<&str>,
    timeout: Duration,
    expected: Option<&str>,
) -> Result<Value, PeerError> {
    let expected = expected.map(str::to_owned);
    if cert_sha256.is_some() && !origin.starts_with("https://") {
        return Err(PeerError::Network(
            "A link with cert_sha256 must use an https:// origin.".to_string(),
        ));
    }
    let client = peer_client(cert_sha256)?;
    let deadline = Instant::now() + timeout;
    let origin_owned = origin.to_string();
    let path_owned = path.to_string();
    let token_owned = token.map(str::to_string);
    let body_owned = body.cloned();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let outcome = execute_peer_request(
            &client,
            method,
            &origin_owned,
            &path_owned,
            token_owned.as_deref(),
            body_owned.as_ref(),
            timeout,
            deadline,
            expected.as_deref(),
        );
        let _ = tx.send(outcome);
    });
    let remaining = deadline.saturating_duration_since(Instant::now());
    match rx.recv_timeout(remaining) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(PeerError::Network(format!(
            "{path} did not answer within {timeout:?}."
        ))),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(PeerError::Network(format!(
            "{path} request worker stopped unexpectedly."
        ))),
    }
}

/// An identifier for one segment of a peer's route, percent-encoded. Refused
/// when a `/`-separated part of it is empty, `.` or `..`, or it holds a
/// backslash or control character, so it never names another route.
pub fn route_id(name: &str, id: &str) -> WorkspaceResult<String> {
    if id.split('/').any(|part| matches!(part, "" | "." | ".."))
        || id.chars().any(|c| c == '\\' || c.is_control())
    {
        return Err(validation(format!(
            "{name} {id:?} is not a valid identifier."
        )));
    }
    Ok(encode(id))
}

/// Refuses, before anything is sent, a route that does not parse back to
/// exactly `origin` and `path`: one that normalizing would move to another
/// route or origin.
fn check_route(origin: &str, path: &str) -> WorkspaceResult<()> {
    let url = format!("{origin}{path}");
    match reqwest::Url::parse(&url) {
        Ok(parsed) if parsed.as_str() == url => Ok(()),
        _ => Err(validation(format!(
            "{path:?} does not stay on its route at {origin}."
        ))),
    }
}

/// Percent-encodes one path segment.
pub(crate) fn encode(segment: &str) -> String {
    segment
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            byte => format!("%{byte:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    #[test]
    fn call_with_timeout_enforces_one_deadline_across_a_slow_streaming_body_and_marks_relay() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_forwarded = Arc::new(Mutex::new(String::new()));
        let seen_clone = seen_forwarded.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = [0u8; 2048];
            let n = stream.read(&mut req).unwrap_or(0);
            *seen_clone.lock().unwrap() = String::from_utf8_lossy(&req[..n]).to_lowercase();
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n",
            );
            let _ = stream.flush();
            for _ in 0..40 {
                if stream.write_all(b"1\r\n \r\n").is_err() || stream.flush().is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });

        let started = Instant::now();
        let result = call_with_timeout(
            Method::GET,
            &format!("http://{addr}"),
            "/slow",
            Some("test-token"),
            None,
            None,
            Duration::from_millis(200),
            None,
        );
        let elapsed = started.elapsed();

        assert!(
            matches!(&result, Err(PeerError::Network(msg)) if msg.contains("did not answer within")),
            "expected deadline timeout, got {result:?}"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "slow streaming body outlasted deadline: {elapsed:?}"
        );
        let headers = seen_forwarded.lock().unwrap().clone();
        assert!(
            headers.contains("forwarded: by=spark-peer"),
            "expected relay marker in headers: {headers}"
        );
        let _ = server.join();
    }

    #[test]
    fn is_tls_pin_mismatch_matches_only_typed_pin_mismatch_error() {
        let pin_err = rustls::Error::InvalidCertificate(rustls::CertificateError::Other(
            rustls::OtherError(Arc::new(PinMismatchError {
                expected: "aa".into(),
                actual: "bb".into(),
            })),
        ));
        assert!(is_tls_pin_mismatch(&pin_err));

        let wrapped = std::io::Error::new(std::io::ErrorKind::InvalidData, pin_err);
        assert!(is_tls_pin_mismatch(&wrapped));

        let unpinned_cert_err =
            rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer);
        assert!(!is_tls_pin_mismatch(&unpinned_cert_err));

        let fake_string_err = std::io::Error::other(
            "PinMismatchError: peer TLS certificate SHA-256 invalid peer certificate",
        );
        assert!(!is_tls_pin_mismatch(&fake_string_err));
    }
}
