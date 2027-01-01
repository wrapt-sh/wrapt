//! T11: idempotency keys, guarded replays and the key store (plan D10). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use bytes::Bytes;
use jiff::SignedDuration;
use rstest::rstest;
use serde_json::{Value, json};
use sqlx::Row;
use support::{
    Wrapt, authenticated_as, body_bytes, body_json, config, get as get_request, header_str, send,
    user_actor, wrapt_cx,
};
use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::auth::Authenticated;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::PrincipalKind;
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, Version};
use wrapt_http::idempotency::{
    ClaimAdmission, ClaimAdmitter, KeptAnswer, NotAdmitted, OmitStoredBody, ReplayGuard,
    StoredOutcome, purge_expired,
};
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{ApiError, HttpContext, IdempotencyKey, IfNoneMatch, RouteTable, Versioned};
use wrapt_testkit::TestDb;

const KEY: &str = "idem-key-0001";
const RES: Uuid = Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0001);
const MIB: usize = 1024 * 1024;

fn v(n: i64) -> Version {
    Version::try_from(n).unwrap()
}

// --- the test application ---

#[derive(Default)]
struct St {
    calls: AtomicUsize,
    entered: Notify,
    release: Notify,
}

type Shared = Arc<St>;

fn counted(s: &Shared) -> usize {
    s.calls.fetch_add(1, Ordering::SeqCst)
}

async fn create(State(s): State<Shared>) -> Response {
    counted(&s);
    Versioned::new(v(1), json!({"key": "W-1", "title": "Brass hinge"}))
        .resource(RES)
        .created("/w/W-1")
}

async fn amend(State(s): State<Shared>) -> Response {
    counted(&s);
    Versioned::new(v(2), json!({"key": "W-1", "title": "Brass hinge v2"}))
        .resource(RES)
        .respond(&IfNoneMatch::default())
}

async fn plain(State(s): State<Shared>) -> Response {
    counted(&s);
    (StatusCode::CREATED, axum::Json(json!({"ok": true}))).into_response()
}

/// A response that must never be kept: the way a handler marks a body that carries a secret.
async fn secret(State(s): State<Shared>) -> Response {
    counted(&s);
    let mut res = (
        StatusCode::CREATED,
        axum::Json(json!({"token": "hrn_pat_fictional"})),
    )
        .into_response();
    res.extensions_mut().insert(OmitStoredBody);
    res
}

/// The answer to an earlier request that never reached this layer.
async fn kept(State(s): State<Shared>) -> Response {
    let mut res = create(State(s)).await;
    res.extensions_mut().insert(KeptAnswer);
    res
}

/// A guard's refusal: the first call is refused before "the handler ran" and marked `NotAdmitted`;
/// later calls succeed (the reason for the refusal is gone).
async fn gate(State(s): State<Shared>) -> Response {
    if counted(&s) == 0 {
        let mut res = (
            StatusCode::FORBIDDEN,
            axum::Json(json!({"code": "forbidden", "detail": "not yet"})),
        )
            .into_response();
        res.extensions_mut().insert(NotAdmitted);
        return res;
    }
    (StatusCode::CREATED, axum::Json(json!({"ok": true}))).into_response()
}

/// The same refusal without the mark: stored like any other non-5xx answer.
async fn gate_unmarked(State(s): State<Shared>) -> Response {
    if counted(&s) == 0 {
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({"code": "forbidden", "detail": "not yet"})),
        )
            .into_response();
    }
    (StatusCode::CREATED, axum::Json(json!({"ok": true}))).into_response()
}

async fn invalid(State(s): State<Shared>) -> ApiError {
    counted(&s);
    ApiError::from_code(ErrorCode::ValidationFailed).with_detail("Title is required.")
}

async fn stale(State(s): State<Shared>) -> ApiError {
    counted(&s);
    ApiError::from_code(ErrorCode::VersionConflict)
        .with_current(RES, json!({"title": "Brass hinge"}))
}

async fn boom(State(s): State<Shared>) -> ApiError {
    counted(&s);
    ApiError::from_code(ErrorCode::Internal)
}

async fn limited(State(s): State<Shared>) -> ApiError {
    counted(&s);
    ApiError::from_code(ErrorCode::RateLimited)
}

async fn big(State(s): State<Shared>) -> Response {
    counted(&s);
    Versioned::new(v(1), json!({"blob": "x".repeat(MIB + MIB / 2)}))
        .resource(RES)
        .created("/w/W-9")
}

async fn query(State(s): State<Shared>) -> axum::Json<Value> {
    counted(&s);
    axum::Json(json!({"items": []}))
}

async fn list(State(s): State<Shared>) -> axum::Json<Value> {
    counted(&s);
    axum::Json(json!({"items": []}))
}

/// The first call waits until the test releases it; later calls answer at once.
async fn slow(State(s): State<Shared>) -> Response {
    let n = counted(&s);
    let who = if n == 0 {
        s.entered.notify_one();
        s.release.notified().await;
        "first"
    } else {
        "second"
    };
    (StatusCode::CREATED, axum::Json(json!({"who": who}))).into_response()
}

/// Never answers: the handler timeout cancels it.
async fn hang(State(s): State<Shared>) -> Response {
    counted(&s);
    std::future::pending::<Response>().await
}

async fn echo(IdempotencyKey(key): IdempotencyKey) -> axum::Json<Value> {
    axum::Json(json!({"key": key}))
}

fn router(s: &Shared) -> Router {
    Router::new()
        .route("/w", post(create).patch(amend).get(list))
        .route("/w:query", post(query))
        .route("/plain", post(plain))
        .route("/kept", post(kept))
        .route("/gate", post(gate))
        .route("/gate-unmarked", post(gate_unmarked))
        .route("/secret", post(secret))
        .route("/invalid", post(invalid))
        .route("/stale", post(stale))
        .route("/boom", post(boom))
        .route("/limited", post(limited))
        .route("/big", post(big))
        .route("/slow", post(slow))
        .route("/hang", post(hang))
        .route("/echo", post(echo))
        .route("/api/v1/auth/token", post(plain))
        .with_state(s.clone())
}

