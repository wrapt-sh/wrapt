//! The web analytics REST API through the composed HTTP app (DT5a groups 2 and 3, plan D2 to
//! D4, D8, D9): member property summaries, goals, virtual events (including the concurrent
//! create/archive race of review B1) and channel rule sets. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_text, build_on, config,
    grant_platform_roles, http_app, load_fixture_people, send,
};
use wrapt_analytics::{AnalyticsDeps, service as analytics_service};
use wrapt_app::ProcessRole;
use wrapt_core::Actor;
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_testkit::TestDb;
use wrapt_web::{WebDeps, service as web_service};
use wrapt_web_api::{
    CreateGoal, CreateVirtualEvent, GoalDefinition, GoalKind, RuleField, VirtualEventBase,
    VirtualEventDefinition, VirtualEventRule, WebError,
};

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

const GOALS: &str = "/api/v1/web/properties/{property}/goals";
const GOAL: &str = "/api/v1/web/properties/{property}/goals/{slug}";
const GOAL_ARCHIVE: &str = "/api/v1/web/properties/{property}/goals/{slug}:archive";
const VES: &str = "/api/v1/web/properties/{property}/virtual-events";
const VE: &str = "/api/v1/web/properties/{property}/virtual-events/{slug}";
const VE_ARCHIVE: &str = "/api/v1/web/properties/{property}/virtual-events/{slug}:archive";
const RULES: &str = "/api/v1/web/properties/{property}/channel-rules";
const VERSIONS: &str = "/api/v1/web/properties/{property}/channel-rules/versions";
const PROPS: &str = "/api/v1/web/properties";
const PROP: &str = "/api/v1/web/properties/{property}";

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

    async fn create_property(&self, slug: &str, host: &str) -> Value {
        let r = self
            .call(
                &self.maya,
                "POST",
                "/api/v1/analytics/properties",
                "/api/v1/analytics/properties",
                Some(json!({
                    "slug": slug, "name": format!("Fictional {slug}"), "kind": "web",
                    "hosts": [{"host": host}], "internal_networks": ["192.0.2.0/24"],
                })),
            )
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        r.body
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

    async fn events(&self, ty: &str) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT payload FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id",
        )
        .bind(ty)
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    fn service(&self) -> wrapt_web::Service {
        let p = &self.t.app.platform;
        let analytics = analytics_service(AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse: None,
            archive: None,
            jobs: p.late_jobs.clone(),
        });
        let analytics = Arc::new(analytics);
        web_service(WebDeps {
            db: p.db.clone(),
            settings: p.settings.clone(),
            events: p.events.clone(),
            properties: analytics.clone(),
            query: analytics.clone(),
            catalog: analytics.clone(),
            catalog_reads: analytics,
            jobs: p.late_jobs.clone(),
            ..wrapt_app::modules::web::deps(p)
        })
    }

    fn cx(&self, kind: PrincipalKind, role: Role) -> Ctx {
        let principal = Principal::new(TOM, role, kind);
        let clock: Arc<dyn Clock> = self.t.clock.clone();
        Ctx::builder(Actor::User { user_id: TOM }, principal, clock)
            .build()
            .unwrap()
    }
}

fn goal_body(slug: &str) -> Value {
    json!({"slug": slug, "name": "Signed up", "kind": "event",
           "definition": {"event": "signup_completed", "filters": [
               {"field": "properties.plan", "op": "eq", "value": "pro"}]}})
}

fn ve_body(slug: &str) -> Value {
    json!({"slug": slug, "name": "Billing toggle", "event": "$click",
           "rules": [{"field": "data_track", "op": "eq", "value": "billing-toggle"},
                     {"field": "path", "op": "eq", "value": "/pricing"}]})
}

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

// ------------------------------------------------------------------ property summaries

#[tokio::test]
async fn members_and_read_tokens_read_property_summaries_without_secrets() {
    let w = world().await;
    let made = w.create_property("shop", "www.shop.example").await;
    let first_key = made["property"]["browser_keys"][0]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    // Rotate: the old key stays valid for a week, but the summary shows only the current key.
    let rotated = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/analytics/properties/{slug}:rotateBrowserKey",
            "/api/v1/analytics/properties/shop:rotateBrowserKey",
            None,
        )
        .await;
    assert_eq!(rotated.status, 200);
    let current = rotated.body["browser_keys"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["expires_at"].is_null())
        .unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(current, first_key);

    let read_token = w.token(&w.tom, &["web:read"]).await;
    for who in [Who::Session(&w.tom), Who::Bearer(&read_token)] {
        let list = w.call_as(&who, "GET", PROPS, PROPS, None, &[]).await;
        assert_eq!(list.status, 200, "{}", list.body);
        let item = &list.body["items"][0];
        assert_eq!(item["slug"], "shop");
        assert_eq!(item["kind"], "web");
        assert_eq!(item["namespace"], "shop");
        assert_eq!(item["hosts"][0]["host"], "www.shop.example");
        assert_eq!(item["browser_key"], current);
        assert_eq!(item["consent_policy"]["version"], 1);
        assert_eq!(item["consent_policy"]["default_mode"], "full");
        let one = w
            .call_as(&who, "GET", PROP, "/api/v1/web/properties/shop", None, &[])
            .await;
        assert_eq!(one.status, 200);
        assert_eq!(&one.body, item);
        let text = one.body.to_string();
        assert!(
            !text.contains("write_keys") && !text.contains("hxsk_"),
            "{text}"
        );
        assert!(
            !text.contains("internal_networks") && !text.contains("192.0.2."),
            "{text}"
        );
        assert!(
            !text.contains(&first_key),
            "only the current browser key: {text}"
        );
    }
    let missing = w
        .call(&w.tom, "GET", PROP, "/api/v1/web/properties/nope", None)
        .await;
    assert_eq!(missing.status, 404);
    // A guest sees nothing.
    assert_eq!(w.call(&w.gia, "GET", PROPS, PROPS, None).await.status, 404);
    assert_eq!(
        w.call(&w.gia, "GET", PROP, "/api/v1/web/properties/shop", None)
            .await
            .status,
        404
    );
}

