//! The token of a service-tier plugin through the assembled app (PL8 T3, amendments A1 and A8): a
//! service plugin is installed from a local git marketplace over REST, its token works on an
//! approved read endpoint and on the MCP gateway, is refused on an unapproved scope and an
//! unapproved data class, on the review decision routes and on the plugin install and rotate
//! routes (the agent ceiling), stops at once on rotation and on disable, and neither the token nor
//! the signing secret reaches `api.idempotency` (`OmitStoredBody`). Needs
//! `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::market;
use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::mcp::{list, tool_names};
use support::{
    MAYA, TestApp, authenticate, body_json, http_app, load_fixture_people, send, sign_in,
};
use wrapt_http::HttpApp;

const MARKET: &str = "example-market";
const ID: &str = "acme-sync";
const HOST: &str = "localhost:5173";

pub(crate) struct Browser {
    cookie: String,
    csrf: String,
}

impl Browser {
    async fn login(t: &TestApp, app: &HttpApp) -> Self {
        let cookie = sign_in(app, MAYA).await;
        let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
        Self { cookie, csrf }
    }

    pub(crate) fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        key: &str,
    ) -> Request<Body> {
        let b = Request::builder()
            .method(method)
            .uri(path)
            .header(header::COOKIE, &self.cookie)
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &self.csrf)
            .header("idempotency-key", key);
        json_body(b, body)
    }
}

fn json_body(b: axum::http::request::Builder, body: Option<&Value>) -> Request<Body> {
    match body {
        Some(json) => {
            let bytes = serde_json::to_vec(json).unwrap();
            b.header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    }
}

/// A request with the plugin token as bearer on the public listener.
pub(crate) fn as_plugin(
    token: &str,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> Request<Body> {
    let b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("idempotency-key", uuid::Uuid::now_v7().simple().to_string())
        .header("if-match", "\"1\"");
    json_body(b, body)
}

pub(crate) async fn call(app: &HttpApp, req: Request<Body>) -> (u16, Value) {
    let res = send(app, req, None).await;
    let status = res.status().as_u16();
    (status, body_json(res).await)
}

async fn status_of(app: &HttpApp, req: Request<Body>) -> u16 {
    send(app, req, None).await.status().as_u16()
}

pub(crate) struct World {
    pub(crate) t: TestApp,
    pub(crate) app: HttpApp,
    pub(crate) maya: Browser,
    fx: market::Fixture,
    _svc: String,
}

async fn world() -> World {
    world_with(json!({
        "scopes": ["tasks:read", "revenue:read"],
        "data_classes": [],
    }))
    .await
}

async fn world_with(permissions: Value) -> World {
    world_of(|release| release.permissions(permissions)).await
}

/// A world whose marketplace offers one release of the service plugin, as `shape` makes it.
pub(crate) async fn world_of(shape: impl FnOnce(market::Release) -> market::Release) -> World {
    // The signing secret is sealed with the integrations vault: it needs a master key
    // (base64 of 32 fictional bytes).
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let cfg = support::config(
        &test,
        &[(
            "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY",
            "MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=",
        )],
    );
    let t = support::build_on(test, cfg, wrapt_app::ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    support::sync_jobs(&t).await;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    let app = http_app(&t);
    let maya = Browser::login(&t, &app).await;
    // The marketplace is a local directory: the instance setting allows it.
    let (status, body) = call(
        &app,
        maya.request(
            "PATCH",
            "/api/v1/admin/settings/plugins.allow_local_sources",
            Some(&json!({"value": true})),
            "allow-local",
        ),
    )
    .await;
    assert!(status < 300, "{status} {body}");
    let fx = market::Fixture::new();
    let service_endpoint = "http://127.0.0.1:9".to_owned();
    let release = fx.release(shape(
        market::Release::service(ID, "1.0.0", &service_endpoint).compat(">=0.1, <2"),
    ));
    let opts = market::IndexOpts::signed(MARKET, &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&release])]);
    let (status, body) = call(
        &app,
        maya.request(
            "POST",
            "/api/v1/marketplaces",
            Some(&json!({
                "url": fx.market_url(),
                "approved_fingerprints": [fx.key.fingerprint],
                "accept_unsigned": false,
            })),
            "add-market",
        ),
    )
    .await;
    assert!(status < 300, "{status} {body}");
    World {
        t,
        app,
        maya,
        fx,
        _svc: service_endpoint,
    }
}

