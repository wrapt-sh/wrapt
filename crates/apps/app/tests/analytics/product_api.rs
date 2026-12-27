//! The product REST API through the composed HTTP app (DT6a D1, D2, plan D9): dashboards, saved
//! insights, the kill switch, authorization, the `dashboard:<slug>` graph entity and the dev seed.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_text, build_on, config,
    grant_platform_roles, http_app, load_fixture_people, send,
};
use wrapt_app::ProcessRole;
use wrapt_core::Actor;
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_product::{ProductDeps, service as product_service};
use wrapt_product_api::{CreateDashboard, ProductError, ProductService, UpdateDashboard};
use wrapt_testkit::TestDb;

struct Browser {
    cookie: String,
    csrf: String,
}

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    spec: Spec,
    maya: Browser,
    tom: Browser,
    gia: Browser,
}

struct Reply {
    status: u16,
    etag: Option<String>,
    body: Value,
}

async fn browser(t: &TestApp, user: wrapt_core::id::UserId) -> Browser {
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

async fn world() -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let guest = wrapt_core::id::UserId::new();
    t.app
        .platform
        .identity
        .seed_users(&[wrapt_identity::SeedUser {
            id: guest,
            email: "gia@wrapt.example",
            handle: "@gia",
            display_name: "Gia Stone",
            role: Role::Guest,
        }])
        .await
        .unwrap();
    // The prefix table is filled by startup in the real app.
    let system = Ctx::system("product.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &system)
        .await
        .unwrap();
    let app = http_app(&t);
    let maya = browser(&t, MAYA).await;
    let tom = browser(&t, TOM).await;
    let gia = browser(&t, guest).await;
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    World {
        t,
        app,
        spec,
        maya,
        tom,
        gia,
    }
}

enum Who<'a> {
    Session(&'a Browser),
    Bearer(&'a str),
}

impl World {
    async fn call_as(
        &self,
        who: &Who<'_>,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> Reply {
        let mut b = Request::builder().method(method).uri(uri);
        match who {
            Who::Session(br) => {
                b = b.header(header::COOKIE, &br.cookie);
                if method != "GET" {
                    b = b
                        .header(header::ORIGIN, APP_ORIGIN)
                        .header("x-csrf-token", &br.csrf);
                }
            }
            Who::Bearer(token) => {
                b = b.header(header::AUTHORIZATION, format!("Bearer {token}"));
            }
        }
        if method != "GET" {
            b = b.header("idempotency-key", uuid::Uuid::now_v7().to_string());
        }
        for (k, v) in extra {
            b = b.header(*k, *v);
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let etag = response
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let text = body_text(response).await;
        let body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        };
        if !body.is_null() {
            self.spec.check(method, template, status, &kind, &body);
        }
        Reply { status, etag, body }
    }

    async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Reply {
        self.call_as(&Who::Session(who), method, template, uri, body, &[])
            .await
    }

    async fn token(&self, who: &Browser, scopes: &[&str]) -> String {
        let r = self
            .call(
                who,
                "POST",
                "/api/v1/me/tokens",
                "/api/v1/me/tokens",
                Some(json!({"name": "web-test", "scopes": scopes})),
            )
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        r.body["token"].as_str().unwrap().to_owned()
    }

    fn seed_cx(&self) -> Ctx {
        let clock: Arc<dyn Clock> = self.t.clock.clone();
        Ctx::builder(
            Actor::User { user_id: MAYA },
            Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
            clock,
        )
        .build()
        .unwrap()
    }

    fn deps(&self) -> ProductDeps {
        wrapt_app::modules::product::deps(&self.t.app.platform)
    }

    fn service(&self) -> wrapt_product::Service {
        product_service(self.deps())
    }

    fn cx(&self, kind: PrincipalKind, role: Role) -> Ctx {
        let principal = Principal::new(TOM, role, kind);
        let clock: Arc<dyn Clock> = self.t.clock.clone();
        Ctx::builder(Actor::User { user_id: TOM }, principal, clock)
            .build()
            .unwrap()
    }
}

const DASHBOARDS: &str = "/api/v1/product/dashboards";
const DASHBOARD: &str = "/api/v1/product/dashboards/{slug}";
const DASHBOARD_ARCHIVE: &str = "/api/v1/product/dashboards/{slug}:archive";
const INSIGHTS: &str = "/api/v1/product/insights";
const INSIGHT: &str = "/api/v1/product/insights/{id}";
const INSIGHT_ARCHIVE: &str = "/api/v1/product/insights/{id}:archive";
const CATALOG: &str = "/api/v1/analytics/catalog/metrics";

fn pointers(body: &Value) -> Vec<String> {
    body["errors"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|e| e["pointer"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn funnel() -> Value {
    json!({
        "kind": "funnel",
        "steps": [{"event": "signed_up"}, {"event": "repo_connected"}],
        "window": "30d", "unit": "account", "order": "ordered",
        "range": {"last": "30d"}, "namespace": "toucan",
    })
}

impl World {
    async fn metric(&self, slug: &str) -> String {
        self.metric_in(slug, "toucan").await
    }

    async fn metric_in(&self, slug: &str, namespace: &str) -> String {
        let r = self
            .call(
                &self.tom,
                "POST",
                CATALOG,
                CATALOG,
                Some(json!({"spec": {
                    "slug": slug, "name": "Weekly active workspaces", "source": "product",
                    "namespace": namespace, "type": "unique", "unit": "account",
                    "event": "workspace_created", "grain": "week",
                }})),
            )
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        r.body["key"].as_str().unwrap().to_owned()
    }

    async fn dashboard(&self, who: &Browser, slug: &str, cards: Value) -> Reply {
        self.call(
            who,
            "POST",
            DASHBOARDS,
            DASHBOARDS,
            Some(
                json!({"slug": slug, "name": format!("Board {slug}"), "namespace": "toucan",
                        "cards": cards}),
            ),
        )
        .await
    }

    async fn insight(&self, who: &Browser, name: &str) -> Reply {
        self.call(
            who,
            "POST",
            INSIGHTS,
            INSIGHTS,
            Some(json!({"name": name, "kind": "funnel", "query": funnel(), "namespace": "toucan"})),
        )
        .await
    }

    async fn set_default_dashboard(&self, slug: &str) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind("product.default_dashboard")
            .bind(json!(slug))
            .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
            .execute(self.t.test.admin())
            .await
            .unwrap();
        self.t.app.platform.settings.load().await.unwrap();
    }

    async fn set_gate(&self, on: bool) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind("product.enabled")
            .bind(json!({"all": on, "groups": [], "users": [], "percentage": 0}))
            .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
            .execute(self.t.test.admin())
            .await
            .unwrap();
        self.t.app.platform.settings.load().await.unwrap();
    }
}

#[tokio::test]
async fn every_product_route_answers_503_while_the_gate_is_off() {
    let w = world().await;
    let made = w.dashboard(&w.tom, "board", json!([])).await;
    assert_eq!(made.status, 201, "{}", made.body);
    let insight = w.insight(&w.tom, "Funnel").await;
    let id = insight.body["id"].as_str().unwrap().to_owned();
    w.set_gate(false).await;
    let body = || Some(json!({"name": "X", "namespace": "toucan"}));
    let insight_body =
        || Some(json!({"name": "X", "kind": "funnel", "query": funnel(), "namespace": "toucan"}));
    for (method, template, uri, b) in [
        ("GET", DASHBOARDS, DASHBOARDS.to_owned(), None),
        ("POST", DASHBOARDS, DASHBOARDS.to_owned(), body()),
        ("GET", DASHBOARD, format!("{DASHBOARDS}/board"), None),
        ("PATCH", DASHBOARD, format!("{DASHBOARDS}/board"), body()),
        (
            "POST",
            DASHBOARD_ARCHIVE,
            format!("{DASHBOARDS}/board:archive"),
            None,
        ),
        ("GET", INSIGHTS, INSIGHTS.to_owned(), None),
        ("POST", INSIGHTS, INSIGHTS.to_owned(), insight_body()),
        ("GET", INSIGHT, format!("{INSIGHTS}/{id}"), None),
        ("PATCH", INSIGHT, format!("{INSIGHTS}/{id}"), body()),
        (
            "POST",
            INSIGHT_ARCHIVE,
            format!("{INSIGHTS}/{id}:archive"),
            None,
        ),
    ] {
        let r = w.call(&w.maya, method, template, &uri, b).await;
        assert_eq!(r.status, 503, "{method} {uri}: {}", r.body);
    }
    w.set_gate(true).await;
    let again = w.call(&w.maya, "GET", DASHBOARDS, DASHBOARDS, None).await;
    assert_eq!(again.status, 200);
}

#[tokio::test]
async fn the_dashboard_list_reports_the_default_slug_from_the_setting() {
    let w = world().await;
    let list = w.call(&w.maya, "GET", DASHBOARDS, DASHBOARDS, None).await;
    assert_eq!(list.status, 200, "{}", list.body);
    assert_eq!(list.body["default_slug"], "product-health");
    w.set_default_dashboard("growth").await;
    let list = w.call(&w.maya, "GET", DASHBOARDS, DASHBOARDS, None).await;
    assert_eq!(list.body["default_slug"], "growth");
}

#[tokio::test]
async fn dashboards_create_read_patch_and_archive_with_etags() {
    let w = world().await;
    let key = w.metric("weekly_active").await;
    let insight = w.insight(&w.tom, "Activation funnel").await;
    assert_eq!(insight.status, 201, "{}", insight.body);
    let insight_id = insight.body["id"].as_str().unwrap().to_owned();

    let made = w
        .dashboard(
            &w.tom,
            "board",
            json!([{"kind": "metric", "metric_key": key}, {"kind": "insight", "insight_id": insight_id}]),
        )
        .await;
    assert_eq!(made.status, 201, "{}", made.body);
    assert_eq!(made.etag.as_deref(), Some("\"1\""));
    assert_eq!(made.body["owner_id"], json!(TOM.to_string()));
    assert_eq!(
        made.body["cards"][0],
        json!({"kind": "metric", "metric_key": key})
    );
    assert_eq!(made.body["cards"][1]["kind"], "insight");

    // Read, with a conditional get.
    let got = w
        .call(
            &w.maya,
            "GET",
            DASHBOARD,
            &format!("{DASHBOARDS}/board"),
            None,
        )
        .await;
    assert_eq!(got.status, 200);
    assert_eq!(got.body, made.body);

    // A duplicate slug conflicts; a derived slug works.
    let dup = w.dashboard(&w.tom, "board", json!([])).await;
    assert_eq!(dup.status, 409, "{}", dup.body);
    let derived = w
        .call(
            &w.tom,
            "POST",
            DASHBOARDS,
            DASHBOARDS,
            Some(json!({"name": "Growth Overview", "namespace": "toucan"})),
        )
        .await;
    assert_eq!(derived.status, 201);
    assert_eq!(derived.body["slug"], "growth-overview");

    // Patch: reorder the cards; the order is kept.
    let patched = w
        .call_as(
            &Who::Session(&w.tom),
            "PATCH",
            DASHBOARD,
            &format!("{DASHBOARDS}/board"),
            Some(json!({"cards": [
                {"kind": "insight", "insight_id": insight_id},
                {"kind": "metric", "metric_key": key},
                {"kind": "metric", "metric_key": key},
            ], "notes_md": "Notes"})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    assert_eq!(patched.etag.as_deref(), Some("\"2\""));
    assert_eq!(patched.body["cards"][0]["kind"], "insight");
    assert_eq!(patched.body["cards"].as_array().unwrap().len(), 3);
    assert_eq!(patched.body["notes_md"], "Notes");

    // A stale If-Match is refused with 412.
    let stale = w
        .call_as(
            &Who::Session(&w.tom),
            "PATCH",
            DASHBOARD,
            &format!("{DASHBOARDS}/board"),
            Some(json!({"name": "Renamed"})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);

    // An unknown metric key, a bad key and an unknown insight come back with pointers.
    let unknown = w
        .call(
            &w.tom,
            "PATCH",
            DASHBOARD,
            &format!("{DASHBOARDS}/board"),
            Some(json!({"cards": [
                {"kind": "metric", "metric_key": "MET-99999"},
                {"kind": "metric", "metric_key": "nope"},
                {"kind": "insight", "insight_id": uuid::Uuid::now_v7()},
            ]})),
        )
        .await;
    assert_eq!(unknown.status, 422, "{}", unknown.body);
    assert_eq!(
        pointers(&unknown.body),
        [
            "/cards/0/metric_key",
            "/cards/1/metric_key",
            "/cards/2/insight_id"
        ]
    );
    // The failed patch changed nothing.
    let after = w
        .call(
            &w.tom,
            "GET",
            DASHBOARD,
            &format!("{DASHBOARDS}/board"),
            None,
        )
        .await;
    assert_eq!(after.body["cards"].as_array().unwrap().len(), 3);

    // The 25th card is refused; 24 are fine.
    let many = |n: usize| json!({"cards": (0..n).map(|_| json!({"kind": "metric", "metric_key": key})).collect::<Vec<_>>()});
    let too_many = w
        .call(
            &w.tom,
            "PATCH",
            DASHBOARD,
            &format!("{DASHBOARDS}/board"),
            Some(many(25)),
        )
        .await;
    assert_eq!(too_many.status, 422);
    assert_eq!(pointers(&too_many.body), ["/cards"]);
    let ok = w
        .call(
            &w.tom,
            "PATCH",
            DASHBOARD,
            &format!("{DASHBOARDS}/board"),
            Some(many(24)),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.body);

    // The slug is immutable; there is no PUT.
    let slug = w
        .call(
            &w.tom,
            "PATCH",
            DASHBOARD,
            &format!("{DASHBOARDS}/board"),
            Some(json!({"slug": "x"})),
        )
        .await;
    assert_eq!(slug.status, 422);
    assert_eq!(pointers(&slug.body), ["/slug"]);
    let doc = serde_json::to_value(wrapt_app::http::document(&w.t.app).unwrap()).unwrap();
    let ops = &doc["paths"]["/api/v1/product/dashboards/{slug}"];
    assert!(
        ops.get("patch").is_some() && ops.get("put").is_none(),
        "{ops}"
    );

    // Archive hides it from the list, keeps it readable and is idempotent.
    let archived = w
        .call(
            &w.tom,
            "POST",
            DASHBOARD_ARCHIVE,
            &format!("{DASHBOARDS}/board:archive"),
            None,
        )
        .await;
    assert_eq!(archived.status, 200, "{}", archived.body);
    assert!(!archived.body["archived_at"].is_null());
    let again = w
        .call(
            &w.tom,
            "POST",
            DASHBOARD_ARCHIVE,
            &format!("{DASHBOARDS}/board:archive"),
            None,
        )
        .await;
    assert_eq!(again.body["version"], archived.body["version"]);
    let list = w.call(&w.tom, "GET", DASHBOARDS, DASHBOARDS, None).await;
    let slugs: Vec<&str> = list.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs, ["growth-overview"]);
    let archived_list = w
        .call(
            &w.tom,
            "GET",
            DASHBOARDS,
            &format!("{DASHBOARDS}?archived=true"),
            None,
        )
        .await;
    assert_eq!(archived_list.body["items"][0]["slug"], "board");
    let edit = w
        .call(
            &w.tom,
            "PATCH",
            DASHBOARD,
            &format!("{DASHBOARDS}/board"),
            Some(json!({"name": "N"})),
        )
        .await;
    assert_eq!(edit.status, 409);
}

#[tokio::test]
async fn only_the_owner_or_an_admin_edits_and_guests_agents_and_scopes_are_checked() {
    let w = world().await;
    // Maya (administrator) creates; Tom (member) can read but not edit or archive.
    assert_eq!(w.dashboard(&w.maya, "mayas", json!([])).await.status, 201);
    let url = format!("{DASHBOARDS}/mayas");
    assert_eq!(
        w.call(&w.tom, "GET", DASHBOARD, &url, None).await.status,
        200
    );
    let denied = w
        .call(
            &w.tom,
            "PATCH",
            DASHBOARD,
            &url,
            Some(json!({"name": "Mine now"})),
        )
        .await;
    assert_eq!(denied.status, 403, "{}", denied.body);
    let denied = w
        .call(
            &w.tom,
            "POST",
            DASHBOARD_ARCHIVE,
            &format!("{url}:archive"),
            None,
        )
        .await;
    assert_eq!(denied.status, 403);
    // Tom's own board: Maya (admin) may edit it.
    assert_eq!(w.dashboard(&w.tom, "toms", json!([])).await.status, 201);
    let by_admin = w
        .call(
            &w.maya,
            "PATCH",
            DASHBOARD,
            &format!("{DASHBOARDS}/toms"),
            Some(json!({"name": "Renamed by admin"})),
        )
        .await;
    assert_eq!(by_admin.status, 200, "{}", by_admin.body);
    // The same for insights.
    let insight = w.insight(&w.maya, "Mayas funnel").await;
    let path = format!("{INSIGHTS}/{}", insight.body["id"].as_str().unwrap());
    let denied = w
        .call(&w.tom, "PATCH", INSIGHT, &path, Some(json!({"name": "X"})))
        .await;
    assert_eq!(denied.status, 403);
    let denied = w
        .call(
            &w.tom,
            "POST",
            INSIGHT_ARCHIVE,
            &format!("{path}:archive"),
            None,
        )
        .await;
    assert_eq!(denied.status, 403);

    // Guests see nothing.
    for (method, template, uri, b) in [
        ("GET", DASHBOARDS, DASHBOARDS.to_owned(), None),
        ("GET", DASHBOARD, url.clone(), None),
        (
            "POST",
            DASHBOARDS,
            DASHBOARDS.to_owned(),
            Some(json!({"name": "G", "namespace": "toucan"})),
        ),
        ("GET", INSIGHTS, INSIGHTS.to_owned(), None),
    ] {
        let r = w.call(&w.gia, method, template, &uri, b).await;
        assert_eq!(r.status, 404, "{method} {uri}: {}", r.body);
    }

    // Tokens: product:read reads and cannot write; product:write writes; web:read sees nothing.
    let read = w.token(&w.tom, &["product:read"]).await;
    let write = w.token(&w.tom, &["product:read", "product:write"]).await;
    let other = w.token(&w.tom, &["web:read"]).await;
    let new = || Some(json!({"name": "By token", "namespace": "toucan"}));
    let r = w
        .call_as(
            &Who::Bearer(&read),
            "GET",
            DASHBOARDS,
            DASHBOARDS,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, 200);
    let r = w
        .call_as(
            &Who::Bearer(&read),
            "POST",
            DASHBOARDS,
            DASHBOARDS,
            new(),
            &[],
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    let r = w
        .call_as(
            &Who::Bearer(&write),
            "POST",
            DASHBOARDS,
            DASHBOARDS,
            new(),
            &[],
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    let r = w
        .call_as(
            &Who::Bearer(&other),
            "GET",
            DASHBOARDS,
            DASHBOARDS,
            None,
            &[],
        )
        .await;
    assert_eq!(r.status, 404);

    // Agent principals read but cannot write (service level).
    let svc = w.service();
    let agent = w.cx(PrincipalKind::Agent, Role::Member);
    assert!(svc.list_dashboards(&agent, false).await.is_ok());
    let body = CreateDashboard {
        slug: None,
        name: "Agent".to_owned(),
        description: String::new(),
        notes_md: String::new(),
        namespace: "toucan".to_owned(),
        cards: vec![],
    };
    assert_eq!(
        svc.create_dashboard(&agent, body).await.unwrap_err(),
        ProductError::AgentWriteUnavailable
    );
    assert_eq!(
        svc.update_dashboard(&agent, "toms", UpdateDashboard::default(), None)
            .await
            .unwrap_err(),
        ProductError::AgentWriteUnavailable
    );
    assert_eq!(
        svc.archive_dashboard(&agent, "toms", None)
            .await
            .unwrap_err(),
        ProductError::AgentWriteUnavailable
    );
}

#[tokio::test]
async fn insights_validate_their_query_by_kind_and_filter_by_kind() {
    let w = world().await;
    let made = w.insight(&w.tom, "Activation funnel").await;
    assert_eq!(made.status, 201, "{}", made.body);
    assert_eq!(made.body["kind"], "funnel");
    assert_eq!(made.body["query"]["steps"][0]["event"], "signed_up");
    let id = made.body["id"].as_str().unwrap().to_owned();
    let url = format!("{INSIGHTS}/{id}");

    // A retention insight too; the list filters by kind.
    let retention = w
        .call(
            &w.tom,
            "POST",
            INSIGHTS,
            INSIGHTS,
            Some(json!({"name": "Retention", "kind": "retention", "namespace": "toucan", "query": {
                "kind": "retention", "cohort": "workspace_created", "return": {"any_event": true},
                "period": "week", "periods": 8, "mode": "bounded", "unit": "account",
                "range": {"last": "90d"},
            }})),
        )
        .await;
    assert_eq!(retention.status, 201, "{}", retention.body);
    let all = w.call(&w.tom, "GET", INSIGHTS, INSIGHTS, None).await;
    assert_eq!(all.body["items"].as_array().unwrap().len(), 2);
    let only = w
        .call(
            &w.tom,
            "GET",
            INSIGHTS,
            &format!("{INSIGHTS}?kind=retention"),
            None,
        )
        .await;
    assert_eq!(only.body["items"].as_array().unwrap().len(), 1);
    assert_eq!(only.body["items"][0]["name"], "Retention");

    // A query that is not an AdHocQuery names the offending field.
    let mut bad = funnel();
    bad["steps"][1]["event"] = json!(42);
    let r = w
        .call(
            &w.tom,
            "POST",
            INSIGHTS,
            INSIGHTS,
            Some(json!({"name": "Bad", "kind": "funnel", "query": bad, "namespace": "toucan"})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert!(
        pointers(&r.body).iter().any(|p| p.starts_with("/query")),
        "{}",
        r.body
    );
    let mut missing = funnel();
    missing.as_object_mut().unwrap().remove("window");
    let r = w
        .call(
            &w.tom,
            "POST",
            INSIGHTS,
            INSIGHTS,
            Some(json!({"name": "Bad", "kind": "funnel", "query": missing, "namespace": "toucan"})),
        )
        .await;
    assert_eq!(r.status, 422);
    // The query's kind must be the insight's kind.
    let r = w
        .call(
            &w.tom,
            "POST",
            INSIGHTS,
            INSIGHTS,
            Some(json!({"name": "Bad", "kind": "trend", "query": funnel(), "namespace": "toucan"})),
        )
        .await;
    assert_eq!(r.status, 422);
    assert_eq!(pointers(&r.body), ["/query/kind"]);
    // C3's web kinds (DT4b) are Web Analytics queries, never a product insight.
    for web in [
        json!({"kind": "web_stats", "range": {"last": "28d"}}),
        json!({"kind": "sessions", "range": {"last": "28d"}, "dimension": "channel"}),
        json!({"kind": "live"}),
    ] {
        let r = w
            .call(
                &w.tom,
                "POST",
                INSIGHTS,
                INSIGHTS,
                Some(json!({"name": "Web", "kind": "trend", "query": web, "namespace": "toucan"})),
            )
            .await;
        assert_eq!(r.status, 422, "{web}: {}", r.body);
        assert!(
            pointers(&r.body).iter().any(|p| p.starts_with("/query")),
            "{web}: {}",
            r.body
        );
    }

    // Patch: a new query of the same kind, a stale tag, an immutable kind.
    let mut next = funnel();
    next["window"] = json!("7d");
    let ok = w
        .call_as(
            &Who::Session(&w.tom),
            "PATCH",
            INSIGHT,
            &url,
            Some(json!({"query": next, "name": "Activation 7d"})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    assert_eq!(ok.body["version"], 2);
    assert_eq!(ok.body["query"]["window"], "7d");
    let stale = w
        .call_as(
            &Who::Session(&w.tom),
            "PATCH",
            INSIGHT,
            &url,
            Some(json!({"name": "Late"})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(stale.status, 412);
    let kind = w
        .call(
            &w.tom,
            "PATCH",
            INSIGHT,
            &url,
            Some(json!({"kind": "trend"})),
        )
        .await;
    assert_eq!(kind.status, 422);
    assert_eq!(pointers(&kind.body), ["/kind"]);

    // Archive leaves the default list and a dashboard cannot add it any more.
    let archived = w
        .call(
            &w.tom,
            "POST",
            INSIGHT_ARCHIVE,
            &format!("{url}:archive"),
            None,
        )
        .await;
    assert_eq!(archived.status, 200);
    let left = w.call(&w.tom, "GET", INSIGHTS, INSIGHTS, None).await;
    assert_eq!(left.body["items"].as_array().unwrap().len(), 1);
    let r = w
        .dashboard(
            &w.tom,
            "late",
            json!([{"kind": "insight", "insight_id": id}]),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(pointers(&r.body), ["/cards/0/insight_id"]);
}

#[tokio::test]
async fn a_dashboard_is_a_linkable_entity_that_notes_attach_to() {
    let w = world().await;
    assert_eq!(
        w.dashboard(&w.tom, "product-health", json!([]))
            .await
            .status,
        201
    );
    let resolve = |r: &str| format!("/api/v1/refs:resolve?refs={r}");
    let one = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/refs:resolve",
            &resolve("dashboard:product-health"),
            None,
        )
        .await;
    assert_eq!(one.status, 200, "{}", one.body);
    let item = &one.body["items"][0];
    assert_eq!(item["state"], "active");
    assert_eq!(item["title"], "Board product-health");
    assert_eq!(item["entity_type"], "dashboard");
    assert_eq!(item["module"], "product");
    assert_eq!(item["url"], "/product?dashboard=product-health");

    // A note attaches to the dashboard through Notes' `attach_to` (C9).
    let space = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/notes/spaces",
            "/api/v1/notes/spaces",
            Some(json!({"name": "Fictional product", "kind": "workspace"})),
        )
        .await;
    assert_eq!(space.status, 201, "{}", space.body);
    let note = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/notes",
            "/api/v1/notes",
            Some(json!({"space_id": space.body["id"], "title": "Weekly review",
                        "markdown": "Notes on the board", "attach_to": ["dashboard:product-health"]})),
        )
        .await;
    assert_eq!(note.status, 201, "{}", note.body);
    assert_eq!(note.body["attached"][0]["ref"], "dashboard:product-health");
    assert_eq!(note.body["attached"][0]["title"], "Board product-health");

    // A rename updates the entity title and the chip.
    let renamed = w
        .call(
            &w.tom,
            "PATCH",
            DASHBOARD,
            &format!("{DASHBOARDS}/product-health"),
            Some(json!({"name": "Product health, renamed"})),
        )
        .await;
    assert_eq!(renamed.status, 200);
    let two = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/refs:resolve",
            &resolve("dashboard:product-health"),
            None,
        )
        .await;
    assert_eq!(two.body["items"][0]["title"], "Product health, renamed");

    // Archive marks the entity archived.
    let archived = w
        .call(
            &w.tom,
            "POST",
            DASHBOARD_ARCHIVE,
            &format!("{DASHBOARDS}/product-health:archive"),
            None,
        )
        .await;
    assert_eq!(archived.status, 200);
    let three = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/refs:resolve",
            &resolve("dashboard:product-health"),
            None,
        )
        .await;
    assert_eq!(three.body["items"][0]["state"], "archived");
}

#[tokio::test]
async fn the_seed_is_idempotent_and_adds_only_metrics_that_exist() {
    let w = world().await;
    let maya = Ctx::builder(
        Actor::User { user_id: MAYA },
        Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
        {
            let clock: Arc<dyn Clock> = w.t.clock.clone();
            clock
        },
    )
    .build()
    .unwrap();
    let deps = w.deps();
    wrapt_product::seed(&deps, &maya).await.unwrap();
    wrapt_product::seed(&deps, &maya).await.unwrap();

    let board = w
        .call(
            &w.maya,
            "GET",
            DASHBOARD,
            &format!("{DASHBOARDS}/product-health"),
            None,
        )
        .await;
    assert_eq!(board.status, 200, "{}", board.body);
    assert_eq!(board.body["name"], "Product health");
    assert_eq!(board.body["namespace"], "demo");
    // No catalog metrics yet: only the two insights.
    let cards = board.body["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert!(cards.iter().all(|c| c["kind"] == "insight"));
    let insights = w.call(&w.maya, "GET", INSIGHTS, INSIGHTS, None).await;
    let names: Vec<&str> = insights.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["Activation funnel", "Weekly retention by signup cohort"]
    );

    // Once the catalog has one of the mockup's metrics, the next seed adds its card (once).
    let key = w.metric_in("activation_7d", "demo").await;
    wrapt_product::seed(&deps, &maya).await.unwrap();
    wrapt_product::seed(&deps, &maya).await.unwrap();
    let board = w
        .call(
            &w.maya,
            "GET",
            DASHBOARD,
            &format!("{DASHBOARDS}/product-health"),
            None,
        )
        .await;
    let cards = board.body["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 3, "{cards:?}");
    assert_eq!(
        cards
            .iter()
            .filter(|c| c["metric_key"] == json!(key))
            .count(),
        1
    );
}

#[tokio::test]
async fn the_seed_builds_the_four_metric_cards_and_two_insights_of_the_demo_dashboard() {
    let w = world().await;
    let maya = w.seed_cx();
    let deps = w.deps();
    let mut keys = Vec::new();
    for slug in [
        "weekly_active_workspaces",
        "activation_7d",
        "items_created_per_week",
        "item_completion_rate",
    ] {
        keys.push(w.metric_in(slug, "demo").await);
    }
    wrapt_product::seed(&deps, &maya).await.unwrap();
    wrapt_product::seed(&deps, &maya).await.unwrap();
    let board = w
        .call(
            &w.maya,
            "GET",
            DASHBOARD,
            &format!("{DASHBOARDS}/product-health"),
            None,
        )
        .await;
    assert_eq!(board.body["namespace"], "demo", "{}", board.body);
    let cards = board.body["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 6, "{cards:?}");
    let metric_keys: Vec<_> = cards
        .iter()
        .filter(|c| c["kind"] == "metric")
        .map(|c| c["metric_key"].clone())
        .collect();
    assert_eq!(
        metric_keys,
        keys.iter().map(|k| json!(k)).collect::<Vec<_>>()
    );
    assert_eq!(cards.iter().filter(|c| c["kind"] == "insight").count(), 2);
    let insights = w.call(&w.maya, "GET", INSIGHTS, INSIGHTS, None).await;
    assert!(
        insights.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["namespace"] == "demo"),
        "{}",
        insights.body
    );
}

/// PJ8a: with the project registry unwired the creates stamp the Default project, because
/// `project_id` is NOT NULL after the contract step.
#[tokio::test]
async fn creates_without_a_project_registry_stamp_the_default_project() {
    let w = world().await;
    let mut deps = w.deps();
    deps.projects = None;
    let svc = product_service(deps);
    let cx = w.cx(PrincipalKind::Session, Role::Member);
    let dash = svc
        .create_dashboard(
            &cx,
            CreateDashboard {
                slug: Some("unwired".to_owned()),
                name: "Unwired".to_owned(),
                description: String::new(),
                notes_md: String::new(),
                namespace: "toucan".to_owned(),
                cards: vec![],
            },
        )
        .await
        .unwrap();
    let insight = svc
        .create_insight(
            &cx,
            wrapt_product_api::CreateInsight {
                name: "Unwired".to_owned(),
                kind: wrapt_product_api::InsightKind::Funnel,
                query: funnel(),
                namespace: "toucan".to_owned(),
            },
        )
        .await
        .unwrap();
    let default = wrapt_projects_api::DEFAULT_PROJECT_ID;
    let d: uuid::Uuid =
        sqlx::query_scalar("SELECT project_id FROM product.dashboard WHERE slug = $1")
            .bind(&dash.slug)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    let i: uuid::Uuid =
        sqlx::query_scalar("SELECT project_id FROM product.saved_insight WHERE id = $1")
            .bind(insight.id)
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!((d, i), (default, default));
}
