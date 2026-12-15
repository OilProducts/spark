//! Live-toggled TLS LAN listener for peer-authenticated multi-machine access.
//!
//! Runs a second HTTPS (`tokio-rustls`) listener beside the plain loopback HTTP
//! listener. Every request arriving here carries [`RequirePeerToken`], so
//! owner access is never granted on it—even from `127.0.0.1`. Disabling LAN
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
    let ips = ordered_lan_ipv4s(primary_ipv4(), platform_interface_ipv4s());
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
        if origins.len() >= spark_workspace::environments::MAX_INVITE_ORIGINS {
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

/// UDP connect asks the kernel for its outbound address without sending packets.
fn primary_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect(("192.0.2.1", 80)).ok()?;
    match socket.local_addr().ok()? {
        SocketAddr::V4(addr) => Some(*addr.ip()),
        SocketAddr::V6(_) => None,
    }
}

struct InterfaceIpv4 {
    ip: Ipv4Addr,
    // ponytail: adapter names are hints, so keep virtual addresses as fallbacks.
    is_virtual: bool,
}

fn ordered_lan_ipv4s(
    primary: Option<Ipv4Addr>,
    mut interfaces: Vec<InterfaceIpv4>,
) -> Vec<Ipv4Addr> {
    // Keep OS order within each group. collect_lan_origins filters and deduplicates before capping.
    interfaces.sort_by_key(|interface| interface.is_virtual);
    primary
        .into_iter()
        .chain(interfaces.into_iter().map(|interface| interface.ip))
        .collect()
}