/// Plans and installs the plugin as the admin; returns the install answer's plugin object.
pub(crate) async fn install(w: &World) -> Value {
    let (status, plan) = call(
        &w.app,
        w.maya.request(
            "POST",
            "/api/v1/plugins:plan",
            Some(&json!({"marketplace": MARKET, "id": ID})),
            "plan-1",
        ),
    )
    .await;
    assert_eq!(status, 200, "{plan}");
    assert_eq!(plan["outcome"], "installable");
    let (status, out) = call(
        &w.app,
        w.maya.request(
            "POST",
            "/api/v1/plugins:install",
            Some(&json!({"marketplace": MARKET, "id": ID, "approve": plan["plan_digest"]})),
            "install-1",
        ),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    out["plugin"].clone()
}

async fn make_task(w: &World, title: &str) -> String {
    let (status, made) = call(
        &w.app,
        w.maya.request(
            "POST",
            "/api/v1/tasks",
            Some(&json!({"title": title})),
            &format!("task-{}", title.replace(' ', "-")),
        ),
    )
    .await;
    assert_eq!(status, 201, "{made}");
    made["key"].as_str().unwrap().to_owned()
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_plugin_token_works_within_what_was_approved_and_nowhere_else() {
    let w = world().await;
    let plugin = install(&w).await;
    let token = plugin["credentials"]["token"].as_str().unwrap().to_owned();
    let secret = plugin["credentials"]["signing_secret"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(token.starts_with("hrn_plg_"));
    let key = make_task(&w, "Fictional quarterly plan").await;

    // An approved read endpoint answers.
    let (status, task) = call(
        &w.app,
        as_plugin(&token, "GET", &format!("/api/v1/tasks/{key}"), None),
    )
    .await;
    assert_eq!(status, 200, "{task}");
    assert_eq!(task["title"], "Fictional quarterly plan");

    // An unapproved scope is refused (the notes module was never approved).
    let (status, body) = call(
        &w.app,
        as_plugin(&token, "GET", "/api/v1/notes/spaces", None),
    )
    .await;
    assert!(
        matches!(status, 403 | 404) || (status == 200 && body["items"] == json!([])),
        "{status} {body}"
    );

    // An unapproved data class: the revenue scope was approved, the revenue class was not.
    let (status, body) = call(
        &w.app,
        as_plugin(&token, "GET", "/api/v1/revenue/mrr", None),
    )
    .await;
    assert_eq!(status, 403, "{body}");
    assert!(body.to_string().contains("data_class_required"), "{body}");

    // The agent ceiling: a write needs `tasks:write`, which was not approved.
    let status = status_of(
        &w.app,
        as_plugin(
            &token,
            "POST",
            "/api/v1/tasks",
            Some(&json!({"title": "Nope"})),
        ),
    )
    .await;
    assert_eq!(status, 403);

    // It cannot decide a proposal, install a plugin or rotate credentials.
    for (path, body) in [
        ("/api/v1/review/proposals/PC-1:approve", json!({})),
        (
            "/api/v1/review/proposals/PC-1:reject",
            json!({"reason_code": "other"}),
        ),
        (
            "/api/v1/plugins:install",
            json!({"marketplace": MARKET, "id": ID}),
        ),
        (
            &format!("/api/v1/plugins/{ID}:rotateCredentials"),
            json!({}),
        ),
        (&format!("/api/v1/plugins/{ID}:disable"), json!({})),
    ] {
        let (status, answer) = call(&w.app, as_plugin(&token, "POST", path, Some(&body))).await;
        assert!(
            matches!(status, 403 | 404 | 428),
            "{path}: {status} {answer}"
        );
    }

    // The MCP gateway lists the tools the approved scope allows, and nothing of other modules.
    let res = send(
        &w.app,
        {
            let mut r = list(HOST, Some(&token));
            r.headers_mut().insert(header::HOST, HOST.parse().unwrap());
            r
        },
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    let names = tool_names(&body_json(res).await);
    assert!(names.iter().any(|n| n.starts_with("tasks_")), "{names:?}");
    assert!(!names.iter().any(|n| n.starts_with("notes_")), "{names:?}");

    // The sandbox listener refuses the token (identity tests cover the listener; here the
    // internal route answers no plugin token either).
    let status = status_of(
        &w.app,
        Request::builder()
            .uri("/api/v1/tasks")
            .header(header::HOST, HOST)
            .header(header::AUTHORIZATION, "Bearer hrn_plg_not-a-real-token")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, 401);

    // Neither secret was kept by the idempotency store, and a replay of the install is a 409
    // without the secrets (A8).
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM api.idempotency WHERE response::text LIKE '%' || $1 || '%' \
         OR response::text LIKE '%' || $2 || '%'",
    )
    .bind(&token)
    .bind(&secret)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(stored, 0);
    let omitted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM api.idempotency WHERE path = '/api/v1/plugins:install' \
         AND status = 200 AND (response->>'omitted')::boolean",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(omitted, 1);
    let (status, replay) = call(
        &w.app,
        w.maya.request(
            "POST",
            "/api/v1/plugins:install",
            Some(&json!({"marketplace": MARKET, "id": ID, "approve": "x"})),
            "install-1",
        ),
    )
    .await;
    assert!(status >= 400, "{status} {replay}");
    assert!(!replay.to_string().contains(&token));
    assert!(!replay.to_string().contains(&secret));
    let _ = &w.fx;
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn rotation_and_disable_stop_the_token_at_once() {
    let w = world().await;
    let plugin = install(&w).await;
    let first = plugin["credentials"]["token"].as_str().unwrap().to_owned();
    let key = make_task(&w, "Fictional roadmap").await;
    let path = format!("/api/v1/tasks/{key}");
    assert_eq!(
        status_of(&w.app, as_plugin(&first, "GET", &path, None)).await,
        200
    );

    // Rotation: the answer carries the new credentials once (and keeps them out of the store).
    let (status, rotated) = call(
        &w.app,
        w.maya.request(
            "POST",
            &format!("/api/v1/plugins/{ID}:rotateCredentials"),
            Some(&json!({})),
            "rotate-1",
        ),
    )
    .await;
    assert_eq!(status, 200, "{rotated}");
    let second = rotated["credentials"]["token"].as_str().unwrap().to_owned();
    let secret = rotated["credentials"]["signing_secret"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(first, second);
    assert_eq!(
        status_of(&w.app, as_plugin(&first, "GET", &path, None)).await,
        401
    );
    assert_eq!(
        status_of(&w.app, as_plugin(&second, "GET", &path, None)).await,
        200
    );
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM api.idempotency WHERE response::text LIKE '%' || $1 || '%' \
         OR response::text LIKE '%' || $2 || '%'",
    )
    .bind(&second)
    .bind(&secret)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(stored, 0);
    // A read of the plugin shows no credentials.
    let (status, got) = call(
        &w.app,
        Request::builder()
            .uri(format!("/api/v1/plugins/{ID}"))
            .header(header::COOKIE, &w.maya.cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(status, 200, "{got}");
    assert!(got.get("credentials").is_none());

    // Disable: the token stops; enable mints a new one (shown once, not stored).
    let (status, off) = call(
        &w.app,
        w.maya.request(
            "POST",
            &format!("/api/v1/plugins/{ID}:disable"),
            Some(&json!({})),
            "disable-1",
        ),
    )
    .await;
    assert_eq!(status, 200, "{off}");
    assert_eq!(
        status_of(&w.app, as_plugin(&second, "GET", &path, None)).await,
        401
    );
    let (status, on) = call(
        &w.app,
        w.maya.request(
            "POST",
            &format!("/api/v1/plugins/{ID}:enable"),
            Some(&json!({})),
            "enable-1",
        ),
    )
    .await;
    assert_eq!(status, 200, "{on}");
    let third = on["credentials"]["token"].as_str().unwrap().to_owned();
    assert_ne!(third, second);
    assert_eq!(
        status_of(&w.app, as_plugin(&third, "GET", &path, None)).await,
        200
    );
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM api.idempotency WHERE response::text LIKE '%' || $1 || '%'",
    )
    .bind(&third)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(stored, 0);
}

fn task_event(subject: uuid::Uuid, acl: wrapt_events::AclSnapshot) -> wrapt_events::Event {
    use wrapt_core::id::{CorrelationId, UserId};
    use wrapt_events::{Event, EventId, Subject};
    Event {
        id: EventId::new(),
        event_type: "tasks.task.updated".to_owned(),
        schema_version: 1,
        occurred_at: "2026-11-23T10:00:00Z".parse().unwrap(),
        actor: wrapt_core::actor::Actor::User {
            user_id: UserId::new(),
        },
        subject: Subject {
            reference: "T-1".parse().unwrap(),
            id: subject,
            version: None,
        },
        payload: json!({}),
        facets: None,
        causation_id: None,
        correlation_id: CorrelationId::new(),
        client_key: None,
        traceparent: None,
        acl,
        feed_seq: 1,
        known: true,
    }
}

fn spec(scopes: &[&str]) -> wrapt_plugins_api::ServiceAccountSpec {
    wrapt_plugins_api::ServiceAccountSpec {
        plugin_id: ID.to_owned(),
        scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
        data_classes: Vec::new(),
        projects: Vec::new(),
    }
}

/// The real `GraphWebhookAccess` (PL8 A7): a plugin is told about an event only when its token's
/// reach, as it is now, can read the event's object. A real task is the graph entity; the plugin
/// that holds `tasks:read` is inside, the one that holds only `revenue:read` is outside, and an
/// object the graph no longer knows is judged by the event's own ACL snapshot.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_real_webhook_access_delivers_inside_the_acl_and_not_outside_it() {
    use wrapt_events::AclSnapshot;
    let w = world().await;
    let key = make_task(&w, "Fictional webhook subject").await;
    let (status, task) = call(
        &w.app,
        w.maya
            .request("GET", &format!("/api/v1/tasks/{key}"), None, "get-task"),
    )
    .await;
    assert_eq!(status, 200, "{task}");
    let entity: uuid::Uuid = task["id"]
        .as_str()
        .expect("the task has an id")
        .parse()
        .unwrap();
    let p = &w.t.app.platform;
    let access = wrapt_app::graph_webhook_access(&p.db, &p.graph, &p.identity, w.t.clock.clone());
    let event = task_event(entity, AclSnapshot::org());

    // Inside: the module's read scope.
    assert!(
        access
            .may_receive(&spec(&["tasks:read"]), &event)
            .await
            .unwrap()
    );
    // Outside: a token that holds another module's scope only cannot read a task.
    assert!(
        !access
            .may_receive(&spec(&["revenue:read"]), &event)
            .await
            .unwrap()
    );
    // No scopes at all is outside too.
    assert!(!access.may_receive(&spec(&[]), &event).await.unwrap());

    // The current ACL decides, not the snapshot: a snapshot that says "org" for an entity the
    // plugin may read is delivered; the same for an entity the graph does not know falls back to
    // the snapshot, which restricts it to someone else.
    let gone = uuid::Uuid::now_v7();
    let other_person = uuid::Uuid::now_v7();
    let hidden = task_event(gone, AclSnapshot::restricted(vec![other_person]));
    assert!(
        !access
            .may_receive(&spec(&["tasks:read"]), &hidden)
            .await
            .unwrap()
    );
    let visible = task_event(gone, AclSnapshot::org());
    assert!(
        access
            .may_receive(&spec(&["tasks:read"]), &visible)
            .await
            .unwrap()
    );
}

/// The hard limits of D9, through REST with a real token: the token of a plugin that holds every
/// scope it may hold still cannot decide a review proposal, install or administer a plugin, write
/// a core table beyond its approved scopes (its writes are attributed to the plugin), or
/// publish another plugin's or a core event type.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_hard_limits_hold_through_rest_for_a_plugin_that_holds_write_scopes() {
    let w = world_with(json!({
        "scopes": ["tasks:read", "tasks:write"],
        "data_classes": [],
        "events_publish": ["acme_sync.run.finished"],
    }))
    .await;
    let plugin = install(&w).await;
    let token = plugin["credentials"]["token"].as_str().unwrap().to_owned();

    // A write inside an approved write scope is the token's own act: it is attributed to the
    // plugin (an integration actor), never to a person; the plugin has no database access.
    let (status, made) = call(
        &w.app,
        as_plugin(
            &token,
            "POST",
            "/api/v1/tasks",
            Some(&json!({"title": "Fictional plugin task"})),
        ),
    )
    .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(
        made["created_by"]["via"]["integration"], "plugin:acme-sync",
        "{made}"
    );

    // The token cannot decide a review proposal, whatever the proposal.
    for (action, body) in [
        ("approve", json!({})),
        ("reject", json!({"reason_code": "other"})),
        ("retry", json!({})),
        ("revert", json!({})),
    ] {
        let (status, answer) = call(
            &w.app,
            as_plugin(
                &token,
                "POST",
                &format!("/api/v1/review/proposals/PC-1:{action}"),
                Some(&body),
            ),
        )
        .await;
        assert_eq!(status, 403, "{action}: {answer}");
    }

    // It cannot plan or install a plugin, nor administer this one.
    for (path, body) in [
        (
            "/api/v1/plugins:plan",
            json!({"marketplace": MARKET, "id": ID}),
        ),
        (
            "/api/v1/plugins:install",
            json!({"marketplace": MARKET, "id": ID, "approve": "x"}),
        ),
        (&format!("/api/v1/plugins/{ID}:disable"), json!({})),
        (&format!("/api/v1/plugins/{ID}:remove"), json!({})),
        (
            &format!("/api/v1/plugins/{ID}:rotateCredentials"),
            json!({}),
        ),
    ] {
        let (status, answer) = call(&w.app, as_plugin(&token, "POST", path, Some(&body))).await;
        assert_eq!(status, 403, "{path}: {answer}");
    }
    // Nor read the admin-only service routes.
    for path in [
        format!("/api/v1/plugins/{ID}/service"),
        format!("/api/v1/plugins/{ID}/deliveries"),
    ] {
        let (status, answer) = call(&w.app, as_plugin(&token, "GET", &path, None)).await;
        assert_eq!(status, 403, "{path}: {answer}");
    }

    // Events: it may publish its own approved type, and nothing else.
    let publish = |body: Value| {
        as_plugin(
            &token,
            "POST",
            &format!("/api/v1/plugins/{ID}/events"),
            Some(&body),
        )
    };
    let (status, answer) = call(
        &w.app,
        publish(json!({"type": "acme_sync.run.finished", "data": {}})),
    )
    .await;
    assert_eq!(status, 201, "{answer}");
    for ty in [
        "tasks.task.created",
        "acme_other.run.finished",
        "acme_sync.run.started",
        "plugins.plugin_event.published",
    ] {
        let (status, answer) = call(&w.app, publish(json!({"type": ty, "data": {}}))).await;
        assert_eq!(status, 422, "{ty}: {answer}");
    }
    // Another plugin's path is not its own.
    let (status, answer) = call(
        &w.app,
        as_plugin(
            &token,
            "POST",
            "/api/v1/plugins/tasks/events",
            Some(&json!({"type": "tasks.task.created", "data": {}})),
        ),
    )
    .await;
    assert_eq!(status, 403, "{answer}");
}

/// A1/D9: a plugin token with an approved write scope is under the agent ceiling in every module,
/// not only in the authorization layer: its REST writes are never applied directly. A create is a
/// suggestion for a person to accept (as an agent's is), an update, a delete and an archive are
/// refused, whatever `If-Match` it sends.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_plugin_token_with_a_write_scope_never_applies_a_task_write_directly() {
    let w = world_with(json!({
        "scopes": ["tasks:read", "tasks:write"],
        "data_classes": [],
    }))
    .await;
    let plugin = install(&w).await;
    let token = plugin["credentials"]["token"].as_str().unwrap().to_owned();
    let key = make_task(&w, "Fictional release checklist").await;

    // Create: held as a suggestion, not a live task.
    let (status, made) = call(
        &w.app,
        as_plugin(
            &token,
            "POST",
            "/api/v1/tasks",
            Some(&json!({"title": "Fictional plugin task"})),
        ),
    )
    .await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["status"], "suggested", "{made}");
    // A direct create is refused, as for an agent.
    let (status, answer) = call(
        &w.app,
        as_plugin(
            &token,
            "POST",
            "/api/v1/tasks",
            Some(&json!({"title": "Direct", "mode": "create"})),
        ),
    )
    .await;
    assert_eq!(status, 403, "{answer}");

    // Update with a matching If-Match is not applied.
    let (status, current) = call(
        &w.app,
        as_plugin(&token, "GET", &format!("/api/v1/tasks/{key}"), None),
    )
    .await;
    assert_eq!(status, 200, "{current}");
    let version = current["version"].clone();
    let mut req = as_plugin(
        &token,
        "PATCH",
        &format!("/api/v1/tasks/{key}"),
        Some(&json!({"title": "Overwritten"})),
    );
    req.headers_mut().insert(
        "if-match",
        format!("\"{}\"", version.as_i64().unwrap_or(1))
            .parse()
            .unwrap(),
    );
    let (status, answer) = call(&w.app, req).await;
    assert_eq!(status, 403, "{answer}");
    // Without If-Match it is refused before anything else.
    let mut req = as_plugin(
        &token,
        "PATCH",
        &format!("/api/v1/tasks/{key}"),
        Some(&json!({"title": "Overwritten"})),
    );
    req.headers_mut().remove("if-match");
    let (status, answer) = call(&w.app, req).await;
    assert!(matches!(status, 403 | 428), "{status} {answer}");

    // Delete and archive: refused.
    for (method, path) in [
        ("DELETE", format!("/api/v1/tasks/{key}")),
        ("POST", format!("/api/v1/tasks/{key}:archive")),
    ] {
        let (status, answer) = call(&w.app, as_plugin(&token, method, &path, None)).await;
        assert_eq!(status, 403, "{method} {path}: {answer}");
    }

    // The person's task is untouched.
    let (_, after) = call(
        &w.app,
        w.maya
            .request("GET", &format!("/api/v1/tasks/{key}"), None, "get-after"),
    )
    .await;
    assert_eq!(after["title"], "Fictional release checklist", "{after}");
    assert_ne!(after["status"], "archived", "{after}");
}

/// The same ceiling in the notes module: a plugin token with `notes:write` neither creates a page
/// directly (an agent's page create needs a `direct` policy it never has) nor creates a space.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_plugin_token_with_a_notes_write_scope_never_creates_a_page_directly() {
    let w = world_with(json!({
        "scopes": ["notes:read", "notes:write"],
        "data_classes": [],
    }))
    .await;
    let plugin = install(&w).await;
    let token = plugin["credentials"]["token"].as_str().unwrap().to_owned();
    let (status, space) = call(
        &w.app,
        w.maya.request(
            "POST",
            "/api/v1/notes/spaces",
            Some(&json!({"name": "Fictional handbook", "kind": "workspace"})),
            "space-1",
        ),
    )
    .await;
    assert!(status < 300, "{status} {space}");
    let space_id = space["id"].as_str().unwrap().to_owned();
    let (status, answer) = call(
        &w.app,
        as_plugin(
            &token,
            "POST",
            "/api/v1/notes",
            Some(&json!({"space_id": space_id, "title": "Fictional plugin page"})),
        ),
    )
    .await;
    assert!(
        matches!(status, 403 | 409 | 422),
        "a direct page create must be refused: {status} {answer}"
    );
    let (_, count) = call(
        &w.app,
        w.maya
            .request("GET", "/api/v1/notes/spaces", None, "spaces-after"),
    )
    .await;
    assert!(
        !count.to_string().contains("Fictional plugin page"),
        "{count}"
    );
}

