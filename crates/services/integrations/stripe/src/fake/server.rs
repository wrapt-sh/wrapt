//! The fake Stripe server (DT7a D12): an `axum` router on `127.0.0.1:0` over the deterministic
//! [`Store`](super::store::Store), with fault scripts and a request log.

use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::response::Response;
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::fixtures::Fixtures;
use super::store::{ALL, ApiError, Store};
use crate::config::DEFAULT_API_VERSION;
use crate::resources::Resource;

/// The key the fake accepts unless the test sets another.
pub const DEFAULT_KEY: &str = "sk_test_dt7a_fake_key_0001";
/// The fixed clock of created objects: 2026-10-27T12:00:00Z.
pub const DEFAULT_CREATED_AT: i64 = 1_793_102_400;

/// How to start the fake.
#[derive(Debug, Clone)]
pub struct FakeConfig {
    /// The bearer token the fake accepts.
    pub key: String,
    /// The `created` of objects the fake creates (its fixed clock), Unix seconds.
    pub created_at: i64,
    /// Load the acacia fixtures into the store (otherwise it starts empty).
    pub fixtures: bool,
}

impl Default for FakeConfig {
    fn default() -> Self {
        Self {
            key: DEFAULT_KEY.to_owned(),
            created_at: DEFAULT_CREATED_AT,
            fixtures: true,
        }
    }
}

/// One scripted failure, consumed by the next request whose path starts with the script's prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// 429 with `Retry-After` (whole seconds, rounded up) and `Stripe-Rate-Limited-Reason`.
    RateLimited {
        /// The `Stripe-Rate-Limited-Reason` header.
        reason: String,
        /// The `Retry-After` header.
        retry_after: Duration,
    },
    /// An error answer with this status (500, 503, 409, ...).
    ServerError(u16),
    /// A 500 with `Stripe-Should-Retry` set to this.
    ShouldRetry(bool),
    /// The connection is closed in the middle of the answer.
    Drop,
}

/// One request as the fake saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRecord {
    /// `GET`, `POST`, ...
    pub method: String,
    /// The path, without the query.
    pub path: String,
    /// The decoded query, in order.
    pub query: Vec<(String, String)>,
    /// The `Stripe-Version` request header.
    pub stripe_version: Option<String>,
    /// The `Idempotency-Key` request header.
    pub idempotency_key: Option<String>,
    /// Whether the bearer token was the fake's key.
    pub authorized: bool,
}

struct Inner {
    store: Store,
    faults: Vec<(String, VecDeque<Fault>)>,
    log: Vec<RequestRecord>,
    requests: u64,
}

struct Shared {
    key: String,
    created_at: i64,
    inner: Mutex<Inner>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A running fake Stripe. The server stops when this is dropped.
pub struct FakeStripe {
    shared: Arc<Shared>,
    base_url: String,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

impl std::fmt::Debug for FakeStripe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeStripe")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl FakeStripe {
    /// Starts the fake on a free loopback port.
    ///
    /// # Panics
    /// If no loopback port can be bound.
    #[allow(clippy::expect_used)]
    pub async fn start(config: FakeConfig) -> Self {
        let store = if config.fixtures {
            Store::from_fixtures(&Fixtures::acacia())
        } else {
            Store::default()
        };
        let shared = Arc::new(Shared {
            key: config.key,
            created_at: config.created_at,
            inner: Mutex::new(Inner {
                store,
                faults: Vec::new(),
                log: Vec::new(),
                requests: 0,
            }),
        });
        let app = Router::new().fallback(handle).with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback port");
        let addr = listener.local_addr().expect("local address");
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async move {
                    let _ = stopped.await;
                })
                .await;
        });
        Self {
            shared,
            base_url: format!("http://{addr}"),
            stop: Some(stop),
            task,
        }
    }

    /// The server's address, `http://127.0.0.1:<port>` (no trailing slash).
    #[must_use]
    pub fn base_url(&self) -> String {
        self.base_url.clone()
    }

    /// The bearer token the fake accepts.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.shared.key
    }

    /// Queues `faults` for requests whose path starts with `path_prefix`; they are consumed one
    /// per matching request, in order, after the ones already queued for that prefix.
    pub fn inject(&self, path_prefix: &str, faults: Vec<Fault>) {
        let mut inner = self.shared.lock();
        if let Some((_, queue)) = inner.faults.iter_mut().find(|(p, _)| p == path_prefix) {
            queue.extend(faults);
        } else {
            inner.faults.push((path_prefix.to_owned(), faults.into()));
        }
    }

    /// Every request so far, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<RequestRecord> {
        self.shared.lock().log.clone()
    }

    /// Adds an object to the store (replacing one with the same id).
    pub fn insert(&self, resource: Resource, object: Value) {
        self.shared.lock().store.insert(resource, object);
    }

    /// Sets the ordered line sequence of invoice `invoice_id`; the invoice's embedded page and
    /// its `/lines` pages are slices of it.
    pub fn set_invoice_lines(&self, invoice_id: &str, lines: Vec<Value>) {
        self.shared.lock().store.set_lines(invoice_id, lines);
    }

    /// The ids of `resource` in the order a list serves them.
    #[must_use]
    pub fn ids(&self, resource: Resource) -> Vec<String> {
        self.shared.lock().store.ids(resource)
    }
}

