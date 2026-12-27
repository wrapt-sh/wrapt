//! Completion (plan D7): the access export is assembled; an erasure scrubs the subject; a failed
//! request can be retried.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::Value;
use support::builder;
use wrapt_privacy::{PrivacyAdminError, StoreBucket};
use wrapt_privacy_api::{EraseMode, Phase, RequestStatus, RequestType};

#[tokio::test]
async fn an_access_request_assembles_one_export_with_every_bundle_and_a_seven_day_expiry() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, beta) = b.module("beta", Phase::Source);
    let (b, gamma) = b.module("gamma", Phase::Derived);
    let w = b.build().await;
    alpha.exports_plain(2);
    beta.exports_plain(1);
    drop(gamma);
    let request = w.verified(RequestType::Access).await;
    w.drain().await;

    let detail = w.privacy.get(&w.admin(), request.id).await.unwrap();
    assert_eq!(detail.request.status, RequestStatus::Completed);
    assert!(detail.request.completed_at.is_some());
    assert!(detail.export_ready);
    let want_expiry = w
        .now()
        .as_jiff()
        .checked_add(jiff::SignedDuration::from_hours(24 * 7))
        .unwrap();
    assert_eq!(
        detail.request.export_expires_at.unwrap().as_jiff(),
        want_expiry
    );

    let doc: Value = serde_json::from_slice(
        &w.store
            .bytes(
                StoreBucket::Exports,
                &format!("exports/{}/export.json", request.id),
            )
            .unwrap(),
    )
    .unwrap();
    assert_eq!(doc["request_id"], request.id.to_string());
    assert_eq!(doc["subject_kind"], "external_person");
    let modules: Vec<&str> = doc["modules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["module"].as_str().unwrap())
        .collect();
    assert_eq!(modules, ["alpha", "beta", "gamma"]);
    assert_eq!(
        doc["modules"][0]["sections"][0]["rows"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let completed = w.events_of("privacy.request.completed").await;
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0]["request_id"], request.id.to_string());
    assert_eq!(completed[0]["status"], "completed");
}

#[tokio::test]
async fn an_erasure_completes_by_scrubbing_the_subject_to_hashes() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let alpha = alpha.holds_rows(4);
    let request = w.verified(RequestType::Erasure).await;
    w.drain().await;

    assert_eq!(alpha.erase_calls(), 1);
    assert_eq!(w.status(request.id).await, "completed");
    let detail = w.privacy.get(&w.admin(), request.id).await.unwrap();
    assert!(detail.scrubbed);
    assert_eq!(detail.identifiers, None);
    assert!(!detail.export_ready);

    let identifiers: String =
        sqlx::query_scalar("SELECT identifiers::text FROM privacy.subject WHERE id = $1")
            .bind(request.subject_id)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(
        !identifiers.to_lowercase().contains("rowan"),
        "{identifiers}"
    );
    let stored: Value = serde_json::from_str(&identifiers).unwrap();
    assert_eq!(stored["hashes"].as_array().unwrap().len(), 1);
    assert_eq!(stored["hashes"][0]["kind"], "email");
    let scrubbed_at: Option<String> =
        sqlx::query_scalar("SELECT scrubbed_at::text FROM privacy.subject WHERE id = $1")
            .bind(request.subject_id)
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert!(scrubbed_at.is_some());
    assert_eq!(w.events_of("privacy.request.completed").await.len(), 1);
    // The handlers were given the full identifiers, not the hashes.
    assert_eq!(alpha.seen_identifiers()[0].names, vec!["Rowan Vale"]);
}

#[tokio::test]
async fn pseudonymize_mode_reaches_the_handlers() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let mut intake = w.intake(RequestType::Erasure);
    intake.erase_mode = Some(EraseMode::Pseudonymize);
    let request = w.privacy.intake(&w.admin(), intake).await.unwrap();
    w.privacy.verify(&w.admin(), request.id).await.unwrap();
    w.drain().await;
    assert_eq!(alpha.erase_modes(), vec![EraseMode::Pseudonymize]);
}

#[tokio::test]
async fn a_failed_request_is_retried_with_a_new_generation_and_completes() {
    let (b, alpha) = builder().module("alpha", Phase::Source);
    let (b, gamma) = b.module("gamma", Phase::Derived);
    let w = b.build().await;
    alpha.fail_erase(8).holds_rows(1);
    gamma.holds_rows(1);
    let request = w.verified(RequestType::Erasure).await;
    w.drain().await;
    assert_eq!(w.status(request.id).await, "failed");
    assert_eq!(w.task_status(request.id, "gamma").await, "pending");

    // Retry needs a recent sign-in and an admin.
    assert_eq!(
        w.privacy
            .retry(&w.admin_stale(), request.id)
            .await
            .unwrap_err(),
        PrivacyAdminError::StepUpRequired
    );
    assert_eq!(
        w.privacy.retry(&w.member(), request.id).await.unwrap_err(),
        PrivacyAdminError::Forbidden
    );
    let retried = w.privacy.retry(&w.admin(), request.id).await.unwrap();
    assert_eq!(retried.status, RequestStatus::InProgress);
    assert_eq!(w.task_status(request.id, "alpha").await, "pending");
    let keys = w.unique_keys("privacy.handle_request").await;
    assert!(
        keys.contains(&format!("privacy.task:{}:alpha:1", request.id)),
        "{keys:?}"
    );

    w.drain().await;
    assert_eq!(w.status(request.id).await, "completed");
    assert_eq!(gamma.erase_calls(), 1);
    assert_eq!(
        w.audit_actions("privacy.request.retry").await,
        vec![("security".to_owned(), "privacy.request.retry".to_owned())]
    );
}

