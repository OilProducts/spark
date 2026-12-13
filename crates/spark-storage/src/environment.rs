//! A Spark home among environments: its identity, the peer tokens and
//! pairing codes it issues, its links to other homes, and the delegations it
//! sends (`delegations_out`) and admits (`delegations_in`). Rows live in the
//! shared state database.
use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};
use rustls_pki_types::pem::PemObject as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use subtle::ConstantTimeEq;

use crate::conversation::{StateDatabase, STATE_DATABASE_FILE_NAME};
use crate::error::{Result, StorageError};

/// The home's environment ID, written once.
pub const ENVIRONMENT_ID_FILE_NAME: &str = "environment_id";
/// The home's persistent self-signed TLS certificate (PEM).
pub const ENVIRONMENT_TLS_CERT_FILE_NAME: &str = "environment_tls_cert.pem";
/// The home's persistent self-signed TLS private key (PEM).
pub const ENVIRONMENT_TLS_KEY_FILE_NAME: &str = "environment_tls_key.pem";
/// Peers require an exact match.
pub const PROTOCOL_VERSION: u32 = 1;
/// Frontend↔backend HTTP/SSE contract version for remote UI views; bump on
/// breaking workspace/attractor API or SSE envelope changes. v3 retired the
/// `proposed_plans` artifact collection and its review route.
pub const UI_API_VERSION: u32 = 3;
/// How long a pairing code stays valid.
pub const PAIRING_CODE_TTL: time::Duration = time::Duration::minutes(10);
/// Reserved outside the UUIDs pairing issues. Never accept a former shared bearer.
const AGENT_TOKEN_ID: &str = "spark-agent";

/// The home's environment ID, created on first use by exclusive creation of a
/// complete file. The caller holds the home lock. A file that is not a UUID
/// fails rather than being replaced.
pub fn ensure_environment_id(home: &Path) -> Result<String> {
    let path = home.join(ENVIRONMENT_ID_FILE_NAME);
    if !path.exists() {
        let mut temp = tempfile::NamedTempFile::new_in(home)
            .map_err(|source| StorageError::io("create", home, source))?;
        temp.write_all(uuid::Uuid::new_v4().to_string().as_bytes())
            .and_then(|()| temp.as_file().sync_all())
            .map_err(|source| StorageError::io("write", temp.path().to_path_buf(), source))?;
        // An existing file wins: it is read and checked below.
        if let Err(error) = temp.persist_noclobber(&path) {
            if error.error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(StorageError::io("create", &path, error.error));
            }
        }
    }
    let text =
        std::fs::read_to_string(&path).map_err(|source| StorageError::io("read", &path, source))?;
    canonical_environment_id(text.trim()).ok_or_else(|| StorageError::InvalidConversationState {
        path: path.clone(),
        reason: format!(
            "The environment ID file {} is malformed; it must hold one UUID.",
            path.display()
        ),
    })
}

/// Deterministic DNS SAN embedded in a home's self-signed TLS certificate.
pub fn environment_tls_dns_name(environment_id: &str) -> String {
    format!("{environment_id}.spark.internal")
}

/// Validates and normalizes a leaf TLS certificate SHA-256 fingerprint to
/// 64 lowercase ASCII hex characters.
pub fn normalize_cert_sha256(value: &str) -> std::result::Result<String, String> {
    let trimmed = value.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(
            "cert_sha256 must be a 64-character hexadecimal SHA-256 fingerprint.".to_string(),
        );
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// The home's persistent self-signed TLS certificate, private key, and leaf
/// certificate DER SHA-256 fingerprint.
#[derive(Clone, PartialEq, Eq)]
pub struct EnvironmentTlsIdentity {
    pub cert_pem: String,
    pub key_pem: String,
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub cert_sha256: String,
}

impl fmt::Debug for EnvironmentTlsIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EnvironmentTlsIdentity")
            .field("cert_sha256", &self.cert_sha256)
            .field("cert_der_len", &self.cert_der.len())
            .field("key_pem", &"<redacted>")
            .field("key_der", &"<redacted>")
            .finish()
    }
}

fn write_private_temp_file(home: &Path, contents: &[u8]) -> Result<tempfile::TempPath> {
    #[cfg(windows)]
    let temp = tempfile::Builder::new().make_in(home, crate::private::create_new);
    #[cfg(not(windows))]
    let temp = tempfile::NamedTempFile::new_in(home);
    let mut temp = temp.map_err(|source| StorageError::io("create", home, source))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        temp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|source| {
                StorageError::io("set permissions", temp.path().to_path_buf(), source)
            })?;
    }
    #[cfg(windows)]
    crate::private::set_acl(&[temp.path()])?;
    temp.write_all(contents)
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|source| StorageError::io("write", temp.path().to_path_buf(), source))?;
    Ok(temp.into_temp_path())
}

