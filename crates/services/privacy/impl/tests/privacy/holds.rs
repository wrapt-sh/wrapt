//! Legal holds (plan D6).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::builder;
use uuid::Uuid;
use wrapt_privacy::PrivacyAdminError;
use wrapt_privacy_api::{Phase, PrivacyService};

async fn world() -> support::World {
    let (b, _) = builder().module("alpha", Phase::Source);
    b.build().await
}

#[tokio::test]
async fn place_and_release_a_hold() {
    let w = world().await;
    let (entity, entity_ref) = w.entity().await;
    let text = entity_ref.to_string();
    assert!(w.privacy.snapshot_holds().await.unwrap().is_empty());

    let hold = w
        .privacy
        .place_hold(&w.admin(), &text, "Fictional dispute")
        .await
        .unwrap();
    assert_eq!(hold.entity_id, entity);
    assert_eq!(hold.entity_ref, text);
    assert_eq!(hold.placed_by, support::ADMIN.as_uuid());
    assert_eq!(hold.reason, "Fictional dispute");
    assert!(hold.released_at.is_none());
    assert!(w.privacy.snapshot_holds().await.unwrap().is_held(entity));
    assert_eq!(
        w.privacy
            .held(&w.system(), &[entity, Uuid::now_v7()])
            .await
            .unwrap(),
        vec![entity]
    );

    let released = w
        .privacy
        .release_hold(&w.admin(), hold.id, "Dispute settled")
        .await
        .unwrap();
    assert_eq!(released.released_by, Some(support::ADMIN.as_uuid()));
    assert_eq!(released.release_reason.as_deref(), Some("Dispute settled"));
    assert!(!w.privacy.snapshot_holds().await.unwrap().is_held(entity));
    assert!(
        w.privacy
            .held(&w.system(), &[entity])
            .await
            .unwrap()
            .is_empty()
    );

    let actions: Vec<_> = w.audit_actions("privacy.hold.%").await;
    assert_eq!(
        actions,
        vec![
            ("security".to_owned(), "privacy.hold.place".to_owned()),
            ("security".to_owned(), "privacy.hold.release".to_owned()),
        ]
    );
    // The same entity can be held again after a release; the list keeps both.
    w.privacy
        .place_hold(&w.admin(), &text, "Second dispute")
        .await
        .unwrap();
    assert_eq!(w.privacy.holds(&w.admin()).await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_held_entity_cannot_be_held_twice_and_a_released_hold_cannot_be_released_again() {
    let w = world().await;
    let (_, entity_ref) = w.entity().await;
    let text = entity_ref.to_string();
    let hold = w
        .privacy
        .place_hold(&w.admin(), &text, "One")
        .await
        .unwrap();
    assert!(matches!(
        w.privacy
            .place_hold(&w.admin(), &text, "Two")
            .await
            .unwrap_err(),
        PrivacyAdminError::Conflict(_)
    ));
    w.privacy
        .release_hold(&w.admin(), hold.id, "Done")
        .await
        .unwrap();
    assert!(matches!(
        w.privacy
            .release_hold(&w.admin(), hold.id, "Done")
            .await
            .unwrap_err(),
        PrivacyAdminError::Conflict(_)
    ));
    assert_eq!(
        w.privacy
            .release_hold(&w.admin(), Uuid::now_v7(), "Done")
            .await
            .unwrap_err(),
        PrivacyAdminError::NotFound
    );
}

#[tokio::test]
async fn an_unknown_entity_or_a_malformed_reference_is_refused() {
    let w = world().await;
    assert_eq!(
        w.privacy
            .place_hold(&w.admin(), "WG-99999", "x")
            .await
            .unwrap_err(),
        PrivacyAdminError::NotFound
    );
    assert!(matches!(
        w.privacy.place_hold(&w.admin(), "not a ref!", "x").await.unwrap_err(),
        PrivacyAdminError::Invalid { ref pointer, .. } if pointer == "/entity_ref"
    ));
    let (_, entity_ref) = w.entity().await;
    assert!(matches!(
        w.privacy.place_hold(&w.admin(), &entity_ref.to_string(), "  ").await.unwrap_err(),
        PrivacyAdminError::Invalid { ref pointer, .. } if pointer == "/reason"
    ));
    assert!(w.privacy.holds(&w.admin()).await.unwrap().is_empty());
}

#[tokio::test]
async fn holds_need_an_admin_with_a_recent_sign_in() {
    let w = world().await;
    let (_, entity_ref) = w.entity().await;
    let text = entity_ref.to_string();
    for cx in [w.member(), w.guest(), w.agent()] {
        assert_eq!(
            w.privacy.place_hold(&cx, &text, "x").await.unwrap_err(),
            PrivacyAdminError::Forbidden
        );
        assert_eq!(
            w.privacy.holds(&cx).await.unwrap_err(),
            PrivacyAdminError::Forbidden
        );
    }
    assert_eq!(
        w.privacy
            .place_hold(&w.admin_stale(), &text, "x")
            .await
            .unwrap_err(),
        PrivacyAdminError::StepUpRequired
    );
    let hold = w.privacy.place_hold(&w.admin(), &text, "x").await.unwrap();
    assert_eq!(
        w.privacy
            .release_hold(&w.admin_stale(), hold.id, "x")
            .await
            .unwrap_err(),
        PrivacyAdminError::StepUpRequired
    );
    assert_eq!(
        w.privacy
            .release_hold(&w.member(), hold.id, "x")
            .await
            .unwrap_err(),
        PrivacyAdminError::Forbidden
    );
}