#[tokio::test]
async fn only_a_failed_request_can_be_retried() {
    let (b, _alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let request = w.verified(RequestType::Access).await;
    let e = w.privacy.retry(&w.admin(), request.id).await.unwrap_err();
    assert!(matches!(e, PrivacyAdminError::Conflict(_)), "{e:?}");
}

#[tokio::test]
async fn reject_and_close_follow_the_lifecycle() {
    let (b, _alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;

    // Reject: only from `received`.
    let a = w.open(RequestType::Access).await;
    let rejected = w
        .privacy
        .reject(&w.admin(), a.id, "Could not verify the requester")
        .await
        .unwrap();
    assert_eq!(rejected.status, RequestStatus::Rejected);
    assert_eq!(
        rejected.outcome.as_deref(),
        Some("Could not verify the requester")
    );
    assert!(matches!(
        w.privacy
            .reject(&w.admin(), a.id, "again")
            .await
            .unwrap_err(),
        PrivacyAdminError::Conflict(_)
    ));
    let b_req = w.verified(RequestType::Access).await;
    assert!(matches!(
        w.privacy
            .reject(&w.admin(), b_req.id, "late")
            .await
            .unwrap_err(),
        PrivacyAdminError::Conflict(_)
    ));
    assert!(matches!(
        w.privacy.reject(&w.admin(), a.id, "  ").await.unwrap_err(),
        PrivacyAdminError::Invalid { .. }
    ));

    // Close: from completed.
    w.drain().await;
    let closed = w
        .privacy
        .close(&w.admin(), b_req.id, "Export sent by email")
        .await
        .unwrap();
    assert_eq!(closed.status, RequestStatus::Closed);
    assert_eq!(closed.closed_by, Some(support::ADMIN.as_uuid()));
    assert!(closed.closed_at.is_some());
    // Not from received, rejected or closed.
    let received = w.open(RequestType::Access).await;
    for id in [received.id, a.id, b_req.id] {
        assert!(matches!(
            w.privacy.close(&w.admin(), id, "x").await.unwrap_err(),
            PrivacyAdminError::Conflict(_)
        ));
    }
    // Manual types close from in_progress.
    let manual = w.verified(RequestType::Objection).await;
    let closed = w
        .privacy
        .close(&w.admin(), manual.id, "Objection upheld; marketing stopped")
        .await
        .unwrap();
    assert_eq!(closed.status, RequestStatus::Closed);
    // An access request in progress cannot be closed by hand.
    let (b2, alpha2) = builder().module("alpha", Phase::Source);
    let _ = alpha2;
    let w2 = b2.build().await;
    let in_progress = w2.verified(RequestType::Access).await;
    assert!(matches!(
        w2.privacy
            .close(&w2.admin(), in_progress.id, "x")
            .await
            .unwrap_err(),
        PrivacyAdminError::Conflict(_)
    ));
    // A failed request can be closed.
    let (b3, alpha3) = builder().module("alpha", Phase::Source);
    let w3 = b3.build().await;
    alpha3.invalid_erase();
    let failing = w3.verified(RequestType::Erasure).await;
    w3.drain().await;
    assert_eq!(w3.status(failing.id).await, "failed");
    assert_eq!(
        w3.privacy
            .close(&w3.admin(), failing.id, "Handled by hand")
            .await
            .unwrap()
            .status,
        RequestStatus::Closed
    );

    let actions: Vec<String> = w
        .audit_actions("privacy.request.%")
        .await
        .into_iter()
        .map(|(_, a)| a)
        .collect();
    assert!(actions.contains(&"privacy.request.reject".to_owned()));
    assert!(actions.contains(&"privacy.request.close".to_owned()));
}

#[tokio::test]
async fn get_and_list_report_days_left_and_filter() {
    let (b, _alpha) = builder().module("alpha", Phase::Source);
    let w = b.build().await;
    let a = w.open(RequestType::Access).await;
    let e = w.open(RequestType::Erasure).await;
    let detail = w.privacy.get(&w.admin(), a.id).await.unwrap();
    assert_eq!(detail.days_left, 30);
    w.advance_days(35);
    assert_eq!(w.privacy.get(&w.admin(), a.id).await.unwrap().days_left, -5);

    let all = w
        .privacy
        .list(&w.admin(), Default::default(), None, 50)
        .await
        .unwrap();
    assert_eq!(
        all.items.iter().map(|r| r.id).collect::<Vec<_>>(),
        vec![e.id, a.id]
    );
    let only_access = w
        .privacy
        .list(
            &w.admin(),
            wrapt_privacy_api::RequestFilter {
                status: None,
                request_type: Some(RequestType::Access),
            },
            None,
            50,
        )
        .await
        .unwrap();
    assert_eq!(only_access.items.len(), 1);
    let page1 = w
        .privacy
        .list(&w.admin(), Default::default(), None, 1)
        .await
        .unwrap();
    assert_eq!(page1.items.len(), 1);
    let page2 = w
        .privacy
        .list(&w.admin(), Default::default(), page1.next, 1)
        .await
        .unwrap();
    assert_eq!(page2.items[0].id, a.id);
    assert_eq!(page2.next, None);
    let none = w
        .privacy
        .list(
            &w.admin(),
            wrapt_privacy_api::RequestFilter {
                status: Some(RequestStatus::Closed),
                request_type: None,
            },
            None,
            50,
        )
        .await
        .unwrap();
    assert!(none.items.is_empty());
    for cx in [w.member(), w.guest(), w.agent()] {
        assert_eq!(
            w.privacy.get(&cx, a.id).await.unwrap_err(),
            PrivacyAdminError::Forbidden
        );
        assert_eq!(
            w.privacy
                .list(&cx, Default::default(), None, 5)
                .await
                .unwrap_err(),
            PrivacyAdminError::Forbidden
        );
    }
}
