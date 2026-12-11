//! Live-toggled TLS LAN listener for peer-authenticated multi-machine access.
//!
//! Runs a second HTTPS (`tokio-rustls`) listener beside the plain loopback HTTP
//! listener. Every request arriving here carries [`RequirePeerToken`], so
//! `is_local_owner` is never granted on it—even from `127.0.0.1`. Disabling LAN
//! sharing stops accepting new connections and immediately aborts every active
//! TLS connection and SSE stream on this listener without affecting loopback.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::Router;
use hyper_util::rt::TokioIo;
use rustls_pki_types::pem::PemObject as _;
use rustls_pki_types::{CertificateDer, PrivateKeyDer};
use serde::Serialize;
use spark_storage::environment::{
    ensure_environment_tls_identity, EnvironmentRepository, EnvironmentTlsIdentity,
};
use spark_workspace::WorkspaceError;
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;

use crate::environment_auth::{display_name_async, ListenerAddr, RequirePeerToken};
use crate::WorkspaceApiError;

/// Maximum time a LAN client has to finish its TLS handshake before dropping it.
const TLS_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Public status view returned by `GET /environment/sharing` and `PUT /environment/sharing`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LanShareStatus {
    pub enabled: bool,
    pub active: bool,
    pub port: Option<u16>,
    pub display_name: String,
    pub cert_sha256: String,
    pub origins: Vec<String>,
    pub error: Option<String>,
}

struct RunningLanListener {
    bound_addr: SocketAddr,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct LanShareInner {
    running: Option<RunningLanListener>,
    last_error: Option<String>,
    origin_resolver: Option<fn(SocketAddr) -> Vec<String>>,
}

/// Controls the live-toggled LAN TLS listener for one Spark home.
pub struct LanShareController {
    data_dir: PathBuf,
    bind_host: IpAddr,
    require_native_enable: bool,
    inner: tokio::sync::Mutex<LanShareInner>,
}

/// Startup/shutdown handle for the LAN TLS listener alongside a served app.
pub struct LanShareRuntime {
    controller: Arc<LanShareController>,
    lan_router: Router,
}

impl LanShareRuntime {
    pub(crate) fn new(controller: Arc<LanShareController>, lan_router: Router) -> Self {
        Self {
            controller,
            lan_router,
        }
    }

    /// Starts the LAN TLS listener if persisted state has `lan_sharing_enabled = true`.
    /// Any startup bind or TLS identity error is recorded in status rather than
    /// crashing local startup.
    pub async fn start_if_enabled(&self) {
        self.controller
            .start_if_enabled(self.lan_router.clone())
            .await;
    }

    /// Enables LAN sharing live on the embedded server (used by native host surfaces
    /// such as Spark Desktop after user confirmation).
    pub async fn enable(&self, port: Option<u16>) -> Result<LanShareStatus, WorkspaceApiError> {
        self.controller.enable(self.lan_router.clone(), port).await
    }

    /// Disables LAN sharing live on the embedded server, immediately closing active
    /// remote TLS connections and streams.
    pub async fn disable(&self) -> Result<LanShareStatus, WorkspaceApiError> {
        self.controller.disable().await
    }

    /// Stops the LAN TLS listener and waits for active connections and the TCP
    /// socket to close.
    pub async fn shutdown(&self) {
        self.controller.shutdown().await;
    }

    pub fn controller(&self) -> &Arc<LanShareController> {
        &self.controller
    }
}

impl LanShareController {
    pub(crate) fn new(data_dir: PathBuf, bind_host: IpAddr, require_native_enable: bool) -> Self {
        Self {
            data_dir,
            bind_host,
            require_native_enable,
            inner: tokio::sync::Mutex::new(LanShareInner::default()),
        }
    }

    pub fn require_native_enable(&self) -> bool {
        self.require_native_enable
    }

    #[doc(hidden)]
    pub async fn set_origin_resolver_for_tests(&self, resolver: fn(SocketAddr) -> Vec<String>) {
        self.inner.lock().await.origin_resolver = Some(resolver);
    }

