//! The Web Push payload (OS3f T3, ADR-0116 D9): generic by default, the item's title only when
//! the person asked for it and the item carries no restricted data class, a `/r/<ref>` link only,
//! and no push at all for a recipient who cannot read the item.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{ASSIGNED, Entity, Fx, raise_for, user};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_events::Visibility;
use wrapt_shell::push::{PayloadOutcome, PushPayload, payload_for, set_push_title};

const TITLE: &str = "Churn of Fictional Corp";

async fn item(fx: &Fx, subject: &Entity, n: u128) -> Uuid {
    raise_for(fx, n, ASSIGNED, Some(subject), TITLE)
        .await
        .parse()
        .unwrap()
}

async fn ready(fx: &Fx, n: u128, id: Uuid) -> PushPayload {
    match payload_for(&fx.deps, user(n), id).await.unwrap() {
        PayloadOutcome::Ready(p) => p,
        other @ PayloadOutcome::Skipped(_) => panic!("expected a payload, got {other:?}"),
    }
}

#[tokio::test]
async fn the_default_payload_is_generic() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    let id = item(&fx, &subject, 2).await;
    let p = ready(&fx, 2, id).await;
    assert_eq!(p.v, 1);
    assert_eq!(p.title, "Wrapt");
    assert_eq!(p.body, "New activity in Wrapt");
    assert_eq!(p.url, format!("/r/{}", subject.reference));
    let json = serde_json::to_string(&p).unwrap();
    assert!(!json.contains("Fictional Corp"), "{json}");
}

#[tokio::test]
async fn the_item_title_setting_shows_the_frozen_title_of_a_normal_item() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    let id = item(&fx, &subject, 2).await;
    set_push_title(&fx.deps, user(2), "item").await.unwrap();
    let p = ready(&fx, 2, id).await;
    assert_eq!(p.title, TITLE);
    assert_eq!(p.body, "New activity in Wrapt");
    // Another person is unaffected by this person's setting.
    let other = item(&fx, &subject, 3).await;
    assert_eq!(ready(&fx, 3, other).await.title, "Wrapt");
}

#[tokio::test]
async fn every_restricted_class_hides_the_title_and_shows_only_the_module() {
    for class in DataClass::ALL {
        let fx = Fx::new().await;
        let subject = fx
            .entity_in("mrr", "revenue", Visibility::Org, &[], Some(*class))
            .await;
        fx.grant(2, *class).await;
        let id = item(&fx, &subject, 2).await;
        set_push_title(&fx.deps, user(2), "item").await.unwrap();
        let p = ready(&fx, 2, id).await;
        assert_eq!(p.title, "An item in Revenue", "{class}");
        let json = serde_json::to_string(&p).unwrap();
        assert!(!json.contains("Fictional Corp"), "{class}: {json}");
    }
}

#[tokio::test]
async fn a_class_set_on_the_subject_later_still_hides_the_title() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    let id = item(&fx, &subject, 2).await;
    set_push_title(&fx.deps, user(2), "item").await.unwrap();
    fx.set_data_class(&subject, DataClass::CrmPii).await;
    fx.grant(2, DataClass::CrmPii).await;
    let p = ready(&fx, 2, id).await;
    assert!(p.title.starts_with("An item in "), "{}", p.title);
    assert!(!p.title.contains("Fictional"));
}

#[tokio::test]
async fn a_class_in_the_set_only_hides_the_title() {
    // A subject whose primary class is null but whose class set is populated (ADR-0009).
    let fx = Fx::new().await;
    let subject = fx.entity("T-206").await;
    let id = item(&fx, &subject, 2).await;
    set_push_title(&fx.deps, user(2), "item").await.unwrap();
    fx.set_classes(&subject, &[DataClass::CrmPii]).await;
    sqlx::query("UPDATE graph.entity SET data_class = NULL WHERE id = $1")
        .bind(subject.id)
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.grant(2, DataClass::CrmPii).await;
    let p = ready(&fx, 2, id).await;
    assert!(p.title.starts_with("An item in "), "{}", p.title);
    assert!(!p.title.contains("Fictional"), "{}", p.title);
}

#[tokio::test]
async fn a_recipient_who_cannot_read_the_item_gets_no_push() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    let id = item(&fx, &subject, 2).await;
    fx.restrict(&subject, &[user(3)]).await;
    let out = payload_for(&fx.deps, user(2), id).await.unwrap();
    assert_eq!(out, PayloadOutcome::Skipped("not_readable"));
    // The item of another person is never a payload for this one.
    let other = item(&fx, &fx.entity("T-206").await, 3).await;
    let out = payload_for(&fx.deps, user(2), other).await.unwrap();
    assert_eq!(out, PayloadOutcome::Skipped("not_readable"));
    // A missing item.
    let out = payload_for(&fx.deps, user(2), Uuid::now_v7())
        .await
        .unwrap();
    assert_eq!(out, PayloadOutcome::Skipped("gone"));
}

#[tokio::test]
async fn an_item_without_a_subject_links_the_inbox() {
    let fx = Fx::new().await;
    let id: Uuid = raise_for(&fx, 2, ASSIGNED, None, TITLE)
        .await
        .parse()
        .unwrap();
    assert_eq!(ready(&fx, 2, id).await.url, "/inbox");
}
