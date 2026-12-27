//! `wrapt-egress`: the sandbox egress tier (ADR-0055, AG3 plan). A CONNECT and plain-HTTP
//! forward proxy that allows only a sandbox's effective policy, and the injecting `mcp.` and
//! named routes that put the agent token (or a granted credential) on requests, so no Wrapt
//! token ever reaches the VM. It finds the sandbox by the connection's source address and learns
//! bindings, policies and sessions from the core's internal routes.
#![warn(missing_docs)]

pub mod body;
pub mod config;
pub mod core_client;
pub mod dial;
pub mod exchange;
pub mod http_util;
pub mod inject;
pub mod proxy;
pub mod records;
pub mod state;

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use jiff::Timestamp;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use wrapt_egress_api::AddressGuard;
use wrapt_egress_api::internal::{Channel, EgressRecord, Verdict};

pub use config::{EgressConfig, NamedRoute, RouteSettings, Settings};
pub use dial::{Resolve, SystemResolver};

use crate::core_client::{CoreClient, SessionOutcome};
use crate::records::{Flusher, RecordQueue, Recorder};
use crate::state::{SandboxEntry, State};

/// What the handlers share.
pub struct Ctx {
    /// The settings.
    pub settings: Settings,
    /// Bindings, policies, sessions and open exchanges.
    pub state: Arc<State>,
    /// The access log and records queue.
    pub recorder: Arc<Recorder>,
    /// The name resolver.
    pub resolver: Arc<dyn Resolve>,
    /// The address guard.
    pub guard: AddressGuard,
    /// The client of the injected upstreams (the core's `/mcp`, the named routes').
    pub http: reqwest::Client,
}

/// What the library needs besides settings; tests substitute both.
pub struct Deps {
    /// The address guard (`AddressGuard::new()` in production).
    pub guard: AddressGuard,
    /// The resolver ([`SystemResolver`] in production).
    pub resolver: Arc<dyn Resolve>,
}

impl Deps {
    /// The production dependencies.
    #[must_use]
    pub fn production() -> Self {
        Self {
            guard: AddressGuard::new(),
            resolver: Arc::new(SystemResolver),
        }
    }
}

/// The current instant, from the one allowed clock (ADR-0001).
pub(crate) fn now() -> Timestamp {
    use wrapt_core::time::Clock;
    wrapt_core::time::SystemClock.now().as_jiff()
}

/// The denial record for `entry`.
pub(crate) fn deny_record(
    entry: &SandboxEntry,
    channel: Channel,
    host: &str,
    port: u16,
    reason: &str,
) -> EgressRecord {
    EgressRecord {
        id: uuid::Uuid::now_v7().to_string(),
        grant_id: None,
        sandbox: entry.sandbox.clone(),
        subject: entry.subject.clone(),
        channel,
        host: host.to_owned(),
        port,
        decision: Verdict::Deny,
        reason: Some(reason.to_owned()),
        bytes_up: 0,
        bytes_down: 0,
        duration_ms: 0,
        at: now(),
    }
}