impl Drop for FakeStripe {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.task.abort();
    }
}

// ---------------------------------------------------------------------------------------------

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

struct Meta {
    version: String,
    request_id: String,
}

fn respond(meta: &Meta, status: u16, body: Bytes, extra: &[(&'static str, String)]) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() =
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let h = response.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    if let Ok(v) = HeaderValue::from_str(&meta.version) {
        h.insert("stripe-version", v);
    }
    if let Ok(v) = HeaderValue::from_str(&meta.request_id) {
        h.insert("request-id", v);
    }
    for (k, v) in extra {
        if let Ok(v) = HeaderValue::from_str(v) {
            h.insert(*k, v);
        }
    }
    response
}

fn json_response(meta: &Meta, status: u16, value: &Value) -> Response {
    let body = serde_json::to_vec(value).unwrap_or_default();
    respond(meta, status, Bytes::from(body), &[])
}

fn error_response(meta: &Meta, e: &ApiError) -> Response {
    json_response(meta, e.status, &e.body())
}

fn fault_response(meta: &Meta, fault: &Fault) -> Response {
    match fault {
        Fault::RateLimited {
            reason,
            retry_after,
        } => {
            let secs = retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0);
            let body = json!({"error": {"code": "rate_limit", "message": "Request rate limit exceeded.", "type": "invalid_request_error"}});
            let mut r = json_response(meta, 429, &body);
            if let Ok(v) = HeaderValue::from_str(&secs.to_string()) {
                r.headers_mut().insert(header::RETRY_AFTER, v);
            }
            if let Ok(v) = HeaderValue::from_str(reason) {
                r.headers_mut().insert("stripe-rate-limited-reason", v);
            }
            r
        }
        Fault::ServerError(status) => {
            let body = if *status >= 500 {
                json!({"error": {"message": "An unknown error occurred.", "type": "api_error"}})
            } else {
                json!({"error": {"code": "lock_timeout", "message": "The object is locked by another request.", "type": "invalid_request_error"}})
            };
            json_response(meta, *status, &body)
        }
        Fault::ShouldRetry(retry) => {
            let body =
                json!({"error": {"message": "An unknown error occurred.", "type": "api_error"}});
            let mut r = json_response(meta, 500, &body);
            r.headers_mut().insert(
                "stripe-should-retry",
                HeaderValue::from_static(if *retry { "true" } else { "false" }),
            );
            r
        }
        Fault::Drop => {
            // A body that fails after the head: the server aborts the connection.
            let broken = futures_util::stream::once(async {
                Err::<Bytes, io::Error>(io::Error::new(io::ErrorKind::ConnectionAborted, "dropped"))
            });
            let mut r = Response::new(Body::from_stream(broken));
            r.headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from_static("1024"));
            r
        }
    }
}