/// Finding 4: the C15 tasks of a service plugin belong to the shared `plugins` handler. A pending
/// export request keeps the plugin's documents until it is done: the purge is refused.
#[tokio::test]
async fn a_pending_privacy_export_blocks_the_purge_of_a_service_plugin() {
    use wrapt_core::principal::Role;
    use wrapt_plugins_api::{PluginsError, PluginsService, PurgeBlocker};
    use wrapt_privacy_api::{Intake, RequestSource, RequestType, SubjectIdentifiers, SubjectKind};
    let w = world().await;
    install(&w).await;
    let admin = support::session_cx(&w.t, support::MAYA, Role::Admin, 0);
    // The plugin is removed (kept in maintenance, its data in place).
    let (status, out) = call(
        &w.app,
        w.maya.request(
            "POST",
            &format!("/api/v1/plugins/{ID}:remove"),
            Some(&json!({})),
            "remove-1",
        ),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    // An export request for a fictional person, verified: its tasks are waiting, none done.
    let request =
        w.t.app
            .platform
            .privacy
            .intake(
                &admin,
                Intake {
                    request_type: RequestType::Access,
                    subject_kind: SubjectKind::ExternalPerson,
                    identifiers: SubjectIdentifiers {
                        kind: SubjectKind::ExternalPerson,
                        user_ids: vec![],
                        emails: vec!["rowan.vale@wrapt.example".to_owned()],
                        names: vec![],
                        handles: vec![],
                        person_refs: vec![],
                        visitor_ids: vec![],
                        stripe_customer_ids: vec![],
                        user_ids_by_namespace: Default::default(),
                        anonymous_ids_by_namespace: Default::default(),
                    },
                    erase_mode: None,
                    source: RequestSource::Admin,
                    received_at: None,
                    notes: None,
                },
            )
            .await
            .unwrap();
    w.t.app
        .platform
        .privacy
        .verify(&admin, request.id)
        .await
        .unwrap();
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM privacy.request_task WHERE request_id = $1 AND module = 'plugins' AND status <> 'done'",
    )
    .bind(request.id)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert!(pending > 0, "the shared plugins handler has a task to do");
    match w.t.app.platform.plugins.purge(&admin, ID, ID).await {
        Err(PluginsError::PurgeBlocked(b)) => assert!(
            b.iter()
                .any(|b| matches!(b, PurgeBlocker::OpenPrivacyRequest { .. })),
            "{b:?}"
        ),
        other => panic!("the purge must be blocked, got {other:?}"),
    }
}

