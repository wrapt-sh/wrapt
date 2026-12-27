//! Shared helpers for the integration tests: a captured `tracing` subscriber, request builders
//! and response readers. Everything here uses fictional values.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, header};
use axum::response::Response;
use serde_json::Value;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};
use uuid::Uuid;
use wrapt_core::Ctx as CoreCtx;
use wrapt_core::actor::Actor;
use wrapt_core::auth::{Authenticated, Listener};
use wrapt_core::id::UserId;
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{HttpApp, HttpConfig, HttpContext, RouteTable, layers};
use wrapt_testkit::manual_clock;

pub mod graph;
pub mod query;
pub mod spec;

pub const ORIGIN: &str = "https://wrapt.example";

/// One captured event or span: name or message plus its fields rendered as text.
#[derive(Debug, Clone, Default)]
pub struct Record_ {
    pub name: String,
    pub level: String,
    pub fields: HashMap<String, String>,
}

#[derive(Default)]
struct FieldMap(HashMap<String, String>);

impl Visit for FieldMap {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }
}

#[derive(Clone, Default)]
pub struct Capture {
    events: Arc<Mutex<Vec<Record_>>>,
    spans: Arc<Mutex<HashMap<u64, Record_>>>,
}

impl Capture {
    pub fn events(&self) -> Vec<Record_> {
        self.events.lock().unwrap().clone()
    }

    pub fn spans(&self) -> Vec<Record_> {
        self.spans.lock().unwrap().values().cloned().collect()
    }

    /// Every captured event and span as one string, for "this text never appears" assertions.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for r in self.events().iter().chain(self.spans().iter()) {
            let _ = writeln!(out, "{r:?}");
        }
        out
    }
}

impl<S: Subscriber> Layer<S> for Capture {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut v = FieldMap::default();
        event.record(&mut v);
        self.events.lock().unwrap().push(Record_ {
            name: event.metadata().name().to_owned(),
            level: event.metadata().level().to_string(),
            fields: v.0,
        });
    }

    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _ctx: Context<'_, S>) {
        let mut v = FieldMap::default();
        attrs.record(&mut v);
        self.spans.lock().unwrap().insert(
            id.into_u64(),
            Record_ {
                name: attrs.metadata().name().to_owned(),
                level: attrs.metadata().level().to_string(),
                fields: v.0,
            },
        );
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _ctx: Context<'_, S>) {
        let mut v = FieldMap::default();
        values.record(&mut v);
        if let Some(s) = self.spans.lock().unwrap().get_mut(&id.into_u64()) {
            s.fields.extend(v.0);
        }
    }
}

/// Installs a capturing subscriber for the current thread until the guard drops.
pub fn capture() -> (Capture, tracing::subscriber::DefaultGuard) {
    let cap = Capture::default();
    let sub = Registry::default().with(cap.clone());
    (cap, tracing::subscriber::set_default(sub))
}

pub fn user_actor() -> Actor {
    Actor::User {
        user_id: UserId::new(),
    }
}

/// The principal an actor stands for: the actor's user as a member, with the agent scope of an
/// `Actor::Agent` so that `Authenticated::actor` derives the same actor back.
pub fn principal_of(actor: &Actor, kind: PrincipalKind) -> Principal {
    let principal = Principal::new(actor.user_id(), Role::Member, kind);
    match actor {
        Actor::Agent { agent, .. } if kind == PrincipalKind::Agent => {
            principal.with_agent(AgentScope::new(
                agent.grant_id,
                agent.reference.clone(),
                "2026-10-24T10:00:00Z".parse().unwrap(),
            ))
        }
        _ => principal,
    }
}

/// An authenticated caller for `principal`, with a fresh credential id.
pub fn authenticated_principal(principal: Principal, fingerprint: &str) -> Authenticated {
    let csrf_token =
        (principal.kind == PrincipalKind::Session).then(|| "csrf-fictional-1".to_owned());
    Authenticated {
        principal: Arc::new(principal),
        credential_id: Uuid::now_v7(),
        access_fingerprint: fingerprint.to_owned(),
        csrf_token,
    }
}

