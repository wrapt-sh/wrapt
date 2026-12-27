//! The Overview and live reports of the web module (DT5b B1, B2, plan D12): through the router
//! with real sessions, the C3 query layer and the lane ClickHouse.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*`; the tests skip without them
//! (and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::analytics_world::{at, event as base_event, ms};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_text, config, grant_platform_roles,
    http_app, load_fixture_people, send,
};
use uuid::Uuid;
use wrapt_analytics_ingest::rows::EventRow;
use wrapt_analytics_ingest::rows::enums::{
    CONSENT_DENIED, CONSENT_EXEMPT, CONSENT_GRANTED, CONSENT_NOT_REQUIRED, CONSENT_UNKNOWN,
    SOURCE_SERVER,
};
use wrapt_app::ProcessRole;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::time::Clock as _;
use wrapt_core::{Ctx, Date};
use wrapt_testkit::TestDb;
use wrapt_web_api::ReportRange;

struct Browser {
    cookie: String,
    csrf: String,
}

struct Reply {
    status: u16,
    body: Value,
}

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    spec: Spec,
    maya: Browser,
    tom: Browser,
    gia: Browser,
    ch: Option<(TestClickHouse, wrapt_clickhouse::ClickHouse, String)>,
}

async fn browser(t: &TestApp, user: wrapt_core::id::UserId) -> Browser {
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

impl World {
    /// An app on a fresh database at 2026-10-27 10:00 UTC; with ClickHouse when `name` is given.
    async fn new(name: Option<&str>) -> Option<Self> {
        Self::with_expensive(name, wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000)).await
    }

    /// As [`World::new`], with the quota of the `expensive` rate class.
    async fn with_expensive(
        name: Option<&str>,
        expensive: wrapt_http::ratelimit::RateQuota,
    ) -> Option<Self> {
        Self::build(name, false, expensive).await
    }

    /// An app whose ClickHouse is configured but nothing listens at its URL (a closed port of
    /// the loopback range: 127.0.0.1:9, the discard port).
    async fn with_down_clickhouse() -> Self {
        let quota = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
        Self::build(None, true, quota).await.unwrap()
    }

    async fn build(
        name: Option<&str>,
        down: bool,
        expensive: wrapt_http::ratelimit::RateQuota,
    ) -> Option<Self> {
        let ch = match name {
            Some(name) => Some(TestClickHouse::require(name)?),
            None => None,
        };
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let clock = wrapt_testkit::manual_clock();
        clock.set(at("2026-10-27T10:00:00Z"));
        let dyn_clock: Arc<dyn wrapt_core::time::Clock> = clock.clone();
        let mut cfg = config(&test, &[]);
        cfg.http.rate_limits.expensive = expensive;
        let mut overrides = wrapt_app::Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            ..wrapt_app::Overrides::default()
        };
        let mut handle = None;
        if down {
            let mut config = wrapt_clickhouse::ClickHouseConfig::new(
                "http://127.0.0.1:9",
                wrapt_config::Secret::new("unused".to_owned()),
            );
            config.request_timeout_secs = 2;
            overrides.clickhouse = Some(
                wrapt_clickhouse::ClickHouse::connect(&config)
                    .unwrap()
                    .with_databases(wrapt_clickhouse::migrate::Databases::with_prefix(
                        "down_",
                        &["analytics", "dim"],
                    )),
            );
        }
        if let Some(ch) = &ch {
            ch.ensure_dict_user().await;
            let dbs = ch.databases(&[
                "analytics",
                "dim",
                "revenue_raw",
                "revenue_dict",
                "revenue_api",
                "experiments",
            ]);
            let h = ch.handle(dbs.clone());
            overrides.clickhouse = Some(h.clone());
            handle = Some((h, dbs.get("analytics").unwrap().to_owned()));
        }
        let app = Box::pin(wrapt_app::build_with(cfg, ProcessRole::Server, overrides))
            .await
            .unwrap();
        if let Some((h, _)) = &handle {
            for spec in &app.clickhouse_schemas {
                wrapt_clickhouse::migrate::run(
                    h,
                    spec,
                    h.databases(),
                    &ch.as_ref().unwrap().lock(),
                )
                .await
                .unwrap();
            }
        }
        let t = TestApp { test, app, clock };
        // The queues the registry declares are rows of `jobs.queue` after a sync.
        let sync_cx = Ctx::system("web-rebuild-test", t.clock.clone());
        t.app
            .jobs
            .sync(&t.app.platform.db, &sync_cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        t.app
            .platform
            .graph
            .sync_registry(t.test.db(), &sync_cx)
            .await
            .unwrap();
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
        let http = http_app(&t);
        let maya = browser(&t, MAYA).await;
        let tom = browser(&t, TOM).await;
        let gia = browser(&t, guest).await;
        let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
        let ch = ch.zip(handle).map(|(c, (h, db))| (c, h, db));
        Some(Self {
            t,
            app: http,
            spec,
            maya,
            tom,
            gia,
            ch,
        })
    }

    async fn call_with(
        &self,
        who: Option<&Browser>,
        bearer: Option<&str>,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Reply {
        let mut b = Request::builder().method(method).uri(uri);
        if let Some(br) = who {
            b = b.header(header::COOKIE, &br.cookie);
            if method != "GET" {
                b = b
                    .header(header::ORIGIN, APP_ORIGIN)
                    .header("x-csrf-token", &br.csrf);
            }
        }
        if let Some(token) = bearer {
            b = b.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if method != "GET" {
            b = b.header("idempotency-key", Uuid::now_v7().to_string());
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
        Reply { status, body }
    }

    async fn call(
        &self,
        who: &Browser,
        method: &str,
        template: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Reply {
        self.call_with(Some(who), None, method, template, uri, body)
            .await
    }

    async fn property(&self, slug: &str) -> (u16, String) {
        let r = self
            .call(
                &self.maya,
                "POST",
                "/api/v1/analytics/properties",
                "/api/v1/analytics/properties",
                Some(json!({
                    "slug": slug, "name": format!("Fictional {slug}"), "kind": "web",
                    "hosts": [{"host": format!("www.{slug}.example")}],
                })),
            )
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        let (id, ns): (i16, String) =
            sqlx::query_as("SELECT id, namespace FROM analytics.property WHERE slug = $1")
                .bind(slug)
                .fetch_one(self.t.test.admin())
                .await
                .unwrap();
        (u16::try_from(id).unwrap(), ns)
    }

    async fn token(&self, who: &Browser, scopes: &[&str]) -> String {
        let r = self
            .call(
                who,
                "POST",
                "/api/v1/me/tokens",
                "/api/v1/me/tokens",
                Some(json!({"name": "reports-test", "scopes": scopes})),
            )
            .await;
        assert_eq!(r.status, 201, "{}", r.body);
        r.body["token"].as_str().unwrap().to_owned()
    }

    async fn get(&self, who: &Browser, template: &str, uri: &str) -> Reply {
        self.call(who, "GET", template, uri, None).await
    }

    async fn overview(&self, property: &str, query: &str) -> Reply {
        self.get(
            &self.tom,
            "/api/v1/web/properties/{property}/overview",
            &format!("/api/v1/web/properties/{property}/overview{query}"),
        )
        .await
    }

    async fn insert(&self, events: &[EventRow]) {
        let (_, handle, db) = self.ch.as_ref().unwrap();
        let client = handle.insert_client().with_database(db);
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        for e in events {
            insert.write(e).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    fn analytics_deps(&self) -> wrapt_analytics::AnalyticsDeps {
        let p = &self.t.app.platform;
        let (_, handle, _) = self.ch.as_ref().unwrap();
        wrapt_analytics::AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse: Some(handle.clone()),
            archive: None,
            jobs: p.late_jobs.clone(),
        }
    }

    /// Builds sessions from the events inserted so far, under the web module's rules.
    async fn sessions(&self) {
        let p = &self.t.app.platform;
        let source = wrapt_web::session_rules_source(p.db.clone());
        let cx = Ctx::system("web-reports-test", self.t.clock.clone());
        wrapt_analytics::run_sessions_with(&self.analytics_deps(), source.as_ref(), &cx)
            .await
            .unwrap();
    }

    fn deps(&self) -> wrapt_web::WebDeps {
        let p = &self.t.app.platform;
        let analytics = Arc::new(wrapt_analytics::service(self.analytics_deps()));
        wrapt_web::WebDeps {
            db: p.db.clone(),
            settings: p.settings.clone(),
            events: p.events.clone(),
            properties: analytics.clone(),
            query: analytics.clone(),
            catalog: analytics.clone(),
            catalog_reads: analytics,
            jobs: p.late_jobs.clone(),
            ..wrapt_app::modules::web::deps(p)
        }
    }

    fn service(&self) -> wrapt_web::Service {
        wrapt_web::service(self.deps())
    }

    fn member_cx(&self) -> Ctx {
        let principal =
            wrapt_core::principal::Principal::new(TOM, Role::Member, PrincipalKind::Session);
        let clock: Arc<dyn wrapt_core::time::Clock> = self.t.clock.clone();
        Ctx::builder(wrapt_core::Actor::User { user_id: TOM }, principal, clock)
            .build()
            .unwrap()
    }
}

/// One event of the fixtures.
struct Ev {
    n: u128,
    property: u16,
    namespace: String,
    name: &'static str,
    when: &'static str,
    visitor: &'static str,
    session: &'static str,
    started: &'static str,
    path: &'static str,
    country: &'static str,
    consent: i8,
}

impl Ev {
    fn pageview(
        w: &Fx,
        n: u128,
        when: &'static str,
        visitor: &'static str,
        path: &'static str,
    ) -> Self {
        Self {
            n,
            property: w.property,
            namespace: w.namespace.clone(),
            name: "$pageview",
            when,
            visitor,
            session: visitor,
            started: when,
            path,
            country: "DE",
            consent: CONSENT_GRANTED,
        }
    }

    /// The same event in the session that started at `started`.
    fn started(mut self, started: &'static str) -> Self {
        self.started = started;
        self
    }

    fn consent(mut self, consent: i8) -> Self {
        self.consent = consent;
        self
    }

    fn country(mut self, country: &'static str) -> Self {
        self.country = country;
        self
    }

    fn row(&self, tweak: impl FnOnce(&mut EventRow)) -> EventRow {
        let mut e = base_event(self.n, self.property, 1, self.when, 1);
        let t = u64::try_from(ms(self.started)).unwrap();
        e.namespace = self.namespace.clone();
        e.event = self.name.to_owned();
        e.anonymous_id = self.visitor.to_owned();
        e.person_id = Uuid::nil();
        e.path = self.path.to_owned();
        e.country = [self.country.as_bytes()[0], self.country.as_bytes()[1]];
        e.consent_analytics = self.consent;
        // A session id is a UUIDv7-shaped text; the visitor name makes it unique per session.
        let tag: u64 =
            self.session.bytes().fold(7, |a, b| a * 131 + u64::from(b)) & 0xffff_ffff_ffff;
        e.session_id = format!("{:08x}-{:04x}-7000-8000-{tag:012x}", t >> 16, t & 0xffff);
        tweak(&mut e);
        e
    }
}

/// A property of a fixture.
struct Fx {
    property: u16,
    namespace: String,
}

fn rows(events: &[Ev]) -> Vec<EventRow> {
    events.iter().map(|e| e.row(|_| {})).collect()
}

/// A world with ClickHouse, or `None` (skip) without it.
async fn world(name: &str) -> Option<World> {
    World::new(Some(name)).await
}

// -- the Overview --------------------------------------------------------------------------------

/// Seven visitors in 2026-10-21..=27 plus excluded ones, and one visitor in the week before.
/// Counted: v1 (2 pageviews), v2, v3, v5 (exempt), v6 (not required), v7 (unknown) = 6 visitors,
/// 6 sessions, 7 pageviews. Out: v4 (denied), a bot, an internal visitor, a staging visitor.
async fn overview_fixture(w: &World, property: &str) -> Fx {
    let (id, namespace) = w.property(property).await;
    let fx = Fx {
        property: id,
        namespace,
    };
    let mut events = [
        Ev::pageview(&fx, 1, "2026-10-26T10:00:00Z", "v1", "/pricing"),
        Ev::pageview(&fx, 2, "2026-10-26T10:02:00Z", "v1", "/docs/intro")
            .started("2026-10-26T10:00:00Z"),
        Ev::pageview(&fx, 3, "2026-10-26T11:00:00Z", "v2", "/pricing").country("US"),
        Ev::pageview(&fx, 4, "2026-10-27T08:00:00Z", "v3", "/docs/api"),
        Ev::pageview(&fx, 5, "2026-10-27T08:10:00Z", "v4", "/pricing").consent(CONSENT_DENIED),
        Ev::pageview(&fx, 6, "2026-10-27T08:20:00Z", "v5", "/pricing")
            .consent(CONSENT_EXEMPT)
            .country("FR"),
        Ev::pageview(&fx, 7, "2026-10-27T08:30:00Z", "v6", "/blog")
            .consent(CONSENT_NOT_REQUIRED)
            .country("FR"),
        Ev::pageview(&fx, 8, "2026-10-27T08:40:00Z", "v7", "/blog")
            .consent(CONSENT_UNKNOWN)
            .country("US"),
        // The week before the range: one visitor.
        Ev::pageview(&fx, 9, "2026-10-15T09:00:00Z", "v1", "/pricing"),
    ]
    .iter()
    .map(|e| e.row(|_| {}))
    .collect::<Vec<_>>();
    // Excluded: a bot, internal traffic and another environment.
    events.push(
        Ev::pageview(&fx, 20, "2026-10-26T12:00:00Z", "bot1", "/pricing").row(|e| e.is_bot = 1),
    );
    events.push(
        Ev::pageview(&fx, 21, "2026-10-26T12:10:00Z", "int1", "/pricing")
            .row(|e| e.is_internal = 1),
    );
    events.push(
        Ev::pageview(&fx, 22, "2026-10-26T12:20:00Z", "stg1", "/pricing")
            .row(|e| e.environment = "staging".into()),
    );
    // Signups come from the app backend (a server source) in the same namespace.
    for (n, when) in [(30, "2026-10-26T13:00:00Z"), (31, "2026-10-27T09:00:00Z")] {
        let mut ev = Ev::pageview(&fx, n, when, "srv", "");
        ev.name = "signup_completed";
        events.push(ev.row(|e| {
            e.source = SOURCE_SERVER;
            e.session_id = String::new();
            e.anonymous_id = String::new();
        }));
    }
    w.insert(&events).await;
    w.sessions().await;
    fx
}

#[tokio::test]
async fn the_overview_returns_the_mockup_shaped_numbers() {
    let Some(w) = world("web_reports_overview").await else {
        return;
    };
    overview_fixture(&w, "acme-web").await;
    let r = w.overview("acme-web", "?range=7d").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let b = &r.body;
    assert_eq!(b["property"], "acme-web");
    assert_eq!(b["has_data"], true);
    assert_eq!(
        b["range"],
        json!({"from": "2026-10-21", "to": "2026-10-27", "days": 7})
    );
    assert_eq!(
        b["compare"],
        json!({"from": "2026-10-14", "to": "2026-10-20"})
    );
    let t = &b["tiles"];
    assert_eq!(t["visitors"], json!({"value": 6, "previous": 1}), "{b}");
    assert_eq!(t["sessions"]["value"], 6, "{b}");
    assert_eq!(t["sessions"]["previous"], 1, "{b}");
    assert_eq!(t["signups"], json!({"value": 2, "previous": 0}), "{b}");
    let rate = t["signup_rate"]["value"].as_f64().unwrap();
    assert!((rate - 2.0 / 6.0).abs() < 1e-9, "{b}");
    assert_eq!(t["visitors_estimate"]["estimate"], false);

    // The Visitors tile (a C3 breakdown) counts the population `web_stats` counts per day:
    // denied out, exempt in, bots, internal traffic and staging out.
    let days = b["series"].as_array().unwrap();
    assert_eq!(days.len(), 7);
    let per_day: u64 = days.iter().map(|d| d["visitors"].as_u64().unwrap()).sum();
    assert_eq!(per_day, 6, "{b}");
    let day = |iso: &str| days.iter().find(|d| d["day"] == iso).unwrap().clone();
    assert_eq!(
        day("2026-10-26"),
        json!({"day": "2026-10-26", "visitors": 2, "signups": 1})
    );
    assert_eq!(day("2026-10-27")["visitors"], 4);
    assert_eq!(day("2026-10-27")["signups"], 1);
    assert_eq!(day("2026-10-21")["visitors"], 0);

    let pages = b["pages"].as_array().unwrap();
    assert_eq!(pages[0]["path"], "/pricing");
    assert_eq!(pages[0]["pageviews"], 3);
    let total: f64 = pages.iter().map(|p| p["share"].as_f64().unwrap()).sum();
    assert!((total - 1.0).abs() < 1e-9, "{pages:?}");
    let countries = b["countries"].as_array().unwrap();
    assert_eq!(countries[0]["value"], "DE");
    assert_eq!(countries[0]["visitors"], 2);
    assert!(!b["channels"].as_array().unwrap().is_empty());

    // The consent mix: all four counted states, summing to 100%.
    let mix = b["consent_mix"].as_array().unwrap();
    let states: Vec<&str> = mix.iter().map(|m| m["state"].as_str().unwrap()).collect();
    for s in ["granted", "exempt", "not_required", "unknown"] {
        assert!(states.contains(&s), "{s} missing: {mix:?}");
    }
    assert!(!states.contains(&"denied"));
    let sum: f64 = mix.iter().map(|m| m["share"].as_f64().unwrap()).sum();
    assert!((sum - 1.0).abs() < 1e-9, "{mix:?}");

    // The bot share: one bot session among seven.
    let bots = b["bot_share"].as_f64().unwrap();
    assert!((bots - 1.0 / 7.0).abs() < 1e-9, "{b}");
    assert!(b["freshness"].is_string());
}

#[tokio::test]
async fn compare_none_and_a_custom_range() {
    let Some(w) = world("web_reports_compare").await else {
        return;
    };
    overview_fixture(&w, "acme-web").await;
    let r = w
        .overview("acme-web", "?from=2026-10-26&to=2026-10-27&compare=none")
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["range"]["days"], 2);
    assert!(r.body["compare"].is_null());
    assert_eq!(
        r.body["tiles"]["visitors"],
        json!({"value": 6, "previous": null})
    );
    assert_eq!(r.body["series"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_filter_applies_to_every_panel_and_unsupported_filters_are_refused() {
    let Some(w) = world("web_reports_filters").await else {
        return;
    };
    overview_fixture(&w, "acme-web").await;
    let r = w
        .overview("acme-web", "?range=7d&filter=country%3Aeq%3ADE")
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["tiles"]["visitors"]["value"], 2, "{}", r.body);
    assert_eq!(r.body["tiles"]["sessions"]["value"], 2);
    assert_eq!(r.body["filters"], json!(["country:eq:DE"]));
    let countries = r.body["countries"].as_array().unwrap();
    assert!(
        countries.iter().all(|c| c["value"] == "DE"),
        "{countries:?}"
    );

    for field in ["channel", "path", "entry_path"] {
        let r = w
            .overview("acme-web", &format!("?filter={field}%3Aeq%3Ax"))
            .await;
        assert_eq!(r.status, 422, "{field}: {}", r.body);
        assert_eq!(r.body["reason"], "unsupported_filter");
    }
    for query in [
        "?range=14d",
        "?from=2026-10-01",
        "?range=7d&from=2026-10-01&to=2026-10-02",
        "?to=2099-01-01&from=2026-10-01",
    ] {
        assert_eq!(w.overview("acme-web", query).await.status, 422, "{query}");
    }
}

#[tokio::test]
async fn a_property_without_events_has_no_data() {
    let Some(w) = world("web_reports_empty").await else {
        return;
    };
    w.property("quiet-web").await;
    let r = w.overview("quiet-web", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["has_data"], false);
    assert_eq!(r.body["tiles"]["visitors"]["value"], 0);
    assert!(r.body["tiles"]["signup_rate"]["value"].is_null());
    assert!(r.body["bot_share"].is_null());
    assert_eq!(r.body["series"].as_array().unwrap().len(), 30);
    assert_eq!(w.overview("missing-web", "").await.status, 404);
}

#[tokio::test]
async fn web_read_tokens_read_and_guests_get_404() {
    let Some(w) = world("web_reports_access").await else {
        return;
    };
    overview_fixture(&w, "acme-web").await;
    let token = w.token(&w.maya, &["web:read"]).await;
    for (template, uri) in [
        (
            "/api/v1/web/properties/{property}/overview",
            "/api/v1/web/properties/acme-web/overview?range=7d",
        ),
        (
            "/api/v1/web/properties/{property}/live",
            "/api/v1/web/properties/acme-web/live",
        ),
        (
            "/api/v1/web/properties/{property}/events",
            "/api/v1/web/properties/acme-web/events",
        ),
    ] {
        let r = w
            .call_with(None, Some(&token), "GET", template, uri, None)
            .await;
        assert_eq!(r.status, 200, "{uri}: {}", r.body);
        let guest = w.get(&w.gia, template, uri).await;
        assert_eq!(guest.status, 404, "{uri}");
    }
    // A token without the scope does not read.
    let other = w.token(&w.maya, &["tasks:read"]).await;
    let r = w
        .call_with(
            None,
            Some(&other),
            "GET",
            "/api/v1/web/properties/{property}/overview",
            "/api/v1/web/properties/acme-web/overview",
            None,
        )
        .await;
    assert!(matches!(r.status, 403 | 404), "{}", r.status);
}

/// DT5b review M6: the report routes spend the shared analytics-query bucket (ADR-0004), though
/// `/api/v1/web` is not an expensive prefix. A quota of one call with no refill: the second
/// call of any report route by the same principal is 429.
#[tokio::test]
async fn each_report_route_spends_the_expensive_bucket() {
    for (n, (template, uri)) in [
        (
            "/api/v1/web/properties/{property}/overview",
            "/api/v1/web/properties/acme-web/overview?range=7d",
        ),
        (
            "/api/v1/web/properties/{property}/live",
            "/api/v1/web/properties/acme-web/live",
        ),
        (
            "/api/v1/web/properties/{property}/events",
            "/api/v1/web/properties/acme-web/events",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let Some(w) = World::with_expensive(
            Some(&format!("web_reports_bucket_{n}")),
            wrapt_http::ratelimit::RateQuota::new(1, 3600, 1),
        )
        .await
        else {
            return;
        };
        // Maya's own bucket pays for creating the property (an `/analytics` route); Tom reads.
        w.property("acme-web").await;
        let first = w.get(&w.tom, template, uri).await;
        assert_eq!(first.status, 200, "{uri}: {}", first.body);
        let second = w.get(&w.tom, template, uri).await;
        assert_eq!(second.status, 429, "{uri}: {}", second.body);
        assert_eq!(second.body["code"], "rate_limited", "{}", second.body);
    }
}

// -- goals ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_prefix_goal_counts_the_same_through_c3_and_through_sessions() {
    let Some(w) = world("web_reports_parity").await else {
        return;
    };
    let (id, namespace) = w.property("acme-docs").await;
    let fx = Fx {
        property: id,
        namespace,
    };
    let goal = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/web/properties/{property}/goals",
            "/api/v1/web/properties/acme-docs/goals",
            Some(
                json!({"slug": "docs_read", "name": "Read the docs", "kind": "path",
                        "definition": {"pattern": "/docs/*"}}),
            ),
        )
        .await;
    assert_eq!(goal.status, 201, "{}", goal.body);
    let exact = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/web/properties/{property}/goals",
            "/api/v1/web/properties/acme-docs/goals",
            Some(
                json!({"slug": "pricing_seen", "name": "Saw pricing", "kind": "path",
                        "definition": {"pattern": "/pricing"}}),
            ),
        )
        .await;
    assert_eq!(exact.status, 201, "{}", exact.body);
    // Two sessions under /docs/, and look-alikes a prefix match must not take.
    let events = rows(&[
        Ev::pageview(&fx, 1, "2026-10-26T10:00:00Z", "d1", "/docs/start"),
        Ev::pageview(&fx, 2, "2026-10-26T10:05:00Z", "d2", "/docs/api/v2"),
        Ev::pageview(&fx, 3, "2026-10-26T10:06:00Z", "d2", "/pricing")
            .started("2026-10-26T10:05:00Z"),
        Ev::pageview(&fx, 4, "2026-10-26T11:00:00Z", "d3", "/docs-old/start"),
        Ev::pageview(&fx, 5, "2026-10-26T11:10:00Z", "d4", "/docs"),
        Ev::pageview(&fx, 6, "2026-10-26T11:20:00Z", "d5", "/pricing/team"),
    ]);
    w.insert(&events).await;
    w.sessions().await;

    let svc = w.service();
    let cx = w.member_cx();
    let range = ReportRange {
        from: "2026-10-26".parse::<Date>().unwrap(),
        to: "2026-10-26".parse::<Date>().unwrap(),
        days: 1,
    };
    let counts = svc.goal_counts(&cx, "acme-docs", range).await.unwrap();
    let sessions_of = |slug: &str| {
        counts
            .iter()
            .find(|c| c.goal == slug)
            .map_or(0, |c| c.sessions)
    };
    assert_eq!(sessions_of("docs_read"), 2, "{counts:?}");
    assert_eq!(sessions_of("pricing_seen"), 1, "{counts:?}");
    let docs = svc
        .goal_event_count(&cx, "acme-docs", "docs_read", range)
        .await
        .unwrap();
    assert_eq!(docs, 2);
    let pricing = svc
        .goal_event_count(&cx, "acme-docs", "pricing_seen", range)
        .await
        .unwrap();
    assert_eq!(pricing, 1);
    assert!(
        svc.goal_event_count(&cx, "acme-docs", "nope", range)
            .await
            .is_err()
    );
}

// -- live ----------------------------------------------------------------------------------------

#[tokio::test]
async fn on_the_site_now_counts_every_visitor_above_the_live_list_limit() {
    let Some(w) = world("web_reports_live").await else {
        return;
    };
    let (id, namespace) = w.property("acme-live").await;
    let fx = Fx {
        property: id,
        namespace,
    };
    // The clock is 2026-10-27 10:00. 150 distinct visitors in the last five minutes, 20 of them
    // twice; 100 on /pricing and 50 on /docs; one visitor ten minutes ago.
    let mut events = Vec::new();
    let names: Vec<&'static str> = (0..150)
        .map(|i| &*Box::leak(format!("lv{i}").into_boxed_str()))
        .collect();
    for (i, name) in names.iter().enumerate() {
        let path = if i < 100 { "/pricing" } else { "/docs" };
        let when: &'static str =
            Box::leak(format!("2026-10-27T09:56:{:02}Z", i % 60).into_boxed_str());
        events.push(Ev::pageview(&fx, 100 + i as u128, when, name, path));
        if i < 20 {
            events.push(
                Ev::pageview(
                    &fx,
                    400 + i as u128,
                    "2026-10-27T09:58:30Z",
                    name,
                    "/pricing",
                )
                .started(when),
            );
        }
    }
    events.push(Ev::pageview(
        &fx,
        900,
        "2026-10-27T09:50:00Z",
        "old",
        "/blog",
    ));
    w.insert(&rows(&events)).await;

    let uri = "/api/v1/web/properties/acme-live/live";
    let template = "/api/v1/web/properties/{property}/live";
    let r = w.get(&w.tom, template, uri).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["now"], 150, "{}", r.body);
    assert_eq!(
        r.body["top_page"],
        json!({"path": "/pricing", "visitors": 100})
    );
    let list = r.body["events"].as_array().unwrap();
    assert_eq!(list.len(), 50);
    let cursor = r.body["cursor"].as_str().unwrap().to_owned();

    // Members without `analytics.pii` get no visitor or person ids.
    for e in list {
        for key in ["visitor_id", "person_id", "user_id", "account_id"] {
            assert!(e.get(key).is_none(), "{key} leaked: {e}");
        }
    }

    // `after` passes through: nothing is newer than the cursor.
    let again = w
        .get(&w.tom, template, &format!("{uri}?after={cursor}"))
        .await;
    assert_eq!(again.status, 200, "{}", again.body);
    assert!(
        again.body["events"].as_array().unwrap().is_empty(),
        "{}",
        again.body
    );
    assert_eq!(again.body["now"], 150);

    // With the personal-data class the ids are there.
    sqlx::query(
        "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
         granted_by, granted_at) VALUES ($1, 'user', $2, 'analytics.pii', 'because', $2, now())",
    )
    .bind(Uuid::now_v7())
    .bind(TOM.as_uuid())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let granted = browser(&w.t, TOM).await;
    let r = w.get(&granted, template, uri).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let first = &r.body["events"][0];
    assert!(
        first["visitor_id"]
            .as_str()
            .is_some_and(|v| v.starts_with("lv")),
        "{first}"
    );
}

// -- the live tile counts any event; has_data does not depend on the range ---------------------

#[tokio::test]
async fn on_the_site_now_counts_a_visitor_whose_only_event_is_a_click() {
    let Some(w) = world("web_reports_live_click").await else {
        return;
    };
    let (id, namespace) = w.property("acme-click").await;
    let fx = Fx {
        property: id,
        namespace,
    };
    // The clock is 2026-10-27 10:00. c1 only clicked (two minutes ago), c2 only has a custom
    // event, p1 viewed a page; c3 clicked ten minutes ago.
    let mut click = Ev::pageview(&fx, 1, "2026-10-27T09:58:00Z", "c1", "/pricing");
    click.name = "$click";
    let mut custom = Ev::pageview(&fx, 2, "2026-10-27T09:57:00Z", "c2", "/pricing");
    custom.name = "demo_booked";
    let view = Ev::pageview(&fx, 3, "2026-10-27T09:59:00Z", "p1", "/docs");
    let mut old = Ev::pageview(&fx, 4, "2026-10-27T09:50:00Z", "c3", "/docs");
    old.name = "$click";
    w.insert(&rows(&[click, custom, view, old])).await;
    let r = w
        .get(
            &w.tom,
            "/api/v1/web/properties/{property}/live",
            "/api/v1/web/properties/acme-click/live",
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["now"], 3, "{}", r.body);
    // The top page stays over pageviews.
    assert_eq!(r.body["top_page"], json!({"path": "/docs", "visitors": 1}));
}

#[tokio::test]
async fn a_quiet_range_on_a_property_with_older_data_still_has_data() {
    let Some(w) = world("web_reports_quiet").await else {
        return;
    };
    let (id, namespace) = w.property("acme-quiet").await;
    let fx = Fx {
        property: id,
        namespace,
    };
    // Pageviews three weeks ago; nothing in the last 7 days or the 7 days before them.
    w.insert(&rows(&[
        Ev::pageview(&fx, 1, "2026-10-05T10:00:00Z", "q1", "/pricing"),
        Ev::pageview(&fx, 2, "2026-10-05T10:01:00Z", "q2", "/docs"),
    ]))
    .await;
    let r = w.overview("acme-quiet", "?range=7d").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["has_data"], true, "{}", r.body);
    assert_eq!(r.body["tiles"]["visitors"]["value"], 0);
    assert_eq!(r.body["tiles"]["sessions"]["value"], 0);
    // A property that never received an event keeps the setup state.
    w.property("acme-never").await;
    let r = w.overview("acme-never", "?range=7d").await;
    assert_eq!(r.body["has_data"], false, "{}", r.body);
}

// -- the Events tab ------------------------------------------------------------------------------

const EVENTS: &str = "/api/v1/web/properties/{property}/events";

async fn create(w: &World, who: &Browser, property: &str, kind: &str, body: Value) {
    let r = w
        .call(
            who,
            "POST",
            &format!("/api/v1/web/properties/{{property}}/{kind}"),
            &format!("/api/v1/web/properties/{property}/{kind}"),
            Some(body),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
}

fn tracked(fx: &Fx, n: u128, name: &'static str, when: &'static str, visitor: &'static str) -> Ev {
    let mut e = Ev::pageview(fx, n, when, visitor, "/pricing");
    e.name = name;
    e
}

#[tokio::test]
async fn the_events_tab_merges_seen_virtual_and_goal_events() {
    let Some(w) = world("web_reports_events").await else {
        return;
    };
    let (id, namespace) = w.property("acme-events").await;
    let fx = Fx {
        property: id,
        namespace,
    };
    create(
        &w,
        &w.maya,
        "acme-events",
        "virtual-events",
        json!({"slug": "billing_toggle", "name": "Billing toggle", "description": "Plan switch",
               "event": "$click",
               "rules": [{"field": "data_track", "op": "eq", "value": "billing-toggle"}]}),
    )
    .await;
    for goal in [
        json!({"slug": "signed_up", "name": "Signed up", "kind": "event",
               "definition": {"event": "signup_completed"}}),
        json!({"slug": "toggled", "name": "Toggled billing", "kind": "virtual_event",
               "definition": {"virtual_event": "billing_toggle"}}),
        json!({"slug": "saw_pricing", "name": "Saw pricing", "kind": "path",
               "definition": {"pattern": "/pricing"}}),
        json!({"slug": "booked_big", "name": "Booked from big", "kind": "event",
               "definition": {"event": "demo_booked",
                              "filters": [{"field": "path", "op": "eq", "value": "/big"}]}}),
        json!({"slug": "never_fired", "name": "Never fired", "kind": "event",
               "definition": {"event": "trial_started"}}),
    ] {
        create(&w, &w.maya, "acme-events", "goals", goal).await;
    }
    let toggle = |n, when, visitor| {
        let mut e = tracked(&fx, n, "$click", when, visitor);
        e.started = when;
        e.row(|r| r.properties = r#"{"data_track":"billing-toggle"}"#.into())
    };
    let mut events = rows(&[
        Ev::pageview(&fx, 1, "2026-10-26T10:00:00Z", "e1", "/pricing"),
        Ev::pageview(&fx, 2, "2026-10-26T10:01:00Z", "e2", "/docs"),
        Ev::pageview(&fx, 3, "2026-10-26T10:02:00Z", "e3", "/pricing"),
        tracked(&fx, 4, "$click", "2026-10-26T11:00:00Z", "e1"),
        tracked(&fx, 5, "$click", "2026-10-26T11:01:00Z", "e2"),
        tracked(&fx, 6, "signup_completed", "2026-10-26T12:00:00Z", "e1"),
        tracked(&fx, 7, "signup_completed", "2026-10-26T12:30:00Z", "e2"),
        tracked(&fx, 8, "demo_booked", "2026-10-26T13:00:00Z", "e3"),
        // Older than seven days: not listed.
        tracked(&fx, 9, "legacy_event", "2026-10-10T10:00:00Z", "e9"),
    ]);
    events.push(toggle(10, "2026-10-26T14:00:00Z", "e1"));
    events.push(toggle(11, "2026-10-26T14:01:00Z", "e2"));
    w.insert(&events).await;
    w.sessions().await;

    let uri = "/api/v1/web/properties/acme-events/events";
    let r = w.get(&w.tom, EVENTS, uri).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["property"], "acme-events");
    let list = r.body["events"].as_array().unwrap();
    let names: Vec<&str> = list.iter().map(|e| e["name"].as_str().unwrap()).collect();
    // Most occurrences first, then by name; the goal event nobody fired is listed with zero.
    assert_eq!(
        names,
        [
            "$click",
            "$pageview",
            "billing_toggle",
            "signup_completed",
            "demo_booked",
            "trial_started"
        ],
        "{}",
        r.body
    );
    let by = |name: &str| list.iter().find(|e| e["name"] == name).unwrap();
    assert_eq!(by("$click")["kind"], "auto");
    assert_eq!(by("$click")["count_7d"], 4);
    assert_eq!(by("$pageview")["count_7d"], 3);
    assert_eq!(by("$pageview")["goals"], json!([]));
    // A seen event that is also a goal's event shows once, with the goal.
    assert_eq!(
        list.iter()
            .filter(|e| e["name"] == "signup_completed")
            .count(),
        1
    );
    assert_eq!(by("signup_completed")["kind"], "custom");
    assert_eq!(by("signup_completed")["count_7d"], 2);
    assert_eq!(by("signup_completed")["goals"], json!(["signed_up"]));
    assert!(by("signup_completed")["first_seen"].is_string());
    assert!(by("signup_completed")["last_seen"].is_string());
    // A goal with filters does not own its event.
    assert_eq!(by("demo_booked")["goals"], json!([]));
    assert_eq!(by("trial_started")["goals"], json!(["never_fired"]));
    assert_eq!(by("trial_started")["count_7d"], 0);
    assert!(by("trial_started")["first_seen"].is_null());
    // The virtual event: counted over its match, with its rules and its goal.
    let v = by("billing_toggle");
    assert_eq!(v["kind"], "virtual");
    assert_eq!(v["title"], "Billing toggle");
    assert_eq!(v["description"], "Plan switch");
    assert_eq!(v["count_7d"], 2, "{v}");
    assert_eq!(v["goals"], json!(["toggled"]));
    assert_eq!(v["match"]["event"], "$click");
    assert_eq!(v["match"]["rules"][0]["field"], "data_track");
    assert!(by("$click")["match"].is_null());
    assert!(!r.body.to_string().contains("legacy_event"));

    let goals = r.body["goals"].as_array().unwrap();
    assert_eq!(goals.len(), 5);
    let goal = |slug: &str| goals.iter().find(|g| g["slug"] == slug).unwrap();
    assert_eq!(goal("signed_up")["name"], "Signed up");
    assert_eq!(goal("signed_up")["kind"], "event");
    assert_eq!(goal("signed_up")["match"]["event"], "signup_completed");
    assert_eq!(goal("signed_up")["sessions_7d"], 2, "{}", r.body);
    assert_eq!(goal("saw_pricing")["match"]["event"], "$pageview");
    assert_eq!(goal("never_fired")["sessions_7d"], 0);
    assert_eq!(goal("signed_up")["metrics"], json!([]));

    // Archived goals leave the tab.
    let archived = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/web/properties/{property}/goals/{slug}:archive",
            "/api/v1/web/properties/acme-events/goals/never_fired:archive",
            None,
        )
        .await;
    assert_eq!(archived.status, 200, "{}", archived.body);
    let r = w.get(&w.tom, EVENTS, uri).await;
    assert_eq!(r.body["goals"].as_array().unwrap().len(), 4);
    assert!(!r.body["events"].to_string().contains("trial_started"));

    assert_eq!(
        w.get(&w.tom, EVENTS, "/api/v1/web/properties/missing-web/events")
            .await
            .status,
        404
    );
}

/// A fictional entity of another module that links to `metric` with kind `about`.
async fn link_entity(
    w: &World,
    metric: &str,
    number: i64,
    visibility: &str,
    title: &str,
) -> String {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO graph.entity (id,prefix,number,module,entity_type,title,visibility)
         VALUES ($1,'TH',$2,'threads','thread',$3,$4)",
    )
    .bind(id)
    .bind(number)
    .bind(title)
    .bind(visibility)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let n: i64 = metric.trim_start_matches("MET-").parse().unwrap();
    sqlx::query(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via)
         SELECT $1, $2, e.id, 'about', 'user', $3, '{}'::jsonb
           FROM graph.entity e WHERE e.prefix = 'MET' AND e.number = $4",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(MAYA.as_uuid())
    .bind(n)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    format!("TH-{number}")
}