// --- callers ---

fn agent_actor() -> Actor {
    Actor::Agent {
        user_id: UserId::new(),
        agent: AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse::<Ref>().unwrap(),
            grant_id: GrantId::new(),
            provider: "claude_code".to_owned(),
        },
    }
}

fn caller(actor: &Actor, kind: PrincipalKind, fingerprint: &str) -> Authenticated {
    authenticated_as(actor, kind, fingerprint)
}

// --- the replay guard ---

#[derive(Clone, Copy)]
enum Mode {
    Allow,
    Refuse,
    Fail,
}

struct TestGuard {
    mode: Mutex<Mode>,
    seen: Mutex<Vec<StoredOutcome>>,
}

impl TestGuard {
    fn new(mode: Mode) -> Arc<Self> {
        Arc::new(Self {
            mode: Mutex::new(mode),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn seen(&self) -> Vec<StoredOutcome> {
        self.seen.lock().unwrap().clone()
    }
}

impl ReplayGuard for TestGuard {
    fn may_replay<'a>(
        &'a self,
        _current: &'a Authenticated,
        stored: &'a StoredOutcome,
    ) -> Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>> {
        self.seen.lock().unwrap().push(stored.clone());
        let mode = *self.mode.lock().unwrap();
        Box::pin(async move {
            match mode {
                Mode::Allow => Ok(true),
                Mode::Refuse => Ok(false),
                Mode::Fail => Err(ApiError::from_code(ErrorCode::Internal)),
            }
        })
    }
}

// --- the fixture ---

struct Fx {
    h: Wrapt,
    db: TestDb,
    st: Shared,
    guard: Option<Arc<TestGuard>>,
}

impl Fx {
    fn calls(&self) -> usize {
        self.st.calls.load(Ordering::SeqCst)
    }

    async fn rows(&self) -> Vec<sqlx::postgres::PgRow> {
        sqlx::query(
            "SELECT principal_id, key, state, status::int4 AS status, attempt, \
             response, resource_ids, created_at, expires_at \
             FROM api.idempotency ORDER BY created_at, key",
        )
        .fetch_all(self.db.admin())
        .await
        .unwrap()
    }

    async fn row_count(&self) -> usize {
        self.rows().await.len()
    }

    async fn send(&self, req: Request<Body>) -> Response {
        send(&self.h.app, req).await
    }
}

/// The app with idempotency storage, `guard` (if any) and these bearer tokens.
async fn fx_with(guard: Option<Mode>, tokens: Vec<(&str, Authenticated)>) -> Fx {
    let db = TestDb::new().await.unwrap();
    let st: Shared = Arc::default();
    let mut auth = StaticAuthenticator::new();
    for (token, who) in tokens {
        auth = auth.with_token(token, who);
    }
    let guard = guard.map(TestGuard::new);
    let dyn_guard = guard.clone().map(|g| g as Arc<dyn ReplayGuard>);
    let handle = db.db().clone();
    let h = wrapt_cx(
        router(&st),
        &RouteTable::new(),
        config(),
        auth,
        move |cx: HttpContext| cx.with_idempotency(handle, dyn_guard),
    );
    Fx { h, db, st, guard }
}

/// One PAT user, `pat-1`, and a guard in `mode`.
async fn fx(mode: Option<Mode>) -> Fx {
    fx_with(
        mode,
        vec![(
            "pat-1",
            caller(&user_actor(), PrincipalKind::Pat, "fp-fictional"),
        )],
    )
    .await
}

fn req(method: &str, path: &str, token: &str, key: Option<&str>, body: &Value) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(key) = key {
        b = b.header("idempotency-key", key);
    }
    b.body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

fn create_req(key: Option<&str>) -> Request<Body> {
    req("POST", "/w", "pat-1", key, &json!({"title": "Brass hinge"}))
}

fn assert_refused_replay(res: &Response, completed_status: u16) {
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert!(!res.headers().contains_key(header::ETAG));
    assert!(!res.headers().contains_key(header::LOCATION));
    assert!(!res.headers().contains_key("idempotent-replayed"));
    let _ = completed_status;
}

async fn assert_refused(res: Response, completed_status: u16) {
    assert_refused_replay(&res, completed_status);
    let body = body_json(res).await;
    assert_eq!(body["code"], "conflict");
    assert_eq!(body["completed_status"], completed_status);
    assert!(body.get("title").is_some_and(|t| t == "Conflict"));
    let text = body.to_string();
    assert!(
        !text.contains("Brass hinge"),
        "stored content leaked: {text}"
    );
    assert!(!text.contains("W-1"), "stored content leaked: {text}");
}

// --- store and replay ---

#[tokio::test]
async fn the_first_call_executes_and_stores_the_outcome() {
    let f = fx(Some(Mode::Allow)).await;
    let res = f.send(create_req(Some(KEY))).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert!(!res.headers().contains_key("idempotent-replayed"));
    assert_eq!(f.calls(), 1);

    let rows = f.rows().await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.get::<String, _>("key"), KEY);
    assert_eq!(row.get::<String, _>("state"), "completed");
    assert_eq!(row.get::<i32, _>("status"), 201);
    assert_eq!(row.get::<Vec<Uuid>, _>("resource_ids"), vec![RES]);
    let stored: Value = row.get("response");
    assert_eq!(stored["omitted"], false);
    assert_eq!(stored["body"]["title"], "Brass hinge");
    assert_eq!(stored["headers"]["etag"], "\"1\"");
    assert_eq!(stored["headers"]["location"], "/w/W-1");
    let created: Timestamp = row.get("created_at");
    let expires: Timestamp = row.get("expires_at");
    assert_eq!(
        expires.as_jiff().as_second() - created.as_jiff().as_second(),
        24 * 3600
    );
    assert_eq!(created, wrapt_core::time::Clock::now(&*f.h.clock));
}

#[tokio::test]
async fn the_same_key_and_body_replay_the_stored_response() {
    let f = fx(Some(Mode::Allow)).await;
    let first = f.send(create_req(Some(KEY))).await;
    let first_body = body_json(first).await;

    let res = f.send(create_req(Some(KEY))).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert_eq!(header_str(&res, "idempotent-replayed"), "true");
    assert_eq!(header_str(&res, "etag"), "\"1\"");
    assert_eq!(header_str(&res, "location"), "/w/W-1");
    assert!(header_str(&res, "content-type").starts_with("application/json"));
    assert_eq!(body_json(res).await, first_body);
    assert_eq!(f.calls(), 1, "the handler is not called again");

    let seen = f.guard.as_ref().unwrap().seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "POST");
    assert_eq!(seen[0].path, "/w");
    assert_eq!(seen[0].status, 201);
    assert_eq!(seen[0].resource_ids, vec![RES]);
}

