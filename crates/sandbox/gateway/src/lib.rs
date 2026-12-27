//! The outside console gateway (ADR-0053): certificate-bound tunnels, stream multiplexing,
//! core ticket/authorization client, and recording/port forwarding. No core database.
#![warn(missing_docs)]

mod audit;
pub mod browser;
pub mod config;
pub mod connections;
pub mod core;
mod output;
mod presence;
mod preview;
pub mod public;
pub mod tickets;
pub mod tunnel;

pub use config::{GatewayConfig, Settings};
use core::CoreClient;
use std::{
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard},
};
use tickets::TicketVerifier;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tunnel::{Timings, TunnelRegistry};
use wrapt_tunnel_api::TunnelCa;

/// State shared by the browser routes, ticket verifier and tunnel service.
pub struct GatewayState {
    /// Effective settings; secrets remain redacted.
    pub settings: Arc<Settings>,
    /// Typed core internal API client, including the shared access-check route.
    pub core: CoreClient,
    /// Shared JWKS cache and single-use verifier.
    pub tickets: TicketVerifier,
    /// Registered machine incarnations and stream routing.
    pub tunnels: TunnelRegistry,
    /// Authorization registry for console, SSH and preview transports.
    pub connections: connections::ConnectionRegistry,
    /// Dropped protocol frames/input and viewer overflow counts.
    pub protocol: Arc<browser::ProtocolCounters>,
    pub(crate) presence: presence::Presence,
    pub(crate) audit: audit::AuditLog,
    pub(crate) previews: preview::Previews,
    /// Server shutdown notification.
    pub stop: CancellationToken,
}

/// Bound public and tunnel listeners plus their shared library state.
pub struct Running {
    /// Actual public address (supports port zero in tests).
    pub public_addr: SocketAddr,
    /// Actual mTLS gRPC address.
    pub tunnel_addr: SocketAddr,
    /// Cloneable stream multiplexer and tunnel status registry.
    pub registry: TunnelRegistry,
    /// State used to compose the G6b/G7 public router.
    pub state: Arc<GatewayState>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}
impl Running {
    /// Stops acceptance, cancels registered tunnels and drains both servers.
    pub async fn shutdown(self) {
        self.state.connections.shutdown();
        self.state.stop.cancel();
        self.registry.shutdown();
        let _ = tokio::time::timeout(
            wrapt_tunnel_api::timing::ACCESS_CHECK_TIMEOUT,
            self.state.connections.drained(),
        )
        .await;
        self.state.audit.shutdown();
        for mut task in self.tasks {
            if tokio::time::timeout(wrapt_tunnel_api::timing::ACCESS_CHECK_TIMEOUT, &mut task)
                .await
                .is_err()
            {
                task.abort();
                let _ = task.await;
            }
        }
    }
}

/// Loads the CA, creates an in-memory server identity and starts both listeners. Default
/// timings come from `wrapt-tunnel-api`; injection is intended for deterministic tests.
/// # Errors
/// Invalid settings/intervals, missing CA, certificate/client setup or listener bind failures.
pub async fn start(settings: Settings, timings: Timings) -> Result<Running, String> {
    settings.check()?;
    if timings.heartbeat_interval.is_zero()
        || timings.recheck_interval.is_zero()
        || timings.authorization_validity.is_zero()
    {
        return Err("tunnel intervals must be positive".into());
    }
    if timings.server_cert_validity.as_secs() == 0
        || timings.server_cert_renew_after.is_zero()
        || timings.server_cert_renew_after >= timings.server_cert_validity
    {
        return Err("server certificate renewal must be positive and before expiry".into());
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let ca =
        Arc::new(TunnelCa::load_dir(&settings.tunnel_ca_dir).map_err(|_| "cannot load tunnel CA")?);
    let dns = format!("tunnel.{}", settings.tunnel_domain);
    let server = tunnel::listener::server(&ca, &dns, timings)?;
    let core = CoreClient::new(&settings).map_err(|error| error.to_string())?;
    let previews = preview::Previews::new()?;
    // Finish every fallible setup step before spawning any long-lived worker.
    let public = TcpListener::bind(settings.public_listen)
        .await
        .map_err(|error| format!("cannot bind public listener: {error}"))?;
    let tunnel = TcpListener::bind(settings.tunnel_listen)
        .await
        .map_err(|error| format!("cannot bind tunnel listener: {error}"))?;
    let public_addr = public.local_addr().map_err(|error| error.to_string())?;
    let tunnel_addr = tunnel.local_addr().map_err(|error| error.to_string())?;
    let registry = TunnelRegistry::new(core.clone(), ca.clone(), timings);
    let stop = CancellationToken::new();
    let preview_task = previews.start(core.clone(), stop.clone());
    let connections = connections::ConnectionRegistry::new(core.clone(), timings);
    let maintenance = connections.clone();
    let maintenance_task = tokio::spawn(async move {
        maintenance.run().await;
    });
    let (audit, audit_task) = audit::AuditLog::start(core.clone());
    let state = Arc::new(GatewayState {
        settings: Arc::new(settings),
        tickets: TicketVerifier::new(core.clone()),
        core,
        tunnels: registry.clone(),
        connections,
        protocol: Arc::new(browser::ProtocolCounters::default()),
        presence: presence::Presence::default(),
        audit,
        previews,
        stop: stop.clone(),
    });
    let tunnel_task = tokio::spawn(tunnel::listener::run(
        tunnel,
        server,
        ca,
        dns,
        registry.clone(),
        timings,
        stop.clone(),
    ));
    let router = public::router(state.clone());
    let public_task = tokio::spawn(async move {
        if axum::serve(public, router)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
            .is_err()
        {
            tracing::error!("public listener failed");
        }
    });
    Ok(Running {
        public_addr,
        tunnel_addr,
        registry,
        state,
        tasks: vec![
            public_task,
            tunnel_task,
            maintenance_task,
            audit_task,
            preview_task,
        ],
    })
}

/// Current UTC timestamp, through the platform clock (ADR-0001).
#[must_use]
pub fn now() -> jiff::Timestamp {
    use wrapt_core::time::Clock;
    wrapt_core::time::SystemClock.now().as_jiff()
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