fn parse_pairs(raw: &[u8]) -> Vec<(String, String)> {
    form_urlencoded::parse(raw)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let path = parts.uri.path().to_owned();
    let query = parse_pairs(parts.uri.query().unwrap_or_default().as_bytes());
    let authorized = header_text(&parts.headers, "authorization").as_deref()
        == Some(format!("Bearer {}", shared.key).as_str());
    let record = RequestRecord {
        method: parts.method.as_str().to_owned(),
        path: path.clone(),
        query: query.clone(),
        stripe_version: header_text(&parts.headers, "stripe-version"),
        idempotency_key: header_text(&parts.headers, "idempotency-key"),
        authorized,
    };
    let meta;
    let fault;
    {
        let mut inner = shared.lock();
        inner.requests += 1;
        meta = Meta {
            version: record
                .stripe_version
                .clone()
                .unwrap_or_else(|| DEFAULT_API_VERSION.to_owned()),
            request_id: format!("req_DT7aFake{:06}", inner.requests),
        };
        inner.log.push(record.clone());
        fault = inner
            .faults
            .iter_mut()
            .find(|(prefix, queue)| path.starts_with(prefix.as_str()) && !queue.is_empty())
            .and_then(|(_, queue)| queue.pop_front());
    }
    if let Some(fault) = fault {
        return fault_response(&meta, &fault);
    }
    if !authorized {
        let e = ApiError {
            status: 401,
            kind: "invalid_request_error",
            code: None,
            param: None,
            message: "Invalid API Key provided.".to_owned(),
        };
        return error_response(&meta, &e);
    }
    let form = match to_bytes(body).await {
        Some(b) => b,
        None => Bytes::new(),
    };
    route(&shared, &meta, &parts.method, &path, &query, &record, &form)
}

async fn to_bytes(body: Body) -> Option<Bytes> {
    axum::body::to_bytes(body, 1 << 20).await.ok()
}

fn route(
    shared: &Shared,
    meta: &Meta,
    method: &Method,
    path: &str,
    query: &[(String, String)],
    record: &RequestRecord,
    body: &[u8],
) -> Response {
    let not_found = || {
        error_response(
            meta,
            &ApiError {
                status: 404,
                kind: "invalid_request_error",
                code: Some("resource_missing"),
                param: None,
                message: "Unrecognized request URL.".to_owned(),
            },
        )
    };
    if method == Method::POST {
        if path != "/v1/customers" {
            return not_found();
        }
        let form = parse_pairs(body);
        let created = shared.lock().store.create_customer(
            &form,
            record.idempotency_key.as_deref(),
            shared.created_at,
        );
        return match created {
            Ok(c) => {
                let extra: &[(&'static str, String)] = if c.replayed {
                    &[("idempotent-replayed", "true".to_owned())]
                } else {
                    &[]
                };
                respond(meta, 200, c.body, extra)
            }
            Err(e) => error_response(meta, &e),
        };
    }
    if method != Method::GET {
        return not_found();
    }
    let inner = shared.lock();
    let result = if let Some(id) = path
        .strip_prefix("/v1/invoices/")
        .and_then(|rest| rest.strip_suffix("/lines"))
        .filter(|id| !id.is_empty() && !id.contains('/'))
    {
        inner.store.invoice_lines(id, query)
    } else if let Some(resource) = ALL.iter().copied().find(|r| r.list_path() == path) {
        inner.store.list(resource, query)
    } else if let Some((resource, id)) = ALL.iter().copied().find_map(|r| {
        path.strip_prefix(r.list_path())
            .and_then(|rest| rest.strip_prefix('/'))
            .filter(|id| !id.is_empty() && !id.contains('/'))
            .map(|id| (r, id))
    }) {
        inner.store.retrieve(resource, id, query)
    } else {
        drop(inner);
        return not_found();
    };
    drop(inner);
    match result {
        Ok(v) => json_response(meta, 200, &v),
        Err(e) => error_response(meta, &e),
    }
}
