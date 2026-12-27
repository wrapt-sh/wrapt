//! The CRM's Inbox vocabulary (CC4 G1, D15, C14): the type specs, the pure describers against
//! fixture events, and the condition checks the shell runs when a snooze ends.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Actor;
use wrapt_shell_api::{ConditionItem, EventView, InboxClass, InboxDraft, Lifecycle};

use crate::support::{Fx, Script, cmd, member, user};

#[allow(clippy::needless_pass_by_value)]
fn view(kind: &str, subject: &str, payload: Value, facets: Value) -> EventView {
    EventView {
        event_type: kind.into(),
        schema_version: 1,
        occurred_at: "2026-10-27T12:00:00Z".parse().unwrap(),
        actor: Actor::User { user_id: user(1) },
        subject_ref: subject.parse().unwrap(),
        subject_id: Uuid::from_u128(7),
        subject_version: None,
        payload,
        facets: facets.as_object().cloned(),
    }
}

fn describe(ev: &EventView) -> Vec<InboxDraft> {
    wrapt_crm::inbox_describers()
        .into_iter()
        .filter(|(kind, _)| *kind == ev.event_type)
        .flat_map(|(_, d)| d.describe(ev))
        .collect()
}

fn active(owner: Option<u128>) -> Value {
    json!({"company_status": "active", "owner_id": owner.map(user), "status": "open"})
}

#[test]
fn the_specs_are_the_documented_types() {
    let specs = wrapt_crm::inbox_types();
    let by = |id: &str| specs.iter().find(|s| s.id == id).unwrap();
    assert_eq!(specs.len(), 5);
    let assigned = by("crm.deal_assigned");
    assert_eq!(assigned.class, InboxClass::Assignment);
    assert_eq!(assigned.lifecycle, Lifecycle::Event);
    assert!(assigned.done_allowed);
    let none = by("crm.no_next_action");
    assert_eq!(none.class, InboxClass::ActionItem);
    assert_eq!(none.lifecycle, Lifecycle::Condition);
    assert_eq!(
        none.resolve_on,
        [
            "crm.deal.next_action_changed",
            "crm.deal.closed",
            "crm.deal.deleted"
        ]
    );
    assert_eq!(by("crm.company_suggested").lifecycle, Lifecycle::Condition);
}

#[test]
fn an_owner_change_notifies_the_new_owner_by_key_only() {
    let ev = view(
        "crm.deal.owner_changed",
        "D-4",
        json!({"from": user(3), "to": user(2)}),
        active(Some(2)),
    );
    let drafts = describe(&ev);
    assert_eq!(drafts.len(), 1);
    let d = &drafts[0];
    assert_eq!(d.type_id, "crm.deal_assigned");
    assert_eq!(d.recipients, [user(2)]);
    assert_eq!(d.title, "You were assigned D-4");
    assert!(d.body_md.is_empty());
    assert_eq!(d.subject_ref.as_ref(), Some(&ev.subject_ref));
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(format!("deal_assigned:{}", Uuid::from_u128(7)).as_str())
    );
    assert!(!d.test);
}

#[test]
fn no_assignment_draft_for_self_assignment_clearing_or_an_inactive_company() {
    // The actor (user 1) is the new owner.
    let own = view(
        "crm.deal.owner_changed",
        "D-4",
        json!({"from": user(3), "to": user(1)}),
        active(Some(1)),
    );
    assert!(describe(&own).is_empty());
    // The owner was cleared.
    let cleared = view(
        "crm.deal.owner_changed",
        "D-4",
        json!({"from": user(3), "to": null}),
        active(None),
    );
    assert!(describe(&cleared).is_empty());
    // The company is hidden (or has no status facet at all).
    for facets in [
        json!({"company_status": "hidden", "owner_id": user(2)}),
        json!({"company_status": "archived", "owner_id": user(2)}),
        json!({"owner_id": user(2)}),
    ] {
        let ev = view(
            "crm.deal.owner_changed",
            "D-4",
            json!({"from": user(3), "to": user(2)}),
            facets,
        );
        assert!(describe(&ev).is_empty());
    }
    // A person key is never a deal.
    let wrong = view(
        "crm.deal.owner_changed",
        "P-4",
        json!({"to": user(2)}),
        active(Some(2)),
    );
    assert!(describe(&wrong).is_empty());
}

#[test]
fn a_missing_next_action_goes_to_the_named_recipient_with_a_key_only_title() {
    let ev = view(
        "crm.deal.next_action_missing",
        "D-4",
        json!({"deal": "D-4", "company": "C-2", "since": "2026-10-20T09:00:00Z", "recipient": user(5)}),
        active(Some(5)),
    );
    let drafts = describe(&ev);
    assert_eq!(drafts.len(), 1);
    let d = &drafts[0];
    assert_eq!(d.type_id, "crm.no_next_action");
    assert_eq!(d.recipients, [user(5)]);
    assert_eq!(d.title, "D-4 has no next action");
    assert!(d.body_md.is_empty());
    assert_eq!(
        d.dedupe_key.as_deref(),
        Some(format!("no_next_action:{}", Uuid::from_u128(7)).as_str())
    );
}