fn generate_self_signed_tls_pem(environment_id: &str) -> Result<(String, String)> {
    let dns_name = environment_tls_dns_name(environment_id);
    let mut params = rcgen::CertificateParams::new(vec![dns_name.clone()]).map_err(|error| {
        StorageError::InvalidConversationState {
            path: PathBuf::from(ENVIRONMENT_TLS_CERT_FILE_NAME),
            reason: format!("Failed to construct TLS certificate parameters: {error}"),
        }
    })?;
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, dns_name);
    params.is_ca = rcgen::IsCa::ExplicitNoCa;
    params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::hours(1);
    params.not_after = now + time::Duration::days(3650);
    let key_pair =
        rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(|error| {
            StorageError::InvalidConversationState {
                path: PathBuf::from(ENVIRONMENT_TLS_KEY_FILE_NAME),
                reason: format!("Failed to generate TLS private key: {error}"),
            }
        })?;
    let cert =
        params
            .self_signed(&key_pair)
            .map_err(|error| StorageError::InvalidConversationState {
                path: PathBuf::from(ENVIRONMENT_TLS_CERT_FILE_NAME),
                reason: format!("Failed to self-sign TLS certificate: {error}"),
            })?;
    Ok((cert.pem(), key_pair.serialize_pem()))
}

fn load_and_validate_tls_identity(
    cert_path: &Path,
    key_path: &Path,
) -> Result<EnvironmentTlsIdentity> {
    let cert_exists = cert_path.exists();
    let key_exists = key_path.exists();
    if !cert_exists || !key_exists {
        let missing = if !cert_exists { cert_path } else { key_path };
        return Err(StorageError::InvalidConversationState {
            path: missing.to_path_buf(),
            reason: format!(
                "Incomplete environment TLS identity: {} is missing while its pair file exists; refusing to regenerate.",
                missing.display()
            ),
        });
    }
    #[cfg(windows)]
    let _private = crate::private::restrict(&[key_path, cert_path])?;
    let cert_pem = std::fs::read_to_string(cert_path)
        .map_err(|source| StorageError::io("read", cert_path, source))?;
    let key_pem = std::fs::read_to_string(key_path)
        .map_err(|source| StorageError::io("read", key_path, source))?;

    let mut certs = rustls_pki_types::CertificateDer::pem_slice_iter(cert_pem.as_bytes());
    let cert = match certs.next() {
        Some(Ok(cert)) => cert,
        Some(Err(error)) => {
            return Err(StorageError::InvalidConversationState {
                path: cert_path.to_path_buf(),
                reason: format!(
                    "The environment TLS certificate {} is malformed: {error}",
                    cert_path.display()
                ),
            });
        }
        None => {
            return Err(StorageError::InvalidConversationState {
                path: cert_path.to_path_buf(),
                reason: format!(
                    "The environment TLS certificate {} contains no PEM certificate.",
                    cert_path.display()
                ),
            });
        }
    };
    if certs.next().is_some() {
        return Err(StorageError::InvalidConversationState {
            path: cert_path.to_path_buf(),
            reason: format!(
                "The environment TLS certificate {} must contain exactly one PEM certificate.",
                cert_path.display()
            ),
        });
    }

    let mut keys = rustls_pki_types::PrivateKeyDer::pem_slice_iter(key_pem.as_bytes());
    let key = match keys.next() {
        Some(Ok(key)) => key,
        Some(Err(error)) => {
            return Err(StorageError::InvalidConversationState {
                path: key_path.to_path_buf(),
                reason: format!(
                    "The environment TLS private key {} is malformed: {error}",
                    key_path.display()
                ),
            });
        }
        None => {
            return Err(StorageError::InvalidConversationState {
                path: key_path.to_path_buf(),
                reason: format!(
                    "The environment TLS private key {} contains no PEM private key.",
                    key_path.display()
                ),
            });
        }
    };
    if keys.next().is_some() {
        return Err(StorageError::InvalidConversationState {
            path: key_path.to_path_buf(),
            reason: format!(
                "The environment TLS private key {} must contain exactly one PEM private key.",
                key_path.display()
            ),
        });
    }

    let cert_der = cert.as_ref().to_vec();
    let key_der = key.secret_der().to_vec();
    let provider = rustls::crypto::ring::default_provider();
    let certified =
        rustls::sign::CertifiedKey::from_der(vec![cert], key, &provider).map_err(|error| {
            StorageError::InvalidConversationState {
                path: cert_path.to_path_buf(),
                reason: format!(
                    "The environment TLS certificate and private key in {} are invalid or do not match: {error}",
                    cert_path.display()
                ),
            }
        })?;
    certified
        .keys_match()
        .map_err(|error| StorageError::InvalidConversationState {
            path: cert_path.to_path_buf(),
            reason: format!(
                "The environment TLS certificate and private key in {} do not match: {error}",
                cert_path.display()
            ),
        })?;
    let cert_sha256 = spark_common::project::sha256_hex(&cert_der);
    Ok(EnvironmentTlsIdentity {
        cert_pem,
        key_pem,
        cert_der,
        key_der,
        cert_sha256,
    })
}

