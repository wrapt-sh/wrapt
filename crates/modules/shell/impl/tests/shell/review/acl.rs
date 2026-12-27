//! D12: the copied PC ACL converges to the target's current ACL through the outbox.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use support::{Entity, review::*, user};
use wrapt_authz::Visibility;
use wrapt_core::principal::DataClass;
use wrapt_db::Tx;
use wrapt_graph::{Acl, EntityMetaPatch, ResolveState};

async fn set_acl(fx: &ReviewFx, target: &Entity, acl: Acl) {
    let mut tx = Tx::begin(&fx.deps.db, SCHEMA, &fx.system_ctx())
        .await
        .unwrap();
    fx.deps
        .graph
        .update_entity(
            &mut tx,
            target.id,
            EntityMetaPatch {
                acl: Some(acl),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn assert_acl(fx: &ReviewFx, proposal: &wrapt_shell_api::Proposal, expected: &Acl) {
    let stored = fx.stored(proposal.id).await;
    assert_eq!(stored["visibility"], expected.visibility.as_str());
    assert_eq!(stored["acl_principals"], json!(expected.principals));
    assert_eq!(
        stored["data_class"],
        json!(expected.data_class.map(DataClass::as_str))
    );
    assert_eq!(stored["version"], json!(proposal.version));
    let mut tx = Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.system_ctx())
        .await
        .unwrap();
    let actual = fx
        .deps
        .graph
        .entity_acl_any(&mut tx, &[proposal.id.as_uuid()])
        .await
        .unwrap();
    assert_eq!(&actual[&proposal.id.as_uuid()].acl, expected);
}

#[tokio::test]
async fn restricting_target_syncs_every_proposal_and_pc_without_changing_versions() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A", "city":"Harbor"})).await;
    let other = fx.target(json!({"name":"Other"})).await;
    let mut proposals = Vec::new();
    for field in ["name", "city"] {
        proposals.push(
            fx.service()
                .submit(&fx.ctx(1), draft(Some(&target), field, field, json!("B")))
                .await
                .unwrap()
                .proposal,
        );
    }
    let unchanged = fx
        .service()
        .submit(&fx.ctx(1), draft(Some(&other), "other", "name", json!("B")))
        .await
        .unwrap()
        .proposal;
    let reply = fx
        .api()
        .decide_proposal(
            "u1",
            &proposals[1].key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1),
        )
        .await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
    proposals[1] = fx
        .service()
        .get(&fx.ctx(1), &proposals[1].key)
        .await
        .unwrap();
    fx.clock.advance(jiff::SignedDuration::from_secs(1));
    let acl = Acl {
        visibility: Visibility::Restricted,
        principals: vec![user(1).as_uuid(), user(2).as_uuid()],
        data_class: Some(DataClass::CrmPii),
    };
    set_acl(&fx, &target, acl.clone()).await;
    let report = fx.drain().await;
    let viewer = fx.ctx(3);
    for proposal in &proposals {
        assert_acl(&fx, proposal, &acl).await;
        let mut tx = Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &viewer)
            .await
            .unwrap();
        let chip = fx
            .deps
            .graph
            .resolve_one(&mut tx, viewer.principal(), &proposal.reference)
            .await
            .unwrap();
        assert_eq!(chip.state, ResolveState::Unavailable);
        assert!(chip.id.is_none());
        // ACL membership permits existence, but never bypasses the copied data class.
        let chip = fx
            .deps
            .graph
            .resolve_one(&mut tx, fx.ctx(1).principal(), &proposal.reference)
            .await
            .unwrap();
        assert_eq!(chip.state, ResolveState::Restricted);
        assert!(chip.id.is_none() && chip.title.is_none());
    }
    assert_acl(&fx, &unchanged, &Acl::org()).await;
    assert_eq!(
        report.handled["review.acl"], 3,
        "one target and two PC events: {report:?}"
    );
    assert!(report.blocked.is_empty());
    assert!(
        report.parked.values().all(|count| *count == 0),
        "{report:?}"
    );
    assert_eq!(fx.drain().await.published, 0, "PC events do not loop");
}

#[tokio::test]
async fn reordered_and_replayed_acl_events_converge_to_current_target_acl() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let proposal = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&target), "reorder", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    fx.restrict_target(&target, &[1]).await;
    set_acl(&fx, &target, Acl::org()).await;
    let current = Acl {
        visibility: Visibility::Restricted,
        principals: vec![user(2).as_uuid()],
        data_class: Some(DataClass::CrmPii),
    };
    set_acl(&fx, &target, current.clone()).await;
    // Reverse delivery order without changing the snapshots. The oldest ACL is delivered last.
    sqlx::query("WITH ordered AS (SELECT id, row_number() OVER (ORDER BY id) AS n FROM events.outbox WHERE type = 'graph.entity.acl_changed' AND subject_id = $1) UPDATE events.outbox o SET occurred_at = now() - ordered.n * interval '1 second' FROM ordered WHERE o.id = ordered.id")
        .bind(target.id).execute(fx.test.admin()).await.unwrap();
    let report = fx.drain().await;
    let snapshots: Vec<Value> = sqlx::query_scalar("SELECT acl FROM events.outbox WHERE type = 'graph.entity.acl_changed' AND subject_id = $1 ORDER BY feed_seq")
        .bind(target.id).fetch_all(fx.test.admin()).await.unwrap();
    assert_eq!(snapshots.len(), 3);
    assert_eq!(snapshots[0]["principals"], json!([user(2)]));
    assert_eq!(snapshots[2]["principals"], json!([user(1)]));
    assert_acl(&fx, &proposal, &current).await;
    assert_eq!(report.handled["review.acl"], 4, "{report:?}");
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM events.outbox")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    fx.replay("review.acl").await;
    assert_acl(&fx, &proposal, &current).await;
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM events.outbox")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(before, after, "replay emits no new ACL events");
}

#[tokio::test]
async fn acl_sync_uses_last_acl_when_target_was_deleted_before_delivery() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let proposal = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&target), "deleted", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    fx.restrict_target(&target, &[2]).await;
    fx.remove_target(&target).await;
    let report = fx.drain().await;
    assert_acl(
        &fx,
        &proposal,
        &Acl {
            visibility: Visibility::Restricted,
            principals: vec![user(2).as_uuid()],
            data_class: None,
        },
    )
    .await;
    assert_eq!(report.parked["review.acl"], 0);
}