/// A running egress tier.
pub struct Running {
    /// Where the forward proxy listens.
    pub proxy_addr: SocketAddr,
    /// Where the injecting routes listen.
    pub inject_addr: SocketAddr,
    /// The shared state, for tests and diagnostics.
    pub state: Arc<State>,
    stop: CancellationToken,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Running {
    /// Stops accepting, stops the pollers, makes one last attempt to post queued records.
    pub async fn shutdown(self) {
        self.stop.cancel();
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// Starts the listeners and the background tasks.
///
/// # Errors
///
/// Invalid settings (the 5 s directory ceiling included), a listener that cannot bind, or an
/// HTTP client that cannot be built.
pub async fn start(settings: Settings, deps: Deps) -> Result<Running, String> {
    settings.check()?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    let core = CoreClient::new(&settings)?;
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(settings.connect_timeout())
        .build()
        .map_err(|e| format!("cannot build the HTTP client: {e}"))?;
    let proxy_listener = TcpListener::bind(settings.proxy_listen)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", settings.proxy_listen))?;
    let inject_listener = TcpListener::bind(settings.inject_listen)
        .await
        .map_err(|e| format!("cannot listen on {}: {e}", settings.inject_listen))?;
    let proxy_addr = proxy_listener.local_addr().map_err(|e| e.to_string())?;
    let inject_addr = inject_listener.local_addr().map_err(|e| e.to_string())?;

    let state = Arc::new(State::new());
    state.set_routes(
        settings
            .route_table()
            .into_iter()
            .map(|r| (r.host, r.credential)),
    );
    let queue = Arc::new(RecordQueue::new(settings.records_queue_capacity));
    let recorder = Arc::new(Recorder::new(queue.clone()));
    let flush_every = settings.records_flush();
    let directory_every = settings.directory_poll();
    let session_every = settings.session_poll();
    let ctx = Arc::new(Ctx {
        settings,
        state: state.clone(),
        recorder,
        resolver: deps.resolver,
        guard: deps.guard,
        http,
    });

    let stop = CancellationToken::new();
    let tasks = vec![
        tokio::spawn(accept_loop(
            proxy_listener,
            ctx.clone(),
            stop.clone(),
            |ctx, peer, req| Box::pin(proxy::serve(ctx, peer, req)),
            true,
        )),
        tokio::spawn(accept_loop(
            inject_listener,
            ctx.clone(),
            stop.clone(),
            |ctx, peer, req| Box::pin(inject::serve(ctx, peer, req)),
            false,
        )),
        tokio::spawn(directory_loop(
            core.clone(),
            state.clone(),
            directory_every,
            stop.clone(),
        )),
        tokio::spawn(session_loop(
            core.clone(),
            state.clone(),
            session_every,
            stop.clone(),
        )),
        tokio::spawn(Flusher::new(queue, core).run(flush_every, stop.clone())),
    ];
    Ok(Running {
        proxy_addr,
        inject_addr,
        state,
        stop,
        tasks,
    })
}

type Handler = fn(
    Arc<Ctx>,
    SocketAddr,
    http::Request<Incoming>,
) -> std::pin::Pin<
    Box<dyn Future<Output = Result<http::Response<body::RespBody>, Infallible>> + Send>,
>;

async fn accept_loop(
    listener: TcpListener,
    ctx: Arc<Ctx>,
    stop: CancellationToken,
    handler: Handler,
    upgrades: bool,
) {
    loop {
        let accepted = tokio::select! {
            () = stop.cancelled() => return,
            a = listener.accept() => a,
        };
        let Ok((stream, peer)) = accepted else {
            continue;
        };
        let ctx = ctx.clone();
        let stop = stop.clone();
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |req| handler(ctx.clone(), peer, req));
            let conn = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(stream), service);
            let result = if upgrades {
                tokio::select! {
                    r = conn.with_upgrades() => r,
                    () = stop.cancelled() => return,
                }
            } else {
                tokio::select! {
                    r = conn => r,
                    () = stop.cancelled() => return,
                }
            };
            let _ = result;
        });
    }
}

async fn directory_loop(
    core: CoreClient,
    state: Arc<State>,
    every: Duration,
    stop: CancellationToken,
) {
    loop {
        match core.directory().await {
            Some(directory) => state.apply_directory(directory),
            None => state.directory_failed(),
        }
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(every) => {}
        }
    }
}

async fn session_loop(
    core: CoreClient,
    state: Arc<State>,
    poll: Duration,
    stop: CancellationToken,
) {
    let retry = poll.min(Duration::from_secs(2));
    let tick = poll.min(Duration::from_millis(250));
    loop {
        for sandbox in state.sessions_due(poll, retry) {
            match core.session(&sandbox).await {
                SessionOutcome::Granted(session) => state.store_session(&sandbox, *session),
                SessionOutcome::NotFound => state.session_missing(&sandbox),
                SessionOutcome::Revoked => state.session_revoked(&sandbox),
                SessionOutcome::Failed => state.session_failed(&sandbox),
            }
        }
        tokio::select! {
            () = stop.cancelled() => return,
            () = state.wait_for_wake(tick) => {}
        }
    }
}