#[tokio::test]
async fn patch_with_a_key_replays() {
    let f = fx(Some(Mode::Allow)).await;
    let body = json!({"title": "Brass hinge v2"});
    let first = f.send(req("PATCH", "/w", "pat-1", Some(KEY), &body)).await;
    assert_eq!(first.status(), StatusCode::OK);
    let res = f.send(req("PATCH", "/w", "pat-1", Some(KEY), &body)).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(header_str(&res, "idempotent-replayed"), "true");
    assert_eq!(header_str(&res, "etag"), "\"2\"");
    assert_eq!(f.calls(), 1);
}

#[tokio::test]
async fn a_changed_access_fingerprint_refuses_the_replay() {
    let credential = Uuid::now_v7();
    let actor = user_actor();
    let make = |fp: &str| Authenticated {
        credential_id: credential,
        ..authenticated_as(&actor, PrincipalKind::Pat, fp)
    };
    let f = fx_with(
        Some(Mode::Allow),
        vec![("pat-a", make("fp-before")), ("pat-b", make("fp-after"))],
    )
    .await;
    let body = json!({"title": "Brass hinge"});
    let first = f.send(req("POST", "/w", "pat-a", Some(KEY), &body)).await;
    assert_eq!(first.status(), StatusCode::CREATED);

    let res = f.send(req("POST", "/w", "pat-b", Some(KEY), &body)).await;
    assert_refused(res, 201).await;
    assert_eq!(f.calls(), 1, "no handler call");
    assert!(
        f.guard.as_ref().unwrap().seen().is_empty(),
        "the guard is asked only after the fingerprint matched"
    );
}

#[rstest]
#[case::refusing_guard(Some(Mode::Refuse))]
#[case::failing_guard(Some(Mode::Fail))]
#[case::no_guard(None)]
#[tokio::test]
async fn without_a_guard_that_allows_content_is_not_replayed(#[case] mode: Option<Mode>) {
    let f = fx(mode).await;
    let first = f.send(create_req(Some(KEY))).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let res = f.send(create_req(Some(KEY))).await;
    assert_refused(res, 201).await;
    assert_eq!(f.calls(), 1);
}