// ------------------------------------------------------------------ goals

#[tokio::test]
async fn goals_create_read_patch_archive_with_events_and_versions() {
    let w = world().await;
    w.create_property("shop", "www.shop.example").await;
    let list = Who::Session(&w.tom);
    let created = w
        .call_as(
            &list,
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(goal_body("signed_up")),
            &[],
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.body);
    assert_eq!(created.etag.as_deref(), Some("\"1\""));
    assert_eq!(created.body["version"], 1);
    assert_eq!(created.body["kind"], "event");
    assert_eq!(created.body["matches"]["event"], "signup_completed");
    assert_eq!(created.body["created_by"], TOM.as_uuid().to_string());
    let via: Value =
        sqlx::query_scalar("SELECT created_via FROM web.goal WHERE slug = 'signed_up'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(via["user_id"], TOM.as_uuid().to_string(), "{via}");

    let ev = w.events("web.goal.created").await;
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0]["property"], "shop");
    assert_eq!(ev[0]["slug"], "signed_up");
    assert_eq!(ev[0]["kind"], "event");
    assert_eq!(ev[0]["version"], 1);
    assert_eq!(ev[0]["definition"]["event"], "signup_completed");

    // Duplicate slug.
    let dup = w
        .call_as(
            &list,
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(goal_body("signed_up")),
            &[],
        )
        .await;
    assert_eq!(dup.status, 409);
    assert_eq!(dup.body["reason"], "slug_in_use");

    // A path goal resolves to a pageview prefix.
    let path = w
        .call_as(
            &list,
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(json!({"slug": "docs_visit", "name": "Docs", "kind": "path",
                        "definition": {"pattern": "/docs/*"}})),
            &[],
        )
        .await;
    assert_eq!(path.status, 201, "{}", path.body);
    assert_eq!(path.body["matches"]["event"], "$pageview");
    assert_eq!(path.body["matches"]["filters"][0]["op"], "starts_with");
    assert_eq!(path.body["matches"]["filters"][0]["value"], "/docs/");

    // Validation errors carry pointers.
    let bad = w
        .call_as(
            &list,
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(json!({"slug": "Bad", "name": "", "kind": "path",
                        "definition": {"pattern": "/a/*/b"}})),
            &[],
        )
        .await;
    assert_eq!(bad.status, 422, "{}", bad.body);
    let mut p = pointers(&bad.body);
    p.sort();
    assert_eq!(p, ["/definition/pattern", "/name", "/slug"]);

    // Read, with an ETag and a 304.
    let one = w
        .call_as(
            &list,
            "GET",
            GOAL,
            "/api/v1/web/properties/shop/goals/signed_up",
            None,
            &[],
        )
        .await;
    assert_eq!(one.status, 200);
    assert_eq!(one.etag.as_deref(), Some("\"1\""));
    let not_modified = w
        .call_as(
            &list,
            "GET",
            GOAL,
            "/api/v1/web/properties/shop/goals/signed_up",
            None,
            &[("if-none-match", "\"1\"")],
        )
        .await;
    assert_eq!(not_modified.status, 304);

    // Patch: name; version 2 and an updated event.
    let url = "/api/v1/web/properties/shop/goals/signed_up";
    let patched = w
        .call_as(
            &list,
            "PATCH",
            GOAL,
            url,
            Some(json!({"name": "Pro signup"})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    assert_eq!(patched.body["name"], "Pro signup");
    assert_eq!(patched.body["version"], 2);
    assert_eq!(w.events("web.goal.updated").await.len(), 1);

    // A stale If-Match.
    let stale = w
        .call_as(
            &list,
            "PATCH",
            GOAL,
            url,
            Some(json!({"name": "x"})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["code"], "version_conflict");

    // The slug cannot change.
    let slug = w
        .call_as(
            &list,
            "PATCH",
            GOAL,
            url,
            Some(json!({"slug": "other"})),
            &[],
        )
        .await;
    assert_eq!(slug.status, 422);
    assert_eq!(pointers(&slug.body), ["/slug"]);

    // Archive: leaves the default list, appears in archived=true, emits once, idempotent.
    let archive_url = "/api/v1/web/properties/shop/goals/signed_up:archive";
    let archived = w
        .call_as(&list, "POST", GOAL_ARCHIVE, archive_url, None, &[])
        .await;
    assert_eq!(archived.status, 200, "{}", archived.body);
    assert!(archived.body["archived_at"].is_string());
    assert_eq!(archived.body["version"], 3);
    let again = w
        .call_as(&list, "POST", GOAL_ARCHIVE, archive_url, None, &[])
        .await;
    assert_eq!(again.status, 200);
    assert_eq!(again.body["version"], 3);
    assert_eq!(w.events("web.goal.archived").await.len(), 1);
    let live = w
        .call_as(
            &list,
            "GET",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            None,
            &[],
        )
        .await;
    let slugs: Vec<_> = live.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs, ["docs_visit"]);
    let gone = w
        .call_as(
            &list,
            "GET",
            GOALS,
            "/api/v1/web/properties/shop/goals?archived=true",
            None,
            &[],
        )
        .await;
    assert_eq!(gone.body["items"][0]["slug"], "signed_up");
    // An archived goal cannot be patched and keeps its slug.
    let patch_archived = w
        .call_as(
            &list,
            "PATCH",
            GOAL,
            url,
            Some(json!({"name": "again"})),
            &[],
        )
        .await;
    assert_eq!(patch_archived.status, 409);
    let reuse = w
        .call_as(
            &list,
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(goal_body("signed_up")),
            &[],
        )
        .await;
    assert_eq!(reuse.status, 409);
    // Unknown property.
    let none = w
        .call_as(
            &list,
            "GET",
            GOALS,
            "/api/v1/web/properties/nope/goals",
            None,
            &[],
        )
        .await;
    assert_eq!(none.status, 404);
}

#[tokio::test]
async fn virtual_events_and_goals_on_them() {
    let w = world().await;
    w.create_property("shop", "www.shop.example").await;
    let me = Who::Session(&w.tom);
    let ve = w
        .call_as(
            &me,
            "POST",
            VES,
            "/api/v1/web/properties/shop/virtual-events",
            Some(ve_body("pricing_billing_toggle")),
            &[],
        )
        .await;
    assert_eq!(ve.status, 201, "{}", ve.body);
    assert_eq!(ve.body["matches"]["event"], "$click");
    assert_eq!(
        ve.body["matches"]["filters"][0]["field"],
        "properties.data_track"
    );
    assert_eq!(ve.body["matches"]["filters"][1]["field"], "path");
    let ve_url = "/api/v1/web/properties/shop/virtual-events/pricing_billing_toggle";

    // Validation: a `$` slug and zero rules.
    let bad = w
        .call_as(
            &me,
            "POST",
            VES,
            "/api/v1/web/properties/shop/virtual-events",
            Some(json!({"slug": "$x", "name": "x", "event": "$click", "rules": []})),
            &[],
        )
        .await;
    assert_eq!(bad.status, 422);
    let mut p = pointers(&bad.body);
    p.sort();
    assert_eq!(p, ["/rules", "/slug"]);
    let dup = w
        .call_as(
            &me,
            "POST",
            VES,
            "/api/v1/web/properties/shop/virtual-events",
            Some(ve_body("pricing_billing_toggle")),
            &[],
        )
        .await;
    assert_eq!(dup.status, 409);

    // A goal on it resolves to its match; a missing one is refused at the pointer.
    let goal = w
        .call_as(
            &me,
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(
                json!({"slug": "toggled", "name": "Toggled", "kind": "virtual_event",
                        "definition": {"virtual_event": "pricing_billing_toggle"}}),
            ),
            &[],
        )
        .await;
    assert_eq!(goal.status, 201, "{}", goal.body);
    assert_eq!(
        goal.body["definition"]["virtual_event"],
        "pricing_billing_toggle"
    );
    assert_eq!(goal.body["matches"]["event"], "$click");
    let ev = w.events("web.goal.created").await;
    assert_eq!(ev[0]["virtual_event"], "pricing_billing_toggle");
    assert!(ev[0]["definition"].is_null());
    let missing = w
        .call_as(
            &me,
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(json!({"slug": "g2", "name": "G2", "kind": "virtual_event",
                        "definition": {"virtual_event": "nope"}})),
            &[],
        )
        .await;
    assert_eq!(missing.status, 422);
    assert_eq!(pointers(&missing.body), ["/definition/virtual_event"]);

    // In use: archive refused until the goal is archived.
    let archive_ve = format!("{ve_url}:archive");
    let in_use = w
        .call_as(&me, "POST", VE_ARCHIVE, &archive_ve, None, &[])
        .await;
    assert_eq!(in_use.status, 409, "{}", in_use.body);
    assert_eq!(in_use.body["reason"], "in_use");
    let _ = w
        .call_as(
            &me,
            "POST",
            GOAL_ARCHIVE,
            "/api/v1/web/properties/shop/goals/toggled:archive",
            None,
            &[],
        )
        .await;

    // Patch rules, then archive.
    let patched = w
        .call_as(
            &me,
            "PATCH",
            VE,
            ve_url,
            Some(json!({"rules": [{"field": "el_id", "op": "contains", "value": "toggle"}]})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    assert_eq!(patched.body["version"], 2);
    let stale = w
        .call_as(
            &me,
            "PATCH",
            VE,
            ve_url,
            Some(json!({"name": "n"})),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(stale.status, 412);
    let slug = w
        .call_as(&me, "PATCH", VE, ve_url, Some(json!({"slug": "n"})), &[])
        .await;
    assert_eq!(slug.status, 422);
    assert_eq!(pointers(&slug.body), ["/slug"]);
    let archived = w
        .call_as(&me, "POST", VE_ARCHIVE, &archive_ve, None, &[])
        .await;
    assert_eq!(archived.status, 200, "{}", archived.body);
    assert!(archived.body["archived_at"].is_string());
    // A goal on the archived virtual event is refused.
    let refused = w
        .call_as(
            &me,
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(json!({"slug": "g3", "name": "G3", "kind": "virtual_event",
                        "definition": {"virtual_event": "pricing_billing_toggle"}})),
            &[],
        )
        .await;
    assert_eq!(refused.status, 422);
    assert_eq!(pointers(&refused.body), ["/definition/virtual_event"]);
    let live = w
        .call_as(
            &me,
            "GET",
            VES,
            "/api/v1/web/properties/shop/virtual-events",
            None,
            &[],
        )
        .await;
    assert!(live.body["items"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn authorization_guests_agents_and_the_kill_switch() {
    let w = world().await;
    w.create_property("shop", "www.shop.example").await;
    let guest = Who::Session(&w.gia);
    for (method, template, uri, body) in [
        ("GET", GOALS, "/api/v1/web/properties/shop/goals", None),
        (
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(goal_body("g")),
        ),
        (
            "GET",
            VES,
            "/api/v1/web/properties/shop/virtual-events",
            None,
        ),
        (
            "GET",
            RULES,
            "/api/v1/web/properties/shop/channel-rules",
            None,
        ),
    ] {
        let r = w.call_as(&guest, method, template, uri, body, &[]).await;
        assert_eq!(r.status, 404, "{method} {uri}: {}", r.body);
    }
    // A read-only token reads goals but cannot write.
    let read_token = w.token(&w.tom, &["web:read"]).await;
    let read = Who::Bearer(&read_token);
    let list = w
        .call_as(
            &read,
            "GET",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            None,
            &[],
        )
        .await;
    assert_eq!(list.status, 200);
    let write = w
        .call_as(
            &read,
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(goal_body("g")),
            &[],
        )
        .await;
    assert_eq!(write.status, 403, "{}", write.body);
    // A write token creates goals.
    let write_token = w.token(&w.tom, &["web:write"]).await;
    let ok = w
        .call_as(
            &Who::Bearer(&write_token),
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(goal_body("g")),
            &[],
        )
        .await;
    assert_eq!(ok.status, 201, "{}", ok.body);

    // Agent principals cannot write; they can read.
    let svc = w.service();
    let agent = w.cx(PrincipalKind::Agent, Role::Member);
    let body: CreateGoal = serde_json::from_value(goal_body("agent_goal")).unwrap();
    assert_eq!(
        svc.create_goal(&agent, "shop", body).await.unwrap_err(),
        WebError::AgentWriteUnavailable
    );
    assert_eq!(
        svc.archive_goal(&agent, "shop", "g", None)
            .await
            .unwrap_err(),
        WebError::AgentWriteUnavailable
    );
    assert!(svc.list_goals(&agent, "shop", false).await.is_ok());

    // The kill switch.
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
        .bind("web.enabled")
        .bind(json!({"all": false, "groups": [], "users": [], "percentage": 0}))
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.t.app.platform.settings.load().await.unwrap();
    for (method, template, uri, body) in [
        ("GET", GOALS, "/api/v1/web/properties/shop/goals", None),
        (
            "POST",
            GOALS,
            "/api/v1/web/properties/shop/goals",
            Some(goal_body("h")),
        ),
        ("GET", PROPS, "/api/v1/web/properties", None),
        (
            "GET",
            RULES,
            "/api/v1/web/properties/shop/channel-rules",
            None,
        ),
    ] {
        let r = w.call(&w.maya, method, template, uri, body).await;
        assert_eq!(r.status, 503, "{method} {uri}: {}", r.body);
    }
}

// ------------------------------------------------------------------ the B1 race

fn ve_cmd(slug: &str) -> CreateVirtualEvent {
    CreateVirtualEvent {
        slug: slug.to_owned(),
        name: "VE".to_owned(),
        description: String::new(),
        event: VirtualEventBase::Click,
        rules: vec![VirtualEventRule {
            field: RuleField::DataTrack,
            op: wrapt_analytics_api::MatchOp::Eq,
            value: "x".to_owned(),
        }],
    }
}

fn ve_goal(slug: &str, ve: &str) -> CreateGoal {
    CreateGoal {
        slug: slug.to_owned(),
        name: "G".to_owned(),
        description: String::new(),
        kind: GoalKind::VirtualEvent,
        definition: GoalDefinition::VirtualEvent(VirtualEventDefinition {
            virtual_event: ve.to_owned(),
        }),
    }
}

#[tokio::test]
async fn an_archive_in_flight_makes_a_concurrent_goal_create_refuse() {
    let w = world().await;
    w.create_property("shop", "www.shop.example").await;
    let svc = w.service();
    let cx = w.cx(PrincipalKind::Session, Role::Member);
    svc.create_virtual_event(&cx, "shop", ve_cmd("v"))
        .await
        .unwrap();
    // The archive's first step, held open: the row is locked FOR UPDATE.
    let mut archiving = w.t.test.admin().begin().await.unwrap();
    sqlx::query("SELECT id FROM web.virtual_event WHERE slug = 'v' FOR UPDATE")
        .execute(&mut *archiving)
        .await
        .unwrap();
    let creator = {
        let (svc, cx) = (svc.clone(), cx.clone());
        tokio::spawn(async move { svc.create_goal(&cx, "shop", ve_goal("g", "v")).await })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !creator.is_finished(),
        "the goal create must wait for the archive"
    );
    sqlx::query("UPDATE web.virtual_event SET archived_at = now() WHERE slug = 'v'")
        .execute(&mut *archiving)
        .await
        .unwrap();
    archiving.commit().await.unwrap();
    match creator.await.unwrap() {
        Err(WebError::Validation(e)) => assert_eq!(e[0].pointer, "/definition/virtual_event"),
        other => panic!("{other:?}"),
    }
    let goals: i64 = sqlx::query_scalar("SELECT count(*) FROM web.goal")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(goals, 0);
}

#[tokio::test]
async fn a_goal_create_in_flight_makes_a_concurrent_archive_refuse() {
    let w = world().await;
    w.create_property("shop", "www.shop.example").await;
    let svc = w.service();
    let cx = w.cx(PrincipalKind::Session, Role::Member);
    svc.create_virtual_event(&cx, "shop", ve_cmd("v"))
        .await
        .unwrap();
    // The goal create's first steps, held open: FOR SHARE on the row, then the goal row.
    let mut creating = w.t.test.admin().begin().await.unwrap();
    let (ve_id, property): (uuid::Uuid, i16) =
        sqlx::query_as("SELECT id, property_id FROM web.virtual_event WHERE slug = 'v' FOR SHARE")
            .fetch_one(&mut *creating)
            .await
            .unwrap();
    let archiver = {
        let (svc, cx) = (svc.clone(), cx.clone());
        tokio::spawn(async move { svc.archive_virtual_event(&cx, "shop", "v", None).await })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        !archiver.is_finished(),
        "the archive must wait for the goal create"
    );
    sqlx::query(
        "INSERT INTO web.goal (id, property_id, slug, name, kind, virtual_event_id, version, \
         created_at, updated_at, created_by, created_via, updated_by, updated_via) \
         VALUES ($1, $2, 'g', 'G', 'virtual_event', $3, 1, now(), now(), $4, '{}', $4, '{}')",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(property)
    .bind(ve_id)
    .bind(TOM.as_uuid())
    .execute(&mut *creating)
    .await
    .unwrap();
    creating.commit().await.unwrap();
    assert_eq!(
        archiver.await.unwrap().unwrap_err(),
        WebError::Conflict("in_use".to_owned())
    );
}

#[tokio::test]
async fn goal_create_and_virtual_event_archive_never_both_commit() {
    let w = world().await;
    w.create_property("shop", "www.shop.example").await;
    let svc = w.service();
    let cx = w.cx(PrincipalKind::Session, Role::Member);
    for i in 0..12 {
        let ve = format!("v{i}");
        svc.create_virtual_event(&cx, "shop", ve_cmd(&ve))
            .await
            .unwrap();
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let a = {
            let (svc, cx, b, ve) = (svc.clone(), cx.clone(), barrier.clone(), ve.clone());
            tokio::spawn(async move {
                b.wait().await;
                svc.create_goal(&cx, "shop", ve_goal(&format!("g{i}"), &ve))
                    .await
            })
        };
        let z = {
            let (svc, cx, b, ve) = (svc.clone(), cx.clone(), barrier.clone(), ve.clone());
            tokio::spawn(async move {
                b.wait().await;
                svc.archive_virtual_event(&cx, "shop", &ve, None).await
            })
        };
        let (goal, archive) = (a.await.unwrap(), z.await.unwrap());
        assert!(
            goal.is_err() || archive.is_err(),
            "both committed for {ve}: {goal:?} {archive:?}"
        );
        let live_goals: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM web.goal g JOIN web.virtual_event v ON v.id = g.virtual_event_id \
             WHERE g.archived_at IS NULL AND v.archived_at IS NOT NULL",
        )
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        assert_eq!(
            live_goals, 0,
            "a live goal on an archived virtual event ({ve})"
        );
    }
}

// ------------------------------------------------------------------ channel rules

fn one_rule() -> Value {
    json!({"rules": [{"channel": "Partners", "when": [[
        {"field": "referrer_domain", "op": "domain_in", "values": ["partner.example"]}]]}]})
}

#[tokio::test]
async fn channel_rules_default_save_restore_and_authorization() {
    let w = world().await;
    w.create_property("shop", "www.shop.example").await;
    let url = "/api/v1/web/properties/shop/channel-rules";
    let versions_url = "/api/v1/web/properties/shop/channel-rules/versions";

    let first = w.call(&w.tom, "GET", RULES, url, None).await;
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(first.body["version"], 1);
    assert_eq!(first.body["is_default"], true);
    assert_eq!(first.etag.as_deref(), Some("\"1\""));
    let default_rules = first.body["rules"].clone();
    assert_eq!(default_rules[0]["channel"], "Paid Search");
    assert_eq!(default_rules.as_array().unwrap().len(), 10);

    // Members cannot save; admins can; a stale If-Match is refused.
    let denied = w
        .call_as(
            &Who::Session(&w.tom),
            "POST",
            VERSIONS,
            versions_url,
            Some(one_rule()),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(denied.status, 403, "{}", denied.body);
    let saved = w
        .call_as(
            &Who::Session(&w.maya),
            "POST",
            VERSIONS,
            versions_url,
            Some(one_rule()),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(saved.status, 201, "{}", saved.body);
    assert_eq!(saved.body["version"], 2);
    assert_eq!(saved.body["is_default"], false);
    assert_eq!(saved.etag.as_deref(), Some("\"2\""));
    let stale = w
        .call_as(
            &Who::Session(&w.maya),
            "POST",
            VERSIONS,
            versions_url,
            Some(one_rule()),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(stale.status, 412, "{}", stale.body);

    let active = w.call(&w.tom, "GET", RULES, url, None).await;
    assert_eq!(active.body["version"], 2);
    assert_eq!(active.body["rules"][0]["channel"], "Partners");

    let list = w.call(&w.tom, "GET", VERSIONS, versions_url, None).await;
    assert_eq!(list.status, 200);
    let items = list.body["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .map(|i| i["version"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [2, 1]
    );
    assert_eq!(items[0]["active"], true);
    assert_eq!(items[1]["active"], false);
    assert_eq!(items[1]["is_default"], true);

    // Restore version 1 = save its rules again: version 3.
    let restored = w
        .call_as(
            &Who::Session(&w.maya),
            "POST",
            VERSIONS,
            versions_url,
            Some(json!({"rules": default_rules})),
            &[("if-match", "\"2\"")],
        )
        .await;
    assert_eq!(restored.status, 201, "{}", restored.body);
    assert_eq!(restored.body["version"], 3);
    assert_eq!(restored.body["rules"], default_rules);

    // A `web:admin` service account (an admin's token) saves too; `web:write` alone does not.
    let admin_token = w.token(&w.maya, &["web:admin"]).await;
    let by_token = w
        .call_as(
            &Who::Bearer(&admin_token),
            "POST",
            VERSIONS,
            versions_url,
            Some(one_rule()),
            &[("if-match", "\"3\"")],
        )
        .await;
    assert_eq!(by_token.status, 201, "{}", by_token.body);
    assert_eq!(by_token.body["version"], 4);
    let write_token = w.token(&w.maya, &["web:write"]).await;
    let by_write = w
        .call_as(
            &Who::Bearer(&write_token),
            "POST",
            VERSIONS,
            versions_url,
            Some(one_rule()),
            &[],
        )
        .await;
    assert_eq!(by_write.status, 403);

    // Validation: 31 rules, `Other`, a duplicate.
    let many: Vec<Value> = (0..31)
        .map(|i| json!({"channel": format!("C{i}"), "when": [[{"field": "utm_medium", "op": "in", "values": ["x"]}]]}))
        .collect();
    let too_many = w
        .call(
            &w.maya,
            "POST",
            VERSIONS,
            versions_url,
            Some(json!({"rules": many})),
        )
        .await;
    assert_eq!(too_many.status, 422);
    assert_eq!(pointers(&too_many.body), ["/rules"]);
    let other = w
        .call(&w.maya, "POST", VERSIONS, versions_url,
            Some(json!({"rules": [{"channel": "Other", "when": [[{"field": "utm_medium", "op": "empty"}]]}]})))
        .await;
    assert_eq!(other.status, 422);
    assert_eq!(pointers(&other.body), ["/rules/0/channel"]);

    // Every save is audited; guests see nothing.
    let audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'web.channel_rules.saved'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(audits, 3);
    assert_eq!(
        w.call(&w.gia, "GET", VERSIONS, versions_url, None)
            .await
            .status,
        404
    );
    assert_eq!(
        w.call(&w.gia, "POST", VERSIONS, versions_url, Some(one_rule()))
            .await
            .status,
        404
    );
}

// -- the session-rules port (A6) ------------------------------------------------------------------

#[tokio::test]
async fn the_session_rules_source_returns_the_active_set_and_live_goals() {
    let w = world().await;
    w.create_property("shop", "www.shop.example").await;
    let me = Who::Session(&w.tom);
    let id: i16 = sqlx::query_scalar("SELECT id FROM analytics.property WHERE slug = 'shop'")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    let id = u16::try_from(id).unwrap();
    let source = wrapt_web::session_rules_source(w.t.app.platform.db.clone());

    // No rows: version 1 and no goals.
    let rules = source.session_rules(id).await.unwrap();
    assert_eq!(
        rules.channels,
        wrapt_analytics_api::ChannelRuleSet::default_v1()
    );
    assert!(rules.goals.is_empty());

    for (uri, template, body) in [
        (
            "/api/v1/web/properties/shop/virtual-events",
            VES,
            ve_body("pricing_billing_toggle"),
        ),
        (
            "/api/v1/web/properties/shop/goals",
            GOALS,
            json!({"slug": "z_toggle", "name": "Toggle", "kind": "virtual_event",
                   "definition": {"virtual_event": "pricing_billing_toggle"}}),
        ),
        (
            "/api/v1/web/properties/shop/goals",
            GOALS,
            json!({"slug": "docs_visit", "name": "Docs", "kind": "path",
                   "definition": {"pattern": "/docs/*"}}),
        ),
        (
            "/api/v1/web/properties/shop/goals",
            GOALS,
            goal_body("old_goal"),
        ),
    ] {
        let r = w.call_as(&me, "POST", template, uri, Some(body), &[]).await;
        assert_eq!(r.status, 201, "{}", r.body);
    }
    let archived = w
        .call_as(
            &me,
            "POST",
            GOAL_ARCHIVE,
            "/api/v1/web/properties/shop/goals/old_goal:archive",
            None,
            &[("if-match", "\"1\"")],
        )
        .await;
    assert!(archived.status < 300, "{}", archived.body);
    let saved = w
        .call_as(
            &Who::Session(&w.maya),
            "POST",
            VERSIONS,
            "/api/v1/web/properties/shop/channel-rules/versions",
            Some(one_rule()),
            &[("if-match", "\"1\"")],
        )
        .await;
    assert_eq!(saved.status, 201, "{}", saved.body);

    let rules = source.session_rules(id).await.unwrap();
    assert_eq!(rules.channels.version, 2);
    assert_eq!(rules.channels.rules.len(), 1);
    assert_eq!(rules.channels.rules[0].channel, "Partners");
    let slugs: Vec<_> = rules.goals.iter().map(|g| g.slug.as_str()).collect();
    assert_eq!(
        slugs,
        ["docs_visit", "z_toggle"],
        "slug order, archived excluded"
    );
    let docs = &rules.goals[0].matches;
    assert_eq!(docs.event, "$pageview");
    assert_eq!(docs.filters[0].field, "path");
    assert_eq!(docs.filters[0].value, "/docs/");
    let toggle = &rules.goals[1].matches;
    assert_eq!(toggle.event, "$click");
    assert_eq!(toggle.filters[0].field, "properties.data_track");
    assert_eq!(toggle.filters[0].value, "billing-toggle");
    assert_eq!(toggle.filters[1].field, "path");
}

#[tokio::test]
async fn editing_a_virtual_events_rules_versions_the_goals_that_use_it() {
    let w = world().await;
    w.create_property("shop", "www.shop.example").await;
    let me = Who::Session(&w.tom);
    let ve_url = "/api/v1/web/properties/shop/virtual-events/pricing_billing_toggle";
    let goal_url = "/api/v1/web/properties/shop/goals/toggled";
    let made = w
        .call_as(
            &me,
            "POST",
            VES,
            "/api/v1/web/properties/shop/virtual-events",
            Some(ve_body("pricing_billing_toggle")),
            &[],
        )
        .await;
    assert_eq!(made.status, 201, "{}", made.body);
    for (slug, name) in [("toggled", "Toggled"), ("retired", "Retired")] {
        let g = w
            .call_as(
                &me,
                "POST",
                GOALS,
                "/api/v1/web/properties/shop/goals",
                Some(json!({"slug": slug, "name": name, "kind": "virtual_event",
                            "definition": {"virtual_event": "pricing_billing_toggle"}})),
                &[],
            )
            .await;
        assert_eq!(g.status, 201, "{}", g.body);
    }
    let archived = w
        .call_as(
            &me,
            "POST",
            GOAL_ARCHIVE,
            "/api/v1/web/properties/shop/goals/retired:archive",
            None,
            &[],
        )
        .await;
    assert_eq!(archived.status, 200, "{}", archived.body);
    let archived_version: i64 =
        sqlx::query_scalar("SELECT version::bigint FROM web.goal WHERE slug = 'retired'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    let before = w.events("web.goal.updated").await.len();

    let first = w.call_as(&me, "GET", GOAL, goal_url, None, &[]).await;
    assert_eq!(first.status, 200);
    let e1 = first.etag.clone().unwrap();
    assert_eq!(
        first.body["matches"]["filters"][0]["field"],
        "properties.data_track"
    );

    // A name-only edit of the virtual event does not touch the goal.
    let renamed = w
        .call_as(
            &me,
            "PATCH",
            VE,
            ve_url,
            Some(json!({"name": "Renamed"})),
            &[],
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.body);
    let same = w
        .call_as(&me, "GET", GOAL, goal_url, None, &[("if-none-match", &e1)])
        .await;
    assert_eq!(same.status, 304);
    assert_eq!(w.events("web.goal.updated").await.len(), before);

    // A rules edit does.
    let patched = w
        .call_as(
            &me,
            "PATCH",
            VE,
            ve_url,
            Some(json!({"rules": [{"field": "el_id", "op": "contains", "value": "toggle"}]})),
            &[],
        )
        .await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    let after = w
        .call_as(&me, "GET", GOAL, goal_url, None, &[("if-none-match", &e1)])
        .await;
    assert_eq!(after.status, 200, "the conditional GET must not answer 304");
    assert_ne!(after.etag.as_deref(), Some(e1.as_str()));
    assert_eq!(after.body["version"], 2);
    assert_eq!(
        after.body["matches"]["filters"][0]["field"],
        "properties.el_id"
    );
    let ev = w.events("web.goal.updated").await;
    assert_eq!(ev.len(), before + 1, "one event, for the live goal only");
    assert_eq!(ev[before]["slug"], "toggled");
    assert_eq!(ev[before]["version"], 2);
    // If-Match on the old version is refused.
    let stale = w
        .call_as(
            &me,
            "PATCH",
            GOAL,
            goal_url,
            Some(json!({"name": "x"})),
            &[("if-match", &e1)],
        )
        .await;
    assert_eq!(stale.status, 412);
    // The archived goal keeps its version.
    let now: i64 =
        sqlx::query_scalar("SELECT version::bigint FROM web.goal WHERE slug = 'retired'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(now, archived_version);
}

// ------------------------------------------------------------------ the lock order

/// A virtual-event PATCH locks the virtual event and then bumps its goals; a goal PATCH that
/// re-points at a virtual event must take the locks in the same order (virtual event first,
/// then the goal). The virtual-event PATCH is held open between its two steps, as the A3 race
/// tests above do, so a goal PATCH that locked its goal first would deadlock with it.
#[tokio::test]
async fn a_goal_patch_and_a_virtual_event_patch_never_deadlock() {
    let w = world().await;
    w.create_property("shop", "www.shop.example").await;
    let svc = w.service();
    let cx = w.cx(PrincipalKind::Session, Role::Member);
    svc.create_virtual_event(&cx, "shop", ve_cmd("v"))
        .await
        .unwrap();
    svc.create_goal(&cx, "shop", ve_goal("g", "v"))
        .await
        .unwrap();

    // Step 1 of the virtual-event PATCH: the row is locked FOR UPDATE.
    let mut editing = w.t.test.admin().begin().await.unwrap();
    let (ve_id,): (uuid::Uuid,) =
        sqlx::query_as("SELECT id FROM web.virtual_event WHERE slug = 'v' FOR UPDATE")
            .fetch_one(&mut *editing)
            .await
            .unwrap();
    let patcher = {
        let (svc, cx) = (svc.clone(), cx.clone());
        tokio::spawn(async move {
            svc.update_goal(
                &cx,
                "shop",
                "g",
                wrapt_web_api::UpdateGoal {
                    name: Some("Renamed".to_owned()),
                    definition: Some(GoalDefinition::VirtualEvent(VirtualEventDefinition {
                        virtual_event: "v".to_owned(),
                    })),
                    ..wrapt_web_api::UpdateGoal::default()
                },
                None,
            )
            .await
        })
    };
    tokio::time::sleep(Duration::from_millis(400)).await;
    // Step 2: the version bump of the goals that use it.
    let bump = sqlx::query(
        "UPDATE web.goal SET version = version + 1 WHERE virtual_event_id = $1 \
         AND archived_at IS NULL",
    )
    .bind(ve_id)
    .execute(&mut *editing)
    .await;
    if let Err(sqlx::Error::Database(db)) = &bump {
        assert_ne!(db.code().as_deref(), Some("40P01"), "deadlock detected");
    }
    bump.unwrap();
    editing.commit().await.unwrap();
    let patched = patcher.await.unwrap();
    assert!(patched.is_ok(), "the goal patch must succeed: {patched:?}");
}