#[test]
fn a_missing_next_action_without_owner_or_lead_or_for_a_hidden_company_has_no_draft() {
    let payload = json!({"deal": "D-4", "company": "C-2", "since": "2026-10-20T09:00:00Z"});
    // No recipient in the payload: the owner facet is the fallback.
    let by_facet = view(
        "crm.deal.next_action_missing",
        "D-4",
        payload.clone(),
        active(Some(2)),
    );
    assert_eq!(describe(&by_facet)[0].recipients, [user(2)]);
    // Neither: nobody to tell.
    let nobody = view(
        "crm.deal.next_action_missing",
        "D-4",
        payload.clone(),
        active(None),
    );
    assert!(describe(&nobody).is_empty());
    let hidden = view(
        "crm.deal.next_action_missing",
        "D-4",
        json!({"deal": "D-4", "company": "C-2", "since": "2026-10-20T09:00:00Z", "recipient": user(5)}),
        json!({"company_status": "hidden", "owner_id": user(5)}),
    );
    assert!(describe(&hidden).is_empty());
}

#[tokio::test]
async fn hygiene_names_the_owner_else_the_pipeline_lead_as_the_recipient() {
    let fx = Fx::new().await;
    fx.clock.set("2026-10-19T09:00:00Z".parse().unwrap());
    for body in [
        json!({"name": "Alpha Works", "deal": {"owner_id": user(2)}}),
        json!({"name": "Beta Works", "deal": {}}),
    ] {
        fx.service
            .create_company(&fx.cx(member(1)), cmd(body))
            .await
            .unwrap();
    }
    sqlx::query("UPDATE crm.pipeline SET lead_user_id = $1")
        .bind(user(4).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.clock.set("2026-10-22T09:00:00Z".parse().unwrap());
    fx.run_job("crm.hygiene").await;
    let rows = fx.events("crm.deal.next_action_missing").await;
    let recipients: Vec<Option<String>> = rows
        .iter()
        .map(|r| {
            let p: Value = sqlx::Row::get(r, "payload");
            p["recipient"].as_str().map(str::to_owned)
        })
        .collect();
    assert_eq!(
        recipients,
        [
            Some(user(2).as_uuid().to_string()),
            Some(user(4).as_uuid().to_string())
        ]
    );
}

fn item(deal: &str) -> ConditionItem {
    ConditionItem {
        type_id: "crm.no_next_action".into(),
        subject_ref: Some(deal.parse().unwrap()),
        source_ref: None,
        dedupe_key: None,
    }
}

async fn check(fx: &Fx, deal: &str) -> bool {
    let checks = wrapt_crm::condition_checks(fx.late.clone());
    let (_, c) = checks
        .iter()
        .find(|(k, _)| *k == "crm.no_next_action")
        .unwrap();
    c.still_true(&fx.cx(member(1)), &item(deal)).await
}

#[tokio::test]
async fn the_condition_holds_while_the_deal_is_open_and_has_no_accepted_next_action() {
    let script = std::sync::Arc::new(Script::default());
    let fx = Fx::with_tasks(script.tasks()).await;
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Alpha Works", "deal": {}})),
        )
        .await
        .unwrap();
    // Open, active company, nothing planned: the item stays after a snooze.
    assert!(check(&fx, "D-1").await);
    // A next action exists: the item resolves.
    sqlx::query("UPDATE crm.deal SET no_next_action_since = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(!check(&fx, "D-1").await);
    // Back to nothing planned, then the company is hidden.
    sqlx::query("UPDATE crm.deal SET no_next_action_since = now()")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(check(&fx, "D-1").await);
    sqlx::query("UPDATE crm.company SET status = 'hidden'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(!check(&fx, "D-1").await);
    sqlx::query("UPDATE crm.company SET status = 'active'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // Closed deals and unknown ones resolve.
    fx.service
        .close_deal(
            &fx.cx(member(1)),
            "D-1",
            cmd(json!({"outcome": "lost"})),
            None,
        )
        .await
        .unwrap();
    assert!(!check(&fx, "D-1").await);
    assert!(!check(&fx, "D-99").await);
}

#[tokio::test]
async fn a_folded_item_holds_for_its_own_utc_day_only() {
    let fx = Fx::new().await;
    fx.clock.set("2026-10-28T09:00:00Z".parse().unwrap());
    sqlx::query("INSERT INTO crm.signal_delivery (recipient, day, delivered, folded) VALUES ($1, '2026-10-28', 10, 2)")
        .bind(user(2).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let checks = wrapt_crm::condition_checks(fx.late.clone());
    let (_, check) = checks
        .iter()
        .find(|(id, _)| *id == "crm.signal_folded")
        .unwrap();
    let item = |key: &str| ConditionItem {
        type_id: "crm.signal_folded".into(),
        subject_ref: None,
        source_ref: None,
        dedupe_key: Some(key.into()),
    };
    let cx = fx.cx(member(2));
    assert!(check.still_true(&cx, &item("folded:2026-10-28")).await);
    // Another recipient has nothing folded that day; a malformed key proves nothing.
    assert!(
        !check
            .still_true(&fx.cx(member(4)), &item("folded:2026-10-28"))
            .await
    );
    assert!(!check.still_true(&cx, &item("folded:nonsense")).await);
    // After midnight the item no longer says anything true.
    fx.clock.set("2026-10-29T00:00:01Z".parse().unwrap());
    assert!(!check.still_true(&cx, &item("folded:2026-10-28")).await);
}
