//! The stored ACL projection of multi-class threads follows the classes people hold (plan
//! threads-ux-v2 D5, review finding 2): the `identity.grant.changed` consumer and the
//! `threads.acl.sweep` job recompute every retained thread, finished ones included, and write
//! only what changed. Content does not wait for either: the per-request check
//! (`visibility.rs`) fails the next request.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_events::Event;
use wrapt_threads_api::{AddMember, FinishThread, MemberRole};

use crate::support::*;
use crate::visibility::{ann, two_class_thread};

pub fn fixture(payload: &Value) -> Event {
    serde_json::from_value(json!({
        "id": Uuid::now_v7(), "type": "identity.grant.changed", "schema_version": 1,
        "occurred_at": "2026-10-25T12:00:00Z",
        "actor": {"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"identity"},
        "subject": {"ref":"USR-1","id":"019a0000-0000-7000-8000-000000000007","version":1},
        "payload": payload, "facets": null, "causation_id": null,
        "correlation_id": "019a0000-0000-7000-8000-000000000003", "client_key": null,
        "traceparent": null,
        "acl": {"visibility":"org","principals":[],"data_class":null}, "feed_seq": 0
    }))
    .unwrap()
}

fn revoked(n: u128, class: DataClass) -> Event {
    fixture(&json!({
        "kind": "data_class", "change": "revoked", "grant_id": Uuid::now_v7(),
        "principal_kind": "user", "principal_id": user(n).as_uuid(), "data_class": class.as_str()
    }))
}

pub async fn grant_revoked(fx: &Fx, n: u128, class: DataClass) {
    wrapt_threads::consumers::grant_changed::handle(&fx.deps, &revoked(n, class))
        .await
        .unwrap();
}

async fn principals(fx: &Fx, number: i64) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT acl_principals FROM threads.thread WHERE number = $1")
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn entity_principals(fx: &Fx, number: i64) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT acl_principals FROM graph.entity WHERE prefix = 'TH' AND number = $1",
    )
    .bind(number)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn version(fx: &Fx, number: i64) -> i64 {
    sqlx::query_scalar("SELECT version FROM threads.thread WHERE number = $1")
        .bind(number)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// TH-1 active and TH-2 finished, both with Ann and Bob, both carrying revenue and crm.pii.
async fn active_and_finished(fx: &Fx) {
    two_class_thread(fx).await;
    let second = fx
        .service
        .create(&ann(fx), input(json!({"goal": "done work"})))
        .await
        .unwrap()
        .summary
        .key;
    fx.service
        .add_member(
            &ann(fx),
            &second,
            AddMember {
                user_id: user(2),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    fx.service
        .finish(&ann(fx), &second, FinishThread::default(), None)
        .await
        .unwrap();
    assert_eq!(principals(fx, 1).await.len(), 2);
    assert_eq!(principals(fx, 2).await.len(), 2);
}

#[tokio::test]
async fn a_member_who_loses_a_class_leaves_the_active_and_the_finished_thread() {
    let fx = Fx::new().await;
    active_and_finished(&fx).await;
    let updates = fx.events("threads.thread.updated").await.len();
    fx.lose(2, DataClass::CrmPii).await;
    grant_revoked(&fx, 2, DataClass::CrmPii).await;
    for n in [1, 2] {
        assert_eq!(principals(&fx, n).await, [user(1).as_uuid()], "TH-{n}");
        // The graph entity follows (and with it every change-feed and search consumer).
        assert_eq!(
            entity_principals(&fx, n).await,
            [user(1).as_uuid()],
            "TH-{n}"
        );
    }
    // The change is announced once per thread, with the snapshot that no longer lists Bob.
    let after = fx.events("threads.thread.updated").await;
    assert_eq!(after.len(), updates + 2);
    use sqlx::Row;
    let snapshot: Value = after.last().unwrap().get("acl");
    assert_eq!(snapshot["principals"], json!([user(1)]));
    // Gaining the class back restores him on the next event.
    sqlx::query("UPDATE identity.\"grant\" SET revoked_at = NULL, revoked_by = NULL WHERE principal_id = $1 AND data_class = 'crm.pii'")
        .bind(user(2).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    wrapt_threads::consumers::grant_changed::handle(
        &fx.deps,
        &fixture(&json!({
            "kind": "data_class", "change": "granted", "grant_id": Uuid::now_v7(),
            "principal_kind": "user", "principal_id": user(2).as_uuid(), "data_class": "crm.pii"
        })),
    )
    .await
    .unwrap();
    assert_eq!(principals(&fx, 1).await.len(), 2);
    assert_eq!(principals(&fx, 2).await.len(), 2);
}

#[tokio::test]
async fn a_replayed_event_changes_nothing_and_other_kinds_are_ignored() {
    let fx = Fx::new().await;
    active_and_finished(&fx).await;
    fx.lose(2, DataClass::CrmPii).await;
    let event = revoked(2, DataClass::CrmPii);
    wrapt_threads::consumers::grant_changed::handle(&fx.deps, &event)
        .await
        .unwrap();
    let (v1, v2) = (version(&fx, 1).await, version(&fx, 2).await);
    let events = fx.events("threads.thread.updated").await.len();
    // The same event again, and again after a restart: nothing is written.
    for _ in 0..2 {
        wrapt_threads::consumers::grant_changed::handle(&fx.deps, &event)
            .await
            .unwrap();
    }
    assert_eq!((version(&fx, 1).await, version(&fx, 2).await), (v1, v2));
    assert_eq!(fx.events("threads.thread.updated").await.len(), events);
    // An agent grant is not ours.
    wrapt_threads::consumers::grant_changed::handle(
        &fx.deps,
        &fixture(&json!({"kind": "agent", "change": "revoked", "grant_id": Uuid::now_v7()})),
    )
    .await
    .unwrap();
    assert_eq!(fx.events("threads.thread.updated").await.len(), events);
}

#[tokio::test]
async fn purged_threads_are_skipped_and_one_class_threads_are_not_touched() {
    let fx = Fx::new().await;
    active_and_finished(&fx).await;
    // A one-class thread of Ann's has no class-derived principals to recompute.
    fx.hold(7, DataClass::Revenue).await;
    let one = fx.cx(with_classes(member(1), &[DataClass::Revenue]));
    fx.service
        .create(&one, input(json!({"goal": "one class"})))
        .await
        .unwrap();
    sqlx::query("UPDATE threads.sandbox SET desired_state = 'purged' WHERE id = 'th-2'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let v3 = version(&fx, 3).await;
    fx.lose(2, DataClass::CrmPii).await;
    grant_revoked(&fx, 2, DataClass::CrmPii).await;
    assert_eq!(principals(&fx, 1).await, [user(1).as_uuid()]);
    assert_eq!(principals(&fx, 2).await.len(), 2, "purged: left alone");
    assert_eq!(version(&fx, 3).await, v3);
}

#[tokio::test]
async fn a_group_event_recomputes_every_multi_class_thread() {
    let fx = Fx::new().await;
    active_and_finished(&fx).await;
    let group = fx.group_with(2, DataClass::CrmPii).await;
    fx.lose(2, DataClass::CrmPii).await;
    // Bob also holds crm.pii through the group, so a group revocation leaves him in.
    wrapt_threads::consumers::grant_changed::handle(
        &fx.deps,
        &fixture(&json!({
            "kind": "data_class", "change": "revoked", "grant_id": Uuid::now_v7(),
            "principal_kind": "group", "principal_id": group, "data_class": "crm.pii"
        })),
    )
    .await
    .unwrap();
    assert_eq!(principals(&fx, 1).await.len(), 2);
    // Take him out of the group: the event for the group now drops him from both threads.
    sqlx::query("DELETE FROM identity.group_member WHERE group_id = $1")
        .bind(group)
        .execute(fx.test.admin())
        .await
        .unwrap();
    wrapt_threads::consumers::grant_changed::handle(
        &fx.deps,
        &fixture(&json!({
            "kind": "data_class", "change": "revoked", "grant_id": Uuid::now_v7(),
            "principal_kind": "group", "principal_id": group, "data_class": "crm.pii"
        })),
    )
    .await
    .unwrap();
    for n in [1, 2] {
        assert_eq!(principals(&fx, n).await, [user(1).as_uuid()]);
    }
}

#[tokio::test]
async fn the_sweep_follows_group_membership_and_writes_nothing_when_no_set_changed() {
    let fx = Fx::new().await;
    fx.hold(1, DataClass::Revenue).await;
    fx.hold(1, DataClass::CrmPii).await;
    fx.hold(2, DataClass::Revenue).await;
    let group = fx.group_with(2, DataClass::CrmPii).await;
    let key = fx
        .service
        .create(&ann(&fx), input(json!({"goal": "numbers"})))
        .await
        .unwrap()
        .summary
        .key;
    fx.service
        .add_member(
            &ann(&fx),
            &key,
            AddMember {
                user_id: user(2),
                role: MemberRole::Collaborator,
            },
        )
        .await
        .unwrap();
    fx.service
        .finish(&ann(&fx), &key, FinishThread::default(), None)
        .await
        .unwrap();
    // Nothing changed: the sweep writes nothing.
    let (v, events) = (
        version(&fx, 1).await,
        fx.events("threads.thread.updated").await.len(),
    );
    assert_eq!(wrapt_threads::acl_sweep::sweep(&fx.deps).await.unwrap(), 0);
    assert_eq!(
        (
            version(&fx, 1).await,
            fx.events("threads.thread.updated").await.len()
        ),
        (v, events)
    );
    // The Google sync removes Bob from the group (no event): the sweep drops him, the thread
    // being finished does not matter.
    sqlx::query("DELETE FROM identity.group_member WHERE group_id = $1")
        .bind(group)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(wrapt_threads::acl_sweep::sweep(&fx.deps).await.unwrap(), 1);
    assert_eq!(principals(&fx, 1).await, [user(1).as_uuid()]);
    assert_eq!(entity_principals(&fx, 1).await, [user(1).as_uuid()]);
    assert_eq!(wrapt_threads::acl_sweep::sweep(&fx.deps).await.unwrap(), 0);
}
