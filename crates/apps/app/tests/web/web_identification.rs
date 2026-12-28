//! The identification hand-off of the web module (DT5c task 16, plan D9 and D11, reviews M1 and
//! M7): a form identify or a sign-up flows through the identity job, `web.identification_handoff`,
//! `web.visitor.identified` and `web.crm_intake` to the CRM, with no email or name in the event.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*`; the tests skip without them
//! (and fail under `CI`). Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::analytics_world::{event as base_event, ms, uuid};
use support::{
    APP_ORIGIN, MAYA, TestApp, authenticate, body_text, config, grant_platform_roles, http_app,
    load_fixture_people, send,
};
use uuid::Uuid;
use wrapt_analytics::{AnalyticsDeps, IdentityDeps, run_identity};
use wrapt_analytics_ingest::ids::person_id_for_user;
use wrapt_analytics_ingest::rows::IdentifyPiiRow;
use wrapt_app::ProcessRole;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_testkit::TestDb;

const NS: &str = "acme";
const PROPERTY: &str = "acme-web";

pub(crate) struct World {
    pub(crate) t: TestApp,
    app: wrapt_http::HttpApp,
    cookie: String,
    csrf: String,
    handle: wrapt_clickhouse::ClickHouse,
    /// The property the next events come from: the site, until [`World::through`].
    property: std::cell::Cell<u16>,
    next: std::cell::Cell<u128>,
    /// When the next events happen; a day in October when not set.
    at: std::cell::RefCell<Option<String>>,
    _ch: TestClickHouse,
}

impl World {
    /// An app on a fresh database with the lane ClickHouse, a web property and two CRM
    /// companies: Kestrel Robotics with an open deal and Northwind Logistics without one. The
    /// clock is three hours past real time, so every identification is ready (D5).
    pub(crate) async fn new(name: &str) -> Option<Self> {
        let ch = TestClickHouse::require(name)?;
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        let clock = wrapt_testkit::manual_clock();
        clock.set(wrapt_core::Timestamp::from_jiff(
            wrapt_core::time::SystemClock
                .now()
                .as_jiff()
                .checked_add(jiff::SignedDuration::from_hours(3))
                .unwrap(),
        ));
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
        let sync_cx = Ctx::system("web-identification-test", t.clock.clone());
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
            handle,
            property: std::cell::Cell::default(),
            next: std::cell::Cell::new(100),
            at: std::cell::RefCell::default(),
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
        self.property.set(u16::try_from(id).unwrap());
        self.post(
            "/api/v1/companies",
            json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example", "deal": {}}),
        )
        .await;
        self.post(
            "/api/v1/companies",
            json!({"name": "Northwind Logistics", "website": "northwind-logistics.example"}),
        )
        .await;
    }

    /// A server of the same product: it shares the namespace of the site.
    pub(crate) async fn server(&self) -> u16 {
        self.post(
            "/api/v1/analytics/properties",
            json!({"slug": "acme-api", "name": "Fictional server", "kind": "server",
                   "namespace": NS}),
        )
        .await;
        let id: i16 =
            sqlx::query_scalar("SELECT id FROM analytics.property WHERE slug = 'acme-api'")
                .fetch_one(self.t.test.admin())
                .await
                .unwrap();
        u16::try_from(id).unwrap()
    }

    /// Lets the next events come from `property`; answers the one before.
    pub(crate) fn through(&self, property: u16) -> u16 {
        self.property.replace(property)
    }

    /// Lets the next events happen now.
    pub(crate) fn now(&self) {
        *self.at.borrow_mut() = Some(self.t.clock.now().to_string());
    }

    fn at(&self, otherwise: &str) -> String {
        self.at
            .borrow()
            .clone()
            .unwrap_or_else(|| otherwise.to_owned())
    }

    pub(crate) fn deps(&self) -> wrapt_web::WebDeps {
        wrapt_app::modules::web::deps(&self.t.app.platform)
    }

    pub(crate) fn clock(&self) -> Arc<dyn Clock> {
        self.t.clock.clone()
    }

