//! Revenue's C5 provider through the composed app (DT7c D15, task G2): Revenue's events become CRM
//! facts through the real `wrapt_crm::signal_feed`. A recorded churn of a linked customer is a
//! `revenue.movement` item on the CRM company and the company summary shows the MRR; a remap and an
//! unlink with no MRR change after a publish are applied by the CRM (their `as_of` is newer), and an
//! older `mrr_changed` delivered late is `Stale`.
//!
//! The mapping service (group H) does not exist yet, so the remap and the unlink here are direct
//! `customer_link`/`customer_state` writes through `bump_customer_revision`, the helper H reuses,
//! plus a hand-emitted `revenue.customer.mapped` (what H will emit).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, header};
use serde::Serialize;
use serde_json::{Value, json};
use support::{APP_ORIGIN, MAYA, TestApp};
use uuid::Uuid;
use wrapt_app::ProcessRole;
use wrapt_core::principal::{DataClass, DataClassSet};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::{Ctx, Timestamp, time::Clock};
use wrapt_crm_api::{CompanyFact, CompanyKey, FeedOutcome};
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_identity::GrantTarget;
use wrapt_revenue_api::{
    BillingInterval, CustomerMappedV1, CustomerMrrChangedV1, MovementRecordedV1, MovementType,
};

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    cookie: String,
    csrf: String,
    source: Uuid,
}