    /// Starts the LAN TLS listener on server startup when persisted as enabled.
    /// Startup errors are recorded in status and logged rather than aborting
    /// local HTTP startup.
    pub async fn start_if_enabled(&self, lan_router: Router) {
        let mut inner = self.inner.lock().await;
        if inner.running.is_some() {
            return;
        }
        let data_dir = self.data_dir.clone();
        let saved = match crate::run_blocking(move || {
            EnvironmentRepository::new(&data_dir).get_lan_sharing()
        })
        .await
        {
            Ok(Ok(config)) => config,
            Ok(Err(error)) => {
                let message = format!("Unable to read LAN sharing settings: {error}");
                eprintln!("{message}");
                inner.last_error = Some(message);
                return;
            }
            Err(error) => {
                let message = format!("Unable to read LAN sharing settings: {}", error.0);
                eprintln!("{message}");
                inner.last_error = Some(message);
                return;
            }
        };
        if !saved.lan_sharing_enabled {
            return;
        }
        let target_port = saved.lan_sharing_port.unwrap_or(0);
        match self
            .bind_and_start_locked(&mut inner, lan_router, target_port, saved.lan_sharing_port)
            .await
        {
            Ok(()) => {
                inner.last_error = None;
            }
            Err(error) => {
                let message = error.0.to_string();
                eprintln!("Unable to start LAN sharing listener on startup: {message}");
                inner.last_error = Some(message);
            }
        }
    }

    /// Enables LAN sharing, binding the requested or saved port (or an ephemeral
    /// port on first enable), persisting state, and live-starting the TLS listener.
    pub(crate) async fn enable(
        &self,
        lan_router: Router,
        requested_port: Option<u16>,
    ) -> Result<LanShareStatus, WorkspaceApiError> {
        if requested_port == Some(0) {
            return Err(WorkspaceError::Validation(
                "LAN sharing port must be between 1 and 65535.".to_string(),
            )
            .into());
        }
        let mut inner = self.inner.lock().await;
        let data_dir = self.data_dir.clone();
        let saved = crate::run_blocking_result(move || {
            EnvironmentRepository::new(&data_dir)
                .get_lan_sharing()
                .map_err(WorkspaceError::from)
        })
        .await?;

        if let Some(running) = inner.running.as_ref() {
            let current_port = running.bound_addr.port();
            if requested_port.is_none() || requested_port == Some(current_port) {
                let data_dir = self.data_dir.clone();
                crate::run_blocking_result(move || {
                    EnvironmentRepository::new(&data_dir)
                        .set_lan_sharing(true, Some(current_port))
                        .map_err(WorkspaceError::from)
                })
                .await?;
                inner.last_error = None;
                return self.build_status_locked(&inner).await;
            }
        }

        let target_port = requested_port.or(saved.lan_sharing_port).unwrap_or(0);
        self.bind_and_start_locked(&mut inner, lan_router, target_port, saved.lan_sharing_port)
            .await?;
        inner.last_error = None;
        self.build_status_locked(&inner).await
    }

    /// Disables LAN sharing, persisting the disabled state before stopping the
    /// listener and aborting all active remote TLS connections and SSE streams
    /// while preserving the saved port for future re-enables.
    pub(crate) async fn disable(&self) -> Result<LanShareStatus, WorkspaceApiError> {
        let mut inner = self.inner.lock().await;
        let data_dir = self.data_dir.clone();
        crate::run_blocking_result(move || {
            let repo = EnvironmentRepository::new(&data_dir);
            let saved = repo.get_lan_sharing().map_err(WorkspaceError::from)?;
            repo.set_lan_sharing(false, saved.lan_sharing_port)
                .map_err(WorkspaceError::from)
        })
        .await?;
        if let Some(running) = inner.running.take() {
            self.stop_running(running).await;
        }
        inner.last_error = None;
        self.build_status_locked(&inner).await
    }

    /// Stops the LAN TLS listener cleanly on server shutdown without altering
    /// persisted `lan_sharing_enabled`.
    pub async fn shutdown(&self) {
        let mut inner = self.inner.lock().await;
        if let Some(running) = inner.running.take() {
            self.stop_running(running).await;
        }
    }

    /// Returns the current sharing status JSON payload.
    pub async fn status(&self) -> Result<LanShareStatus, WorkspaceApiError> {
        let inner = self.inner.lock().await;
        self.build_status_locked(&inner).await
    }

    /// Returns candidate `https://` origins and the home's TLS certificate
    /// SHA-256 fingerprint when the LAN TLS listener is currently active.
    pub(crate) async fn active_invite_info(
        &self,
    ) -> Result<Option<(Vec<String>, String)>, WorkspaceApiError> {
        let (bound_addr, origin_resolver) = {
            let inner = self.inner.lock().await;
            (
                inner.running.as_ref().map(|running| running.bound_addr),
                inner.origin_resolver.unwrap_or(candidate_lan_origins),
            )
        };
        let Some(bound_addr) = bound_addr else {
            return Ok(None);
        };
        let data_dir = self.data_dir.clone();
        let (origins, cert_sha256) = crate::run_blocking_result(move || {
            let identity =
                ensure_environment_tls_identity(&data_dir).map_err(WorkspaceError::from)?;
            let origins = origin_resolver(bound_addr);
            Ok((origins, identity.cert_sha256))
        })
        .await?;
        Ok(Some((origins, cert_sha256)))
    }

