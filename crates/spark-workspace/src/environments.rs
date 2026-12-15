//! Linked environments. Submit once in the foreground, then follow only
//! the native run or mission ID returned by the destination.
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Read;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::conversations::WorkspaceConversationService;
use crate::inbox::{self, TERMINAL_RUN_STATUSES};
use crate::missions::WorkspaceMissionService;
use crate::{WorkspaceError, WorkspaceResult};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use spark_storage::conversation::NewInboxEvent;
use spark_storage::environment::{
    normalize_cert_sha256, now, EnvironmentLink, EnvironmentRepository, RemoteOwner,
    PROTOCOL_VERSION,
};
use spark_storage::{ConversationRepository, ConversationStore};

pub const FOLLOW_INTERVAL: Duration = Duration::from_secs(5);
/// The longest a failing record waits between attempts.
const MAX_BACKOFF: Duration = Duration::from_secs(60);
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
/// Maximum outstanding question notifications per remote target.
pub const MAX_OUTSTANDING_QUESTIONS: usize = 20;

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

fn probe_invite_origins(
    invite: &EnvironmentInvite,
    timeout: Duration,
) -> WorkspaceResult<(String, Value)> {
    let client = peer_client(Some(&invite.cert_sha256))
        .map_err(|error| WorkspaceError::ServiceUnavailable(error.to_string()))?;
    let deadline = Instant::now() + timeout;
    let (tx, rx) = std::sync::mpsc::channel::<(usize, ProbeOutcome)>();
    let total = invite.origins.len();
    for (index, origin) in invite.origins.iter().cloned().enumerate() {
        let client = client.clone();
        let expected_id = invite.environment_id.clone();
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
        invite.display_name,
        invite.origins.join(", ")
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
    let (origin, descriptor) = probe_invite_origins(&invite, INVITE_PROBE_DEADLINE)?;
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
    environments(settings).save_link(&link, token)?;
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

pub fn linked_request(
    settings: &SparkSettings,
    environment_id: &str,
    path: &str,
    body: Option<&Value>,
) -> WorkspaceResult<Value> {
    let (link, token) = environments(settings)
        .link(environment_id)?
        .ok_or_else(|| {
            WorkspaceError::NotFound(format!(
                "No link to environment {environment_id:?}; add one with spark environment link add."
            ))
        })?;
    check_route(&link.origin, path)?;
    call_with_timeout(
        if body.is_some() {
            Method::POST
        } else {
            Method::GET
        },
        &link.origin,
        path,
        Some(&token),
        body,
        link.cert_sha256.as_deref(),
        PEER_TIMEOUT,
        Some(environment_id),
    )
    .map_err(|error| match error {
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

pub fn project_query(project_path: Option<&str>) -> String {
    match non_empty(project_path) {
        Some(path) => format!("?project_path={}", encode(&path)),
        None => String::new(),
    }
}

/// Lists the projects registered on a linked environment.
pub fn link_projects(settings: &SparkSettings, environment_id: &str) -> WorkspaceResult<Value> {
    linked_get(settings, environment_id, "/workspace/api/projects")
}

/// Lists the flows available on a linked environment, optionally resolved for
/// one of its registered projects.
pub fn link_flows(
    settings: &SparkSettings,
    environment_id: &str,
    project_path: Option<&str>,
) -> WorkspaceResult<Value> {
    let path = format!("/workspace/api/flows{}", project_query(project_path));
    linked_get(settings, environment_id, &path)
}

/// Reads a flow's files (including `flow.md` and declared inputs) from a
/// linked environment.
pub fn link_flow_files(
    settings: &SparkSettings,
    environment_id: &str,
    flow_name: &str,
    project_path: Option<&str>,
) -> WorkspaceResult<Value> {
    let flow_name = flow_name.trim().trim_matches('/');
    if flow_name.is_empty() {
        return Err(validation("flow_name is required."));
    }
    let path = format!(
        "/workspace/api/flows/{}/files{}",
        route_id("flow_name", flow_name)?,
        project_query(project_path)
    );
    linked_get(settings, environment_id, &path)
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
fn run_record(
    settings: &SparkSettings,
    run_id: &str,
) -> WorkspaceResult<Option<attractor_core::RunRecord>> {
    let runs = attractor_runtime::RunStore::for_settings(settings);
    let Some(paths) = runs.find_run_root(run_id).map_err(internal)? else {
        return Ok(None);
    };
    runs.read_run_record(&paths).map_err(internal)
}

fn caller(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    run_id: Option<&str>,
    handle: Option<&str>,
) -> WorkspaceResult<(String, Option<String>)> {
    match (non_empty(run_id), non_empty(handle)) {
        (Some(_), Some(_)) => Err(validation("Name one caller: a run or a conversation.")),
        (Some(run_id), None) => {
            let record = run_record(settings, &run_id)?
                .ok_or_else(|| WorkspaceError::NotFound(format!("Unknown run: {run_id}")))?;
            let status = attractor_runtime::normalize_run_status(record.status.trim());
            if TERMINAL_RUN_STATUSES.contains(&status.as_str()) {
                return Err(WorkspaceError::Conflict(format!(
                    "Run {run_id} has ended ({status}); it cannot start remote work."
                )));
            }
            let owner = inbox::run_owner_conversation_id(settings, &run_id)?;
            Ok((format!("run:{run_id}"), owner))
        }
        (None, Some(handle)) => {
            let repository = ConversationRepository::new(store.clone());
            let unknown =
                || WorkspaceError::NotFound(format!("Unknown conversation handle: {handle}"));
            let found = repository
                .find_conversation_by_handle(&handle)?
                .ok_or_else(unknown)?;
            let head = repository
                .read_head(&found.conversation_id, None)?
                .ok_or_else(unknown)?;
            if head["chat_mode"] == "plan" {
                return Err(WorkspaceError::Forbidden(
                    "A conversation in plan mode cannot start remote work.".to_string(),
                ));
            }
            Ok((
                format!("conversation:{}", found.conversation_id),
                Some(found.conversation_id),
            ))
        }
        (None, None) => Ok(("owner".to_string(), None)),
    }
}

/// The origin supplies identity and enforces its own budgets. Only the destination
/// assigns the run or mission ID. The remote never sees a local conversation ID.
pub fn launch(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    environment_id: &str,
    project: &str,
    conversation: Option<&str>,
    run_id: Option<&str>,
    mut body: Value,
    kind: &str,
) -> WorkspaceResult<Value> {
    if project.trim().is_empty()
        || !body.is_object()
        || ["conversation_handle", "environment", "run_id", "detached"]
            .iter()
            .any(|key| body.get(*key).is_some())
    {
        return Err(validation(
            "Expected a remote project and a launch without embedded caller or target IDs.",
        ));
    }
    let (caller, owner) = caller(settings, store, run_id, conversation)?;
    let (path, id_field) = match kind {
        "run" => {
            body["project_path"] = json!(project);
            ("/workspace/api/runs/launch".to_owned(), "run_id")
        }
        "mission" => (
            format!("/workspace/api/missions{}", project_query(Some(project))),
            "id",
        ),
        _ => return Err(validation("Expected run or mission.")),
    };
    let accepted = inbox::admit_launch(settings, store, owner.as_deref(), None, || {
        let mut accepted = linked_request(settings, environment_id, &path, Some(&body))?;
        let id = non_empty(accepted[id_field].as_str())
            .filter(|id| route_id("target", id).is_ok() && !id.contains('/'))
            .ok_or_else(|| WorkspaceError::ServiceUnavailable(format!(
                "Could not confirm {kind} acceptance. Check spark {kind} list --environment {environment_id} before retrying."
            )))?;
        if owner.is_some() || run_id.is_some() {
            let work = RemoteOwner {
                environment_id: environment_id.into(),
                kind: kind.into(),
                target_id: id.clone(),
                project_path: non_empty(accepted["project_path"].as_str())
                    .unwrap_or_else(|| project.into()),
                caller,
                owner_conversation_id: owner.clone(),
            };
            let summary = if kind == "mission" {
                accepted["fields"]["title"]
                    .as_str()
                    .or_else(|| body["fields"]["title"].as_str())
            } else {
                body["summary"].as_str()
            };
            ConversationRepository::new(store.clone()).record_remote_launch(
                &work, body["flow_name"].as_str().unwrap_or_default(), summary.unwrap_or_default(),
            ).map_err(|error| internal(format!(
                "Remote {kind} {id} was accepted on {environment_id} but recording its owner failed: {error}. Do not submit it again."
            )))?;
        }
        accepted["environment_id"] = json!(environment_id);
        Ok(accepted)
    })?;
    if let Some(owner) = owner {
        if let Err(error) = inbox::process_conversation(settings, store, &owner) {
            eprintln!("Could not publish remote launch to {owner}: {error}");
        }
    }
    Ok(accepted)
}

#[derive(Serialize, Deserialize)]
pub struct Report {
    target_id: String,
    status: String,
    questions: Vec<Value>,
    result: Option<Value>,
}

pub fn run_report(service: &WorkspaceConversationService, id: &str) -> WorkspaceResult<Report> {
    let (status, questions, result) = run_view(service, id)?;
    Ok(Report {
        target_id: id.into(),
        status,
        questions,
        result,
    })
}

pub fn mission_report(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    project: &str,
    id: &str,
) -> WorkspaceResult<Report> {
    let mission = WorkspaceMissionService::new(settings.clone(), store.clone()).get(project, id)?;
    if let Some(closed) = mission.closed {
        return Ok(Report {
            target_id: id.into(),
            status: "closed".into(),
            questions: vec![],
            result: Some(
                json!({"mission_id": id, "title": mission.fields.title, "status":closed.status, "reason":closed.reason}),
            ),
        });
    }
    let mut questions = vec![];
    for segment in ConversationRepository::new(store.clone()).pending_questions(id)? {
        let mut question = segment["request_user_input"].clone();
        question["question_id"] = json!(conversation_question_id(&segment));
        question["conversation_handle"] = json!(mission.conversation_handle);
        questions.push(question);
    }
    Ok(Report {
        target_id: id.into(),
        status: json!(mission.status).as_str().unwrap().into(),
        questions,
        result: None,
    })
}

fn run_view(
    conversations: &WorkspaceConversationService,
    run_id: &str,
) -> WorkspaceResult<(String, Vec<Value>, Option<Value>)> {
    let settings = conversations.settings();
    let runs = attractor_runtime::RunStore::for_settings(settings);
    let record = match runs.find_run_root(run_id).map_err(internal)? {
        Some(paths) => runs
            .read_run_record(&paths)
            .map_err(internal)?
            .map(|r| (paths, r)),
        None => None,
    };
    let Some((paths, record)) = record else {
        return Ok((
            "failed".to_string(),
            vec![],
            Some(json!({"status": "failed", "error": "The remote run no longer exists."})),
        ));
    };
    let status = attractor_runtime::normalize_run_status(record.status.trim());
    let api = conversations.runtime_api_service();
    if TERMINAL_RUN_STATUSES.contains(&status.as_str()) {
        let settled = !attractor_api::run_has_live_executor(run_id)
            || runs
                .read_result(&paths)
                .map_err(internal)?
                .is_some_and(|result| result.state != "pending");
        if !settled {
            return Ok((status, vec![], None));
        }
        let response = api.get_pipeline_result(run_id);
        if response.status_code != 200 {
            return Err(internal(response.body));
        }
        return Ok((status, vec![], Some(response.body)));
    }
    let response = api.list_pipeline_questions(run_id);
    if response.status_code != 200 {
        return Err(internal(response.body));
    }
    let questions = response.body["questions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    // An answered gate can still say waiting while its answer is consumed.
    let status = if status == "waiting"
        && questions.is_empty()
        && record.outcome_reason_code.as_deref() != Some("recovery_decision_required")
    {
        "running".to_string()
    } else {
        status
    };
    Ok((status, questions, None))
}
fn conversation_question_id(segment: &Value) -> Option<&str> {
    [&segment["request_user_input"]["request_id"], &segment["id"]]
        .into_iter()
        .find_map(|id| id.as_str().filter(|id| !id.is_empty()))
}

/// The follower is read-only on the remote, including after restart.
fn follow(
    settings: &SparkSettings,
    store: &Arc<ConversationStore>,
    work: &RemoteOwner,
) -> WorkspaceResult<()> {
    let Some(owner) = work.owner_conversation_id.as_deref() else {
        return Ok(());
    };
    let repository = ConversationRepository::new(store.clone());
    let id = &work.target_id;
    let env = &work.environment_id;
    let kind = &work.kind;
    let path = format!(
        "/workspace/api/{kind}s/{}/report{}",
        route_id(kind, id)?,
        project_query(Some(&work.project_path))
    );
    let report: Report =
        serde_json::from_value(linked_request(settings, env, &path, None)?).map_err(internal)?;
    if &report.target_id != id {
        return Err(validation("Remote report target mismatch."));
    }
    let status = if kind == "mission" && report.status == "closed" {
        report
            .result
            .as_ref()
            .and_then(|result| result["status"].as_str())
            .unwrap_or("closed")
    } else if !report.questions.is_empty() {
        if kind == "run" {
            "waiting"
        } else {
            "needs_you"
        }
    } else {
        &report.status
    };
    // Deleting the chat leaves its ancestors' budget in force until completion.
    if repository.conversation_project_path(owner)?.is_none() {
        if report.result.is_some() {
            store
                .database()
                .write_connection(|conn| work.update(conn, status, None, true))?;
        }
        return Ok(());
    }
    let prefix = format!("remote:{env}:{kind}:{id}:");
    let event = |suffix: &str, name: &str, value: &Value| NewInboxEvent {
        id: format!("{prefix}{suffix}"),
        source: id.clone(),
        kind: format!("{kind}.{name}"),
        payload: json!({"environment_id":env, "project_path":work.project_path, "status":report.status, "report":value}),
    };
    let mut changed = false;
    if let Some(result) = &report.result {
        let name = match (kind.as_str(), report.status.as_str()) {
            ("mission", "closed") => "closed",
            ("run", "completed") => "completed",
            ("run", "failed" | "validation_error") => "failed",
            ("run", "canceled") => "canceled",
            _ => return Err(validation("Invalid terminal remote report.")),
        };
        changed = repository
            .append_inbox_event_with(owner, event("result", name, result), |conn| {
                work.update(conn, status, None, true)
            })?
            .is_some();
    } else {
        // The executor can still be writing its result after the run ends.
        if kind == "run" && TERMINAL_RUN_STATUSES.contains(&status) {
            return Ok(());
        }
        let mut notifications = BTreeMap::new();
        for question in &report.questions {
            let qid = non_empty(question["question_id"].as_str())
                .ok_or_else(|| validation("Missing remote question ID."))?;
            let suffix = format!("question:{}", json!([question["run_id"], qid]));
            let question = event(&suffix, "question", question);
            notifications.insert(question.id.clone(), question);
        }
        let pending = repository.pending_inbox_events(owner)?;
        let outstanding: BTreeSet<_> = notifications
            .keys()
            .chain(
                pending
                    .iter()
                    .map(|e| &e.id)
                    .filter(|id| id.starts_with(&prefix)),
            )
            .collect();
        if outstanding.len() > MAX_OUTSTANDING_QUESTIONS {
            return Err(validation("Too many outstanding remote questions."));
        }
        changed |= store
            .database()
            .write_connection(|conn| work.update(conn, status, report.questions.first(), false))?;
        for question in notifications.into_values() {
            changed |= repository.append_inbox_event(owner, question)?.is_some();
        }
        if kind == "run" && report.status == "waiting" && report.questions.is_empty() {
            changed |= repository
                .append_inbox_event(
                    owner,
                    event("waiting", "waiting", &json!({"status":"waiting"})),
                )?
                .is_some();
        }
    }
    if changed {
        inbox::process_conversation(settings, store, owner)?;
    }
    Ok(())
}

#[derive(Default)]
pub struct Follower {
    backoff: HashMap<(String, String, String), (Instant, Duration)>,
}

impl Follower {
    pub fn tick(&mut self, settings: &SparkSettings, store: &Arc<ConversationStore>) {
        let records = match environments(settings).pending_reports() {
            Ok(records) => records,
            Err(error) => {
                eprintln!("Cannot read pending remote reports: {error}");
                return;
            }
        };
        let now = Instant::now();
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        let mut previous = std::mem::take(&mut self.backoff);
        for work in records {
            let key = (
                work.environment_id.clone(),
                work.kind.clone(),
                work.target_id.clone(),
            );
            let last = previous.remove(&key);
            if let Some((due, delay)) = last {
                if due > now {
                    self.backoff.insert(key, (due, delay));
                    continue;
                }
            }
            groups
                .entry(work.environment_id.clone())
                .or_default()
                .push((key, work, last));
        }
        // A temporarily unavailable machine must not block reports from others.
        std::thread::scope(|scope| {
            let workers: Vec<_> = groups
                .into_values()
                .map(|group| {
                    scope.spawn(move || {
                        let mut failures = vec![];
                        for (key, work, last) in group {
                            if let Err(error) = follow(settings, store, &work) {
                                eprintln!(
                                    "Cannot collect remote {} {} on {}: {error}",
                                    work.kind, work.target_id, work.environment_id
                                );
                                let delay =
                                    last.map_or(FOLLOW_INTERVAL, |(_, d)| (d * 2).min(MAX_BACKOFF));
                                failures.push((key, (Instant::now() + delay, delay)));
                            }
                        }
                        failures
                    })
                })
                .collect();
            for worker in workers {
                match worker.join() {
                    Ok(failures) => self.backoff.extend(failures),
                    Err(_) => eprintln!("A remote report worker panicked."),
                }
            }
        });
    }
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