#[tokio::test]
async fn a_goal_metric_shows_its_usages_and_an_invisible_usage_is_not_listed() {
    let Some(w) = world("web_reports_events_usage").await else {
        return;
    };
    w.property("acme-usage").await;
    create(
        &w,
        &w.maya,
        "acme-usage",
        "goals",
        json!({"slug": "signed_up", "name": "Signed up", "kind": "event",
               "definition": {"event": "signup_completed"}}),
    )
    .await;
    wrapt_web::sync_goal_metrics(&w.deps(), w.t.clock.clone(), None)
        .await
        .unwrap();
    let rows: Vec<(String, String, i64)> = sqlx::query_as(
        "SELECT unit, metric_key, metric_version FROM web.goal_metric ORDER BY unit",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    // Ordered by unit: `session`, then `visitor`.
    let session_key = rows[0].1.clone();
    let visible = link_entity(&w, &session_key, 1, "org", "Fictional pricing experiment").await;
    let hidden = link_entity(
        &w,
        &session_key,
        2,
        "restricted",
        "Fictional private thread",
    )
    .await;

    let uri = "/api/v1/web/properties/acme-usage/events";
    let r = w.get(&w.tom, EVENTS, uri).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let metrics = r.body["goals"][0]["metrics"].as_array().unwrap();
    assert_eq!(metrics.len(), 2, "{}", r.body);
    let by_unit = |unit: &str| metrics.iter().find(|m| m["unit"] == unit).unwrap();
    assert_eq!(by_unit("visitor")["key"], rows[1].1.as_str());
    assert_eq!(by_unit("visitor")["usages"], json!([]));
    assert_eq!(by_unit("visitor")["version"], rows[1].2);
    assert!(
        by_unit("session")["title"]
            .as_str()
            .unwrap()
            .contains("Signed up")
    );
    let usages = by_unit("session")["usages"].as_array().unwrap();
    assert_eq!(usages.len(), 1, "{}", r.body);
    assert_eq!(usages[0]["key"], visible.as_str());
    assert_eq!(usages[0]["title"], "Fictional pricing experiment");
    assert_eq!(usages[0]["kind"], "about");
    assert!(!r.body.to_string().contains(&hidden), "{}", r.body);
    assert!(!r.body.to_string().contains("private"), "{}", r.body);

    // A metric that vanished from the catalog is skipped, never a 500.
    sqlx::query("UPDATE web.goal_metric SET metric_key = 'MET-99999' WHERE unit = 'visitor'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let r = w.get(&w.tom, EVENTS, uri).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["goals"][0]["metrics"].as_array().unwrap().len(), 1);
}

// -- no ClickHouse -------------------------------------------------------------------------------

/// Without a configured ClickHouse there is no analytics data (the analytics module's rule): the
/// reports answer empty instead of an error, and the Events tab still lists what Postgres holds.
#[tokio::test]
async fn without_clickhouse_the_reports_are_empty_not_an_error() {
    let w = World::new(None).await.unwrap();
    w.property("acme-bare").await;
    create(
        &w,
        &w.maya,
        "acme-bare",
        "virtual-events",
        json!({"slug": "billing_toggle", "name": "Billing toggle", "description": "Plan switch",
               "event": "$click",
               "rules": [{"field": "data_track", "op": "eq", "value": "billing-toggle"}]}),
    )
    .await;
    create(
        &w,
        &w.maya,
        "acme-bare",
        "goals",
        json!({"slug": "signed_up", "name": "Signed up", "kind": "event",
               "definition": {"event": "signup_completed"}}),
    )
    .await;

    let r = w.overview("acme-bare", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["has_data"], false);
    assert_eq!(r.body["tiles"]["visitors"]["value"], 0);
    assert_eq!(r.body["series"].as_array().unwrap().len(), 30);
    assert_eq!(w.overview("missing-web", "").await.status, 404);

    let r = w
        .get(&w.tom, EVENTS, "/api/v1/web/properties/acme-bare/events")
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let list = r.body["events"].as_array().unwrap();
    let virtual_event = list
        .iter()
        .find(|e| e["name"] == "billing_toggle")
        .unwrap_or_else(|| panic!("the virtual event is listed: {list:?}"));
    assert_eq!(virtual_event["count_7d"], 0);
    assert!(list.iter().all(|e| e["count_7d"] == 0), "{list:?}");
    let goals = r.body["goals"].as_array().unwrap();
    assert_eq!(goals.len(), 1, "{goals:?}");
    assert_eq!(goals[0]["slug"], "signed_up");
    assert_eq!(goals[0]["sessions_7d"], 0);

    let r = w
        .get(
            &w.tom,
            "/api/v1/web/properties/{property}/live",
            "/api/v1/web/properties/acme-bare/live",
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["now"], 0);
    assert!(r.body["top_page"].is_null());
    assert_eq!(r.body["events"].as_array().unwrap().len(), 0);
}

/// A ClickHouse that is configured but down is an error, never an empty report.
#[tokio::test]
async fn a_configured_clickhouse_that_is_down_still_fails_the_reports() {
    let w = World::with_down_clickhouse().await;
    w.property("acme-down").await;
    let r = w.overview("acme-down", "").await;
    assert_eq!(r.status, 503, "{}", r.body);
    for (template, uri) in [
        (EVENTS, "/api/v1/web/properties/acme-down/events"),
        (
            "/api/v1/web/properties/{property}/live",
            "/api/v1/web/properties/acme-down/live",
        ),
    ] {
        let r = w.get(&w.tom, template, uri).await;
        assert_eq!(r.status, 503, "{uri}: {}", r.body);
    }
}
