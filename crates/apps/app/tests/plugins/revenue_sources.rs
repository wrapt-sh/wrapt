//! The creation source of Revenue (ADR-0126 section 6): a paying Stripe customer with a business
//! domain becomes an organization, from the raw rows through the mapping job to the Directory.
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*`. Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, Timestamp};
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

use crate::revenue_plugin_clickhouse::{W, world};
use crate::support::sources::{Admin, after_the_list, counts, held, isolate, made, made_of, serve};

const PAYING: &str = "revenue.paying_customers";

type Link = (Option<String>, Option<String>);

impl W {
    /// A Stripe customer of the demo source as the fetch stores it, and what the build says of
    /// its subscription.
    async fn customer(&self, id: &str, mut payload: Value, (mrr, status): (i64, &str)) {
        payload["id"] = json!(id);
        payload["object"] = json!("customer");
        let warehouse: String =
            sqlx::query_scalar("SELECT warehouse_id FROM revenue.source WHERE key = 'demo'")
                .fetch_one(self.api.t.test.admin())
                .await
                .unwrap();
        let raw = self.ch.databases().get("revenue_raw").unwrap();
        self.ch
            .execute(&format!(
                "INSERT INTO {raw}.stripe_customers (source_id, id, payload, _fetched_at, \
                 _fetch_reason, _api_version) VALUES ('{warehouse}', '{id}', '{payload}', \
                 now64(3), 'webhook', '2024-11-20.acacia')"
            ))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO revenue.customer_state (source_id, stripe_customer_id, mrr_cents, \
               status, currency, paying_since) \
             SELECT id, $1, $2, $3, 'usd', $4 FROM revenue.source WHERE key = 'demo'",
        )
        .bind(id)
        .bind(mrr)
        .bind(status)
        .bind(self.now())
        .execute(self.api.t.test.admin())
        .await
        .unwrap();
    }

    async fn company(&self, name: &str, domain: &str) {
        let p = &self.api.t.app.platform;
        let cx = Ctx::system("sources.tests", p.clock.clone());
        let body = json!({"name": name, "domains": [domain]});
        wrapt_app::modules::crm::service(p)
            .create_company(&cx, serde_json::from_value(body).unwrap())
            .await
            .unwrap();
    }

    fn now(&self) -> Timestamp {
        self.api.t.clock.now()
    }

    fn wait(&self) {
        self.api.t.clock.advance(jiff::SignedDuration::from_mins(5));
    }

    /// The nightly run and what follows from it.
    async fn maps(&self) {
        let t = &self.api.t;
        let cx = Ctx::system("sources.tests", t.clock.clone());
        let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_revenue::SCHEMA, &cx)
            .await
            .unwrap();
        let jobs = t.app.platform.late_jobs.get().unwrap();
        jobs.enqueue(
            &mut tx,
            JobDraft::new(wrapt_revenue::MAP_CUSTOMERS, &json!({})),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        self.settles().await;
    }

    async fn settles(&self) {
        let t = &self.api.t;
        for _ in 0..2 {
            let report = drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new())
                .await
                .unwrap();
            assert_eq!(report.discarded, 0, "{report:?}");
            wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
                .await
                .unwrap();
        }
    }

    /// The current company link of a customer: `(name of the organization, method)`.
    async fn link(&self, customer: &str) -> Link {
        sqlx::query_as(
            "SELECT o.name, l.company_method FROM revenue.customer_link l \
             LEFT JOIN directory.organization o ON o.id = l.company_id \
             WHERE l.stripe_customer_id = $1 AND l.valid_to IS NULL",
        )
        .bind(customer)
        .fetch_optional(self.api.t.test.admin())
        .await
        .unwrap()
        .unwrap_or((None, None))
    }

    async fn links(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM revenue.customer_link")
            .fetch_one(self.api.t.test.admin())
            .await
            .unwrap()
    }

    /// The Stripe customers the Directory holds for the organization of `domain`.
    async fn identifiers(&self, domain: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT s.value_norm FROM directory.identifier d JOIN directory.identifier s \
             ON s.entity_id = d.entity_id AND s.kind = 'revenue.stripe_customer' \
                AND s.valid_to IS NULL \
             WHERE d.kind = 'domain' AND d.value_norm = $1 AND d.valid_to IS NULL ORDER BY 1",
        )
        .bind(domain)
        .fetch_all(self.api.t.test.admin())
        .await
        .unwrap()
    }
}

fn mapped(name: &str) -> Link {
    (
        Some(name.to_owned()),
        Some("crm_resolver_domain".to_owned()),
    )
}

#[tokio::test]
async fn a_paying_customer_becomes_an_organization_only_while_the_source_is_on() {
    let Some(w) = world("rev_sources_on").await else {
        return;
    };
    let t = &w.api.t;
    w.settles().await;
    serve(t).await;
    let admin = Admin::new(t).await;
    w.company("Tern Known", "tern-known.example").await;
    w.company("Osprey Labs", "osprey.example").await;
    let pays = (12_000, "paying");
    w.customer(
        "cus_early",
        json!({"name": "Early Works", "metadata": {"domain": "early-works.example"}}),
        pays,
    )
    .await;
    w.maps().await;
    let before = held(t).await;
    assert_eq!(w.link("cus_early").await, (None, None));
    assert!(made(t).await.is_empty(), "off: a customer creates nothing");

    w.wait();
    admin.switch(PAYING, true).await;
    w.maps().await;
    assert_eq!(held(t).await, before, "on: only who starts to pay now");
    w.wait();
    let named = |name: &str, email: &str| json!({"name": name, "email": email});
    w.customer(
        "cus_kite",
        named("Kite Works", "ops@kite-works.example"),
        pays,
    )
    .await;
    // A second customer of the same organization, and one without a name.
    w.customer(
        "cus_kite2",
        named("Kite Two", "ana@kite-works.example"),
        pays,
    )
    .await;
    w.customer("cus_plain", json!({"email": "bo@lind-labs.example"}), pays)
        .await;
    // Never: free mail, a disposable domain, one of the workspace, no address at all, somebody
    // who pays nothing, is behind with paying or has left.
    w.customer("cus_free", named("Fay", "fay@gmail.com"), pays)
        .await;
    w.customer("cus_dex", named("Dex", "dex@mailinator.com"), pays)
        .await;
    let mut ours = named("Ours", "ops@ours-elsewhere.example");
    ours["metadata"] = json!({"domain": "wrapt.example"});
    w.customer("cus_ours", ours, pays).await;
    w.customer("cus_blank", json!({"name": "Blank"}), pays)
        .await;
    w.customer(
        "cus_trial",
        named("Trial", "t@trial-co.example"),
        (0, "paying"),
    )
    .await;
    w.customer(
        "cus_late",
        named("Late", "l@late-co.example"),
        (9_000, "past_due"),
    )
    .await;
    w.customer(
        "cus_gone",
        named("Gone", "g@gone-co.example"),
        (0, "churned"),
    )
    .await;
    // Somebody has to say first whether this is the company of the same name.
    w.customer(
        "cus_same",
        named("Osprey Labs", "ops@osprey-mail.example"),
        pays,
    )
    .await;
    // A company the CRM knows is linked as before.
    w.customer("cus_tern", named("Tern", "ops@tern-known.example"), pays)
        .await;
    w.maps().await;

    let organizations = made(t).await;
    let shown: Vec<(&str, &str)> = organizations
        .iter()
        .map(|m| (m.value.as_str(), m.name.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("kite-works.example", "Kite Works"),
            ("lind-labs.example", "lind-labs.example"),
        ]
    );
    for o in &organizations {
        assert_eq!(o.creation_source, PAYING);
        assert_eq!(o.sources, ["revenue"]);
        assert_eq!(o.data_class.as_deref(), Some("revenue"));
        assert_eq!(
            o.evidence,
            json!({}),
            "the domain and nothing of the address"
        );
    }
    assert_eq!(held(t).await.0, before.0, "no person");
    assert_eq!(w.link("cus_kite").await, mapped("Kite Works"));
    assert_eq!(w.link("cus_kite2").await, mapped("Kite Works"));
    assert_eq!(w.link("cus_tern").await, mapped("Tern Known"));
    assert_eq!(w.link("cus_same").await, (None, None));
    let answered = sqlx::query(
        "UPDATE revenue.link_suggestion SET status = 'dismissed' \
         WHERE stripe_customer_id = 'cus_same' AND status = 'open'",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    assert_eq!(answered.rows_affected(), 1);
    assert_eq!(
        w.identifiers("kite-works.example").await,
        ["demo:cus_kite", "demo:cus_kite2"]
    );
    // The CRM shows none of them.
    let (status, crm) = admin
        .call("GET", "/api/v1/companies?project=default", None, None)
        .await;
    assert_eq!(status, 200);
    let crm = crm.to_string();
    assert!(crm.contains("Tern Known"), "{crm}");
    for name in ["Kite Works", "lind-labs"] {
        assert!(!crm.contains(name), "{name} in {crm}");
    }

    // The next night adds the one that was in question, and the night after it nothing.
    w.maps().await;
    let organizations = made(t).await;
    assert_eq!(organizations.len(), 3);
    assert_eq!(w.link("cus_same").await, mapped("Osprey Labs"));
    let links = w.links().await;
    w.maps().await;
    assert_eq!(w.links().await, links);
    assert_eq!(made(t).await, organizations);

    // Off: what is there stays linked, and nobody new comes.
    admin.switch(PAYING, false).await;
    w.wait();
    w.customer("cus_heron", named("Heron", "ops@heron-co.example"), pays)
        .await;
    w.customer(
        "cus_kite3",
        named("Kite Three", "x@kite-works.example"),
        pays,
    )
    .await;
    w.maps().await;
    assert_eq!(made(t).await, organizations);
    assert_eq!(w.link("cus_kite").await, mapped("Kite Works"));
    assert_eq!(w.link("cus_kite3").await, mapped("Kite Works"));
    assert_eq!(w.link("cus_heron").await, (None, None));

    // The CRM adds one of them: it is the same organization, and the link stays.
    w.company("Kite Works Ltd", "kite-works.example").await;
    w.maps().await;
    assert_eq!(made(t).await.len(), 2);
    assert_eq!(
        w.link("cus_kite").await.1.as_deref(),
        Some("crm_resolver_domain")
    );
    assert_eq!(w.links().await, links + 1, "only the third Kite customer");
}

/// The customers that paid before the switch come only with a back-fill, and the next mapping
/// links them.
#[tokio::test]
async fn earlier_paying_customers_are_added_by_a_back_fill() {
    let Some(w) = world("rev_sources_backfill").await else {
        return;
    };
    let t = &w.api.t;
    w.settles().await;
    serve(t).await;
    let admin = Admin::new(t).await;
    // Whatever the demo data holds is no part of this.
    sqlx::query("UPDATE revenue.customer_state SET mrr_cents = 0")
        .execute(t.test.admin())
        .await
        .unwrap();
    let pays = (12_000, "paying");
    let named = |name: &str, email: &str| json!({"name": name, "email": email});
    w.customer("cus_a", named("Kite Works", "ops@kite-works.example"), pays)
        .await;
    w.customer("cus_b", named("Kite Two", "ana@kite-works.example"), pays)
        .await;
    w.customer("cus_c", named("Fay", "fay@gmail.com"), pays)
        .await;
    w.customer("cus_d", named("Left", "l@left-co.example"), (0, "churned"))
        .await;
    w.customer("cus_e", named("Erased", "e@erased-co.example"), pays)
        .await;
    sqlx::query(
        "INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, salt) \
         SELECT id, 'cus_e', '\\x00' FROM revenue.source WHERE key = 'demo'",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    w.maps().await;
    let before = held(t).await;
    w.wait();
    admin.switch(PAYING, true).await;
    let preview = admin.preview(PAYING).await;
    assert_eq!(counts(&preview), [1, 0, 1, 0, 0], "{preview}");
    assert_eq!(held(t).await, before);
    let run = admin.start(PAYING, &preview).await;
    w.settles().await;
    let run = admin.run(&run).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert_eq!(counts(&run), [1, 0, 1, 0]);
    w.maps().await;
    assert_eq!(w.link("cus_a").await, mapped("Kite Works"));
    assert_eq!(w.link("cus_b").await, mapped("Kite Works"));
    assert_eq!(held(t).await.1, before.1 + 1);

    // With projects kept apart, an organization belongs to the project of its Stripe source.
    let other = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'island', 'Island')")
        .bind(other)
        .execute(t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE revenue.source SET project_id = $1 WHERE key = 'demo'")
        .bind(other)
        .execute(t.test.admin())
        .await
        .unwrap();
    isolate(t).await;
    w.wait();
    w.customer("cus_ida", named("Ida Island", "ida@island.example"), pays)
        .await;
    w.maps().await;
    let project: uuid::Uuid = sqlx::query_scalar(
        "SELECT o.project_id FROM directory.organization o \
         JOIN directory.identifier i ON i.entity_id = o.id WHERE i.value_norm = 'island.example'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(project, other);
    assert_eq!(w.link("cus_ida").await, mapped("Ida Island"));
}

/// A customer erased after the back-fill read its list creates nothing, and one that stopped
/// paying neither: the job asks again for each, under the lock an erasure takes.
#[tokio::test]
async fn an_erased_customer_is_not_added_by_a_back_fill_that_is_under_way() {
    let Some(w) = world("rev_sources_erased").await else {
        return;
    };
    let t = &w.api.t;
    w.settles().await;
    serve(t).await;
    let admin = Admin::new(t).await;
    sqlx::query("UPDATE revenue.customer_state SET mrr_cents = 0")
        .execute(t.test.admin())
        .await
        .unwrap();
    let pays = (12_000, "paying");
    let named = |name: &str, email: &str| json!({"name": name, "email": email});
    w.customer("cus_a", named("Kite Works", "ops@kite-works.example"), pays)
        .await;
    w.customer("cus_b", named("Erased", "e@erased-co.example"), pays)
        .await;
    w.customer("cus_c", named("Left", "l@left-co.example"), pays)
        .await;
    w.wait();
    admin.switch(PAYING, true).await;
    let preview = admin.preview(PAYING).await;
    assert_eq!(counts(&preview), [3, 0, 0, 0, 0], "{preview}");
    let run = admin.start(PAYING, &preview).await;
    after_the_list(t, w.settles(), async {
        for sql in [
            "INSERT INTO revenue.privacy_tombstone (source_id, stripe_customer_id, salt) \
             SELECT id, 'cus_b', '\\x00' FROM revenue.source WHERE key = 'demo'",
            "UPDATE revenue.customer_state SET status = 'churned', mrr_cents = 0 \
             WHERE stripe_customer_id = 'cus_c'",
        ] {
            sqlx::query(sql).execute(t.test.admin()).await.unwrap();
        }
    })
    .await;
    let run = admin.run(&run).await;
    assert_eq!(run["state"], "finished", "{run}");
    assert_eq!(counts(&run), [1, 0, 0, 2]);
    assert_eq!(made_of(t).await, ["kite-works.example"]);
}

/// The key Revenue shows for a customer it brought in leads somewhere without the CRM's page.
#[tokio::test]
async fn a_paying_customer_key_opens() {
    let Some(w) = world("rev_sources_key").await else {
        return;
    };
    let t = &w.api.t;
    w.settles().await;
    serve(t).await;
    let admin = Admin::new(t).await;
    admin.switch(PAYING, true).await;
    wrapt_app::modules::directory::openers::compare(&t.app.platform)
        .await
        .unwrap();
    w.wait();
    let customer = json!({"name": "Kite Works", "email": "ops@kite-works.example"});
    w.customer("cus_kite", customer, (12_000, "paying")).await;
    w.maps().await;
    let key: String = sqlx::query_scalar(
        "SELECT 'C-' || number FROM directory.organization WHERE name = 'Kite Works'",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();

    let get = async |uri: String| admin.call("GET", &uri, None, None).await;
    let (status, _) = get(format!("/api/v1/crm/companies/{key}")).await;
    assert_eq!(status, 404, "the CRM does not hold it");
    let (status, seen) = get(format!("/api/v1/refs/{key}")).await;
    assert_eq!(status, 200, "{seen}");
    assert_eq!(seen["title"], "Kite Works");
    assert_eq!(seen["url"], json!(format!("/?peek={key}")));
    let (status, shown) = get(format!("/api/v1/directory/{key}")).await;
    assert_eq!(status, 200, "{shown}");
    assert_eq!(shown["name"], "Kite Works");
}