impl World {
    async fn new() -> Self {
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let cfg = support::config(&test, &[]);
        let t = support::build_on(test, cfg, ProcessRole::Worker, vec![]).await;
        let cx = Ctx::system("revenue.crm.tests", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        support::sync_jobs(&t).await;
        support::load_fixture_people(&t).await;
        let app = support::http_app(&t);
        let mut start = wrapt_identity::StartSession::new(MAYA, wrapt_identity::SignInMethod::Dev);
        start.auth_time = Some(t.clock.now());
        let session = t.app.platform.identity.start_session(start).await.unwrap();
        let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
        let csrf = support::authenticate(&t, &cookie).await.csrf_token.unwrap();
        // Maya reads revenue.
        let cx = support::session_cx(&t, MAYA, wrapt_core::principal::Role::Admin, 60);
        t.app
            .platform
            .identity
            .grant_data_class(
                &cx,
                GrantTarget::User(MAYA),
                DataClass::Revenue,
                "fixture",
                None,
            )
            .await
            .unwrap();
        let source = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id)
             VALUES ($1, 'demo', 'Demo billing', $2, 'acct_DT7cCrm', '2026-01-28', 'usd', 'UTC', '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(source)
        .bind(Uuid::now_v7())
        .execute(t.test.admin())
        .await
        .unwrap();
        Self {
            t,
            app,
            cookie,
            csrf,
            source,
        }
    }

    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &self.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &self.csrf);
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = support::send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let bytes = http_body_util::BodyExt::collect(response.into_body())
            .await
            .unwrap()
            .to_bytes();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, body)
    }

    /// Creates a company and returns its id.
    async fn company(&self, name: &str, website: &str) -> Uuid {
        let (s, b) = self
            .call(
                "POST",
                "/api/v1/companies",
                Some(json!({"name": name, "website": website})),
            )
            .await;
        assert_eq!(s, 201, "{b}");
        b["id"].as_str().unwrap().parse().unwrap()
    }

    async fn revenue(&self, key: &str) -> Value {
        let (s, b) = self
            .call("GET", &format!("/api/v1/companies/{key}/revenue"), None)
            .await;
        assert_eq!(s, 200, "{b}");
        b
    }

    async fn timeline(&self, key: &str) -> Vec<Value> {
        let (s, b) = self
            .call("GET", &format!("/api/v1/companies/{key}/timeline"), None)
            .await;
        assert_eq!(s, 200, "{b}");
        b["items"].as_array().unwrap().clone()
    }

    fn now(&self) -> Timestamp {
        self.t.clock.now()
    }

    /// Writes one Revenue event in a Revenue transaction.
    async fn emit(&self, event_type: &str, key: &str, payload: &impl Serialize) {
        let p = &self.t.app.platform;
        let cx = Ctx::system("revenue.crm.tests", self.t.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&p.db, wrapt_revenue::SCHEMA, &cx)
            .await
            .unwrap();
        let subject = Subject {
            reference: Ref::External(
                ExternalRef::new("revenue", &format!("customer-{key}")).unwrap(),
            ),
            id: Uuid::now_v7(),
            version: None,
        };
        let acl = AclSnapshot::org().with_classes(DataClassSet::from_iter([DataClass::Revenue]));
        p.events
            .emit(
                &mut tx,
                EventDraft::new(event_type, subject, payload, acl).unwrap(),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn drain(&self) {
        let report =
            wrapt_testkit::events::drain(&self.t.app.platform.events, &self.t.app.platform.db)
                .await
                .unwrap();
        assert!(
            report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
            "{report:?}"
        );
    }

    /// A customer state row, as the ledger step leaves it.
    async fn state(&self, customer: &str, mrr: i64, status: &str) {
        sqlx::query(
            "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, status, plan, billing_interval, currency, revision_at)
             VALUES ($1, $2, $3, $4, 'Team Seats', 'month', 'usd', $5)
             ON CONFLICT (source_id, stripe_customer_id) DO UPDATE SET mrr_cents = EXCLUDED.mrr_cents, status = EXCLUDED.status",
        )
        .bind(self.source)
        .bind(customer)
        .bind(mrr)
        .bind(status)
        .bind(self.now())
        .execute(self.t.test.admin())
        .await
        .unwrap();
    }

    fn changed(
        &self,
        customer: &str,
        company: Option<Uuid>,
        mrr: i64,
        status: &str,
        revision: Timestamp,
    ) -> CustomerMrrChangedV1 {
        CustomerMrrChangedV1 {
            source_id: self.source,
            stripe_customer_id: customer.to_owned(),
            account_ref: None,
            company_ref: company.map(|c| c.to_string()),
            mrr_before_cents: 0,
            mrr_after_cents: mrr,
            currency: "usd".to_owned(),
            status: status.to_owned(),
            plan: Some("Team Seats".to_owned()),
            billing_interval: Some(BillingInterval::Month),
            seats: Some(12),
            paying_since: None,
            revision_at: revision,
        }
    }
}

fn after(t: Timestamp, micros: i64) -> Timestamp {
    Timestamp::from_jiff(t.as_jiff() + jiff::SignedDuration::from_micros(micros))
}

#[tokio::test]
async fn a_recorded_churn_of_a_linked_customer_is_a_timeline_item_and_the_summary_shows_the_mrr() {
    let w = World::new().await;
    let kestrel = w
        .company("Kestrel Robotics", "kestrel-robotics.example")
        .await;
    let t0 = w.now();

    // Two customers of one company: the second keeps paying 450 USD.
    w.emit(
        "revenue.customer.mrr_changed",
        "cus_DT7cKestrelA",
        &w.changed("cus_DT7cKestrelA", Some(kestrel), 30_000, "paying", t0),
    )
    .await;
    w.emit(
        "revenue.customer.mrr_changed",
        "cus_DT7cKestrelB",
        &w.changed("cus_DT7cKestrelB", Some(kestrel), 45_000, "paying", t0),
    )
    .await;
    // The first one churns: -300 USD.
    let t1 = after(t0, 5_000_000);
    w.emit(
        "revenue.movement.recorded",
        "cus_DT7cKestrelA",
        &MovementRecordedV1 {
            source_id: w.source,
            stripe_customer_id: "cus_DT7cKestrelA".to_owned(),
            account_ref: None,
            company_ref: Some(kestrel.to_string()),
            movement_id: "mv_DT7cChurnA".to_owned(),
            movement_type: MovementType::Churn,
            mrr_delta_cents: -30_000,
            mrr_before_cents: 30_000,
            mrr_after_cents: 0,
            currency: "usd".to_owned(),
            effective_at: t1,
            billing_interval: Some(BillingInterval::Month),
            inferred: false,
            revision_at: t1,
            l8_threshold_cents: Some(-20_000),
        },
    )
    .await;
    w.emit(
        "revenue.customer.mrr_changed",
        "cus_DT7cKestrelA",
        &w.changed("cus_DT7cKestrelA", Some(kestrel), 0, "churned", t1),
    )
    .await;
    w.drain().await;

    let items = w.timeline("C-1").await;
    let movement = items
        .iter()
        .find(|i| i["kind"] == "revenue.movement")
        .unwrap_or_else(|| panic!("no revenue.movement item in {items:?}"));
    assert_eq!(movement["payload"]["mrr_delta_cents"], -30_000);
    assert_eq!(movement["payload"]["movement_type"], "churn");
    assert_eq!(movement["payload"]["restated"], false);
    assert_eq!(
        movement["evidence"]["target"],
        "/revenue/customers/demo/cus_DT7cKestrelA"
    );
    assert!(
        movement["text"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("churn")
    );

    let panel = w.revenue("C-1").await;
    assert_eq!(panel["state"], "shown", "{panel}");
    assert_eq!(panel["totals"][0]["mrr_cents"], 45_000);
    assert_eq!(panel["totals"][0]["currency"], "USD");
    assert_eq!(panel["customers"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_remap_and_an_unlink_without_an_mrr_change_are_applied_and_a_late_older_event_is_stale() {
    let w = World::new().await;
    let first = w
        .company("Kestrel Robotics", "kestrel-robotics.example")
        .await;
    let second = w.company("Tessellate AI", "tessellate.example").await;
    let customer = "cus_DT7cRemap01";
    let published = w.now();

    // The published snapshot: the customer pays 450 USD for the first company.
    w.state(customer, 45_000, "paying").await;
    let snapshot = w.changed(customer, Some(first), 45_000, "paying", published);
    w.emit("revenue.customer.mrr_changed", customer, &snapshot)
        .await;
    w.drain().await;
    assert_eq!(w.revenue("C-1").await["totals"][0]["mrr_cents"], 45_000);
    assert_eq!(w.revenue("C-2").await["state"], "none");

    // A remap to the second company: no MRR change, a newer revision of the customer.
    let mut tx = wrapt_db::Tx::begin(
        &w.t.app.platform.db,
        wrapt_revenue::SCHEMA,
        &Ctx::system("revenue.crm.tests", w.t.clock.clone()),
    )
    .await
    .unwrap();
    let remap_revision =
        wrapt_revenue::bump_customer_revision(&mut tx, w.source, customer, w.now())
            .await
            .unwrap();
    tx.commit().await.unwrap();
    assert!(remap_revision > published);
    let mapped = |old: Option<Uuid>, new: Option<Uuid>, revision: Timestamp| CustomerMappedV1 {
        source_id: w.source,
        stripe_customer_id: customer.to_owned(),
        old_account_ref: None,
        new_account_ref: None,
        old_company_ref: old.map(|c| c.to_string()),
        new_company_ref: new.map(|c| c.to_string()),
        account_method: None,
        company_method: new.map(|_| "manual".to_owned()),
        revision_at: revision,
    };
    w.emit(
        "revenue.customer.mapped",
        customer,
        &mapped(Some(first), Some(second), remap_revision),
    )
    .await;
    w.drain().await;
    assert_eq!(
        w.revenue("C-2").await["totals"][0]["mrr_cents"],
        45_000,
        "the remap is applied"
    );
    assert_eq!(
        w.revenue("C-1").await["state"],
        "none",
        "and leaves the first company"
    );

    // An unlink: newer again.
    let mut tx = wrapt_db::Tx::begin(
        &w.t.app.platform.db,
        wrapt_revenue::SCHEMA,
        &Ctx::system("revenue.crm.tests", w.t.clock.clone()),
    )
    .await
    .unwrap();
    let unlink_revision =
        wrapt_revenue::bump_customer_revision(&mut tx, w.source, customer, w.now())
            .await
            .unwrap();
    tx.commit().await.unwrap();
    assert!(unlink_revision > remap_revision);
    w.emit(
        "revenue.customer.mapped",
        customer,
        &mapped(Some(second), None, unlink_revision),
    )
    .await;
    w.drain().await;
    assert_eq!(
        w.revenue("C-2").await["state"],
        "none",
        "the unlink is applied"
    );

    // The snapshot event arrives late, again: older than the unlink, so the CRM ignores it.
    w.emit("revenue.customer.mrr_changed", customer, &snapshot)
        .await;
    w.drain().await;
    assert_eq!(w.revenue("C-1").await["state"], "none");
    assert_eq!(w.revenue("C-2").await["state"], "none");

    // The CRM's own answer for that fact is `Stale`.
    let source = wrapt_crm_api::RevenueSource {
        id: "demo".to_owned(),
        label: "Demo billing".to_owned(),
    };
    let view = wrapt_revenue::CustomerView {
        customer: customer.to_owned(),
        account_ref: None,
        company_ref: Some(first.to_string()),
        mrr_cents: 45_000,
        currency: "usd".to_owned(),
        status: "paying".to_owned(),
        plan: None,
        billing_interval: None,
        seats: None,
        paying_since: None,
        revision_at: published,
    };
    let fact = wrapt_revenue::customer_fact(Uuid::now_v7(), &view, &source).unwrap();
    assert!(
        matches!(&fact, CompanyFact::RevenueCustomer(f) if f.company == Some(CompanyKey::Company(first)))
    );
    let feed = wrapt_app::modules::crm::signal_feed(&w.t.app.platform);
    let outcome = feed
        .apply(&Ctx::system("revenue.crm.tests", w.t.clock.clone()), fact)
        .await
        .unwrap();
    assert_eq!(outcome, FeedOutcome::Stale);
}

#[tokio::test]
async fn a_manual_link_through_the_api_resolves_the_real_crm_company_and_reaches_its_panel() {
    let w = World::new().await;
    let kestrel = w
        .company("Kestrel Robotics", "kestrel-robotics.example")
        .await;
    let customer = "cus_DT7cLink01";
    w.state(customer, 25_000, "paying").await;
    let uri = format!("/api/v1/revenue/customers/demo/{customer}:link");

    // The company is found by its key through the CRM service; an unknown key is a 422.
    let (status, problem) = w
        .call("POST", &uri, Some(json!({"company_key": "C-99"})))
        .await;
    assert_eq!(status, 422, "{problem}");
    let (status, set) = w
        .call("POST", &uri, Some(json!({"company_key": "C-1"})))
        .await;
    assert_eq!(status, 200, "{set}");
    assert_eq!(set["link"]["company"]["key"], "C-1");
    assert_eq!(set["link"]["company"]["name"], "Kestrel Robotics");
    assert_eq!(set["link"]["company_method"], "manual");

    // The mapping event moves the customer into the company's revenue panel (C5).
    w.drain().await;
    let panel = w.revenue("C-1").await;
    assert_eq!(panel["state"], "shown", "{panel}");
    assert_eq!(panel["totals"][0]["mrr_cents"], 25_000);

    // The account is still missing: the customer stays in the Unmapped queue, with the company's
    // name rather than its id.
    let (status, queue) = w
        .call("GET", "/api/v1/revenue/mapping/unmapped", None)
        .await;
    assert_eq!(status, 200, "{queue}");
    assert_eq!(queue["items"][0]["customer_id"], customer);
    assert_eq!(
        queue["items"][0]["link"]["company"]["name"],
        "Kestrel Robotics"
    );

    // Removing the manual link unmaps the customer again and the CRM follows.
    let (status, gone) = w
        .call(
            "POST",
            &format!("/api/v1/revenue/customers/demo/{customer}:unlink"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{gone}");
    assert!(gone["link"].is_null(), "{gone}");
    w.drain().await;
    let panel = w.revenue("C-1").await;
    assert!(
        panel["customers"].as_array().is_none_or(Vec::is_empty),
        "{panel}"
    );
    let _ = kestrel;
}