    async fn bind_and_start_locked(
        &self,
        inner: &mut LanShareInner,
        lan_router: Router,
        target_port: u16,
        previous_saved_port: Option<u16>,
    ) -> Result<(), WorkspaceApiError> {
        let data_dir = self.data_dir.clone();
        let identity = crate::run_blocking_result(move || {
            ensure_environment_tls_identity(&data_dir).map_err(WorkspaceError::from)
        })
        .await?;
        let acceptor = build_server_tls_acceptor(&identity)?;

        let bind_addr = SocketAddr::new(self.bind_host, target_port);
        let listener = TcpListener::bind(bind_addr).await.map_err(|error| {
            let message = format!("Unable to bind LAN sharing listener on {bind_addr}: {error}");
            if error.kind() == std::io::ErrorKind::AddrInUse {
                WorkspaceApiError(WorkspaceError::Conflict(message))
            } else {
                WorkspaceApiError(WorkspaceError::Internal(message))
            }
        })?;
        let bound_addr = listener.local_addr().map_err(|error| {
            WorkspaceApiError(WorkspaceError::Internal(format!(
                "Unable to read LAN sharing listener address: {error}"
            )))
        })?;

        if previous_saved_port != Some(bound_addr.port()) || inner.running.is_none() {
            let data_dir = self.data_dir.clone();
            let port = bound_addr.port();
            crate::run_blocking_result(move || {
                EnvironmentRepository::new(&data_dir)
                    .set_lan_sharing(true, Some(port))
                    .map_err(WorkspaceError::from)
            })
            .await?;
        }

        if let Some(old) = inner.running.take() {
            self.stop_running(old).await;
        }

        let cancel = CancellationToken::new();
        let task = spawn_lan_listener(listener, bound_addr, acceptor, lan_router, cancel.clone());
        inner.running = Some(RunningLanListener {
            bound_addr,
            cancel,
            task,
        });
        Ok(())
    }

    async fn stop_running(&self, running: RunningLanListener) {
        running.cancel.cancel();
        let _ = running.task.await;
    }

    async fn build_status_locked(
        &self,
        inner: &LanShareInner,
    ) -> Result<LanShareStatus, WorkspaceApiError> {
        let display_name = display_name_async().await?.to_string();
        let bound_addr = inner.running.as_ref().map(|running| running.bound_addr);
        let origin_resolver = inner.origin_resolver.unwrap_or(candidate_lan_origins);
        let error = inner.last_error.clone();
        let data_dir = self.data_dir.clone();
        crate::run_blocking_result(move || {
            let saved = EnvironmentRepository::new(&data_dir)
                .get_lan_sharing()
                .map_err(WorkspaceError::from)?;
            let identity =
                ensure_environment_tls_identity(&data_dir).map_err(WorkspaceError::from)?;
            let active = bound_addr.is_some();
            let port = bound_addr
                .map(|addr| addr.port())
                .or(saved.lan_sharing_port);
            let origins = bound_addr.map(origin_resolver).unwrap_or_default();
            Ok(LanShareStatus {
                enabled: saved.lan_sharing_enabled,
                active,
                port,
                display_name,
                cert_sha256: identity.cert_sha256,
                origins,
                error,
            })
        })
        .await
    }
}

fn build_server_tls_acceptor(
    identity: &EnvironmentTlsIdentity,
) -> Result<TlsAcceptor, WorkspaceApiError> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cert = CertificateDer::from(identity.cert_der.clone());
    let key = PrivateKeyDer::from_pem_slice(identity.key_pem.as_bytes()).map_err(|error| {
        WorkspaceApiError(WorkspaceError::Internal(format!(
            "Unable to load environment TLS private key: {error}"
        )))
    })?;
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| {
            WorkspaceApiError(WorkspaceError::Internal(format!(
                "Unable to configure TLS protocol versions: {error}"
            )))
        })?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|error| {
            WorkspaceApiError(WorkspaceError::Internal(format!(
                "Unable to configure environment TLS certificate: {error}"
            )))
        })?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsAcceptor::from(Arc::new(config)))
}