    fn identity_deps(&self) -> IdentityDeps {
        let p = &self.t.app.platform;
        IdentityDeps {
            base: AnalyticsDeps {
                db: p.db.clone(),
                graph: p.graph.clone(),
                events: p.events.clone(),
                identity: p.identity.clone(),
                settings: p.settings.clone(),
                clock: p.clock.clone(),
                clickhouse: Some(self.handle.clone()),
                archive: None,
                jobs: p.late_jobs.clone(),
            },
            events: p.events.clone(),
            privacy: None,
            email_pepper: Some(b"fictional-test-pepper".to_vec()),
        }
    }

    /// The tracker's `$identify` and its trait row, then the identity job.
    pub(crate) async fn identify(&self, anon: &str, user: &str, traits: &Value) -> u128 {
        let n = self.next.get();
        self.next.set(n + 1);
        let at = self.at("2026-10-26T10:00:00Z");
        let mut e = base_event(n, self.property.get(), n, &at, 1);
        e.namespace = NS.into();
        e.event = "$identify".into();
        e.anonymous_id = anon.into();
        e.user_id = user.into();
        self.insert_event(e).await;
        let row = IdentifyPiiRow {
            namespace: NS.into(),
            person_id: uuid(n),
            user_id: user.into(),
            anonymous_id: anon.into(),
            traits: traits.to_string(),
            received_at: ms(&at),
            uuid: uuid(n),
            batch_id: uuid(1),
        };
        let db = self.handle.databases().get("analytics").unwrap().to_owned();
        let client = self.handle.insert_client().with_database(&db);
        let mut insert = client
            .insert::<IdentifyPiiRow>("identify_pii_queue")
            .await
            .unwrap();
        insert.write(&row).await.unwrap();
        insert.end().await.unwrap();
        n
    }

    pub(crate) async fn signup(&self, user: &str) {
        let n = self.next.get();
        self.next.set(n + 1);
        let mut e = base_event(
            n,
            self.property.get(),
            n,
            &self.at("2026-10-26T10:05:00Z"),
            1,
        );
        e.namespace = NS.into();
        e.event = "signup_completed".into();
        e.anonymous_id = String::new();
        e.user_id = user.into();
        self.insert_event(e).await;
    }

    async fn insert_event(&self, e: wrapt_analytics_ingest::rows::EventRow) {
        let db = self.handle.databases().get("analytics").unwrap().to_owned();
        let client = self.handle.insert_client().with_database(&db);
        let mut insert = client
            .insert::<wrapt_analytics_ingest::rows::EventRow>("events")
            .await
            .unwrap();
        insert.write(&e).await.unwrap();
        insert.end().await.unwrap();
    }

    pub(crate) async fn identity(&self) {
        let cx = Ctx::system("web-identification-test", self.clock());
        run_identity(&self.identity_deps(), &cx).await.unwrap();
    }

    pub(crate) async fn handoff(&self) -> usize {
        wrapt_web::run_identification_handoff(&self.deps(), self.clock())
            .await
            .unwrap()
            .emitted
    }

    async fn outbox(&self) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT payload FROM events.outbox WHERE type = 'web.visitor.identified' ORDER BY id",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    pub(crate) async fn settle(&self) {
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

    async fn crm_person(&self, email: &str) -> Option<(String, i64)> {
        sqlx::query_as(
            "SELECT p.origin, (SELECT count(*) FROM crm.affiliation a WHERE a.person_id = p.id) \
             FROM crm.person p JOIN crm.person_email e ON e.person_id = p.id WHERE e.email = $1",
        )
        .bind(email)
        .fetch_optional(self.t.test.admin())
        .await
        .unwrap()
    }