/// The home's persistent self-signed TLS identity, created atomically on first
/// use with owner-only (`0600`) permissions on Unix. Corrupted, incomplete, or
/// mismatched files fail clearly rather than being silently regenerated.
pub fn ensure_environment_tls_identity(home: &Path) -> Result<EnvironmentTlsIdentity> {
    let environment_id = ensure_environment_id(home)?;
    let cert_path = home.join(ENVIRONMENT_TLS_CERT_FILE_NAME);
    let key_path = home.join(ENVIRONMENT_TLS_KEY_FILE_NAME);
    if !cert_path.exists() && !key_path.exists() {
        let _lock = crate::settings::lock_document(&cert_path)?;
        if !cert_path.exists() && !key_path.exists() {
            let (cert_pem, key_pem) = generate_self_signed_tls_pem(&environment_id)?;
            let key_temp = write_private_temp_file(home, key_pem.as_bytes())?;
            let cert_temp = write_private_temp_file(home, cert_pem.as_bytes())?;
            key_temp
                .persist_noclobber(&key_path)
                .map_err(|error| StorageError::io("create", &key_path, error.error))?;
            if let Err(error) = cert_temp.persist_noclobber(&cert_path) {
                let _ = std::fs::remove_file(&key_path);
                return Err(StorageError::io("create", &cert_path, error.error));
            }
        }
    }
    load_and_validate_tls_identity(&cert_path, &key_path)
}

/// A token this home issued. Its secret is never stored or listed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PeerToken {
    pub environment_id: Option<String>,
    pub token_id: String,
    pub label: String,
    pub created_at: String,
    pub revoked_at: Option<String>,
}

/// Persisted LAN sharing state for this Spark home.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanSharingConfig {
    pub lan_sharing_enabled: bool,
    pub lan_sharing_port: Option<u16>,
}

/// A saved link to another environment. Its token is not part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EnvironmentLink {
    pub environment_id: String,
    pub origin: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cert_sha256: Option<String>,
    pub created_at: String,
}

/// Exact ids take precedence. A prefix and a label matching different links are ambiguous.
pub fn resolve_link_id<'a>(
    selector: &str,
    links: impl Iterator<Item = (&'a str, &'a str)>,
) -> std::result::Result<&'a str, String> {
    let selector = selector.trim();
    if selector.is_empty() {
        return Err("Environment is required.".into());
    }
    let mut found = None;
    let mut ambiguous = false;
    for (id, label) in links {
        if id == selector {
            return Ok(id);
        }
        if id.starts_with(selector) || label.to_lowercase() == selector.to_lowercase() {
            ambiguous |= found.is_some();
            found = Some(id);
        }
    }
    if ambiguous {
        return Err(format!("Ambiguous environment {selector:?}."));
    }
    found.ok_or_else(|| format!("No link to environment {selector:?}."))
}

/// A delegation this home sent.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DelegationOut {
    pub delegation_id: String,
    pub environment_id: String,
    pub project_path: String,
    pub kind: String,
    pub request: Value,
    pub request_sha256: String,
    pub caller: String,
    pub request_key: String,
    pub owner_conversation_id: Option<String>,
    pub phase: String,
    pub target_id: Option<String>,
    pub last_state: Option<Value>,
    pub result: Option<Value>,
    pub paused: Option<String>,
    pub cancel_requested_at: Option<String>,
    pub cancel_acknowledged_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    /// When the follower first sent the record; `None` means B never saw it.
    pub submitted_at: Option<String>,
}

/// Which outgoing delegations a list returns; each field set narrows it.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DelegationListFilter {
    #[serde(default)]
    pub environment_id: Option<String>,
    #[serde(default)]
    pub phase: Option<String>,
    /// Only unsealed records.
    #[serde(default)]
    pub open: bool,
    #[serde(default)]
    pub paused: bool,
}

/// A delegation this home admitted, or a cancellation tombstone.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DelegationIn {
    pub delegation_id: String,
    pub origin_environment_id: String,
    pub project_path: String,
    pub kind: String,
    pub request: Value,
    pub request_sha256: String,
    pub target_kind: String,
    pub target_id: String,
    pub phase: String,
    pub result: Option<Value>,
    pub created_at: String,
    pub sealed_at: Option<String>,
    /// When a cancel reached this home.
    pub canceled_at: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentSession {
    Conversation(String),
    Run(String),
}

/// Belongs to one open Spark home. No agent credential reaches SQLite.
#[derive(Default)]
pub struct AgentTokens(Mutex<BTreeMap<AgentSession, Option<String>>>);

impl AgentTokens {
    pub fn token(&self, session: AgentSession) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .entry(session)
            .or_insert_with(|| Some(secret()))
            .clone()
    }

    pub fn resolve(&self, bearer: &str) -> Option<AgentSession> {
        // ponytail: compare every secret in constant time. Index by a public
        // selector if a server accumulates enough sessions for this to matter.
        let mut matched = None;
        for (session, token) in self.0.lock().unwrap().iter() {
            if let Some(token) = token {
                if bool::from(token.as_bytes().ct_eq(bearer.as_bytes())) {
                    matched = Some(session.clone());
                }
            }
        }
        matched
    }

    pub(crate) fn delete_conversation(&self, id: &str) {
        // Fence a turn already preparing to launch when deletion committed.
        self.0
            .lock()
            .unwrap()
            .insert(AgentSession::Conversation(id.into()), None);
    }
}