fn interface_output(program: &str, args: &[&str]) -> String {
    match spark_common::background_command(program)
        .args(args)
        .output()
    {
        Ok(output) if output.status.success() => {
            return String::from_utf8_lossy(&output.stdout).into_owned()
        }
        Ok(output) => eprintln!(
            "LAN interface discovery via {program} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ),
        Err(error) => eprintln!("LAN interface discovery via {program} failed: {error}"),
    }
    String::new()
}

#[cfg(windows)]
fn platform_interface_ipv4s() -> Vec<InterfaceIpv4> {
    // Use .NET properties to avoid localized ipconfig labels.
    let script = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
foreach ($nic in [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces()) {
    if ($nic.OperationalStatus -ne 'Up') { continue }
    foreach ($ip in $nic.GetIPProperties().UnicastAddresses) {
        if ($ip.Address.AddressFamily -eq 'InterNetwork') {
            '{0} {1} {2}' -f $ip.Address, $nic.Name, $nic.Description
        }
    }
}
"#;
    parse_windows_ipv4s(&interface_output(
        "powershell.exe",
        &["-NoProfile", "-NonInteractive", "-Command", script],
    ))
}

#[cfg(any(windows, test))]
fn parse_windows_ipv4s(text: &str) -> Vec<InterfaceIpv4> {
    text.lines()
        .filter_map(|line| {
            let (address, adapter) = line.split_once(' ')?;
            let adapter = adapter.to_ascii_lowercase();
            let is_virtual = [
                "vethernet",
                "hyper-v",
                "wsl",
                "docker",
                "vmware",
                "vmnet",
                "parallels",
                "virtualbox",
            ]
            .iter()
            .any(|marker| adapter.contains(marker));
            Some(InterfaceIpv4 {
                ip: address.parse().ok()?,
                is_virtual,
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn platform_interface_ipv4s() -> Vec<InterfaceIpv4> {
    parse_linux_ipv4s(&interface_output(
        "ip",
        &["-4", "-o", "addr", "show", "up", "scope", "global"],
    ))
}

#[cfg(any(test, target_os = "linux"))]
fn parse_linux_ipv4s(text: &str) -> Vec<InterfaceIpv4> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let name = fields.nth(1)?;
            if fields.next()? != "inet" {
                return None;
            }
            let address = fields.next()?.split('/').next()?;
            unix_interface_ipv4(name, address)
        })
        .collect()
}

#[cfg(any(
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
fn platform_interface_ipv4s() -> Vec<InterfaceIpv4> {
    parse_ifconfig_ipv4s(&interface_output("ifconfig", &[]))
}

#[cfg(any(
    test,
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
fn parse_ifconfig_ipv4s(text: &str) -> Vec<InterfaceIpv4> {
    let mut name = None;
    text.lines()
        .filter_map(|line| {
            if !line.starts_with(char::is_whitespace) {
                name = line.split_once(':').map(|(name, _)| name);
                return None;
            }
            let mut fields = line.split_whitespace();
            if fields.next()? != "inet" {
                return None;
            }
            unix_interface_ipv4(name?, fields.next()?)
        })
        .collect()
}

#[cfg(any(unix, test))]
fn unix_interface_ipv4(name: &str, address: &str) -> Option<InterfaceIpv4> {
    let is_virtual = [
        "docker", "br-", "veth", "virbr", "bridge", "vnic", "vmnet", "vmenet", "vboxnet",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix));
    Some(InterfaceIpv4 {
        ip: address.parse().ok()?,
        is_virtual,
    })
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
fn platform_interface_ipv4s() -> Vec<InterfaceIpv4> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wildcard_origins(primary: Option<Ipv4Addr>, interfaces: Vec<InterfaceIpv4>) -> Vec<String> {
        collect_lan_origins(
            SocketAddr::from(([0, 0, 0, 0], 45678)),
            Some("box"),
            &ordered_lan_ipv4s(primary, interfaces),
        )
    }

    #[test]
    fn windows_ranks_by_alias_and_description_before_the_invite_limit() {
        let interfaces = parse_windows_ipv4s(
            "172.20.0.1 vEthernet (Default Switch) Adapter\r\n\
             172.20.0.2 Ethernet 2 Microsoft Hyper-V Virtual Ethernet Adapter\r\n\
             172.20.0.3 WSL Adapter\r\n\
             172.20.0.4 DockerNAT Adapter\r\n\
             172.20.0.5 Ethernet 3 VMware Virtual Ethernet Adapter\r\n\
             172.20.0.6 Parallels Shared Networking Adapter\r\n\
             172.20.0.7 VMnet8 Adapter\r\n\
             172.20.0.8 VirtualBox Host-Only Ethernet Adapter\r\n\
             127.0.0.1 Loopback Pseudo-Interface 1\r\n\
             169.254.1.2 Ethernet 4\r\n\
             invalid Ethernet\r\n\
             fe80::1 Ethernet\r\n\
             192.168.1.2 Réseau sans fil Wi-Fi\r\n\
             192.168.1.3 Réseau sans fil Wi-Fi\r\n\
             10.1.0.5 Ethernet Realtek PCIe\r\n",
        );
        assert_eq!(
            wildcard_origins(Some(Ipv4Addr::new(10, 1, 0, 5)), interfaces),
            [
                "https://box.local:45678",
                "https://10.1.0.5:45678",
                "https://192.168.1.2:45678",
                "https://192.168.1.3:45678",
                "https://172.20.0.1:45678",
                "https://172.20.0.2:45678",
                "https://172.20.0.3:45678",
                "https://172.20.0.4:45678",
            ]
        );
    }

    #[test]
    fn linux_keeps_lan_addresses_ahead_of_container_bridges_without_a_route() {
        let interfaces = parse_linux_ipv4s(
            "2: docker0    inet 172.17.0.1/16 brd 172.17.255.255 scope global docker0
             3: br-abc123    inet 172.18.0.1/16 scope global br-abc123
             4: veth123@if7    inet 172.19.0.1/24 scope global veth123
             5: virbr0    inet 192.168.122.1/24 scope global virbr0
             6: enp3s0    inet6 fe80::1/64 scope link
             6: enp3s0    inet bad/24 scope global enp3s0
             6: enp3s0    inet 192.168.0.5/24 brd 192.168.0.255 scope global enp3s0
             6: enp3s0    inet 192.168.0.5/24 scope global enp3s0
             7: wlan0    inet 10.0.1.2/24 scope global dynamic wlan0
             8: ppp0    inet 10.0.2.1 peer 10.0.2.2/32 scope global ppp0",
        );
        assert_eq!(
            wildcard_origins(None, interfaces),
            [
                "https://box.local:45678",
                "https://192.168.0.5:45678",
                "https://10.0.1.2:45678",
                "https://10.0.2.1:45678",
                "https://172.17.0.1:45678",
                "https://172.18.0.1:45678",
                "https://172.19.0.1:45678",
                "https://192.168.122.1:45678",
            ]
        );
    }

    #[test]
    fn macos_tracks_each_interface_and_preserves_a_virtual_primary() {
        let interfaces = parse_ifconfig_ipv4s(
            "  inet 10.9.9.9
bridge100: flags=8863<UP,BROADCAST,RUNNING> mtu 1500
    inet 192.168.64.1 netmask 0xffffff00 broadcast 192.168.64.255
vnic0: flags=8843<UP,BROADCAST,RUNNING> mtu 1500
    inet 10.211.55.2 netmask 0xffffff00
vmnet8: flags=8863<UP,BROADCAST,RUNNING> mtu 1500
    inet 192.168.15.1 netmask 0xffffff00
vmenet0: flags=8963<UP,BROADCAST,RUNNING> mtu 1500
    inet 192.168.16.1 netmask 0xffffff00
en0: flags=8863<UP,BROADCAST,RUNNING> mtu 1500
    inet6 fe80::1%en0 prefixlen 64
    inet invalid
\tinet 10.0.0.8 netmask 0xffffff00 broadcast 10.0.0.255
    inet 10.0.0.9 netmask 0xffffff00",
        );
        assert_eq!(
            wildcard_origins(Some(Ipv4Addr::new(192, 168, 16, 1)), interfaces),
            [
                "https://box.local:45678",
                "https://192.168.16.1:45678",
                "https://10.0.0.8:45678",
                "https://10.0.0.9:45678",
                "https://192.168.64.1:45678",
                "https://10.211.55.2:45678",
                "https://192.168.15.1:45678",
            ]
        );
    }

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
            spark_workspace::environments::MAX_INVITE_ORIGINS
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