    async fn crm_people(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM crm.person")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }

    async fn cursor(&self) -> Option<i64> {
        sqlx::query_scalar("SELECT seq FROM web.handoff_cursor WHERE name = 'identification'")
            .fetch_optional(self.t.test.admin())
            .await
            .unwrap()
    }
}

pub(crate) fn form_traits(email: &str) -> Value {
    json!({"email": email, "name": "Jonas Example", "company": "Kestrel", "$hx_form": "demo"})
}

#[tokio::test]
async fn a_form_identify_reaches_the_crm_person_of_a_known_domain_and_the_event_holds_no_contact() {
    let Some(w) = World::new("web_identification_form").await else {
        return;
    };
    w.identify(
        "anon-jonas",
        "",
        &form_traits("jonas@kestrel-robotics.example"),
    )
    .await;
    w.identity().await;
    assert_eq!(w.handoff().await, 1);

    // The event carries the person and the domain, never the email or the name.
    let events = w.outbox().await;
    assert_eq!(events.len(), 1);
    let payload = &events[0];
    assert_eq!(payload["namespace"], NS);
    assert_eq!(payload["via"], "form");
    assert_eq!(payload["email_domain"], "kestrel-robotics.example");
    assert_eq!(payload["company_hint"], "Kestrel");
    let text = payload.to_string();
    assert!(!text.contains("jonas"), "{text}");
    assert!(!text.contains("Example"), "{text}");
    assert!(!text.contains('@'), "{text}");
    assert!(payload.get("email").is_none() && payload.get("name").is_none());
    let person = person_id_for_user(
        NS,
        &wrapt_analytics::email_user_id("jonas@kestrel-robotics.example"),
    );
    assert_eq!(payload["person_id"], person.to_string());

    // The consumer and the job hand it to the CRM.
    w.settle().await;
    let (origin, affiliations) = w
        .crm_person("jonas@kestrel-robotics.example")
        .await
        .unwrap();
    assert_eq!(origin, "web_form");
    assert_eq!(affiliations, 1);
    let decisions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM crm.match_decision WHERE caller = 'web'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(decisions, 1);
}

#[tokio::test]
async fn a_signup_for_a_company_without_a_deal_creates_no_person() {
    let Some(w) = World::new("web_identification_signup").await else {
        return;
    };
    // A login-style identify gives the user an email (no `$hx_form`: not a hand-off), then the
    // server SDK's `signup_completed` is the hand-off.
    w.identify(
        "anon-pia",
        "user-pia",
        &json!({"email": "pia@northwind-logistics.example", "name": "Pia Example"}),
    )
    .await;
    w.identify(
        "anon-tom",
        "user-tom",
        &json!({"email": "tom@kestrel-robotics.example", "name": "Tom Example"}),
    )
    .await;
    w.signup("user-pia").await;
    w.signup("user-tom").await;
    w.identity().await;
    assert_eq!(w.handoff().await, 2);
    let events = w.outbox().await;
    assert!(events.iter().all(|e| e["via"] == "signup"));
    w.settle().await;
    // Northwind has no open deal and is not paying: nothing is written. Kestrel has a deal.
    assert_eq!(w.crm_person("pia@northwind-logistics.example").await, None);
    assert!(w.crm_person("tom@kestrel-robotics.example").await.is_some());
    assert_eq!(w.crm_people().await, 1);
}

#[tokio::test]
async fn the_cursor_survives_a_restart_and_a_rerun_emits_nothing_twice() {
    let Some(w) = World::new("web_identification_cursor").await else {
        return;
    };
    w.identify("anon-a", "", &form_traits("ana@kestrel-robotics.example"))
        .await;
    w.identity().await;
    assert_eq!(w.handoff().await, 1);
    let first = w.cursor().await.unwrap();
    assert!(first > 0);
    // A "restart": new deps and a new run read the cursor from the table.
    assert_eq!(w.handoff().await, 0);
    assert_eq!(w.cursor().await, Some(first));
    w.identify("anon-b", "", &form_traits("ben@kestrel-robotics.example"))
        .await;
    w.identity().await;
    assert_eq!(w.handoff().await, 1);
    assert!(w.cursor().await.unwrap() > first);
    assert_eq!(w.outbox().await.len(), 2);
    assert_eq!(w.handoff().await, 0);
    assert_eq!(w.outbox().await.len(), 2);
}

/// Turns the `crm.enabled` kill switch on or off and reloads the settings.
async fn set_crm(w: &World, on: bool) {
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
         VALUES ('crm.enabled', $1, 1, $2, now()) \
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1",
    )
    .bind(json!({"all": on, "groups": [], "users": [], "percentage": 0}))
    .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
    .execute(w.t.test.admin())
    .await
    .unwrap();
    w.t.app.platform.settings.load().await.unwrap();
}

