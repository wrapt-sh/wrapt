//! Verification (plan D7): identifier resolution, then per type the tasks and jobs it creates.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use support::{AddEmail, builder};
use wrapt_privacy::PrivacyAdminError;
use wrapt_privacy::tombstone;
use wrapt_privacy_api::{IdentifierKind, Phase, RequestStatus, RequestType};

async fn three_modules() -> (support::World, [Arc<support::fake::Fake>; 3]) {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, beta) = b.module("beta", Phase::Source);
    let (b, gamma) = b.module("gamma", Phase::Derived);
    (b.build().await, [alpha, beta, gamma])
}

#[tokio::test]
async fn access_creates_a_task_per_handler_and_enqueues_phase_one_only() {
    let (w, _) = three_modules().await;
    let request = w.verified(RequestType::Access).await;
    assert_eq!(request.status, RequestStatus::InProgress);
    assert_eq!(request.verified_by, Some(support::ADMIN.as_uuid()));
    assert_eq!(request.verified_at, Some(w.now()));
    let detail = w.privacy.get(&w.admin(), request.id).await.unwrap();
    let tasks: Vec<(String, i32, String)> = detail
        .tasks
        .iter()
        .map(|t| (t.module.clone(), t.phase, t.status.as_str().to_owned()))
        .collect();
    assert_eq!(
        tasks,
        vec![
            ("alpha".to_owned(), 1, "pending".to_owned()),
            ("beta".to_owned(), 1, "pending".to_owned()),
            ("gamma".to_owned(), 2, "pending".to_owned()),
        ]
    );
    let id = request.id;
    assert_eq!(
        w.unique_keys("privacy.handle_request").await,
        vec![
            format!("privacy.task:{id}:alpha:0"),
            format!("privacy.task:{id}:beta:0"),
        ]
    );
    assert!(w.jobs_of("privacy.ledger").await.is_empty());
    assert_eq!(
        w.audit_actions("privacy.request.verify").await,
        vec![("security".to_owned(), "privacy.request.verify".to_owned())]
    );
}

#[tokio::test]
async fn erasure_writes_tombstones_and_enqueues_only_the_ledger() {
    let (w, _) = three_modules().await;
    let request = w.verified(RequestType::Erasure).await;
    assert_eq!(request.status, RequestStatus::Verified);
    assert_eq!(request.ledger_written_at, None);
    let hashes: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT id_hash FROM privacy.tombstone WHERE request_id = $1")
            .bind(request.id)
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert_eq!(
        hashes.len(),
        1,
        "one email is hashable; names and handles are not"
    );
    let want = tombstone::hash(&w.pepper, IdentifierKind::Email, "rowan.vale@wrapt.example");
    assert_eq!(hashes[0], want.to_vec());
    assert_eq!(
        w.unique_keys("privacy.ledger").await,
        vec![format!("privacy.ledger:{}", request.id)]
    );
    assert!(w.jobs_of("privacy.handle_request").await.is_empty());
    assert_eq!(
        w.count("SELECT count(*) FROM privacy.request_task").await,
        0
    );
}

#[tokio::test]
async fn manual_types_move_to_in_progress_without_tasks_or_jobs() {
    let (w, _) = three_modules().await;
    for t in [
        RequestType::Rectification,
        RequestType::Restriction,
        RequestType::Objection,
    ] {
        let request = w.verified(t).await;
        assert_eq!(request.status, RequestStatus::InProgress, "{t:?}");
    }
    assert_eq!(
        w.count("SELECT count(*) FROM privacy.request_task").await,
        0
    );
    assert_eq!(w.count("SELECT count(*) FROM jobs.job").await, 0);
}

#[tokio::test]
async fn resolvers_complete_the_identifiers_before_the_fan_out() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b
        .resolver(Arc::new(AddEmail("Rowan.Alt@Wrapt.example")))
        .build()
        .await;
    let request = w.verified(RequestType::Access).await;
    let detail = w.privacy.get(&w.admin(), request.id).await.unwrap();
    let ids = detail.identifiers.unwrap();
    assert_eq!(
        ids.emails,
        vec!["rowan.alt@wrapt.example", "rowan.vale@wrapt.example"]
    );
    w.drain().await;
    let seen = alpha.seen_identifiers();
    assert!(!seen.is_empty());
    assert_eq!(
        seen[0].emails.len(),
        2,
        "handlers receive the resolved identifiers"
    );
}

#[tokio::test]
async fn erasure_hashes_cover_resolved_identifiers() {
    let (b, _alpha) = builder().module("alpha", Phase::Source);
    let w = b
        .resolver(Arc::new(AddEmail("rowan.alt@wrapt.example")))
        .build()
        .await;
    let request = w.verified(RequestType::Erasure).await;
    let n = w
        .count(&format!(
            "SELECT count(*) FROM privacy.tombstone WHERE request_id = '{}'",
            request.id
        ))
        .await;
    assert_eq!(n, 2);
}

#[tokio::test]
async fn verify_is_refused_without_step_up_and_for_non_admins() {
    let (w, _) = three_modules().await;
    let request = w.open(RequestType::Access).await;
    assert_eq!(
        w.privacy
            .verify(&w.admin_stale(), request.id)
            .await
            .unwrap_err(),
        PrivacyAdminError::StepUpRequired
    );
    assert_eq!(
        w.privacy.verify(&w.pat(), request.id).await.unwrap_err(),
        PrivacyAdminError::StepUpRequired
    );
    for cx in [w.member(), w.guest(), w.agent()] {
        assert_eq!(
            w.privacy.verify(&cx, request.id).await.unwrap_err(),
            PrivacyAdminError::Forbidden
        );
    }
    assert_eq!(w.status(request.id).await, "received");
    assert_eq!(w.count("SELECT count(*) FROM jobs.job").await, 0);
}

#[tokio::test]
async fn only_a_received_request_can_be_verified() {
    let (w, _) = three_modules().await;
    let request = w.verified(RequestType::Access).await;
    let again = w.privacy.verify(&w.admin(), request.id).await.unwrap_err();
    assert!(matches!(again, PrivacyAdminError::Conflict(_)), "{again:?}");
    let missing = w
        .privacy
        .verify(&w.admin(), uuid::Uuid::now_v7())
        .await
        .unwrap_err();
    assert_eq!(missing, PrivacyAdminError::NotFound);
}

#[tokio::test]
async fn access_with_no_handlers_assembles_an_empty_export() {
    // A deployment whose registry has entries without handlers only.
    let w = builder().build().await;
    let request = w.verified(RequestType::Access).await;
    assert_eq!(w.unique_keys("privacy.assemble_export").await.len(), 1);
    w.drain().await;
    assert_eq!(w.status(request.id).await, "completed");
}
