//! `crm.deal_stage_entry` (ADR-0111 amendment 2026-11-12): written in the transaction of every
//! stage change, creation, close, reopen and applied proposal; rebuilt by the migration backfill
//! from the timeline, except for merge-touched deals.

use serde_json::json;
use sqlx::Row;
use wrapt_core::actor::AgentKind;
use wrapt_shell_api::{ApplyCall, Attempt};

use crate::support::{Fx, admin, cmd, member, user};

/// `(stage key, entered_at)` of one deal, oldest first (ties by stage position).
async fn entries(fx: &Fx, key: &str) -> Vec<(String, String)> {
    sqlx::query(
        "SELECT s.key, e.entered_at::text AS at FROM crm.deal_stage_entry e \
         JOIN crm.deal d ON d.id = e.deal_id JOIN crm.stage s ON s.id = e.stage_id \
         WHERE 'D-' || d.number = $1 ORDER BY e.entered_at, s.position",
    )
    .bind(key)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("key"), r.get("at")))
    .collect()
}

fn keys(v: &[(String, String)]) -> Vec<&str> {
    v.iter().map(|e| e.0.as_str()).collect()
}

fn at(fx: &Fx, when: &str) {
    fx.clock.set(when.parse().unwrap());
}

#[tokio::test]
async fn create_move_close_and_reopen_each_write_an_entry() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    at(&fx, "2026-11-01T09:00:00Z");
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    assert_eq!(keys(&entries(&fx, "D-1").await), ["inbound"]);
    at(&fx, "2026-11-02T09:00:00Z");
    fx.service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    // A reorder inside the same stage writes nothing.
    fx.service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    assert_eq!(keys(&entries(&fx, "D-1").await), ["inbound", "demo"]);
    at(&fx, "2026-11-03T09:00:00Z");
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    assert_eq!(keys(&entries(&fx, "D-1").await), ["inbound", "demo", "won"]);
    at(&fx, "2026-11-04T09:00:00Z");
    fx.service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    let all = entries(&fx, "D-1").await;
    assert_eq!(keys(&all), ["inbound", "demo", "won", "demo"]);
    assert_eq!(all[3].1, "2026-11-04 09:00:00+00");
}

#[tokio::test]
async fn an_applied_proposal_writes_entries_too() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    let handlers = wrapt_crm::apply_handlers(&fx.late);
    let h = |kind: &str| handlers.iter().find(|h| h.kind() == kind).unwrap();
    let proposer = crate::support::agent(1, AgentKind::Thread, false).0;
    let view = |kind: &str, payload: serde_json::Value| wrapt_shell_api::ProposalView {
        id: wrapt_shell_api::ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: kind.into(),
        class: wrapt_shell_api::ProposalClass::EntityPatch,
        state: wrapt_shell_api::ProposalState::Pending,
        target: Some(wrapt_shell_api::Target {
            reference: deal.key.parse().unwrap(),
            id: deal.id.as_uuid(),
        }),
        base_version: None,
        payload,
        edits: None,
        validated: None,
        applied: None,
        created_by: user(1),
        proposer: proposer.clone(),
    };
    let mut v = view("crm.field", json!({"changes": {"stage": "contacted"}}));
    v.base_version = Some(deal.version);
    h("crm.field")
        .apply(
            &fx.cx(member(1)),
            &ApplyCall {
                view: &v,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(keys(&entries(&fx, "D-1").await), ["inbound", "contacted"]);
    let deal = fx.service.deal(&cx, "D-1").await.unwrap();
    let mut v = view(
        "crm.deal_close",
        json!({"outcome": "lost", "reason": "No budget"}),
    );
    v.base_version = Some(deal.version);
    h("crm.deal_close")
        .apply(
            &fx.cx(member(1)),
            &ApplyCall {
                view: &v,
                edits: None,
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        keys(&entries(&fx, "D-1").await),
        ["inbound", "contacted", "lost"]
    );
}

#[tokio::test]
async fn a_rolled_back_transaction_leaves_no_entry() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    let before = fx
        .scalar::<i64>("SELECT count(*) FROM crm.deal_stage_entry")
        .await;
    assert_eq!(before, 1);
    // The event emit is the last write of a move: make it fail and the whole transaction rolls back.
    sqlx::raw_sql("ALTER TABLE events.outbox RENAME TO outbox_off")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let moved = fx
        .service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await;
    assert!(moved.is_err());
    let created = fx
        .service
        .create_company(&cx, cmd(json!({"name": "Tessellate AI", "deal": {}})))
        .await;
    assert!(created.is_err());
    sqlx::raw_sql("ALTER TABLE events.outbox_off RENAME TO outbox")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        fx.scalar::<i64>("SELECT count(*) FROM crm.deal_stage_entry")
            .await,
        before
    );
    assert_eq!(keys(&entries(&fx, "D-1").await), ["inbound"]);
}

