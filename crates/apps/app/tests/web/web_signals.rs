//! The company signal jobs of the web module (DT5c task 15, plan D8 to D10):
//! the 02:00 `web.company_visits_daily` across a page boundary with a failure before the
//! commit, the 15-minute `web.buying_signals` with its rules and debounce, the consumer and job
//! that hand both to the CRM's signal feed, and the CRM's re-read through `WebSignalSource`.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*`; the tests skip without them
//! (and fail under `CI`). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::analytics_world::{at, event as base_event, ms, uuid};
use support::{
    APP_ORIGIN, MAYA, TestApp, authenticate, body_text, config, grant_platform_roles, http_app,
    load_fixture_people, send,
};
use uuid::Uuid;
use wrapt_analytics_ingest::rows::EventRow;
use wrapt_app::ProcessRole;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_crm_api::{CompanyFact, CompanyKey, CompanyRange, SignalSource};
use wrapt_testkit::TestDb;

const NS: &str = "acme";
const PROPERTY: &str = "acme-web";
const DAY: &str = "2026-10-26";

const ANA: u128 = 0x11;
const BEN: u128 = 0x12;
const LEE: u128 = 0x13;
const OLA: u128 = 0x14;
const ZED: u128 = 0x15;
const YAN: u128 = 0x16;

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    cookie: String,
    csrf: String,
    handle: wrapt_clickhouse::ClickHouse,
    db: String,
    dim: String,
    property: u16,
    kestrel: (Uuid, String),
    next_event: std::cell::Cell<u128>,
    _ch: TestClickHouse,
}

impl World {
    /// An app on a fresh database at 2026-10-27 10:00 UTC with the lane ClickHouse, the fixture
    /// companies and the visits of 2026-10-26 (five companies).
    async fn new(name: &str) -> Option<Self> {
        let ch = TestClickHouse::require(name)?;
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let clock = wrapt_testkit::manual_clock();
        clock.set(at("2026-10-27T10:00:00Z"));
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let mut cfg = config(&test, &[]);
        cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
        ch.ensure_dict_user().await;
        let dbs = ch.databases(&[
            "analytics",
            "dim",
            "revenue_raw",
            "revenue_dict",
            "revenue_api",
            "experiments",
        ]);
        let handle = ch.handle(dbs.clone());
        let overrides = wrapt_app::Overrides {
            db: Some(support::app_pool(&test).await),
            clock: Some(dyn_clock),
            clickhouse: Some(handle.clone()),
            ..wrapt_app::Overrides::default()
        };
        let app = Box::pin(wrapt_app::build_with(cfg, ProcessRole::Server, overrides))
            .await
            .unwrap();
        for spec in &app.clickhouse_schemas {
            wrapt_clickhouse::migrate::run(&handle, spec, handle.databases(), &ch.lock())
                .await
                .unwrap();
        }
        let t = TestApp { test, app, clock };
        let sync_cx = Ctx::system("web-signals-test", t.clock.clone());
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
        let http = http_app(&t);
        let mut start = wrapt_identity::StartSession::new(MAYA, wrapt_identity::SignInMethod::Dev);
        start.auth_time = Some(t.clock.now());
        let session = t.app.platform.identity.start_session(start).await.unwrap();
        let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
        let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
        let mut w = Self {
            t,
            app: http,
            cookie,
            csrf,
            db: dbs.get("analytics").unwrap().to_owned(),
            dim: dbs.get("dim").unwrap().to_owned(),
            handle,
            property: 0,
            kestrel: (Uuid::nil(), String::new()),
            next_event: std::cell::Cell::new(100),
            _ch: ch,
        };
        w.seed().await;
        Some(w)
    }

    async fn post(&self, uri: &str, body: Value) -> Value {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header(header::COOKIE, &self.cookie)
            .header(header::ORIGIN, APP_ORIGIN)
            .header("x-csrf-token", &self.csrf)
            .header("idempotency-key", Uuid::now_v7().to_string())
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let response = send(&self.app, request, None).await;
        assert_eq!(response.status().as_u16(), 201, "{uri}");
        serde_json::from_str(&body_text(response).await).unwrap()
    }

    async fn exec(&self, sql: &str) {
        self.handle
            .execute(&sql.replace("{a}", &self.db).replace("{d}", &self.dim))
            .await
            .unwrap();
    }

