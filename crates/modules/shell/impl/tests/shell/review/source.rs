//! D17: the review registry source agrees with graph metadata throughout its lifecycle.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::json;
use support::review::*;
use wrapt_core::Timestamp;
use wrapt_graph::{EntityKey, EntityMeta, EntityState, MismatchField, RegistrySource};
use wrapt_shell::{Cutoffs, purge_expired, review_registry_source};

async fn rows(source: &dyn RegistrySource, since: Option<Timestamp>) -> Vec<EntityMeta> {
    let mut stream = source.registry_rows(since);
    let mut rows = Vec::new();
    while let Some(row) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        rows.push(row.unwrap());
    }
    rows
}

async fn consistent(fx: &ReviewFx, checked: u64) {
    let source = review_registry_source(fx.deps.db.clone());
    assert_eq!(source.module(), "review");
    let report = fx
        .deps
        .graph
        .check_consistency(&fx.deps.db, &fx.system_ctx(), &[source])
        .await
        .unwrap();
    let review = report.module("review").unwrap();
    assert_eq!(review.checked, checked, "{report:?}");
    assert!(review.is_consistent(), "{report:?}");
}

#[tokio::test]
async fn registry_source_is_consistent_after_submit_decision_acl_sync_and_retention() {
    let fx = ReviewFx::new().await;
    consistent(&fx, 0).await;
    let target = fx.target(json!({"name":"A"})).await;
    let proposal = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&target), "source", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    let source = review_registry_source(fx.deps.db.clone());
    let initial = rows(source.as_ref(), None).await;
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].id, proposal.id.as_uuid());
    assert_eq!(initial[0].key, EntityKey::Key(proposal.key));
    assert_eq!(initial[0].title, "Proposed change");
    assert_eq!(initial[0].chip_state.as_deref(), Some("pending"));
    assert_eq!(initial[0].state, EntityState::Active);
    assert_eq!(initial[0].updated_at, proposal.updated_at);
    consistent(&fx, 1).await;
    let reply = fx
        .api()
        .decide_proposal(
            "u1",
            &proposal.key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1),
        )
        .await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
    assert_eq!(
        rows(source.as_ref(), None).await[0].chip_state.as_deref(),
        Some("rejected")
    );
    consistent(&fx, 1).await;
    fx.restrict_target(&target, &[2]).await;
    fx.drain().await;
    consistent(&fx, 1).await;
    let acl = &rows(source.as_ref(), None).await[0].acl;
    assert_eq!(acl.visibility, wrapt_authz::Visibility::Restricted);
    assert_eq!(acl.principals, [support::user(2).as_uuid()]);
    fx.clock.advance(jiff::SignedDuration::from_secs(1));
    purge_expired(
        &fx.deps,
        &fx.system_ctx(),
        Cutoffs::at(fx.now()),
        &wrapt_privacy_api::LegalHolds::empty(),
    )
    .await
    .unwrap();
    assert!(rows(source.as_ref(), None).await.is_empty());
    consistent(&fx, 0).await;
}

#[tokio::test]
async fn changed_since_filters_on_updated_at_including_decisions_and_acl_sync() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A", "city":"Harbor"})).await;
    let first = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&target), "first", "name", json!("B")),
        )
        .await
        .unwrap()
        .proposal;
    fx.clock.advance(jiff::SignedDuration::from_secs(1));
    let since = fx.now();
    let second = fx
        .service()
        .submit(
            &fx.ctx(1),
            draft(Some(&target), "second", "city", json!("Bay")),
        )
        .await
        .unwrap()
        .proposal;
    let source = review_registry_source(fx.deps.db.clone());
    assert_eq!(
        rows(source.as_ref(), Some(since))
            .await
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        [second.id.as_uuid()]
    );
    let reply = fx
        .api()
        .decide_proposal(
            "u1",
            &first.key.to_string(),
            "reject",
            json!({"reason_code":"wrong"}),
            Some(1),
        )
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(rows(source.as_ref(), Some(since)).await.len(), 2);
    fx.clock.advance(jiff::SignedDuration::from_secs(1));
    let since_acl = fx.now();
    fx.restrict_target(&target, &[2]).await;
    fx.drain().await;
    let synced = rows(source.as_ref(), Some(since_acl)).await;
    assert_eq!(synced.len(), 2, "ACL sync updates the source timestamp");
    assert!(synced.iter().all(|row| row.updated_at == since_acl));
    consistent(&fx, 2).await;
}

#[tokio::test]
async fn source_streams_multiple_pages_and_consistency_detects_metadata_drift() {
    let fx = ReviewFx::new().await;
    let target = fx.target(json!({"name":"A"})).await;
    let service = fx.service();
    let mut ids = Vec::new();
    // Different fields avoid supersede, and this crosses the 500-row source page boundary.
    for n in 0..501 {
        ids.push(
            service
                .submit(
                    &fx.ctx(1),
                    draft(
                        Some(&target),
                        &format!("page-{n}"),
                        &format!("field{n}"),
                        json!("B"),
                    ),
                )
                .await
                .unwrap()
                .proposal
                .id
                .as_uuid(),
        );
    }
    let source = review_registry_source(fx.deps.db.clone());
    let actual = rows(source.as_ref(), None).await;
    assert_eq!(actual.iter().map(|r| r.id).collect::<Vec<_>>(), ids);
    consistent(&fx, 501).await;
    sqlx::query("UPDATE graph.entity SET title = 'Drift', chip_state = 'wrong', visibility = 'restricted', state = 'deleted' WHERE id = $1")
        .bind(ids[0]).execute(fx.test.admin()).await.unwrap();
    let report = fx
        .deps
        .graph
        .check_consistency(&fx.deps.db, &fx.system_ctx(), &[source])
        .await
        .unwrap();
    let mismatches = &report.module("review").unwrap().mismatched;
    assert_eq!(mismatches.len(), 1);
    assert_eq!(
        mismatches[0].fields,
        [
            MismatchField::Title,
            MismatchField::Chip,
            MismatchField::Acl,
            MismatchField::State
        ]
    );
}