/// Finding 5: a plugin-originated native write proposal gets a real person as its default
/// reviewer (the admin who installed the plugin), so it is accepted end to end, and it keeps the
/// plugin as its proposer.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_native_write_by_a_plugin_token_is_filed_with_its_installing_admin_as_reviewer() {
    let w = world_with(json!({
        "scopes": ["notes:read", "notes:write", "review:read", "review:write"],
        "data_classes": [],
    }))
    .await;
    let plugin = install(&w).await;
    let token = plugin["credentials"]["token"].as_str().unwrap().to_owned();
    let (status, space) = call(
        &w.app,
        w.maya.request(
            "POST",
            "/api/v1/notes/spaces",
            Some(&json!({"name": "Fictional handbook", "kind": "workspace"})),
            "space-5",
        ),
    )
    .await;
    assert!(status < 300, "{status} {space}");
    // The plugin proposes a page: accepted, not refused for want of a reviewer.
    let (status, filed) = call(
        &w.app,
        as_plugin(
            &token,
            "POST",
            "/api/v1/review/proposals",
            Some(&json!({
                "kind": "notes.create",
                "payload": {"space_id": space["id"], "title": "Fictional plugin page"},
                "idempotency_key": "plugin-page-1",
            })),
        ),
    )
    .await;
    assert_eq!(status, 201, "{filed}");
    // The proposal names the installing admin as reviewer, never the system user, and keeps the
    // plugin as its proposer.
    assert_eq!(
        filed["reviewers"],
        json!([support::MAYA.to_string()]),
        "{filed}"
    );
    assert!(
        filed["proposer"].to_string().contains("plugin:acme-sync"),
        "{filed}"
    );
}