fn spawn_lan_listener(
    listener: TcpListener,
    bound_addr: SocketAddr,
    acceptor: TlsAcceptor,
    lan_router: Router,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                Some(_) = connections.join_next(), if !connections.is_empty() => {}
                accepted = listener.accept() => {
                    match accepted {
                        Ok((stream, peer_addr)) => {
                            let acceptor = acceptor.clone();
                            let app = lan_router.clone();
                            let conn_cancel = cancel.clone();
                            connections.spawn(async move {
                                let tls = tokio::select! {
                                    biased;
                                    _ = conn_cancel.cancelled() => return,
                                    result = tokio::time::timeout(
                                        TLS_HANDSHAKE_TIMEOUT,
                                        acceptor.accept(stream),
                                    ) => match result {
                                        Ok(Ok(tls)) => tls,
                                        _ => return,
                                    }
                                };
                                let service = hyper::service::service_fn(
                                    move |req: hyper::Request<hyper::body::Incoming>| {
                                        let app = app.clone();
                                        async move {
                                            let (mut parts, incoming) = req.into_parts();
                                            parts.extensions.insert(ConnectInfo(peer_addr));
                                            parts.extensions.insert(ListenerAddr(bound_addr));
                                            parts.extensions.insert(RequirePeerToken);
                                            let axum_req =
                                                Request::from_parts(parts, Body::new(incoming));
                                            let response = match app.oneshot(axum_req).await {
                                                Ok(response) => response,
                                                Err(infallible) => match infallible {},
                                            };
                                            Ok::<_, std::convert::Infallible>(response)
                                        }
                                    },
                                );
                                let conn = hyper::server::conn::http1::Builder::new()
                                    .serve_connection(TokioIo::new(tls), service);
                                tokio::select! {
                                    biased;
                                    _ = conn_cancel.cancelled() => {}
                                    _ = conn => {}
                                }
                            });
                        }
                        Err(_) => {
                            if cancel.is_cancelled() {
                                break;
                            }
                            tokio::time::sleep(Duration::from_millis(25)).await;
                        }
                    }
                }
            }
        }
        drop(listener);
        connections.abort_all();
        while connections.join_next().await.is_some() {}
    })
}

/// Candidate `https://` origins for a live LAN TLS listener bound to `bound_addr`.
pub(crate) fn candidate_lan_origins(bound_addr: SocketAddr) -> Vec<String> {
    if !bound_addr.ip().is_unspecified() {
        return vec![format_https_origin(bound_addr.ip(), bound_addr.port())];
    }
    let hostname = spark_common::raw_hostname();
    let ips = discover_lan_ipv4s();
    collect_lan_origins(bound_addr, hostname.as_deref(), &ips)
}

fn format_https_origin(ip: IpAddr, port: u16) -> String {
    match ip {
        IpAddr::V4(ip) => format!("https://{ip}:{port}"),
        IpAddr::V6(ip) => format!("https://[{ip}]:{port}"),
    }
}

fn valid_mdns_label(raw: &str) -> Option<String> {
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

fn is_candidate_lan_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_unspecified()
        && !ip.is_broadcast()
        && !ip.is_multicast()
}

#[doc(hidden)]
pub fn collect_lan_origins(
    bound_addr: SocketAddr,
    hostname: Option<&str>,
    lan_ipv4s: &[Ipv4Addr],
) -> Vec<String> {
    if !bound_addr.ip().is_unspecified() {
        return vec![format_https_origin(bound_addr.ip(), bound_addr.port())];
    }
    let port = bound_addr.port();
    let mut origins = Vec::new();
    if let Some(label) = hostname.and_then(valid_mdns_label) {
        origins.push(format!("https://{label}.local:{port}"));
    }
    for &ip in lan_ipv4s {
        if origins.len() >= spark_workspace::delegations::MAX_INVITE_ORIGINS {
            break;
        }
        if is_candidate_lan_ipv4(ip) {
            let origin = format!("https://{ip}:{port}");
            if !origins.contains(&origin) {
                origins.push(origin);
            }
        }
    }
    origins
}

/// Discovers non-loopback, non-link-local IPv4 addresses on this host without
/// performing any DNS lookups or transmitting network traffic.
fn discover_lan_ipv4s() -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    // Primary outbound IPv4 from the kernel routing table (UDP connect sends no packets).
    if let Ok(socket) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        if socket.connect(("192.0.2.1", 80)).is_ok() {
            if let Ok(SocketAddr::V4(addr)) = socket.local_addr() {
                let ip = *addr.ip();
                if is_candidate_lan_ipv4(ip) {
                    ips.push(ip);
                }
            }
        }
    }
    for ip in platform_interface_ipv4s() {
        if is_candidate_lan_ipv4(ip) && !ips.contains(&ip) {
            ips.push(ip);
        }
    }
    ips
}