/// A fresh secret: 32 random bytes, hex encoded.
pub fn secret() -> String {
    let bytes: [u8; 32] = rand::random();
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hash(secret: &str) -> String {
    spark_common::project::sha256_hex(secret.as_bytes())
}

/// A fixed-width UTC time `offset` from now, so times compare as text.
fn utc(offset: time::Duration) -> String {
    let at = time::OffsetDateTime::now_utc() + offset;
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

/// Now, in the fixed-width form these tables store.
pub fn now() -> String {
    utc(time::Duration::ZERO)
}

const OUT_COLUMNS: &str = "delegation_id, environment_id, project_path, kind, request, \
    request_sha256, caller, request_key, owner_conversation_id, phase, target_id, last_state, \
    result, paused, cancel_requested_at, cancel_acknowledged_at, created_at, updated_at, \
    submitted_at";
const IN_COLUMNS: &str = "delegation_id, origin_environment_id, project_path, kind, request, \
    request_sha256, target_kind, target_id, phase, result, created_at, sealed_at, canceled_at";

fn json_column(row: &Row<'_>, index: usize) -> rusqlite::Result<Option<Value>> {
    Ok(row
        .get::<_, Option<String>>(index)?
        .and_then(|text| serde_json::from_str(&text).ok()))
}

fn out_row(row: &Row<'_>) -> rusqlite::Result<DelegationOut> {
    Ok(DelegationOut {
        delegation_id: row.get(0)?,
        environment_id: row.get(1)?,
        project_path: row.get(2)?,
        kind: row.get(3)?,
        request: json_column(row, 4)?.unwrap_or_default(),
        request_sha256: row.get(5)?,
        caller: row.get(6)?,
        request_key: row.get(7)?,
        owner_conversation_id: row.get(8)?,
        phase: row.get(9)?,
        target_id: row.get(10)?,
        last_state: json_column(row, 11)?,
        result: json_column(row, 12)?,
        paused: row.get(13)?,
        cancel_requested_at: row.get(14)?,
        cancel_acknowledged_at: row.get(15)?,
        created_at: row.get(16)?,
        updated_at: row.get(17)?,
        submitted_at: row.get(18)?,
    })
}

fn in_row(row: &Row<'_>) -> rusqlite::Result<DelegationIn> {
    Ok(DelegationIn {
        delegation_id: row.get(0)?,
        origin_environment_id: row.get(1)?,
        project_path: row.get(2)?,
        kind: row.get(3)?,
        request: json_column(row, 4)?.unwrap_or_default(),
        request_sha256: row.get(5)?,
        target_kind: row.get(6)?,
        target_id: row.get(7)?,
        phase: row.get(8)?,
        result: json_column(row, 9)?,
        created_at: row.get(10)?,
        sealed_at: row.get(11)?,
        canceled_at: row.get(12)?,
    })
}

/// Seals an outgoing delegation on `connection`, inside the caller's
/// transaction, so the seal and its inbox event commit together. A sealed
/// record keeps its first result. With `unsubmitted`, it seals only a record
/// paused before it was ever submitted, checked in the same statement, so a
/// relink or submission that commits first leaves it open. Returns whether
/// it sealed.
pub fn seal_out_on(
    connection: &Connection,
    delegation_id: &str,
    result: &Value,
    unsubmitted: bool,
) -> Result<bool> {
    Ok(connection.execute(
        "UPDATE delegations_out SET phase = 'sealed', result = ?2, paused = NULL, \
         updated_at = ?3 WHERE delegation_id = ?1 AND phase != 'sealed' \
         AND (NOT ?4 OR (paused IS NOT NULL AND submitted_at IS NULL))",
        params![delegation_id, result.to_string(), now(), unsubmitted],
    )? > 0)
}

/// The environment tables of one Spark home.
pub struct EnvironmentRepository {
    home: PathBuf,
}

/// Result of looking up a presented bearer secret against `peer_tokens`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerTokenStatus {
    Active(PeerToken),
    Revoked,
    Unknown,
}

fn read_peer_token(row: &rusqlite::Row<'_>) -> rusqlite::Result<PeerToken> {
    Ok(PeerToken {
        token_id: row.get(0)?,
        label: row.get(1)?,
        created_at: row.get(2)?,
        revoked_at: row.get(3)?,
        environment_id: row.get(4)?,
    })
}

pub fn canonical_environment_id(value: &str) -> Option<String> {
    uuid::Uuid::parse_str(value).ok().map(|id| id.to_string())
}

impl EnvironmentRepository {
    pub fn new(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    fn database(&self) -> Result<Arc<StateDatabase>> {
        StateDatabase::open_shared(&self.home)
    }

    fn database_path(&self) -> PathBuf {
        self.home.join(STATE_DATABASE_FILE_NAME)
    }

    // ---- Pairing and tokens ----------------------------------------------

    /// Stores a new single-use pairing code and returns it with its expiry.
    pub fn create_pairing_code(&self, label: &str) -> Result<(String, String)> {
        let code = secret();
        let expires_at = utc(PAIRING_CODE_TTL);
        self.database()?.write_connection(|connection| {
            connection.execute(
                "INSERT INTO pairing_codes (code_sha256, label, expires_at) VALUES (?1, ?2, ?3)",
                params![hash(&code), label, expires_at],
            )?;
            Ok(())
        })?;
        Ok((code, expires_at))
    }

    /// Consumes an unexpired, unused code and issues a token in one
    /// transaction. Returns the token and its secret, or `None` for a code
    /// that is unknown, used or expired.
    pub fn pair(&self, code: &str, label: &str) -> Result<Option<(PeerToken, String)>> {
        self.pair_environment(code, label, None)
    }

    pub fn pair_environment(
        &self,
        code: &str,
        label: &str,
        environment_id: Option<String>,
    ) -> Result<Option<(PeerToken, String)>> {
        self.database()?.write_connection(|connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let now = now();
            let code_label: Option<String> = tx
                .query_row(
                    "UPDATE pairing_codes SET consumed_at = ?2 WHERE code_sha256 = ?1 \
                     AND consumed_at IS NULL AND expires_at > ?2 RETURNING label",
                    params![hash(code), now],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(code_label) = code_label else {
                return Ok(None);
            };
            let token = PeerToken {
                environment_id,
                token_id: uuid::Uuid::new_v4().to_string(),
                label: if code_label.trim().is_empty() {
                    label.trim().to_string()
                } else {
                    code_label
                },
                created_at: now,
                revoked_at: None,
            };
            let secret = secret();
            tx.execute(
                "INSERT INTO peer_tokens (token_id, label, token_sha256, created_at, environment_id) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![token.token_id, token.label, hash(&secret), token.created_at, token.environment_id],
            )?;
            tx.commit()?;
            Ok(Some((token, secret)))
        })
    }

    pub fn tokens(&self) -> Result<Vec<PeerToken>> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT token_id, label, created_at, revoked_at, environment_id FROM peer_tokens \
                 WHERE token_id != ?1 ORDER BY created_at",
            )?;
            let tokens = statement
                .query_map([AGENT_TOKEN_ID], read_peer_token)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(tokens)
        })
    }

    /// Returns whether a live token was revoked. The local agents' token
    /// is never revoked here.
    pub fn revoke_token(&self, token_id: &str) -> Result<bool> {
        self.database()?.write_connection(|connection| {
            Ok(connection.execute(
                "UPDATE peer_tokens SET revoked_at = ?2 WHERE token_id = ?1 AND token_id != ?3 \
                 AND revoked_at IS NULL",
                params![token_id, now(), AGENT_TOKEN_ID],
            )? > 0)
        })
    }

    /// The ID of the unrevoked token whose secret is `secret`.
    pub fn token_for_secret(&self, secret: &str) -> Result<Option<String>> {
        match self.peer_token_status(secret)? {
            PeerTokenStatus::Active(token) => Ok(Some(token.token_id)),
            PeerTokenStatus::Revoked | PeerTokenStatus::Unknown => Ok(None),
        }
    }

    /// Whether `secret` matches an active peer token, a revoked peer token, or none.
    pub fn peer_token_status(&self, secret: &str) -> Result<PeerTokenStatus> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT token_id,label,created_at,revoked_at,environment_id FROM peer_tokens WHERE token_sha256 = ?1",
            )?;
            let row = statement.query_row([hash(secret)],read_peer_token)
                .optional()?;
            Ok(match row {
                Some(token) if token.revoked_at.is_none() && token.token_id != AGENT_TOKEN_ID => PeerTokenStatus::Active(token),
                Some(_) => PeerTokenStatus::Revoked,
                None => PeerTokenStatus::Unknown,
            })
        })
    }

    // ---- LAN sharing ------------------------------------------------------

    /// Reads persisted LAN sharing configuration, defaulting to disabled with
    /// no saved port.
    pub fn get_lan_sharing(&self) -> Result<LanSharingConfig> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT lan_sharing_enabled, lan_sharing_port FROM environment_sharing \
                 WHERE singleton = 1",
            )?;
            let row: Option<(i64, Option<i64>)> = statement
                .query_row([], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()?;
            match row {
                Some((enabled, port)) => Ok(LanSharingConfig {
                    lan_sharing_enabled: enabled != 0,
                    lan_sharing_port: port.and_then(|value| u16::try_from(value).ok()),
                }),
                None => Ok(LanSharingConfig::default()),
            }
        })
    }

    /// Persists LAN sharing configuration (`lan_sharing_enabled` and optional
    /// saved port).
    pub fn set_lan_sharing(&self, enabled: bool, port: Option<u16>) -> Result<LanSharingConfig> {
        if port == Some(0) {
            return Err(StorageError::InvalidConversationInput {
                reason: "lan_sharing_port must be between 1 and 65535.".to_string(),
            });
        }
        self.database()?.write_connection(|connection| {
            connection.execute(
                "INSERT INTO environment_sharing (singleton, lan_sharing_enabled, lan_sharing_port) \
                 VALUES (1, ?1, ?2) ON CONFLICT (singleton) DO UPDATE SET \
                 lan_sharing_enabled = excluded.lan_sharing_enabled, \
                 lan_sharing_port = excluded.lan_sharing_port",
                params![i64::from(enabled), port.map(i64::from)],
            )?;
            Ok(())
        })?;
        Ok(LanSharingConfig {
            lan_sharing_enabled: enabled,
            lan_sharing_port: port,
        })
    }

    // ---- Links -----------------------------------------------------------

    /// Saves the link to `link.environment_id`, replacing any earlier one,
    /// and resumes that environment's paused delegations.
    pub fn save_link(&self, link: &EnvironmentLink, token: &str) -> Result<()> {
        let cert_sha256 = link
            .cert_sha256
            .as_deref()
            .map(normalize_cert_sha256)
            .transpose()
            .map_err(|reason| StorageError::InvalidConversationInput { reason })?;
        if cert_sha256.is_some() && !link.origin.starts_with("https://") {
            return Err(StorageError::InvalidConversationInput {
                reason: "A link with cert_sha256 must use an https:// origin.".to_string(),
            });
        }
        self.database()?.write_connection(|connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO environment_links (environment_id, origin, label, token, cert_sha256, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT (environment_id) DO UPDATE SET \
                 origin = excluded.origin, label = excluded.label, token = excluded.token, \
                 cert_sha256 = excluded.cert_sha256, created_at = excluded.created_at",
                params![
                    link.environment_id,
                    link.origin,
                    link.label,
                    token,
                    cert_sha256,
                    link.created_at
                ],
            )?;
            tx.execute(
                "UPDATE delegations_out SET paused = NULL, updated_at = ?2 \
                 WHERE environment_id = ?1 AND phase != 'sealed' AND paused IS NOT NULL",
                params![link.environment_id, now()],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn links(&self) -> Result<Vec<EnvironmentLink>> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT environment_id, origin, label, cert_sha256, created_at FROM environment_links \
                 ORDER BY created_at",
            )?;
            let links = statement
                .query_map([], |row| {
                    Ok(EnvironmentLink {
                        environment_id: row.get(0)?,
                        origin: row.get(1)?,
                        label: row.get(2)?,
                        cert_sha256: row.get(3)?,
                        created_at: row.get(4)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(links)
        })
    }

    /// The link to `environment_id` and the token it presents.
    pub fn link(&self, environment_id: &str) -> Result<Option<(EnvironmentLink, String)>> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT environment_id, origin, label, cert_sha256, created_at, token \
                 FROM environment_links WHERE environment_id = ?1",
            )?;
            Ok(statement
                .query_row([environment_id], |row| {
                    Ok((
                        EnvironmentLink {
                            environment_id: row.get(0)?,
                            origin: row.get(1)?,
                            label: row.get(2)?,
                            cert_sha256: row.get(3)?,
                            created_at: row.get(4)?,
                        },
                        row.get(5)?,
                    ))
                })
                .optional()?)
        })
    }

    /// Deletes the link and its token, pausing the environment's open
    /// delegations. Returns whether a link existed.
    pub fn remove_link(&self, environment_id: &str) -> Result<bool> {
        self.database()?.write_connection(|connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let removed = tx.execute(
                "DELETE FROM environment_links WHERE environment_id = ?1",
                [environment_id],
            )? > 0;
            tx.execute(
                "UPDATE delegations_out SET paused = 'The link to this environment was removed.', \
                 updated_at = ?2 WHERE environment_id = ?1 AND phase != 'sealed' AND paused IS NULL",
                params![environment_id, now()],
            )?;
            tx.commit()?;
            Ok(removed)
        })
    }

    // ---- Outgoing delegations ----------------------------------------------

    /// Records `record` unless its caller already used its request key, and
    /// returns the record stored under that key: the new one or the earlier.
    pub fn create_out(&self, record: &DelegationOut) -> Result<DelegationOut> {
        self.database()?.write_connection(|connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                &format!(
                    "INSERT INTO delegations_out ({OUT_COLUMNS}) VALUES \
                     (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'created', NULL, NULL, NULL, NULL, NULL, \
                     NULL, ?10, ?10, NULL) ON CONFLICT (caller, request_key) DO NOTHING"
                ),
                params![
                    record.delegation_id,
                    record.environment_id,
                    record.project_path,
                    record.kind,
                    record.request.to_string(),
                    record.request_sha256,
                    record.caller,
                    record.request_key,
                    record.owner_conversation_id,
                    now(),
                ],
            )?;
            let stored = tx.query_row(
                &format!(
                    "SELECT {OUT_COLUMNS} FROM delegations_out WHERE caller = ?1 AND request_key = ?2"
                ),
                params![record.caller, record.request_key],
                out_row,
            )?;
            tx.commit()?;
            Ok(stored)
        })
    }

    /// The record `caller` keeps under `request_key`, if any.
    pub fn out_by_key(&self, caller: &str, request_key: &str) -> Result<Option<DelegationOut>> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(&format!(
                "SELECT {OUT_COLUMNS} FROM delegations_out WHERE caller = ?1 AND request_key = ?2"
            ))?;
            Ok(statement
                .query_row([caller, request_key], out_row)
                .optional()?)
        })
    }

    pub fn out(&self, delegation_id: &str) -> Result<Option<DelegationOut>> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(&format!(
                "SELECT {OUT_COLUMNS} FROM delegations_out WHERE delegation_id = ?1"
            ))?;
            Ok(statement.query_row([delegation_id], out_row).optional()?)
        })
    }

    /// The outgoing delegations `filter` selects, newest first. The filter
    /// runs in SQL, so the payloads of rows it leaves out are never read.
    pub fn list_out(&self, filter: &DelegationListFilter) -> Result<Vec<DelegationOut>> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(&format!(
                "SELECT {OUT_COLUMNS} FROM delegations_out \
                 WHERE (?1 IS NULL OR environment_id = ?1) AND (?2 IS NULL OR phase = ?2) \
                 AND (NOT ?3 OR phase != 'sealed') AND (NOT ?4 OR paused IS NOT NULL) \
                 ORDER BY created_at DESC, delegation_id DESC"
            ))?;
            let records = statement
                .query_map(
                    params![
                        filter.environment_id,
                        filter.phase,
                        filter.open,
                        filter.paused
                    ],
                    out_row,
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(records)
        })
    }

    /// Unsealed records that are not paused, oldest first.
    /// Outgoing delegations the follower should act on: every open unpaused
    /// record, plus any paused never-submitted record whose cancellation is
    /// waiting to seal locally.
    pub fn followed_out(&self) -> Result<Vec<DelegationOut>> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(&format!(
                "SELECT {OUT_COLUMNS} FROM delegations_out WHERE phase != 'sealed' \
                 AND (paused IS NULL OR (cancel_requested_at IS NOT NULL AND submitted_at IS NULL)) \
                 ORDER BY created_at, delegation_id"
            ))?;
            let records = statement
                .query_map([], out_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(records)
        })
    }

    /// Runs one update with `?1` the delegation, `?2` the value and `?3`
    /// now; returns whether a row changed.
    fn update_out(&self, sql: &str, delegation_id: &str, value: &str) -> Result<bool> {
        self.database()?.write_connection(|connection| {
            Ok(connection.execute(sql, params![delegation_id, value, now()])? > 0)
        })
    }

    /// B acknowledged the record under `target_id`.
    pub fn accept_out(&self, delegation_id: &str, target_id: &str) -> Result<bool> {
        self.update_out(
            "UPDATE delegations_out SET phase = 'accepted', target_id = ?2, updated_at = ?3 \
             WHERE delegation_id = ?1 AND phase = 'created'",
            delegation_id,
            target_id,
        )
    }

    /// Stores B's latest view; returns whether it changed.
    pub fn set_out_state(&self, delegation_id: &str, state: &Value) -> Result<bool> {
        self.update_out(
            "UPDATE delegations_out SET last_state = ?2, updated_at = ?3 \
             WHERE delegation_id = ?1 AND phase != 'sealed' AND last_state IS NOT ?2",
            delegation_id,
            &state.to_string(),
        )
    }

    pub fn pause_out(&self, delegation_id: &str, reason: &str) -> Result<bool> {
        self.update_out(
            "UPDATE delegations_out SET paused = ?2, updated_at = ?3 \
             WHERE delegation_id = ?1 AND phase != 'sealed'",
            delegation_id,
            reason,
        )
    }

    /// Notes, before the follower sends a record, that B may now have it.
    /// Refused, so nothing is sent, once the record is sealed, paused or
    /// canceled.
    pub fn submit_out(&self, delegation_id: &str) -> Result<bool> {
        self.database()?.write_connection(|connection| {
            Ok(connection.execute(
                "UPDATE delegations_out SET submitted_at = coalesce(submitted_at, ?2) \
                 WHERE delegation_id = ?1 AND phase = 'created' AND paused IS NULL \
                 AND cancel_requested_at IS NULL",
                params![delegation_id, now()],
            )? > 0)
        })
    }

    /// Records the owner's cancellation once.
    pub fn request_cancel_out(&self, delegation_id: &str) -> Result<bool> {
        self.database()?.write_connection(|connection| {
            Ok(connection.execute(
                "UPDATE delegations_out SET cancel_requested_at = ?2, updated_at = ?2 \
                 WHERE delegation_id = ?1 AND phase != 'sealed' AND cancel_requested_at IS NULL",
                params![delegation_id, now()],
            )? > 0)
        })
    }

    pub fn acknowledge_cancel_out(&self, delegation_id: &str) -> Result<bool> {
        self.database()?.write_connection(|connection| {
            Ok(connection.execute(
                "UPDATE delegations_out SET cancel_acknowledged_at = ?2, updated_at = ?2 \
                 WHERE delegation_id = ?1 AND cancel_acknowledged_at IS NULL",
                params![delegation_id, now()],
            )? > 0)
        })
    }

    /// Seals a record that has no owner conversation to tell; see
    /// [`seal_out_on`].
    pub fn seal_out(&self, delegation_id: &str, result: &Value, unsubmitted: bool) -> Result<bool> {
        self.database()?.write_connection(|connection| {
            seal_out_on(connection, delegation_id, result, unsubmitted)
        })
    }

    // ---- Incoming delegations ----------------------------------------------

    fn read_in_on(connection: &Connection, delegation_id: &str) -> Result<Option<DelegationIn>> {
        let mut statement = connection.prepare_cached(&format!(
            "SELECT {IN_COLUMNS} FROM delegations_in WHERE delegation_id = ?1"
        ))?;
        Ok(statement.query_row([delegation_id], in_row).optional()?)
    }

    /// Inserts `record` unless its ID exists, and returns the stored row:
    /// the new one, an earlier admission, or a tombstone.
    pub fn admit_in(&self, record: &DelegationIn) -> Result<DelegationIn> {
        self.database()?.write_connection(|connection| {
            connection.execute(
                &format!(
                    "INSERT INTO delegations_in ({IN_COLUMNS}) VALUES \
                     (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13) \
                     ON CONFLICT (delegation_id) DO NOTHING"
                ),
                params![
                    record.delegation_id,
                    record.origin_environment_id,
                    record.project_path,
                    record.kind,
                    record.request.to_string(),
                    record.request_sha256,
                    record.target_kind,
                    record.target_id,
                    record.phase,
                    record.result.as_ref().map(Value::to_string),
                    record.created_at,
                    record.sealed_at,
                    record.canceled_at,
                ],
            )?;
            Self::read_in_on(connection, &record.delegation_id)?.ok_or_else(|| {
                StorageError::InvalidConversationState {
                    path: self.database_path(),
                    reason: format!("Delegation {} was not stored.", record.delegation_id),
                }
            })
        })
    }

    pub fn in_(&self, delegation_id: &str) -> Result<Option<DelegationIn>> {
        self.database()?
            .read_connection(|connection| Self::read_in_on(connection, delegation_id))
    }

    /// Admitted rows whose target was never launched.
    pub fn accepted_in(&self) -> Result<Vec<DelegationIn>> {
        self.database()?.read_connection(|connection| {
            let mut statement = connection.prepare_cached(&format!(
                "SELECT {IN_COLUMNS} FROM delegations_in WHERE phase = 'accepted' ORDER BY created_at"
            ))?;
            let records = statement
                .query_map([], in_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(records)
        })
    }

    pub fn mark_in_launched(&self, delegation_id: &str) -> Result<bool> {
        self.database()?.write_connection(|connection| {
            Ok(connection.execute(
                "UPDATE delegations_in SET phase = 'launched' WHERE delegation_id = ?1 \
                 AND phase = 'accepted'",
                [delegation_id],
            )? > 0)
        })
    }

    /// Seals the row once and returns it; an earlier seal stands.
    pub fn seal_in(&self, delegation_id: &str, result: &Value) -> Result<Option<DelegationIn>> {
        self.database()?.write_connection(|connection| {
            connection.execute(
                "UPDATE delegations_in SET phase = 'sealed', result = ?2, sealed_at = ?3 \
                 WHERE delegation_id = ?1 AND phase != 'sealed'",
                params![delegation_id, result.to_string(), now()],
            )?;
            Self::read_in_on(connection, delegation_id)
        })
    }

    /// Records the first cancel that reaches an unsealed row.
    pub fn cancel_in(&self, delegation_id: &str) -> Result<bool> {
        self.database()?.write_connection(|connection| {
            Ok(connection.execute(
                "UPDATE delegations_in SET canceled_at = ?2 WHERE delegation_id = ?1 \
                 AND phase != 'sealed' AND canceled_at IS NULL",
                params![delegation_id, now()],
            )? > 0)
        })
    }

    /// A cancellation for an ID never admitted: a sealed `canceled` row, so
    /// a delayed start returns it without launching. Returns the stored row.
    pub fn tombstone_in(
        &self,
        delegation_id: &str,
        origin_environment_id: &str,
    ) -> Result<DelegationIn> {
        let now = now();
        self.admit_in(&DelegationIn {
            delegation_id: delegation_id.to_string(),
            origin_environment_id: origin_environment_id.to_string(),
            project_path: String::new(),
            kind: String::new(),
            request: Value::Object(Default::default()),
            request_sha256: String::new(),
            target_kind: String::new(),
            target_id: String::new(),
            phase: "sealed".to_string(),
            result: Some(serde_json::json!({"status": "canceled"})),
            created_at: now.clone(),
            sealed_at: Some(now),
            canceled_at: None,
        })
    }
}