/// With `crm.enabled` off the lead is held (the job snoozes, nothing is dropped) and reaches the
/// CRM once it is on again.
#[tokio::test]
async fn with_the_crm_off_the_intake_job_holds_the_lead_until_it_is_on() {
    let Some(w) = World::new("web_identification_crm_off").await else {
        return;
    };
    set_crm(&w, false).await;
    w.identify("anon-c", "", &form_traits("cy@kestrel-robotics.example"))
        .await;
    w.identity().await;
    assert_eq!(w.handoff().await, 1);
    let (completed, snoozed) = run_queue(&w).await;
    assert!(
        snoozed >= 1,
        "the intake job snoozes ({completed} completed)"
    );
    assert_eq!(w.crm_people().await, 0);
    set_crm(&w, true).await;
    w.t.clock.advance(jiff::SignedDuration::from_hours(1));
    run_queue(&w).await;
    assert_eq!(w.crm_people().await, 1, "the held lead was delivered");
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

/// DT5c M5: a queued intake job does not run while Web is off; it waits and runs after.
#[tokio::test]
async fn a_queued_intake_job_waits_while_web_is_off() {
    let Some(w) = World::new("web_identification_kill_switch").await else {
        return;
    };
    w.identify("anon-k", "", &form_traits("kay@kestrel-robotics.example"))
        .await;
    w.identity().await;
    assert_eq!(w.handoff().await, 1);
    set_web(&w, false).await;
    let (completed, snoozed) = run_queue(&w).await;
    assert!(
        snoozed >= 1,
        "the intake job snoozes ({completed} completed)"
    );
    assert_eq!(w.crm_people().await, 0, "nothing reached the CRM");
    set_web(&w, true).await;
    w.t.clock.advance(jiff::SignedDuration::from_hours(1));
    run_queue(&w).await;
    assert_eq!(w.crm_people().await, 1);
}

// -- CM3a: the answer comes from the card, the touches reach the CRM, erasure redacts ----------

#[tokio::test]
async fn the_answer_reaches_the_crm_from_the_card_and_erasure_redacts_the_touch_event() {
    use wrapt_privacy_api::{EraseMode, LegalHolds, PrivacyCtx, SubjectIdentifiers, SubjectKind};

    let Some(w) = World::new("web_identification_touch").await else {
        return;
    };
    let mut traits = form_traits("jonas@kestrel-robotics.example");
    traits["$hx_how_heard"] = json!("heard it from a podcast host at a meetup");
    w.identify("anon-jonas", "", &traits).await;
    w.identity().await;
    assert_eq!(w.handoff().await, 1);

    // The Web event never carries the answer.
    let web_event = w.outbox().await[0].to_string();
    assert!(!web_event.contains("meetup"), "{web_event}");
    assert!(!web_event.contains("self_reported"), "{web_event}");

    // The CRM got it from the card: a touch row and one touch event.
    w.settle().await;
    let answer: String = sqlx::query_scalar("SELECT self_reported FROM crm.person_touch")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(answer, "heard it from a podcast host at a meetup");
    let touch_events = || async {
        sqlx::query_scalar::<_, Value>(
            "SELECT payload FROM events.outbox WHERE type = 'crm.person.touch_recorded'",
        )
        .fetch_all(w.t.test.admin())
        .await
        .unwrap()
    };
    let events = touch_events().await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["person"], "P-1");

    // Erasing the person deletes the row and redacts the stored outbox payload.
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec!["jonas@kestrel-robotics.example".to_owned()];
    s.names = vec!["Jonas Example".to_owned()];
    s.person_refs = vec!["P-1".to_owned()];
    for module in ["crm", "events"] {
        let cx = PrivacyCtx::system(module, w.t.clock.clone(), LegalHolds::empty(), None);
        w.t.app
            .platform
            .privacy
            .registry()
            .unwrap()
            .handler(module)
            .unwrap()
            .erase(&cx, &s, EraseMode::Delete)
            .await
            .unwrap();
    }
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.person_touch")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
    let events = touch_events().await;
    assert_eq!(events.len(), 1);
    let text = events[0].to_string();
    assert!(!text.contains("P-1"), "{text}");
    assert!(!text.contains("Jonas Example"), "{text}");
    assert!(text.contains("[erased]"), "{text}");
    // The free-text answer names no identifier, and is gone all the same (ADR-0019).
    assert!(!text.contains("podcast"), "{text}");
    assert!(events[0].get("self_reported").is_none(), "{text}");
}