#[cfg(target_os = "linux")]
fn platform_interface_ipv4s() -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    let Ok(output) = std::process::Command::new("ip")
        .args(["-4", "-o", "addr", "show", "up", "scope", "global"])
        .output()
    else {
        return ips;
    };
    if !output.status.success() {
        return ips;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let mut tokens = line.split_whitespace();
        while let Some(token) = tokens.next() {
            if token == "inet" {
                if let Some(cidr) = tokens.next() {
                    if let Some(addr) = cidr.split('/').next() {
                        if let Ok(ip) = addr.parse::<Ipv4Addr>() {
                            ips.push(ip);
                        }
                    }
                }
                break;
            }
        }
    }
    ips
}

#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
fn platform_interface_ipv4s() -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    let Ok(output) = std::process::Command::new("ifconfig").output() else {
        return ips;
    };
    if !output.status.success() {
        return ips;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("inet ") {
            if let Some(addr) = rest.split_whitespace().next() {
                if let Ok(ip) = addr.parse::<Ipv4Addr>() {
                    ips.push(ip);
                }
            }
        }
    }
    ips
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
fn platform_interface_ipv4s() -> Vec<Ipv4Addr> {
    // ponytail: UDP route lookup above already finds the primary LAN IPv4 on
    // Windows without spawning `ipconfig`; add Win32 adapter enumeration if
    // multi-homed Windows LAN discovery is ever needed.
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_lan_origins_uses_loopback_when_bound_to_loopback() {
        let origins = collect_lan_origins(
            SocketAddr::from(([127, 0, 0, 1], 45678)),
            Some("my-laptop"),
            &[Ipv4Addr::new(192, 168, 1, 20)],
        );
        assert_eq!(origins, vec!["https://127.0.0.1:45678"]);

        let v6_origins = collect_lan_origins(
            SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 45678)),
            Some("my-laptop"),
            &[Ipv4Addr::new(192, 168, 1, 20)],
        );
        assert_eq!(v6_origins, vec!["https://[::1]:45678"]);
    }

    #[test]
    fn collect_lan_origins_orders_mdns_then_filtered_lan_ipv4s_and_caps_at_max() {
        let origins = collect_lan_origins(
            SocketAddr::from(([0, 0, 0, 0], 45678)),
            Some("My-Workstation.local."),
            &[
                Ipv4Addr::LOCALHOST,
                Ipv4Addr::new(169, 254, 10, 5),
                Ipv4Addr::new(192, 168, 1, 42),
                Ipv4Addr::new(10, 0, 0, 7),
                Ipv4Addr::new(192, 168, 1, 42),
                Ipv4Addr::UNSPECIFIED,
                Ipv4Addr::new(224, 0, 0, 1),
            ],
        );
        assert_eq!(
            origins,
            vec![
                "https://my-workstation.local:45678",
                "https://192.168.1.42:45678",
                "https://10.0.0.7:45678",
            ]
        );

        let many_ips: Vec<Ipv4Addr> = (1..=12).map(|i| Ipv4Addr::new(10, 0, 0, i)).collect();
        let capped = collect_lan_origins(
            SocketAddr::from(([0, 0, 0, 0], 45678)),
            Some("my-workstation"),
            &many_ips,
        );
        assert_eq!(
            capped.len(),
            spark_workspace::delegations::MAX_INVITE_ORIGINS
        );
        assert_eq!(capped[0], "https://my-workstation.local:45678");
        assert_eq!(capped[7], "https://10.0.0.7:45678");
    }

    #[test]
    fn collect_lan_origins_returns_empty_on_wildcard_bind_without_lan_address() {
        assert!(collect_lan_origins(
            SocketAddr::from(([0, 0, 0, 0], 45678)),
            Some("localhost"),
            &[Ipv4Addr::LOCALHOST, Ipv4Addr::new(169, 254, 1, 1)],
        )
        .is_empty());
        assert!(collect_lan_origins(
            SocketAddr::from((std::net::Ipv6Addr::UNSPECIFIED, 45678)),
            None,
            &[Ipv4Addr::LOCALHOST],
        )
        .is_empty());
        assert_eq!(valid_mdns_label("bad host!"), None);
        assert_eq!(valid_mdns_label("-leading"), None);
        assert_eq!(valid_mdns_label("trailing-"), None);
        assert_eq!(
            valid_mdns_label("box.corp.example"),
            Some("box".to_string())
        );
    }
}