#[tokio::test]
async fn a_2xx_json_body_without_declared_resources_is_never_replayed_with_content() {
    let f = fx(Some(Mode::Allow)).await;
    let body = json!({"x": 1});
    let first = f
        .send(req("POST", "/plain", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let res = f
        .send(req("POST", "/plain", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let problem = body_json(res).await;
    assert_eq!(problem["code"], "conflict");
    assert_eq!(problem["completed_status"], 201);
    assert!(problem.get("ok").is_none());
    assert_eq!(f.calls(), 1);
}

#[tokio::test]
async fn a_problem_without_current_replays_with_no_guard() {
    let f = fx(None).await;
    let body = json!({"x": 1});
    let first = f
        .send(req("POST", "/invalid", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(first.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let res = f
        .send(req("POST", "/invalid", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(header_str(&res, "idempotent-replayed"), "true");
    assert_eq!(header_str(&res, "content-type"), "application/problem+json");
    let problem = body_json(res).await;
    assert_eq!(problem["code"], "validation_failed");
    assert_eq!(problem["detail"], "Title is required.");
    assert_eq!(f.calls(), 1);
}

#[tokio::test]
async fn a_replayed_problem_carries_the_replaying_requests_identity() {
    let f = fx(None).await;
    let body = json!({"x": 1});
    let original = Uuid::now_v7();
    let mut first = req("POST", "/invalid", "pat-1", Some(KEY), &body);
    first
        .headers_mut()
        .insert("x-request-id", original.to_string().parse().unwrap());
    let first = f.send(first).await;
    let first = body_json(first).await;
    assert_eq!(first["request_id"], original.to_string());

    let replay_id = Uuid::now_v7();
    let mut again = req("POST", "/invalid", "pat-1", Some(KEY), &body);
    again
        .headers_mut()
        .insert("x-request-id", replay_id.to_string().parse().unwrap());
    let res = f.send(again).await;
    assert_eq!(header_str(&res, "x-request-id"), replay_id.to_string());
    let problem = body_json(res).await;
    assert_eq!(problem["request_id"], replay_id.to_string());
    assert_ne!(problem["request_id"], first["request_id"]);
    assert_eq!(problem["instance"], "/invalid");
}

#[tokio::test]
async fn a_412_with_current_is_refused_when_the_guard_refuses() {
    let f = fx(Some(Mode::Refuse)).await;
    let body = json!({"x": 1});
    let first = f
        .send(req("POST", "/stale", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(first.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(body_json(first).await["current"]["title"], "Brass hinge");
    let rows = f.rows().await;
    assert_eq!(rows[0].get::<Vec<Uuid>, _>("resource_ids"), vec![RES]);

    let res = f
        .send(req("POST", "/stale", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    let problem = body_json(res).await;
    assert_eq!(problem["completed_status"], 412);
    assert!(problem.get("current").is_none());
    assert_eq!(f.calls(), 1);
}

#[tokio::test]
async fn a_412_with_current_replays_when_the_guard_allows() {
    let f = fx(Some(Mode::Allow)).await;
    let body = json!({"x": 1});
    f.send(req("POST", "/stale", "pat-1", Some(KEY), &body))
        .await;
    let res = f
        .send(req("POST", "/stale", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(res.status(), StatusCode::PRECONDITION_FAILED);
    assert_eq!(header_str(&res, "idempotent-replayed"), "true");
    assert_eq!(body_json(res).await["current"]["title"], "Brass hinge");
    assert_eq!(f.calls(), 1);
}

// --- read-class routes ---

#[tokio::test]
async fn a_query_post_with_a_key_executes_every_time_and_stores_nothing() {
    let f = fx(Some(Mode::Allow)).await;
    for _ in 0..2 {
        let res = f
            .send(req("POST", "/w:query", "pat-1", Some(KEY), &json!({})))
            .await;
        assert_eq!(res.status(), StatusCode::OK);
        assert!(!res.headers().contains_key("idempotent-replayed"));
    }
    assert_eq!(f.calls(), 2);
    assert_eq!(f.row_count().await, 0);
}

#[tokio::test]
async fn a_get_with_a_key_ignores_the_key() {
    let f = fx(Some(Mode::Allow)).await;
    for _ in 0..2 {
        let mut r = get_request("/w");
        r.headers_mut()
            .insert(header::AUTHORIZATION, "Bearer pat-1".parse().unwrap());
        r.headers_mut()
            .insert("idempotency-key", KEY.parse().unwrap());
        assert_eq!(f.send(r).await.status(), StatusCode::OK);
    }
    assert_eq!(f.calls(), 2);
    assert_eq!(f.row_count().await, 0);
}

// --- required keys ---

#[tokio::test]
async fn agents_and_integrations_must_send_a_key_on_write_posts() {
    let integration = Actor::Integration {
        user_id: UserId::new(),
        integration: "stripe".to_owned(),
    };
    let f = fx_with(
        Some(Mode::Allow),
        vec![
            (
                "agent-1",
                caller(&agent_actor(), PrincipalKind::Agent, "fp"),
            ),
            (
                "svc-1",
                caller(&integration, PrincipalKind::ServiceAccount, "fp"),
            ),
            ("pat-1", caller(&user_actor(), PrincipalKind::Pat, "fp")),
            // An agent principal without its grant scope (whose actor degrades to the user)
            // is still an agent: the rule follows the principal's kind.
            (
                "agent-bare",
                caller(&user_actor(), PrincipalKind::Agent, "fp"),
            ),
        ],
    )
    .await;
    let body = json!({"title": "Brass hinge"});
    for token in ["agent-1", "svc-1", "agent-bare"] {
        let res = f.send(req("POST", "/w", token, None, &body)).await;
        assert_eq!(res.status(), StatusCode::PRECONDITION_REQUIRED, "{token}");
        assert_eq!(body_json(res).await["code"], "precondition_required");
    }
    assert_eq!(f.calls(), 0, "no handler call without the key");

    // A query route needs no key, a user needs none, a PATCH needs none.
    let q = f
        .send(req("POST", "/w:query", "agent-1", None, &json!({})))
        .await;
    assert_eq!(q.status(), StatusCode::OK);
    let u = f.send(req("POST", "/w", "pat-1", None, &body)).await;
    assert_eq!(u.status(), StatusCode::CREATED);
    let p = f.send(req("PATCH", "/w", "agent-1", None, &body)).await;
    assert_eq!(p.status(), StatusCode::OK);
    assert_eq!(f.calls(), 3);
    assert_eq!(f.row_count().await, 0, "keyless requests store nothing");

    // With a key an agent's create executes and is stored.
    let ok = f.send(req("POST", "/w", "agent-1", Some(KEY), &body)).await;
    assert_eq!(ok.status(), StatusCode::CREATED);
    assert_eq!(f.row_count().await, 1);
}

#[tokio::test]
async fn the_extractor_returns_the_key() {
    let f = fx(None).await;
    let res = f
        .send(req("POST", "/echo", "pat-1", Some(KEY), &json!({})))
        .await;
    assert_eq!(body_json(res).await["key"], KEY);
    let res = f
        .send(req("POST", "/echo", "pat-1", None, &json!({})))
        .await;
    assert_eq!(body_json(res).await["key"], Value::Null);
}

#[tokio::test]
async fn without_storage_the_layer_is_a_pass_through() {
    let st: Shared = Arc::default();
    let auth = StaticAuthenticator::new()
        .with_token("pat-1", caller(&user_actor(), PrincipalKind::Pat, "fp"));
    let h = wrapt_cx(router(&st), &RouteTable::new(), config(), auth, |cx| cx);
    for _ in 0..2 {
        let res = send(&h.app, create_req(Some(KEY))).await;
        assert_eq!(res.status(), StatusCode::CREATED);
        assert!(!res.headers().contains_key("idempotent-replayed"));
    }
    assert_eq!(st.calls.load(Ordering::SeqCst), 2);
}

// --- key format ---

#[rstest]
#[case::empty(HeaderValue::from_static(""))]
#[case::too_long(HeaderValue::from_str(&"k".repeat(65)).unwrap())]
#[case::non_ascii(HeaderValue::from_bytes(b"caf\xe9-key").unwrap())]
#[tokio::test]
async fn a_bad_key_is_a_400(#[case] value: HeaderValue) {
    let f = fx(None).await;
    let mut r = create_req(None);
    r.headers_mut().insert("idempotency-key", value);
    let res = f.send(r).await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(res).await["code"], "malformed_request");
    assert_eq!(f.calls(), 0);
    assert_eq!(f.row_count().await, 0);
}

#[tokio::test]
async fn a_key_of_64_characters_is_fine() {
    let f = fx(None).await;
    let res = f.send(create_req(Some(&"k".repeat(64)))).await;
    assert_eq!(res.status(), StatusCode::CREATED);
}

// --- reuse ---

#[rstest]
#[case::other_body("POST", "/w", json!({"title": "Brass hinge, but different"}))]
#[case::other_path("POST", "/plain", json!({"title": "Brass hinge"}))]
#[case::other_method("PATCH", "/w", json!({"title": "Brass hinge"}))]
#[tokio::test]
async fn the_same_key_on_another_request_is_422(
    #[case] method: &str,
    #[case] path: &str,
    #[case] body: Value,
) {
    let f = fx(Some(Mode::Allow)).await;
    assert_eq!(
        f.send(create_req(Some(KEY))).await.status(),
        StatusCode::CREATED
    );
    let res = f.send(req(method, path, "pat-1", Some(KEY), &body)).await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body_json(res).await["code"], "idempotency_key_reused");
    assert_eq!(f.calls(), 1);
}

#[tokio::test]
async fn the_same_key_with_another_query_string_is_422() {
    let f = fx(Some(Mode::Allow)).await;
    assert_eq!(
        f.send(create_req(Some(KEY))).await.status(),
        StatusCode::CREATED
    );
    let res = f
        .send(req(
            "POST",
            "/w?dry_run=true",
            "pat-1",
            Some(KEY),
            &json!({"title": "Brass hinge"}),
        ))
        .await;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

// --- credential scoping ---

#[tokio::test]
async fn a_session_and_a_pat_of_one_user_do_not_share_keys() {
    let actor = user_actor();
    let session = authenticated_as(&actor, PrincipalKind::Session, "fp");
    let pat = authenticated_as(&actor, PrincipalKind::Pat, "fp");
    let db = TestDb::new().await.unwrap();
    let st: Shared = Arc::default();
    let auth = StaticAuthenticator::new()
        .with_session("sess-1", session)
        .with_token("pat-1", pat);
    let handle = db.db().clone();
    let h = wrapt_cx(router(&st), &RouteTable::new(), config(), auth, move |cx| {
        cx.with_idempotency(handle, None)
    });

    let body = json!({"title": "Brass hinge"});
    let by_session = Request::builder()
        .method("POST")
        .uri("/w")
        .header(header::COOKIE, "__Host-workplace_session=sess-1")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-csrf-token", "csrf-fictional-1")
        .header(header::ORIGIN, support::ORIGIN)
        .header("idempotency-key", KEY)
        .body(Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    assert_eq!(send(&h.app, by_session).await.status(), StatusCode::CREATED);
    let by_pat = send(&h.app, req("POST", "/w", "pat-1", Some(KEY), &body)).await;
    assert_eq!(by_pat.status(), StatusCode::CREATED);
    assert!(!by_pat.headers().contains_key("idempotent-replayed"));
    assert_eq!(st.calls.load(Ordering::SeqCst), 2, "both executed");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM api.idempotency")
        .fetch_one(db.admin())
        .await
        .unwrap();
    assert_eq!(n, 2, "each credential has its own row");
}

// --- concurrency and abandonment ---

#[tokio::test]
async fn two_concurrent_requests_with_one_key_execute_once() {
    let f = fx(Some(Mode::Allow)).await;
    let app = f.h.app.clone();
    let first = tokio::spawn(async move {
        send(&app, req("POST", "/slow", "pat-1", Some(KEY), &json!({}))).await
    });
    f.st.entered.notified().await;

    let second = f
        .send(req("POST", "/slow", "pat-1", Some(KEY), &json!({})))
        .await;
    assert_eq!(second.status(), StatusCode::CONFLICT);
    assert_eq!(body_json(second).await["code"], "idempotency_in_progress");
    assert_eq!(f.calls(), 1);

    f.st.release.notify_one();
    assert_eq!(first.await.unwrap().status(), StatusCode::CREATED);
    assert_eq!(f.calls(), 1);
}

#[tokio::test]
async fn an_abandoned_claim_is_taken_over_and_the_late_original_cannot_overwrite() {
    let f = fx(Some(Mode::Allow)).await;
    let app = f.h.app.clone();
    let first = tokio::spawn(async move {
        send(&app, req("POST", "/slow", "pat-1", Some(KEY), &json!({}))).await
    });
    f.st.entered.notified().await;
    let original_attempt: Uuid = f.rows().await[0].get("attempt");

    // 60 seconds old: still in progress.
    f.h.clock.advance(SignedDuration::from_secs(59));
    let busy = f
        .send(req("POST", "/slow", "pat-1", Some(KEY), &json!({})))
        .await;
    assert_eq!(busy.status(), StatusCode::CONFLICT);

    // 61 seconds: taken over; the second request executes and completes.
    f.h.clock.advance(SignedDuration::from_secs(2));
    let takeover = f
        .send(req("POST", "/slow", "pat-1", Some(KEY), &json!({})))
        .await;
    assert_eq!(takeover.status(), StatusCode::CREATED);
    assert_eq!(f.calls(), 2);
    let rows = f.rows().await;
    let new_attempt: Uuid = rows[0].get("attempt");
    assert_ne!(new_attempt, original_attempt);
    assert_eq!(rows[0].get::<String, _>("state"), "completed");

    // The original finishes late: its completion matches no row.
    f.st.release.notify_one();
    let late = first.await.unwrap();
    assert_eq!(late.status(), StatusCode::CREATED);
    assert_eq!(body_json(late).await["who"], "first");
    let rows = f.rows().await;
    assert_eq!(rows.len(), 1);
    let stored: Value = rows[0].get("response");
    assert_eq!(
        stored["body"]["who"], "second",
        "the late original did not overwrite"
    );
    assert_eq!(rows[0].get::<Uuid, _>("attempt"), new_attempt);
}

#[tokio::test]
async fn a_completed_row_expires_after_24_hours() {
    let f = fx(Some(Mode::Allow)).await;
    f.send(create_req(Some(KEY))).await;
    f.h.clock.advance(SignedDuration::from_secs(24 * 3600 - 1));
    let still = f.send(create_req(Some(KEY))).await;
    assert_eq!(header_str(&still, "idempotent-replayed"), "true");
    assert_eq!(f.calls(), 1);

    f.h.clock.advance(SignedDuration::from_secs(2));
    let res = f.send(create_req(Some(KEY))).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert!(!res.headers().contains_key("idempotent-replayed"));
    assert_eq!(f.calls(), 2);
    assert_eq!(f.row_count().await, 1, "the expired row was replaced");
}

// --- what is stored and what is released ---

#[tokio::test]
async fn a_handler_500_releases_the_key_and_the_retry_executes() {
    let f = fx(Some(Mode::Allow)).await;
    let body = json!({"x": 1});
    let first = f
        .send(req("POST", "/boom", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(first.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(f.row_count().await, 0);
    let again = f
        .send(req("POST", "/boom", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(again.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(f.calls(), 2);
}

#[tokio::test]
async fn a_handler_429_releases_the_key_and_is_not_stored() {
    let f = fx(Some(Mode::Allow)).await;
    let body = json!({"x": 1});
    let first = f
        .send(req("POST", "/limited", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(first.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(f.row_count().await, 0, "released at once");
    let again = f
        .send(req("POST", "/limited", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(again.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(!again.headers().contains_key("idempotent-replayed"));
    assert_eq!(f.calls(), 2, "the retry reached the handler at once");
}

#[tokio::test]
async fn a_422_from_the_handler_is_stored() {
    let f = fx(None).await;
    let body = json!({"x": 1});
    f.send(req("POST", "/invalid", "pat-1", Some(KEY), &body))
        .await;
    let rows = f.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<String, _>("state"), "completed");
    assert_eq!(rows[0].get::<i32, _>("status"), 422);
}

#[tokio::test]
async fn an_unstorable_outcome_is_completed_as_omitted_and_never_re_executes() {
    let f = fx(Some(Mode::Allow)).await;
    let body = json!({"x": 1});
    let first = f.send(req("POST", "/big", "pat-1", Some(KEY), &body)).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let delivered = body_bytes(first).await;
    assert!(
        delivered.len() > MIB + MIB / 2,
        "the client got the whole body"
    );

    let rows = f.rows().await;
    assert_eq!(rows[0].get::<String, _>("state"), "completed");
    let stored: Value = rows[0].get("response");
    assert_eq!(stored["omitted"], true);
    assert!(stored["body"].is_null());

    let res = f.send(req("POST", "/big", "pat-1", Some(KEY), &body)).await;
    assert_eq!(res.status(), StatusCode::CONFLICT);
    assert_eq!(header_str(&res, "location"), "/w/W-9");
    assert_eq!(header_str(&res, "etag"), "\"1\"");
    let problem = body_json(res).await;
    assert_eq!(problem["code"], "conflict");
    assert_eq!(problem["completed_status"], 201);
    assert_eq!(f.calls(), 1, "the handler ran once");
}

#[tokio::test]
async fn an_omitted_replay_withholds_location_and_etag_when_the_guard_refuses() {
    let f = fx(Some(Mode::Refuse)).await;
    let body = json!({"x": 1});
    f.send(req("POST", "/big", "pat-1", Some(KEY), &body)).await;
    let res = f.send(req("POST", "/big", "pat-1", Some(KEY), &body)).await;
    assert_refused_replay(&res, 201);
    assert_eq!(body_json(res).await["completed_status"], 201);
    assert_eq!(f.calls(), 1);
}

// --- the body limit and the claim ---

fn chunked(len: usize) -> Body {
    let chunks = vec![Ok::<_, Infallible>(Bytes::from(vec![b'a'; len]))];
    Body::from_stream(futures_util::stream::iter(chunks))
}

#[rstest]
#[tokio::test]
async fn an_oversized_keyed_body_is_a_413_with_no_handler_call_and_no_row(
    #[values("POST", "PATCH")] method: &str,
    #[values(true, false)] declared: bool,
    #[values(true, false)] streamed: bool,
) {
    let f = fx(Some(Mode::Allow)).await;
    let len = MIB + 10;
    let mut b = Request::builder()
        .method(method)
        .uri("/w")
        .header(header::AUTHORIZATION, "Bearer pat-1")
        .header(header::CONTENT_TYPE, "application/json")
        .header("idempotency-key", KEY);
    if declared {
        b = b.header(header::CONTENT_LENGTH, len);
    }
    let body = if streamed {
        chunked(len)
    } else {
        Body::from(vec![b'a'; len])
    };
    let res = f.send(b.body(body).unwrap()).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(header_str(&res, "content-type"), "application/problem+json");
    assert!(res.headers().contains_key("x-request-id"));
    let problem = body_json(res).await;
    assert_eq!(problem["code"], "payload_too_large");
    assert!(problem["request_id"].is_string());
    assert_eq!(f.calls(), 0);
    assert_eq!(f.row_count().await, 0);
}

// --- the key store ---

#[tokio::test]
async fn purge_deletes_only_expired_rows_and_respects_the_batch() {
    let f = fx(Some(Mode::Allow)).await;
    for n in 0..3 {
        let res = f
            .send(req(
                "POST",
                "/plain",
                "pat-1",
                Some(&format!("old-{n}")),
                &json!({"n": n}),
            ))
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
    }
    f.h.clock.advance(SignedDuration::from_secs(25 * 3600));
    f.send(req(
        "POST",
        "/plain",
        "pat-1",
        Some("fresh"),
        &json!({"n": 9}),
    ))
    .await;
    assert_eq!(f.row_count().await, 4);

    let now = wrapt_core::time::Clock::now(&*f.h.clock);
    assert_eq!(purge_expired(f.db.db(), now, 2).await.unwrap(), 2);
    assert_eq!(f.row_count().await, 2);
    assert_eq!(purge_expired(f.db.db(), now, 2).await.unwrap(), 1);
    assert_eq!(purge_expired(f.db.db(), now, 2).await.unwrap(), 0);
    let rows = f.rows().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<String, _>("key"), "fresh");
}

// --- credential-issuing routes bypass idempotency ---

#[tokio::test]
async fn an_authenticated_token_exchange_with_a_key_stores_and_replays_nothing() {
    let agent = agent_actor();
    let f = fx_with(
        Some(Mode::Allow),
        vec![
            (
                "pat-1",
                caller(&user_actor(), PrincipalKind::Pat, "fp-fictional"),
            ),
            ("agent-1", caller(&agent, PrincipalKind::Agent, "fp-agent")),
        ],
    )
    .await;
    for _ in 0..2 {
        let res = f
            .send(req(
                "POST",
                "/api/v1/auth/token",
                "pat-1",
                Some(KEY),
                &json!({}),
            ))
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
        assert!(!res.headers().contains_key("idempotent-replayed"));
    }
    assert_eq!(f.calls(), 2, "both calls ran; none was replayed");
    assert_eq!(f.row_count().await, 0, "nothing was stored");
    // An agent is not asked for a key on this route either, and nothing is stored.
    let res = f
        .send(req(
            "POST",
            "/api/v1/auth/token",
            "agent-1",
            None,
            &json!({}),
        ))
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert_eq!(f.row_count().await, 0);
    // The same caller and key on an ordinary write route still store.
    let res = f.send(create_req(Some(KEY))).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert_eq!(f.row_count().await, 1);
}

// --- OmitStoredBody ---

#[tokio::test]
async fn a_marked_response_is_stored_as_omitted_and_never_replayed() {
    let f = fx(Some(Mode::Allow)).await;
    let first = f
        .send(req("POST", "/secret", "pat-1", Some(KEY), &json!({})))
        .await;
    assert_eq!(first.status(), StatusCode::CREATED);
    let body = body_json(first).await;
    assert_eq!(
        body["token"], "hrn_pat_fictional",
        "the caller still gets the body"
    );

    let rows = f.rows().await;
    assert_eq!(rows.len(), 1);
    let stored: Value = rows[0].get("response");
    assert_eq!(stored["omitted"], true, "{stored}");
    assert!(stored["body"].is_null(), "{stored}");
    assert!(
        !stored.to_string().contains("hrn_pat"),
        "the secret reached the table: {stored}"
    );
    assert_eq!(rows[0].get::<i32, _>("status"), 201);

    let retry = f
        .send(req("POST", "/secret", "pat-1", Some(KEY), &json!({})))
        .await;
    assert_refused_replay(&retry, 201);
    let body = body_json(retry).await;
    assert_eq!(body["code"], "conflict");
    assert_eq!(body["completed_status"], 201);
    assert!(!body.to_string().contains("hrn_pat"));
    assert_eq!(f.calls(), 1, "the handler ran once");
}

#[tokio::test]
async fn an_answer_that_was_kept_before_follows_the_rules_of_a_replay() {
    let f = fx(Some(Mode::Allow)).await;
    for _ in 0..2 {
        let res = f
            .send(req("POST", "/kept", "pat-1", Some(KEY), &json!({})))
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
        assert_eq!(header_str(&res, "idempotent-replayed"), "true");
        assert_eq!(header_str(&res, "location"), "/w/W-1");
        assert_eq!(body_json(res).await["key"], "W-1");
    }
    assert_eq!(f.calls(), 1);
    let seen = f.guard.as_ref().unwrap().seen();
    assert_eq!(seen.len(), 2, "the first answer was guarded, too");
    assert_eq!((seen[0].path.as_str(), seen[0].status), ("/kept", 201));

    let f = fx(Some(Mode::Refuse)).await;
    let res = f
        .send(req("POST", "/kept", "pat-1", Some(KEY), &json!({})))
        .await;
    assert_refused_replay(&res, 201);
    let body = body_json(res).await;
    assert_eq!(body["completed_status"], 201);
    assert!(!body.to_string().contains("Brass hinge"), "{body}");
}

#[tokio::test]
async fn an_unmarked_response_keeps_its_body() {
    let f = fx(Some(Mode::Allow)).await;
    let res = f
        .send(req("POST", "/plain", "pat-1", Some(KEY), &json!({})))
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let rows = f.rows().await;
    let stored: Value = rows[0].get("response");
    assert_eq!(stored["omitted"], false);
    assert_eq!(stored["body"], json!({"ok": true}));
}

#[tokio::test]
async fn a_handler_timeout_releases_the_claimed_key() {
    let db = TestDb::new().await.unwrap();
    let st: Shared = Arc::default();
    let auth = StaticAuthenticator::new().with_token(
        "pat-1",
        caller(&user_actor(), PrincipalKind::Pat, "fp-fictional"),
    );
    let handle = db.db().clone();
    let mut cfg = config();
    cfg.handler_timeout_ms = 200;
    let h = wrapt_cx(
        router(&st),
        &RouteTable::new(),
        cfg,
        auth,
        move |cx: HttpContext| cx.with_idempotency(handle, None),
    );
    let res = send(&h.app, req("POST", "/hang", "pat-1", Some(KEY), &json!({}))).await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    // The release runs on a spawned task; give it a bounded moment.
    let mut left = 1;
    for _ in 0..50 {
        left = sqlx::query_scalar::<_, i64>("SELECT count(*) FROM api.idempotency")
            .fetch_one(db.admin())
            .await
            .unwrap();
        if left == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(left, 0, "the timed-out attempt's key must be released");
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `api` table.
#[tokio::test]
async fn api_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str]); 1] = [(
        "api.idempotency",
        &[
            "autovacuum_analyze_scale_factor=0.05",
            "autovacuum_vacuum_scale_factor=0.05",
        ],
    )];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
    }
}

// --- before the claim: `ClaimAdmission` and `NotAdmitted` (runner follow-ups D1) ---

/// An admitter that refuses (or not) and records what it was asked.
struct TestAdmitter {
    refuse: bool,
    asked: AtomicUsize,
    saw_pat: Mutex<Vec<bool>>,
}

impl TestAdmitter {
    fn new(refuse: bool) -> Arc<Self> {
        Arc::new(Self {
            refuse,
            asked: AtomicUsize::new(0),
            saw_pat: Mutex::new(Vec::new()),
        })
    }
}

impl ClaimAdmitter for TestAdmitter {
    fn admit<'a>(
        &'a self,
        caller: &'a Authenticated,
        _extensions: &'a axum::http::Extensions,
    ) -> Pin<Box<dyn Future<Output = Option<Response>> + Send + 'a>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.saw_pat
            .lock()
            .unwrap()
            .push(caller.principal.kind == PrincipalKind::Pat);
        let refuse = self.refuse;
        Box::pin(async move {
            refuse.then(|| {
                (
                    StatusCode::NOT_FOUND,
                    axum::Json(json!({"code": "not_found", "detail": "refused before the claim"})),
                )
                    .into_response()
            })
        })
    }
}

fn admitted_by(admitter: &Arc<TestAdmitter>, mut r: Request<Body>) -> Request<Body> {
    r.extensions_mut().insert(ClaimAdmission::new(
        Arc::clone(admitter) as Arc<dyn ClaimAdmitter>
    ));
    r
}

#[tokio::test]
async fn a_response_marked_not_admitted_releases_the_key_so_a_retry_runs() {
    let f = fx(None).await;
    let body = json!({"a": 1});
    let first = f
        .send(req("POST", "/gate", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(first.status(), StatusCode::FORBIDDEN);
    assert_eq!(f.row_count().await, 0, "the refusal is not stored");

    let second = f
        .send(req("POST", "/gate", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(second.status(), StatusCode::CREATED, "the retry ran");
    assert!(!second.headers().contains_key("idempotent-replayed"));
    assert_eq!(f.calls(), 2);
    assert_eq!(f.row_count().await, 1);
}

#[tokio::test]
async fn without_the_mark_a_refusal_is_stored_and_replayed_as_today() {
    let f = fx(None).await;
    let body = json!({"a": 1});
    let first = f
        .send(req("POST", "/gate-unmarked", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(first.status(), StatusCode::FORBIDDEN);
    assert_eq!(f.row_count().await, 1);

    let second = f
        .send(req("POST", "/gate-unmarked", "pat-1", Some(KEY), &body))
        .await;
    assert_eq!(second.status(), StatusCode::FORBIDDEN);
    assert_eq!(header_str(&second, "idempotent-replayed"), "true");
    assert_eq!(f.calls(), 1, "the handler did not run again");
}

#[tokio::test]
async fn a_claim_admission_refusal_is_returned_as_it_is_and_claims_and_stores_nothing() {
    let f = fx(None).await;
    let refuse = TestAdmitter::new(true);
    let res = f.send(admitted_by(&refuse, create_req(Some(KEY)))).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(!res.headers().contains_key("idempotent-replayed"));
    let body = body_json(res).await;
    assert_eq!(body["detail"], "refused before the claim");
    assert_eq!(f.calls(), 0, "the handler did not run");
    assert_eq!(f.row_count().await, 0, "nothing was claimed or stored");
    assert_eq!(refuse.asked.load(Ordering::SeqCst), 1);
    assert_eq!(
        *refuse.saw_pat.lock().unwrap(),
        vec![true],
        "the admitter was given the authenticated caller"
    );

    // The same key is free for a request that is admitted.
    let go = TestAdmitter::new(false);
    let ok = f.send(admitted_by(&go, create_req(Some(KEY)))).await;
    assert_eq!(ok.status(), StatusCode::CREATED);
    assert_eq!(f.calls(), 1);
    assert_eq!(f.row_count().await, 1);
}

#[tokio::test]
async fn a_refused_admission_never_replays_an_outcome_stored_for_an_admitted_request() {
    let f = fx(Some(Mode::Allow)).await;
    let go = TestAdmitter::new(false);
    let first = f.send(admitted_by(&go, create_req(Some(KEY)))).await;
    assert_eq!(first.status(), StatusCode::CREATED);
    assert_eq!(f.calls(), 1);

    let refuse = TestAdmitter::new(true);
    let res = f.send(admitted_by(&refuse, create_req(Some(KEY)))).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND, "not a replay");
    assert!(!res.headers().contains_key("idempotent-replayed"));
    assert_eq!(body_json(res).await["detail"], "refused before the claim");

    // Without the refusal the stored outcome still replays.
    let again = f.send(admitted_by(&go, create_req(Some(KEY)))).await;
    assert_eq!(header_str(&again, "idempotent-replayed"), "true");
    assert_eq!(f.calls(), 1);
}

#[tokio::test]
async fn a_request_without_a_key_is_not_asked_to_admit() {
    let f = fx(None).await;
    let refuse = TestAdmitter::new(true);
    let res = f.send(admitted_by(&refuse, create_req(None))).await;
    assert_eq!(res.status(), StatusCode::CREATED, "a PAT needs no key");
    assert_eq!(refuse.asked.load(Ordering::SeqCst), 0);
}
