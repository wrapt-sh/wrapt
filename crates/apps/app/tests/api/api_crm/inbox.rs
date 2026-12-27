//! The CRM's Inbox items through the composed shell (CC4 G1, D15): the registry builds with the
//! CRM types, an owner change assigns, hygiene asks for a next action and setting one resolves
//! it, and the condition check decides after a snooze.
use super::fixture::{Browser, World};
use crate::support::{MAYA, TOM};
use jiff::SignedDuration;
use serde_json::{Value, json};
use wrapt_core::{Clock, Ctx};

impl World {
    async fn items_of(&self, who: &Browser) -> Vec<Value> {
        let (s, list) = self
            .get(who, "/api/v1/inbox/items", "/api/v1/inbox/items")
            .await;
        assert_eq!(s, 200, "{list}");
        list["items"].as_array().unwrap().clone()
    }

    async fn of_type(&self, who: &Browser, type_id: &str) -> Vec<Value> {
        self.items_of(who)
            .await
            .into_iter()
            .filter(|i| i["type_id"] == type_id)
            .collect()
    }

    /// Enqueues one job as the system and runs everything due.
    async fn job(&self, kind: &str) {
        let cx = Ctx::system("crm.inbox.tests", self.t.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&self.t.app.platform.db, wrapt_crm::SCHEMA, &cx)
            .await
            .unwrap();
        self.t
            .app
            .jobs
            .enqueue(&mut tx, wrapt_jobs::JobDraft::new(kind, &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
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

    async fn assign(&self, deal: &str, owner: Option<&str>) {
        let (s, b) = self
            .call(
                &self.maya,
                "PATCH",
                "/api/v1/deals/{key}",
                &format!("/api/v1/deals/{deal}"),
                Some(json!({"owner_id": owner})),
            )
            .await;
        assert_eq!(s, 200, "{b}");
    }
}

#[tokio::test]
async fn an_owner_change_raises_a_deal_assignment_for_the_new_owner_only() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    w.assign("D-1", Some(&TOM.to_string())).await;
    w.drain().await;
    let items = w.of_type(&w.tom, "crm.deal_assigned").await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["title"], "You were assigned D-1");
    assert_eq!(items[0]["subject_ref"], "D-1");
    // The actor is not told about their own assignment.
    w.assign("D-1", Some(&MAYA.to_string())).await;
    w.drain().await;
    assert!(w.of_type(&w.maya, "crm.deal_assigned").await.is_empty());
}

#[tokio::test]
async fn a_hidden_company_raises_no_assignment() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {}}))
        .await;
    sqlx::query("UPDATE crm.company SET status = 'hidden'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.assign("D-1", Some(&TOM.to_string())).await;
    w.drain().await;
    assert!(w.of_type(&w.tom, "crm.deal_assigned").await.is_empty());
}

#[tokio::test]
async fn hygiene_asks_for_a_next_action_and_setting_one_resolves_it() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {"owner_id": TOM.to_string()}}))
        .await;
    w.t.clock.advance(SignedDuration::from_hours(24 * 6));
    w.job("crm.hygiene").await;
    let items = w.of_type(&w.tom, "crm.no_next_action").await;
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["title"], "D-1 has no next action");
    assert_eq!(items[0]["state"], "open");
    let (s, b) = w
        .call(
            &w.tom,
            "POST",
            "/api/v1/deals/{key}:setNextAction",
            "/api/v1/deals/D-1:setNextAction",
            Some(json!({"kind": "follow_up", "due": "2026-12-01", "request_id": "r1"})),
        )
        .await;
    assert_eq!(s, 200, "{b}");
    w.drain().await;
    let after = w.of_type(&w.tom, "crm.no_next_action").await;
    assert!(
        after.iter().all(|i| i["state"] != "open"),
        "resolved by next_action_changed: {after:?}"
    );
}

#[tokio::test]
async fn after_a_snooze_the_condition_check_keeps_or_resolves_the_item() {
    let w = World::new().await;
    w.company(json!({"name": "Kestrel Robotics", "deal": {"owner_id": TOM.to_string()}}))
        .await;
    w.company(json!({"name": "Driftwood CMS", "deal": {"owner_id": TOM.to_string()}}))
        .await;
    w.t.clock.advance(SignedDuration::from_hours(24 * 6));
    w.job("crm.hygiene").await;
    let items = w.of_type(&w.tom, "crm.no_next_action").await;
    assert_eq!(items.len(), 2, "{items:?}");
    let until =
        w.t.clock
            .now()
            .as_jiff()
            .checked_add(SignedDuration::from_hours(3))
            .unwrap()
            .to_string();
    for item in &items {
        let id = item["id"].as_str().unwrap();
        let (s, b) = w
            .call(
                &w.tom,
                "POST",
                "/api/v1/inbox/items/{id}:snooze",
                &format!("/api/v1/inbox/items/{id}:snooze"),
                Some(json!({"until": until})),
            )
            .await;
        assert_eq!(s, 200, "{b}");
        assert_eq!(b["state"], "snoozed");
    }
    // D-2 gets a next action behind the consumer's back (a missed event); D-1 stays unplanned.
    sqlx::query("UPDATE crm.deal SET no_next_action_since = NULL WHERE number = 2")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.t.clock.advance(SignedDuration::from_hours(4));
    w.job("inbox.unsnooze").await;
    let state_of = |key: &str, items: &[Value]| {
        items
            .iter()
            .find(|i| i["subject_ref"] == key)
            .map(|i| i["state"].as_str().unwrap().to_owned())
    };
    let now = w.of_type(&w.tom, "crm.no_next_action").await;
    assert_eq!(state_of("D-1", &now).as_deref(), Some("open"), "{now:?}");
    assert_ne!(state_of("D-2", &now).as_deref(), Some("open"), "{now:?}");
}
