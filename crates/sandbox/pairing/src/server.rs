//! The machine's pairing listener: `POST /wrapt-pairing/v1/hello` and `/join` (D2).
//!
//! Serve the router with `into_make_service_with_connect_info::<SocketAddr>()` so the
//! one-`hello`-per-second limit can key on the source address.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant, SystemTime},
};

use axum::{
    Extension, Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::json;

use crate::{
    handshake::{HelloRequest, JoinError, JoinRequest, Joined, MachineSession},
    key::MachineKey,
    metadata::Metadata,
};

/// Largest accepted JSON body.
const BODY_LIMIT: usize = 16 * 1024;

#[derive(Clone)]
struct Shared {
    session: Arc<Mutex<MachineSession>>,
    key: Arc<MachineKey>,
    metadata: Arc<dyn Fn() -> Metadata + Send + Sync>,
    on_joined: Arc<dyn Fn(Joined) + Send + Sync>,
    clock: Clock,
    hellos: Arc<Mutex<HashMap<IpAddr, Instant>>>,
    interval: Duration,
}

/// The time source (the library never reads the system clock itself).
pub type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// Builds the router. `metadata` is called per `join` (so capabilities are current);
/// `on_joined` receives the pairing the code just authorized; `clock` is the time source.
pub fn machine_router(
    session: Arc<Mutex<MachineSession>>,
    key: Arc<MachineKey>,
    metadata: impl Fn() -> Metadata + Send + Sync + 'static,
    on_joined: impl Fn(Joined) + Send + Sync + 'static,
    clock: impl Fn() -> SystemTime + Send + Sync + 'static,
) -> Router {
    machine_router_with_interval(
        session,
        key,
        metadata,
        on_joined,
        clock,
        Duration::from_secs(1),
    )
}

/// [`machine_router`] with another minimum interval between two `hello`s from one source.
pub fn machine_router_with_interval(
    session: Arc<Mutex<MachineSession>>,
    key: Arc<MachineKey>,
    metadata: impl Fn() -> Metadata + Send + Sync + 'static,
    on_joined: impl Fn(Joined) + Send + Sync + 'static,
    clock: impl Fn() -> SystemTime + Send + Sync + 'static,
    interval: Duration,
) -> Router {
    let shared = Shared {
        session,
        key,
        metadata: Arc::new(metadata),
        on_joined: Arc::new(on_joined),
        clock: Arc::new(clock),
        hellos: Arc::default(),
        interval,
    };
    Router::new()
        .route("/wrapt-pairing/v1/hello", post(hello))
        .route("/wrapt-pairing/v1/join", post(join))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(shared)
}

fn problem(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "code": code }))).into_response()
}

fn join_problem(e: &JoinError) -> Response {
    match e {
        JoinError::CodeInvalid => problem(StatusCode::FORBIDDEN, "code_invalid"),
        JoinError::WraptKeyMismatch => problem(StatusCode::FORBIDDEN, "wrapt_key_mismatch"),
        JoinError::CodeExpired => problem(StatusCode::FORBIDDEN, "code_expired"),
        JoinError::NoHandshake => problem(StatusCode::CONFLICT, "no_handshake"),
        JoinError::ProtocolMismatch => problem(StatusCode::BAD_REQUEST, "protocol_mismatch"),
        JoinError::Malformed => problem(StatusCode::BAD_REQUEST, "malformed"),
        JoinError::Randomness => problem(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

fn source(info: Option<Extension<ConnectInfo<SocketAddr>>>) -> IpAddr {
    info.map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |c| c.0.0.ip())
}

fn allow_hello(shared: &Shared, ip: IpAddr) -> bool {
    let mut seen = shared.hellos.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    if seen.len() > 1024 {
        let interval = shared.interval;
        seen.retain(|_, at| now.duration_since(*at) < interval);
    }
    if let Some(at) = seen.get(&ip)
        && now.duration_since(*at) < shared.interval
    {
        return false;
    }
    seen.insert(ip, now);
    true
}

async fn hello(
    State(shared): State<Shared>,
    info: Option<Extension<ConnectInfo<SocketAddr>>>,
    Json(req): Json<HelloRequest>,
) -> Response {
    if !allow_hello(&shared, source(info)) {
        return problem(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    }
    let result = shared
        .session
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .hello(&req, &shared.key, (shared.clock)());
    match result {
        Ok(resp) => Json(resp).into_response(),
        Err(e) => join_problem(&e),
    }
}

async fn join(State(shared): State<Shared>, Json(req): Json<JoinRequest>) -> Response {
    let worker = shared.clone();
    let result = tokio::task::spawn_blocking(move || {
        let metadata = (worker.metadata)();
        worker
            .session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .join(&req, &metadata, &worker.key, (worker.clock)())
    })
    .await;
    match result {
        Ok(Ok((resp, joined))) => {
            (shared.on_joined)(joined);
            Json(resp).into_response()
        }
        Ok(Err(e)) => join_problem(&e),
        Err(_) => problem(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}
