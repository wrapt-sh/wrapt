//! The signal rule settings over HTTP (CC5 C1, D6): administrators list and change them with an
//! `If-Match` version, a bad parameter is a `422` with a JSON pointer, and members are refused.
use super::fixture::World;
use serde_json::{Value, json};

const LIST: &str = "/api/v1/crm/signal-rules";
const ONE: &str = "/api/v1/crm/signal-rules/{key}";

#[tokio::test]
async fn administrators_list_and_change_the_rules_and_members_are_refused() {
    let w = World::new().await;
    let (s, rules) = w.get(&w.maya, LIST, LIST).await;
    assert_eq!(s, 200, "{rules}");
    let rules = rules.as_array().unwrap();
    assert_eq!(rules.len(), 7);
    assert_eq!(rules[0]["key"], "web_buying_signal");
    let pilot = rules
        .iter()
        .find(|r| r["key"] == "pilot_activity_drop")
        .unwrap();
    assert_eq!(pilot["params"]["drop_pct"], 40);
    assert_eq!(pilot["cooldown_days"], 7);

    // A member can neither read nor change them.
    let (s, _) = w.get(&w.tom, LIST, LIST).await;
    assert_eq!(s, 403);
    let uri = "/api/v1/crm/signal-rules/pilot_activity_drop";
    let r = w
        .send(
            &w.tom,
            "PATCH",
            ONE,
            uri,
            &[("if-match", "\"1\"")],
            Some(json!({"enabled": false})),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);

    // Bad parameters answer 422 with a pointer.
    let r = w
        .send(
            &w.maya,
            "PATCH",
            ONE,
            uri,
            &[("if-match", "\"1\"")],
            Some(json!({"params": {"drop_pct": 0, "min_previous": 5, "stage_keys": ["pilot"]}})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    assert_eq!(r.body["errors"][0]["pointer"], "/params/drop_pct");

    // A valid change returns the new version; a stale one is refused.
    let r = w
        .send(
            &w.maya,
            "PATCH",
            ONE,
            uri,
            &[("if-match", "\"1\"")],
            Some(json!({"enabled": false, "cooldown_days": 3})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        (r.body["enabled"].clone(), r.body["cooldown_days"].clone()),
        (json!(false), json!(3))
    );
    assert_eq!(r.body["version"], 2);
    let r = w
        .send(
            &w.maya,
            "PATCH",
            ONE,
            uri,
            &[("if-match", "\"1\"")],
            Some(json!({"enabled": true})),
        )
        .await;
    assert_eq!(r.status, 412, "{}", r.body);
}

// ------------------------------------------------------------------- reading and acting (CC5a)

use crate::support::{MAYA, TOM};
use uuid::Uuid;
use wrapt_core::{Ctx, principal::DataClass};
use wrapt_crm_api::CompanyFact;
use wrapt_identity::GrantTarget;

const SIGNALS: &str = "/api/v1/crm/signals";
const COUNT: &str = "/api/v1/crm/signals:count";
const ACK: &str = "/api/v1/crm/signals/{id}:acknowledge";
const FOLLOW: &str = "/api/v1/crm/signals/{id}:followUp";
const REVENUE: &str = "/api/v1/companies/{key}/revenue";

fn fact(value: Value) -> CompanyFact {
    serde_json::from_value(value).unwrap()
}

async fn feed(w: &World, facts: Vec<Value>) {
    let feed = wrapt_app::modules::crm::signal_feed(&w.t.app.platform);
    let cx = Ctx::system("crm.signals.tests", w.t.clock.clone());
    for f in facts {
        feed.apply(&cx, fact(f)).await.unwrap();
    }
}

fn buying(domain: &str) -> Value {
    json!({
        "kind": "web_buying_signal", "fact_id": {"event_id": Uuid::now_v7()},
        "company": {"domain": domain}, "detected_at": "2026-10-28T11:00:00Z",
        "pages": ["/pricing"], "people": 2, "views": 3, "period_days": 7, "source": "identified",
        "evidence": {"module": "web", "target": "/web/companies/C-1", "label": "Web visits"},
    })
}

fn customer(ref_: &str, currency: &str, mrr: i64) -> Value {
    json!({
        "kind": "revenue_customer", "fact_id": {"event_id": Uuid::now_v7()},
        "source": {"id": "quince", "label": "Quince"}, "customer_ref": ref_,
        "company": {"domain": "kestrel-robotics.example"}, "currency": currency, "mrr_cents": mrr,
        "plan": "Business", "billing_interval": "month", "seats": 150, "status": "paying",
        "paying_since": "2025-03-01", "as_of": "2026-10-28T09:00:00Z",
    })
}

fn contraction() -> Value {
    json!({
        "kind": "revenue_movement", "fact_id": {"event_id": Uuid::now_v7()},
        "movement_id": "m-1", "source": {"id": "quince", "label": "Quince"},
        "customer_ref": "cus_1", "company": {"domain": "kestrel-robotics.example"},
        "movement_type": "contraction", "mrr_delta_cents": -30000, "mrr_before_cents": 75000,
        "mrr_after_cents": 45000, "currency": "USD", "effective_at": "2026-10-28T10:00:00Z",
        "inferred": false, "restated": false, "detail": "170 \u{2192} 150 seats",
        "as_of": "2026-10-28T11:00:00Z",
    })
}

async fn kestrel_and_tessellate(w: &World) {
    w.company(json!({
        "name": "Kestrel Robotics", "website": "kestrel-robotics.example",
        "owner_id": MAYA, "deal": {"owner_id": MAYA},
    }))
    .await;
    w.company(json!({"name": "Tessellate AI", "website": "tessellate.example"}))
        .await;
}

async fn grant_revenue(w: &World, user: wrapt_core::id::UserId) {
    w.t.app
        .platform
        .identity
        .grant_data_class(
            &w.cx(MAYA),
            GrantTarget::User(user),
            DataClass::Revenue,
            "fixture",
            None,
        )
        .await
        .unwrap();
}

async fn card(w: &World, who: &super::fixture::Browser) -> Value {
    let (s, b) = w
        .get(
            who,
            "/api/v1/crm/pipelines/{slug}/board",
            "/api/v1/crm/pipelines/sales/board",
        )
        .await;
    assert_eq!(s, 200, "{b}");
    b["stages"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|st| st["cards"].as_array().unwrap().clone())
        .find(|c| c["company"] == "C-1")
        .expect("the card of C-1")
}

#[tokio::test]
async fn a_fed_signal_is_listed_counted_shown_on_the_card_and_leaves_when_acknowledged() {
    let w = World::new().await;
    kestrel_and_tessellate(&w).await;
    feed(&w, vec![buying("kestrel-robotics.example")]).await;

    let (s, page) = w.get(&w.tom, SIGNALS, SIGNALS).await;
    assert_eq!(s, 200, "{page}");
    let items = page["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    let signal = &items[0];
    assert_eq!(signal["company"]["key"], "C-1");
    assert_eq!(signal["company"]["name"], "Kestrel Robotics");
    assert_eq!(signal["company"]["stage"], "inbound");
    assert_eq!(signal["source"], "web");
    assert_eq!(signal["severity"], "notify");
    assert_eq!(signal["evidence"]["target"], "/web/companies/C-1");
    assert_eq!(page["hidden_count"], 0);
    let id = signal["id"].as_str().unwrap().to_owned();

    let (s, count) = w.get(&w.tom, COUNT, &format!("{COUNT}?state=new")).await;
    assert_eq!((s, &count["count"]), (200, &json!(1)));
    let line = card(&w, &w.tom).await["signal"].clone();
    assert_eq!(line["id"], id.as_str());
    assert_eq!(line["source"], "web");
    // The row of the companies list counts it too.
    let (s, rows) = w
        .get(&w.tom, "/api/v1/companies", "/api/v1/companies?limit=10")
        .await;
    assert_eq!(s, 200, "{rows}");
    let row = rows["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == "C-1")
        .unwrap();
    assert_eq!(row["signals"], json!({"new": 1, "total": 1}));

    // Filters on the list.
    let (_, none) = w
        .get(&w.tom, SIGNALS, &format!("{SIGNALS}?source=revenue"))
        .await;
    assert!(none["items"].as_array().unwrap().is_empty());
    let (_, other) = w
        .get(&w.tom, SIGNALS, &format!("{SIGNALS}?company=C-2"))
        .await;
    assert!(other["items"].as_array().unwrap().is_empty());
    let (s, _) = w
        .get(&w.tom, SIGNALS, &format!("{SIGNALS}?state=nope"))
        .await;
    assert_eq!(s, 400);

    // Acknowledge: idempotent, emitted once, the line and the count go.
    let uri = format!("/api/v1/crm/signals/{id}:acknowledge");
    let (s, done) = w.call(&w.tom, "POST", ACK, &uri, None).await;
    assert_eq!(s, 200, "{done}");
    assert!(done["acknowledged_at"].is_string());
    assert_eq!(done["acknowledged_by"]["user_id"], TOM.to_string());
    let (s, again) = w.call(&w.maya, "POST", ACK, &uri, None).await;
    assert_eq!(s, 200, "{again}");
    assert_eq!(again["acknowledged_at"], done["acknowledged_at"]);
    w.drain().await;
    assert_eq!(w.event_payloads("crm.signal.acknowledged").await.len(), 1);
    assert!(card(&w, &w.tom).await["signal"].is_null());
    let (_, count) = w.get(&w.tom, COUNT, &format!("{COUNT}?state=new")).await;
    assert_eq!(count["count"], 0);
    let (_, all) = w
        .get(&w.tom, SIGNALS, &format!("{SIGNALS}?state=all"))
        .await;
    assert_eq!(all["items"].as_array().unwrap().len(), 1);
    // An unknown signal is 404.
    let missing = format!("/api/v1/crm/signals/{}:acknowledge", Uuid::now_v7());
    let (s, _) = w.call(&w.tom, "POST", ACK, &missing, None).await;
    assert_eq!(s, 404);
}

#[tokio::test]
async fn revenue_shows_only_to_holders_on_the_panel_the_card_the_row_and_the_customers_view() {
    let w = World::new().await;
    kestrel_and_tessellate(&w).await;
    feed(
        &w,
        vec![
            customer("cus_usd", "USD", 45000),
            customer("cus_eur", "EUR", 20000),
            contraction(),
        ],
    )
    .await;
    grant_revenue(&w, MAYA).await;
    let uri = "/api/v1/companies/C-1/revenue";
    let (s, shown) = w.get(&w.maya, REVENUE, uri).await;
    assert_eq!(s, 200, "{shown}");
    assert_eq!(shown["state"], "shown");
    let totals = shown["totals"].as_array().unwrap();
    assert_eq!(totals.len(), 2);
    assert_eq!(totals[0]["currency"], "EUR");
    assert_eq!(totals[1]["arr_cents"], 540_000);
    assert_eq!(shown["movements"].as_array().unwrap().len(), 1);
    let (s, hidden) = w.get(&w.tom, REVENUE, uri).await;
    assert_eq!((s, &hidden["state"]), (200, &json!("hidden")));
    let (s, none) = w
        .get(&w.maya, REVENUE, "/api/v1/companies/C-2/revenue")
        .await;
    assert_eq!((s, &none["state"]), (200, &json!("none")));

    // Card and row: the line is Maya's; Tom has none, and the revenue signal is invisible to him.
    let line = card(&w, &w.maya).await;
    assert_eq!(line["revenue"]["currency"], "USD");
    assert_eq!(line["signal"]["source"], "revenue");
    let tom = card(&w, &w.tom).await;
    assert!(tom["revenue"].is_null() && tom["signal"].is_null(), "{tom}");
    let (_, rows) = w
        .get(&w.maya, "/api/v1/companies", "/api/v1/companies")
        .await;
    let c1 = |rows: &Value| {
        rows["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["key"] == "C-1")
            .cloned()
            .unwrap()
    };
    assert_eq!(c1(&rows)["signals"], json!({"new": 1, "total": 1}));
    assert_eq!(c1(&rows)["revenue"]["mrr_cents"], 45000);
    let (_, rows) = w
        .get(&w.tom, "/api/v1/companies", "/api/v1/companies")
        .await;
    assert_eq!(c1(&rows)["signals"], json!({"new": 0, "total": 0}));
    assert!(c1(&rows)["revenue"].is_null());

    // The Customers view lists the company Revenue says is a customer, for everyone.
    for who in [&w.maya, &w.tom] {
        let (s, rows) = w
            .get(who, "/api/v1/companies", "/api/v1/companies?view=customers")
            .await;
        assert_eq!(s, 200, "{rows}");
        let keys: Vec<&str> = rows["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, ["C-1"]);
    }
}

#[tokio::test]
async fn a_follow_up_makes_a_task_that_does_not_carry_the_revenue_signal() {
    let w = World::new().await;
    kestrel_and_tessellate(&w).await;
    feed(&w, vec![contraction(), buying("tessellate.example")]).await;
    grant_revenue(&w, MAYA).await;
    let (_, page) = w.get(&w.maya, SIGNALS, SIGNALS).await;
    let by_company = |key: &str, source: &str| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["company"]["key"] == key && s["source"] == source)
            .map(|s| s["id"].as_str().unwrap().to_owned())
            .unwrap()
    };
    let revenue = by_company("C-1", "revenue");
    let body = json!({"kind": "follow_up", "due": "2026-11-03", "request_id": "r-1"});
    let uri = format!("/api/v1/crm/signals/{revenue}:followUp");
    let (s, done) = w
        .call(&w.maya, "POST", FOLLOW, &uri, Some(body.clone()))
        .await;
    assert_eq!(s, 200, "{done}");
    assert!(done["acknowledged_at"].is_string());
    // A retried request id is one task.
    let (s, _) = w.call(&w.maya, "POST", FOLLOW, &uri, Some(body)).await;
    assert_eq!(s, 200);
    assert_eq!(w.task_count().await, 1);
    // Tom reads the task through Tasks and finds nothing of the movement.
    let (s, deal) = w
        .get(&w.tom, "/api/v1/deals/{key}", "/api/v1/deals/D-1")
        .await;
    assert_eq!(s, 200, "{deal}");
    let task_key = deal["next_action"]["task_key"].as_str().unwrap().to_owned();
    let (s, task) = w
        .get(
            &w.tom,
            "/api/v1/tasks/{key}",
            &format!("/api/v1/tasks/{task_key}"),
        )
        .await;
    assert_eq!(s, 200, "{task}");
    assert_eq!(
        task["description_md"],
        "Follow-up on a revenue signal: /r/C-1"
    );
    // Only the task's text: ids in the JSON (the project's among them) are hex and may hold "300".
    let text = format!(
        "{} {} {}",
        task["title"], task["description_md"], task["labels"]
    );
    assert!(
        !text.contains("ontraction") && !text.contains("300") && !text.contains("seats"),
        "{text}"
    );

    // No open deal: 409, and the signal stays new.
    let web = by_company("C-2", "web");
    let uri = format!("/api/v1/crm/signals/{web}:followUp");
    let body = json!({"kind": "follow_up", "due": "2026-11-03", "request_id": "r-2"});
    let (s, err) = w.call(&w.maya, "POST", FOLLOW, &uri, Some(body)).await;
    assert_eq!(s, 409, "{err}");
    assert_eq!(err["reason"], "no_open_deal");
    let (_, count) = w.get(&w.maya, COUNT, COUNT).await;
    assert_eq!(count["count"], 1);
}

// ---------------------------------------------------------------- the whole path (CC5 F1)

impl World {
    async fn settle(&self) {
        let report = wrapt_testkit::jobs::drain_until_idle(
            &self.t.app.jobs,
            &self.t.app.platform.db,
            wrapt_testkit::jobs::DrainOptions::new(),
        )
        .await
        .unwrap();
        assert_eq!(report.discarded, 0, "{report:?}");
        self.drain().await;
    }

    async fn notices(&self, who: &super::fixture::Browser) -> Vec<Value> {
        let (s, list) = self
            .get(who, "/api/v1/inbox/items", "/api/v1/inbox/items")
            .await;
        assert_eq!(s, 200, "{list}");
        list["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| i["type_id"] == "crm.signal")
            .cloned()
            .collect()
    }
}

#[tokio::test]
async fn a_fed_buying_signal_reaches_the_owners_inbox_and_acknowledging_resolves_it() {
    let w = World::new().await;
    kestrel_and_tessellate(&w).await;
    feed(&w, vec![buying("kestrel-robotics.example")]).await;
    // The firing transaction only queued the delivery; the job raises the notice.
    assert!(w.notices(&w.maya).await.is_empty());
    w.settle().await;
    let notices = w.notices(&w.maya).await;
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(
        notices[0]["title"]
            .as_str()
            .unwrap()
            .contains("Kestrel Robotics")
    );
    assert!(
        w.notices(&w.tom).await.is_empty(),
        "only the deal owner is told"
    );

    let (_, page) = w.get(&w.maya, SIGNALS, SIGNALS).await;
    let id = page["items"][0]["id"].as_str().unwrap().to_owned();
    let uri = format!("/api/v1/crm/signals/{id}:acknowledge");
    let (s, body) = w.call(&w.maya, "POST", ACK, &uri, None).await;
    assert_eq!(s, 200, "{body}");
    w.settle().await;
    assert!(
        w.notices(&w.maya).await.is_empty(),
        "the resolve job closed the notice"
    );
}