    async fn crm_company(&self, name: &str, website: &str) -> (Uuid, String) {
        let r = self
            .post(
                "/api/v1/companies",
                json!({"name": name, "website": website, "deal": {}}),
            )
            .await;
        let id = r["id"].as_str().unwrap().parse().unwrap();
        let key = r["key"].as_str().unwrap().to_owned();
        self.exec(&format!(
            "INSERT INTO {{d}}.company_domains (domain, company_id, company_key, version, is_deleted) \
             VALUES ('{website}', '{id}', '{key}', 1, 0)"
        ))
        .await;
        self.exec(&format!(
            "INSERT INTO {{d}}.crm_companies (company_id, company_key, name, status, relationship, version, is_deleted) \
             VALUES ('{id}', '{key}', '{name}', 'active', 'prospect', 1, 0)"
        ))
        .await;
        (id, key)
    }

    async fn person(&self, n: u128, domain: &str) {
        self.exec(&format!(
            "INSERT INTO {{a}}.persons (namespace, person_id, user_id, properties, email_domain, \
             email_sha256, email_hmac, first_seen, version, is_deleted) VALUES ('{NS}', '{}', \
             'user-{n}', '{{}}', '{domain}', repeat('0', 64), repeat('0', 64), \
             fromUnixTimestamp64Milli({}), 1, 0)",
            uuid(n),
            ms("2026-10-01T00:00:00Z")
        ))
        .await;
    }

    fn ev(&self, person: u128, when: &str, path: &str) -> EventRow {
        let n = self.next_event.get();
        self.next_event.set(n + 1);
        let mut e = base_event(n, self.property, person, when, 1);
        e.namespace = NS.into();
        e.path = path.into();
        e.session_id = format!("s-{person}");
        e
    }

    async fn insert(&self, rows: &[EventRow]) {
        let client = self.handle.insert_client().with_database(&self.db);
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        for e in rows {
            insert.write(e).await.unwrap();
        }
        insert.end().await.unwrap();
    }

    async fn visit(&self, person: u128, when: &str, path: &str) {
        let row = self.ev(person, when, path);
        self.insert(&[row]).await;
    }

    async fn seed(&mut self) {
        self.post(
            "/api/v1/analytics/properties",
            json!({"slug": PROPERTY, "name": "Fictional site", "kind": "web",
                       "namespace": NS, "hosts": [{"host": "www.acme.example"}]}),
        )
        .await;
        let id: i16 = sqlx::query_scalar("SELECT id FROM analytics.property WHERE slug = $1")
            .bind(PROPERTY)
            .fetch_one(self.t.test.admin())
            .await
            .unwrap();
        self.property = u16::try_from(id).unwrap();
        self.kestrel = self
            .crm_company("Kestrel Robotics", "kestrel-robotics.example")
            .await;
        self.crm_company("Northwind Logistics", "northwind-logistics.example")
            .await;
        self.crm_company("Larkspur Bank", "larkspur-bank.example")
            .await;
        for (n, domain) in [
            (ANA, "kestrel-robotics.example"),
            (BEN, "kestrel-robotics.example"),
            (LEE, "larkspur-bank.example"),
            (OLA, "northwind-logistics.example"),
            (ZED, "unknown-biz.example"),
            (YAN, "other-biz.example"),
        ] {
            self.person(n, domain).await;
        }
        for dict in [
            "{a}.person_overrides_dict",
            "{a}.person_domain_dict",
            "{a}.person_account_dict",
            "{d}.account_company_dict",
            "{d}.company_domains_dict",
            "{d}.company_redirects_dict",
        ] {
            self.exec(&format!("SYSTEM RELOAD DICTIONARY {dict}")).await;
        }
        let rows = vec![
            self.ev(ANA, "2026-10-26T10:00:00Z", "/docs/intro"),
            self.ev(ANA, "2026-10-26T10:05:00Z", "/pricing"),
            self.ev(BEN, "2026-10-26T11:00:00Z", "/docs/api"),
            self.ev(OLA, "2026-10-26T12:00:00Z", "/pricing"),
            self.ev(LEE, "2026-10-26T12:30:00Z", "/docs/quickstart"),
            self.ev(ZED, "2026-10-26T13:00:00Z", "/blog"),
            self.ev(YAN, "2026-10-26T14:00:00Z", "/blog"),
        ];
        self.insert(&rows).await;
    }

    fn deps(&self) -> wrapt_web::WebDeps {
        wrapt_app::modules::web::deps(&self.t.app.platform)
    }