/// An authenticated caller for `actor` authenticated as `kind`.
pub fn authenticated_as(actor: &Actor, kind: PrincipalKind, fingerprint: &str) -> Authenticated {
    authenticated_principal(principal_of(actor, kind), fingerprint)
}

pub fn authenticated(kind: PrincipalKind) -> Authenticated {
    authenticated_as(&user_actor(), kind, "fp-fictional")
}

pub struct Wrapt {
    pub app: HttpApp,
    pub auth: Arc<StaticAuthenticator>,
    pub clock: Arc<wrapt_core::time::ManualClock>,
    pub cx: Arc<HttpContext>,
}

pub fn config() -> HttpConfig {
    HttpConfig::new(ORIGIN)
}

/// Builds the layered app for `router` with a fresh `StaticAuthenticator`.
pub fn wrapt(router: axum::Router) -> Wrapt {
    wrapt_with(router, config(), StaticAuthenticator::new())
}

pub fn wrapt_with(router: axum::Router, config: HttpConfig, auth: StaticAuthenticator) -> Wrapt {
    wrapt_with_routes(router, &RouteTable::new(), config, auth)
}

/// Builds the layered app for `router` with the `RouteTable` an `ApiRouter` produced.
pub fn wrapt_routes(router: axum::Router, routes: &RouteTable) -> Wrapt {
    wrapt_with_routes(router, routes, config(), StaticAuthenticator::new())
}

pub fn wrapt_with_routes(
    router: axum::Router,
    routes: &RouteTable,
    config: HttpConfig,
    auth: StaticAuthenticator,
) -> Wrapt {
    wrapt_cx(router, routes, config, auth, |cx| cx)
}

/// Like [`wrapt_with_routes`], with `customize` applied to the `HttpContext` before it is
/// shared (idempotency storage, a fake rate-limit clock).
pub fn wrapt_cx(
    router: axum::Router,
    routes: &RouteTable,
    config: HttpConfig,
    auth: StaticAuthenticator,
    customize: impl FnOnce(HttpContext) -> HttpContext,
) -> Wrapt {
    let auth = Arc::new(auth);
    let clock = manual_clock();
    let cx = customize(
        HttpContext::new(config, auth.clone(), clock.clone() as Arc<dyn Clock>)
            .panic_on_late_render(true),
    );
    let cx = Arc::new(cx);
    let app = layers::apply(router, routes, cx.clone());
    Wrapt {
        app,
        auth,
        clock,
        cx,
    }
}

pub fn get(path: &str) -> Request<Body> {
    Request::builder().uri(path).body(Body::empty()).unwrap()
}

pub fn json_request(method: &str, path: &str, body: &Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

pub async fn body_bytes(res: Response) -> bytes::Bytes {
    http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes()
}

pub async fn body_json(res: Response) -> Value {
    let bytes = body_bytes(res).await;
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "not JSON ({e}): {}",
            String::from_utf8_lossy(&bytes[..bytes.len().min(300)])
        )
    })
}

pub fn assert_problem(status: u16, code: &str, res: &Response) {
    assert_eq!(res.status().as_u16(), status, "status");
    assert_eq!(
        res.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/problem+json",
        "content type of a {code} problem"
    );
    assert!(
        res.headers().contains_key("x-request-id"),
        "X-Request-Id on a {code} problem"
    );
    let _ = code;
}

/// A core context for service calls in tests.
pub fn core_ctx() -> CoreCtx {
    let actor = user_actor();
    let principal = principal_of(&actor, PrincipalKind::Session);
    CoreCtx::builder(actor, principal, manual_clock())
        .build()
        .unwrap()
}

pub const PUBLIC: Listener = Listener::Public;

/// Sends `req` through the app.
pub async fn send(app: &HttpApp, req: Request<Body>) -> Response {
    tower::ServiceExt::oneshot(app.clone(), req).await.unwrap()
}

pub fn header_str<'a>(res: &'a Response, name: &str) -> &'a str {
    res.headers()
        .get(name)
        .unwrap_or_else(|| panic!("no {name} header"))
        .to_str()
        .unwrap()
}