/// The backfill statements of the migration, run again on the live fixture.
async fn backfill(fx: &Fx) {
    let sql = include_str!("../../migrations/20261112183709_pricing.sql");
    let from = sql.find("INSERT INTO crm.deal_stage_entry").unwrap();
    sqlx::raw_sql("DELETE FROM crm.deal_stage_entry")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::raw_sql(&sql[from..])
        .execute(fx.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_backfill_rebuilds_the_entries_of_live_moves() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    at(&fx, "2026-11-01T09:00:00Z");
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    at(&fx, "2026-11-02T09:00:00Z");
    fx.service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    at(&fx, "2026-11-03T09:00:00Z");
    fx.service
        .close_deal(
            &cx,
            "D-1",
            cmd(json!({"outcome": "lost", "reason": "No budget"})),
            None,
        )
        .await
        .unwrap();
    at(&fx, "2026-11-04T09:00:00Z");
    fx.service
        .reopen_deal(&cx, "D-1", cmd(json!({"stage": "contacted"})), None)
        .await
        .unwrap();
    fx.drain().await;
    let live = entries(&fx, "D-1").await;
    assert_eq!(keys(&live), ["inbound", "demo", "lost", "contacted"]);
    backfill(&fx).await;
    // The timeline stamps an item with the event's own time (the wall clock, not the test's
    // manual clock), so the same stages in the same order are what must match.
    assert_eq!(keys(&entries(&fx, "D-1").await), keys(&live));
}

#[tokio::test]
async fn the_backfill_keeps_only_the_current_stage_of_a_deal_without_a_timeline() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    fx.service
        .create_company(&cx, cmd(json!({"name": "Kestrel Robotics", "deal": {}})))
        .await
        .unwrap();
    fx.service
        .move_deal(&cx, "D-1", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    // The consumer never ran: no timeline rows.
    backfill(&fx).await;
    assert_eq!(keys(&entries(&fx, "D-1").await), ["demo"]);
}

#[tokio::test]
async fn a_merge_survivor_is_backfilled_with_its_current_stage_only() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    at(&fx, "2026-11-01T09:00:00Z");
    for name in ["Kestrel Robotics", "Kestrel Robotics Ltd"] {
        fx.service
            .create_company(&cx, cmd(json!({"name": name, "deal": {}})))
            .await
            .unwrap();
    }
    // D-2 (the loser's deal) entered Demo, then the companies merge: D-1 survives.
    at(&fx, "2026-11-02T09:00:00Z");
    fx.service
        .move_deal(&cx, "D-2", cmd(json!({"stage": "demo"})), None)
        .await
        .unwrap();
    fx.drain().await;
    at(&fx, "2026-11-03T09:00:00Z");
    fx.service
        .merge_company(&fx.cx(admin(1)), "C-2", cmd(json!({"into": "C-1"})), None)
        .await
        .unwrap();
    // D-1 later wins without ever entering Demo.
    at(&fx, "2026-11-04T09:00:00Z");
    fx.service
        .close_deal(&cx, "D-1", cmd(json!({"outcome": "won"})), None)
        .await
        .unwrap();
    fx.drain().await;
    backfill(&fx).await;
    assert_eq!(keys(&entries(&fx, "D-1").await), ["won"]);
    assert!(entries(&fx, "D-2").await.is_empty());
    let demo_entries: i64 = fx
        .scalar("SELECT count(*) FROM crm.deal_stage_entry e JOIN crm.stage s ON s.id = e.stage_id WHERE s.key = 'demo'")
        .await;
    assert_eq!(demo_entries, 0, "Demo must not get a win it did not earn");
}