    fn clock(&self) -> Arc<dyn Clock> {
        self.t.clock.clone()
    }

    async fn outbox(&self, kind: &str) -> Vec<Value> {
        sqlx::query_scalar("SELECT payload FROM events.outbox WHERE type = $1 ORDER BY id")
            .bind(kind)
            .fetch_all(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn count(&self, sql: &'static str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {sql}")))
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    /// Runs the consumer and every queued job (the CRM's hand-off), asserting none is dropped.
    async fn settle(&self) {
        wrapt_testkit::events::drain(&self.t.app.platform.events, self.t.test.db())
            .await
            .unwrap();
        let report = wrapt_testkit::jobs::drain_until_idle(
            &self.t.app.jobs,
            self.t.test.db(),
            wrapt_testkit::jobs::DrainOptions::new(),
        )
        .await
        .unwrap();
        assert_eq!(report.discarded, 0, "{report:?}");
        assert_eq!(report.retried, 0, "{report:?}");
    }
}

fn texts(payloads: &[Value], field: &str) -> Vec<String> {
    let mut out: Vec<String> = payloads
        .iter()
        .map(|p| p[field].as_str().unwrap_or_default().to_owned())
        .collect();
    out.sort();
    out
}

#[tokio::test]
async fn the_daily_job_emits_once_per_company_across_pages_and_atomically() {
    let Some(w) = World::new("web_signals_daily").await else {
        return;
    };
    let deps = w.deps();
    // Fail on the third emit, before the commit: the two events written before it and the
    // ledger row are rolled back with it.
    sqlx::query(
        "CREATE FUNCTION public.fail_third_visit() RETURNS trigger LANGUAGE plpgsql AS $$ \
         BEGIN \
           IF NEW.type = 'web.company.visited' \
              AND (SELECT count(*) FROM events.outbox WHERE type = 'web.company.visited') >= 2 \
           THEN RAISE EXCEPTION 'injected failure before commit'; END IF; \
           RETURN NEW; \
         END $$",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_third_visit BEFORE INSERT ON events.outbox \
         FOR EACH ROW EXECUTE FUNCTION public.fail_third_visit()",
    )
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let failed = wrapt_web::run_company_visits(&deps, w.clock(), 2).await;
    assert!(failed.is_err(), "{failed:?}");
    assert_eq!(w.outbox("web.company.visited").await.len(), 0);
    assert_eq!(w.count("web.company_visit_day").await, 0);

    // The retry re-reads the whole day (page size 2 over five companies) and emits all of it.
    sqlx::query("DROP TRIGGER fail_third_visit ON events.outbox")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let report = wrapt_web::run_company_visits(&deps, w.clock(), 2)
        .await
        .unwrap();
    assert_eq!(
        (report.day.as_str(), report.emitted),
        (DAY, 5),
        "{report:?}"
    );
    let events = w.outbox("web.company.visited").await;
    assert_eq!(events.len(), 5);
    assert_eq!(
        texts(&events, "domain"),
        [
            "kestrel-robotics.example",
            "larkspur-bank.example",
            "northwind-logistics.example",
            "other-biz.example",
            "unknown-biz.example"
        ]
    );
    let kestrel = events
        .iter()
        .find(|p| p["company"]["key"] == w.kestrel.1.as_str())
        .unwrap();
    assert_eq!(kestrel["date"], DAY);
    assert_eq!(
        (kestrel["people"].as_u64(), kestrel["pageviews"].as_u64()),
        (Some(2), Some(3))
    );
    assert_eq!(kestrel["sources"], json!(["identified"]));
    assert_eq!(kestrel["properties"], json!([PROPERTY]));
    assert_eq!(
        kestrel["key_pages"].as_array().unwrap().len(),
        3,
        "{kestrel}"
    );
    let unknown = events
        .iter()
        .find(|p| p["domain"] == "unknown-biz.example")
        .unwrap();
    assert!(unknown["company"].is_null());
    // Subjects are the company key, or the domain of an unknown company.
    let subjects: Vec<String> = sqlx::query_scalar(
        "SELECT subject_ref FROM events.outbox WHERE type = 'web.company.visited' ORDER BY 1",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert!(subjects.contains(&w.kestrel.1), "{subjects:?}");
    assert!(
        subjects.contains(&"web:company-domain:unknown-biz.example".to_owned()),
        "{subjects:?}"
    );
    assert_eq!(w.count("web.company_visit_day").await, 1);

    // A re-run of a ledgered day emits nothing.
    let again = wrapt_web::run_company_visits(&deps, w.clock(), 2)
        .await
        .unwrap();
    assert!(again.skipped, "{again:?}");
    assert_eq!(again.emitted, 0);
    assert_eq!(w.outbox("web.company.visited").await.len(), 5);
}

#[tokio::test]
async fn buying_signals_follow_the_rules_and_the_debounce() {
    let Some(w) = World::new("web_signals_rules").await else {
        return;
    };
    let deps = w.deps();
    // Ana and Ben (Kestrel) read intent pages: two people fire `intent_pages`. Lee (Larkspur)
    // read /docs/quickstart once, Ola (Northwind) /pricing once: one person each does not fire.
    let first = wrapt_web::run_buying_signals(&deps, w.clock(), 2)
        .await
        .unwrap();
    assert_eq!((first.matched, first.emitted), (1, 1), "{first:?}");
    let signals = w.outbox("web.company.buying_signal").await;
    assert_eq!(signals.len(), 1);
    let s = &signals[0];
    assert_eq!(s["rule"], "intent_pages");
    assert_eq!(s["company"]["key"], w.kestrel.1.as_str());
    assert_eq!(
        (s["people"].as_u64(), s["period_days"].as_u64()),
        (Some(2), Some(7))
    );
    assert_eq!(s["property"], PROPERTY);
    assert_eq!(s["source"], "identified");
    assert_eq!(s["confidence"], "high");
    let pages = s["pages"].as_array().unwrap();
    assert!(pages.iter().any(|p| p == "/docs/intro"), "{s}");

    // The same Lee fires `pricing_views` after three /pricing views.
    for minute in ["10", "20", "30"] {
        w.visit(LEE, &format!("2026-10-26T15:{minute}:00Z"), "/pricing")
            .await;
    }
    let second = wrapt_web::run_buying_signals(&deps, w.clock(), 2)
        .await
        .unwrap();
    assert_eq!((second.matched, second.emitted), (2, 1), "{second:?}");
    let signals = w.outbox("web.company.buying_signal").await;
    let lee = signals
        .iter()
        .find(|p| p["rule"] == "pricing_views")
        .unwrap();
    assert_eq!(lee["domain"], "larkspur-bank.example");
    assert_eq!(
        (lee["people"].as_u64(), lee["views"].as_u64()),
        (Some(1), Some(3))
    );

    // No signal again within 24 hours; after them each fires once more.
    w.t.clock.advance(jiff::SignedDuration::from_hours(23));
    let third = wrapt_web::run_buying_signals(&deps, w.clock(), 2)
        .await
        .unwrap();
    assert_eq!((third.matched, third.emitted), (2, 0), "{third:?}");
    w.t.clock.advance(jiff::SignedDuration::from_hours(2));
    let fourth = wrapt_web::run_buying_signals(&deps, w.clock(), 2)
        .await
        .unwrap();
    assert_eq!((fourth.matched, fourth.emitted), (2, 2), "{fourth:?}");
    assert_eq!(w.outbox("web.company.buying_signal").await.len(), 4);
    assert_eq!(w.count("web.company_signal_state").await, 2);

    // The Companies tab shows the orange dot from the state.
    let svc = wrapt_web::service(w.deps());
    let cx = support::session_cx(&w.t, MAYA, wrapt_core::principal::Role::Admin, 10);
    let query = wrapt_web::CompaniesQuery::from_query("range=30d").unwrap();
    let visits = svc.companies(&cx, Some(PROPERTY), query).await.unwrap();
    let dots: Vec<(String, Option<String>)> = visits
        .rows
        .iter()
        .map(|r| {
            (
                r.company
                    .as_ref()
                    .map_or_else(|| r.domain.clone(), |c| c.name.clone()),
                r.buying_signal.as_ref().map(|b| b.rule.clone()),
            )
        })
        .collect();
    let signal_of = |name: &str| dots.iter().find(|(n, _)| n == name).unwrap().1.clone();
    assert_eq!(
        signal_of("Kestrel Robotics").as_deref(),
        Some("intent_pages")
    );
    assert_eq!(signal_of("Larkspur Bank").as_deref(), Some("pricing_views"));
    assert_eq!(signal_of("Northwind Logistics"), None);
}

fn web_day(facts: &[CompanyFact], company: &Uuid, date: &str) -> wrapt_crm_api::WebDayFact {
    facts
        .iter()
        .find_map(|f| match f {
            CompanyFact::WebDay(d)
                if d.company == CompanyKey::Company(*company) && d.date.to_string() == date =>
            {
                Some(d.clone())
            }
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn the_consumer_feeds_the_crm_and_a_reread_retracts_an_emptied_day() {
    let Some(w) = World::new("web_signals_crm").await else {
        return;
    };
    let deps = w.deps();
    wrapt_web::run_company_visits(&deps, w.clock(), 2)
        .await
        .unwrap();
    wrapt_web::run_buying_signals(&deps, w.clock(), 2)
        .await
        .unwrap();
    // The consumer queues one job per event; the jobs apply the facts. The two domain-keyed days
    // (unknown business domains) are `Unmatched` and harmless: no job fails or is dropped.
    w.settle().await;
    let kestrel = w.kestrel.0;
    let days: Vec<(Value, String)> = sqlx::query_as(
        "SELECT payload, dedupe_key FROM crm.timeline_item WHERE company_id = $1 AND kind = 'web.day'",
    )
    .bind(kestrel)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(days.len(), 1, "{days:?}");
    assert_eq!(days[0].0["people"], 2);
    assert_eq!(days[0].0["date"], DAY);
    let signal: Vec<Value> = sqlx::query_scalar(
        "SELECT payload FROM crm.timeline_item WHERE company_id = $1 AND signal_rule_key = 'web_buying_signal'",
    )
    .bind(kestrel)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(signal.len(), 1);
    // Three CRM companies visited; the two unknown domains left nothing behind.
    assert_eq!(w.count("crm.timeline_item WHERE kind = 'web.day'").await, 3);

    // The CRM's re-read: a fact per company and date of the range, new ids per restatement.
    let source = wrapt_web::web_signal_source(
        deps.company_activity.clone(),
        deps.properties.clone(),
        w.t.app.platform.settings.clone(),
        true,
    );
    let cx = Ctx::system("web-signals-test", w.clock());
    let range = [CompanyRange {
        company: CompanyKey::Company(kestrel),
        from: "2026-10-20".parse().unwrap(),
        to: "2026-10-26".parse().unwrap(),
    }];
    let first = source.web_days(&cx, &range).await.unwrap();
    assert_eq!(first.len(), 7);
    let day = web_day(&first, &kestrel, DAY);
    assert_eq!((day.people, day.pageviews), (2, 3));
    let quiet = web_day(&first, &kestrel, "2026-10-22");
    assert_eq!((quiet.people, quiet.pageviews), (0, 0));
    w.t.clock.advance(jiff::SignedDuration::from_hours(1));
    let cx = Ctx::system("web-signals-test", w.clock());
    let second = source.web_days(&cx, &range).await.unwrap();
    assert_eq!(second.len(), 7);
    assert_ne!(
        web_day(&first, &kestrel, DAY).fact_id,
        web_day(&second, &kestrel, DAY).fact_id,
        "a restatement has new fact ids"
    );

    // An erasure empties the day; the next re-read answers a zero fact that removes the item.
    w.exec(&format!(
        "ALTER TABLE {{a}}.events DELETE WHERE person_id IN ('{}', '{}') SETTINGS mutations_sync = 2",
        uuid(ANA),
        uuid(BEN)
    ))
    .await;
    // Events carry the database's real time, so the restated fact must be newer than that.
    w.t.clock.set(wrapt_core::Timestamp::from_jiff(
        wrapt_core::time::SystemClock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_hours(1))
            .unwrap(),
    ));
    let cx = Ctx::system("web-signals-test", w.clock());
    let third = source.web_days(&cx, &range).await.unwrap();
    let emptied = web_day(&third, &kestrel, DAY);
    assert_eq!((emptied.people, emptied.pageviews), (0, 0));
    let feed = wrapt_app::modules::crm::signal_feed(&w.t.app.platform);
    for fact in third {
        feed.apply(&cx, fact).await.unwrap();
    }
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.timeline_item WHERE company_id = $1 AND kind = 'web.day'",
    )
    .bind(kestrel)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(left, 0);
}

const HAR: u128 = 0x17;

/// DT5c M2: product (app) activity never counts as web activity, neither in the daily visits nor
/// in the CRM's re-read.
#[tokio::test]
async fn app_property_activity_is_not_web_activity() {
    let Some(w) = World::new("web_signals_app_property").await else {
        return;
    };
    w.post(
        "/api/v1/analytics/properties",
        json!({"slug": "acme-app", "name": "Fictional app", "kind": "app", "namespace": NS}),
    )
    .await;
    let app_id: i16 =
        sqlx::query_scalar("SELECT id FROM analytics.property WHERE slug = 'acme-app'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    let harbor = w
        .crm_company("Harbor Freight", "harbor-freight.example")
        .await;
    w.person(HAR, "harbor-freight.example").await;
    for dict in [
        "{a}.person_overrides_dict",
        "{a}.person_domain_dict",
        "{d}.company_domains_dict",
    ] {
        w.exec(&format!("SYSTEM RELOAD DICTIONARY {dict}")).await;
    }
    // The app-only company, and an app event of a company that also visited the website.
    let mut rows = vec![
        w.ev(HAR, "2026-10-26T15:00:00Z", "/app/home"),
        w.ev(ANA, "2026-10-26T15:30:00Z", "/app/settings"),
    ];
    for row in &mut rows {
        row.property_id = u16::try_from(app_id).unwrap();
    }
    w.insert(&rows).await;

    let deps = w.deps();
    wrapt_web::run_company_visits(&deps, w.clock(), 50)
        .await
        .unwrap();
    let emitted = texts(&w.outbox("web.company.visited").await, "domain");
    assert!(
        !emitted.iter().any(|d| d.contains("harbor-freight")),
        "{emitted:?}"
    );

    let source = wrapt_web::web_signal_source(
        deps.company_activity.clone(),
        deps.properties.clone(),
        w.t.app.platform.settings.clone(),
        true,
    );
    let cx = Ctx::system("web-signals-test", w.clock());
    let range = |company: Uuid| {
        [CompanyRange {
            company: CompanyKey::Company(company),
            from: DAY.parse().unwrap(),
            to: DAY.parse().unwrap(),
        }]
    };
    let facts = source.web_days(&cx, &range(harbor.0)).await.unwrap();
    let none = web_day(&facts, &harbor.0, DAY);
    assert_eq!((none.people, none.pageviews), (0, 0));
    let facts = source.web_days(&cx, &range(w.kestrel.0)).await.unwrap();
    let kestrel = web_day(&facts, &w.kestrel.0, DAY);
    assert_eq!((kestrel.people, kestrel.pageviews), (2, 3));
}

/// Turns the `web.enabled` gate on or off and reloads the settings.
async fn set_web(w: &World, on: bool) {
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
         VALUES ('web.enabled', $1, 1, $2, now()) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1",
    )
    .bind(json!({"all": on, "groups": [], "users": [], "percentage": 0}))
    .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
    .execute(w.t.test.admin())
    .await
    .unwrap();
    w.t.app.platform.settings.load().await.unwrap();
}

/// Runs the consumer and the queued jobs once, without moving the clock: a snoozed job stays
/// queued. Returns (completed, snoozed).
async fn run_queue(w: &World) -> (u32, u32) {
    wrapt_testkit::events::drain(&w.t.app.platform.events, w.t.test.db())
        .await
        .unwrap();
    let report = wrapt_testkit::jobs::drain_until_idle(
        &w.t.app.jobs,
        w.t.test.db(),
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await
    .unwrap();
    assert_eq!(report.discarded, 0, "{report:?}");
    assert_eq!(report.retried, 0, "{report:?}");
    (report.completed, report.snoozed)
}

/// DT5c M5: a queued company-signal job does not apply its fact while Web is off.
#[tokio::test]
async fn queued_company_signal_jobs_wait_while_web_is_off() {
    let Some(w) = World::new("web_signals_kill_switch").await else {
        return;
    };
    let deps = w.deps();
    wrapt_web::run_company_visits(&deps, w.clock(), 50)
        .await
        .unwrap();
    set_web(&w, false).await;
    let (_, snoozed) = run_queue(&w).await;
    assert!(snoozed >= 1, "the signal jobs snooze");
    assert_eq!(w.count("crm.timeline_item WHERE kind = 'web.day'").await, 0);
    set_web(&w, true).await;
    w.t.clock.advance(jiff::SignedDuration::from_hours(1));
    run_queue(&w).await;
    assert_eq!(w.count("crm.timeline_item WHERE kind = 'web.day'").await, 3);
}
