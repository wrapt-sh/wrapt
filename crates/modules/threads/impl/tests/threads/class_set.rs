//! Multi-class entities: a thread publishes its whole class set to the
//! graph entity and to every event snapshot, in one atomic `acl_changed` per raise, and the
//! `threads.acl.sweep` job restores a set the graph lost.

use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::principal::DataClass;
use wrapt_threads_api::AddContext;

use super::loop_runs::{RUN, spec};
use super::support::*;
use super::visibility::{people, two_class_thread};

const BOTH: [DataClass; 2] = [DataClass::Revenue, DataClass::CrmPii];

/// `(data_class, data_classes)` of the thread's graph entity.
async fn entity_classes(fx: &Fx, number: i64) -> (Option<String>, Vec<String>) {
    sqlx::query_as(
        "SELECT data_class, data_classes FROM graph.entity WHERE prefix = 'TH' AND number = $1",
    )
    .bind(number)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

fn both() -> Vec<String> {
    vec!["revenue".to_owned(), "crm.pii".to_owned()]
}

/// The snapshots of every `graph.entity.acl_changed` event of the thread.
async fn acl_changed(fx: &Fx, key: &str) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT acl FROM events.outbox WHERE type = 'graph.entity.acl_changed' AND subject_ref = $1
         ORDER BY occurred_at, id",
    )
    .bind(key)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

/// Every snapshot of every `threads.*` event about the thread.
async fn thread_snapshots(fx: &Fx, key: &str) -> Vec<(String, Value)> {
    sqlx::query(
        "SELECT type, acl FROM events.outbox WHERE type LIKE 'threads.%' AND subject_ref = $1",
    )
    .bind(key)
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
    .into_iter()
    .map(|r| (r.get("type"), r.get("acl")))
    .collect()
}

#[tokio::test]
async fn a_two_class_thread_stores_both_classes_on_its_graph_entity_at_create() {
    let fx = Fx::new().await;
    two_class_thread(&fx).await;
    assert_eq!(
        entity_classes(&fx, 1).await,
        (Some("revenue".to_owned()), both())
    );
}

#[tokio::test]
async fn a_single_class_thread_keeps_a_one_class_entity() {
    let fx = Fx::new().await;
    fx.hold(1, DataClass::Revenue).await;
    fx.service
        .create(
            &fx.cx(with_classes(member(1), &[DataClass::Revenue])),
            input(json!({"goal": "numbers"})),
        )
        .await
        .unwrap();
    assert_eq!(
        entity_classes(&fx, 1).await,
        (Some("revenue".to_owned()), vec!["revenue".to_owned()])
    );
}

#[tokio::test]
async fn a_raise_that_keeps_the_primary_emits_one_complete_acl_changed() {
    let fx = Fx::new().await;
    fx.hold(1, DataClass::Revenue).await;
    let one = fx.cx(with_classes(member(1), &[DataClass::Revenue]));
    let key = fx
        .service
        .create(&one, input(json!({"goal": "numbers"})))
        .await
        .unwrap()
        .summary
        .key;
    let before = acl_changed(&fx, &key).await.len();
    fx.hold(1, DataClass::CrmPii).await;
    wrapt_threads::grants::renew(&fx.deps).await.unwrap();
    assert_eq!(
        entity_classes(&fx, 1).await,
        (Some("revenue".to_owned()), both())
    );
    let events = acl_changed(&fx, &key).await;
    assert_eq!(
        events.len(),
        before + 1,
        "exactly one acl_changed: {events:?}"
    );
    assert_eq!(events.last().unwrap()["data_classes"], json!(both()));
    for (kind, acl) in thread_snapshots(&fx, &key).await {
        if kind == "threads.thread.updated" && acl["data_classes"].is_array() {
            assert_eq!(acl["data_classes"], json!(both()), "{kind}");
        }
    }
}

#[tokio::test]
async fn a_raise_that_changes_the_primary_emits_one_complete_acl_changed() {
    let fx = Fx::new().await;
    fx.hold(1, DataClass::CrmPii).await;
    let one = fx.cx(with_classes(member(1), &[DataClass::CrmPii]));
    let key = fx
        .service
        .create(&one, input(json!({"goal": "pii"})))
        .await
        .unwrap()
        .summary
        .key;
    assert_eq!(
        entity_classes(&fx, 1).await,
        (Some("crm.pii".to_owned()), vec!["crm.pii".to_owned()])
    );
    let before = acl_changed(&fx, &key).await.len();
    fx.hold(1, DataClass::Revenue).await;
    wrapt_threads::grants::renew(&fx.deps).await.unwrap();
    assert_eq!(
        entity_classes(&fx, 1).await,
        (Some("revenue".to_owned()), both()),
        "the primary moved to the first class of the new set"
    );
    let events = acl_changed(&fx, &key).await;
    assert_eq!(
        events.len(),
        before + 1,
        "exactly one acl_changed: {events:?}"
    );
    let last = events.last().unwrap();
    assert_eq!(last["data_class"], "revenue");
    assert_eq!(last["data_classes"], json!(both()));
}

#[tokio::test]
async fn every_event_snapshot_of_a_two_class_thread_lists_both_classes() {
    let fx = Fx::new().await;
    let key = two_class_thread(&fx).await;
    let snaps = thread_snapshots(&fx, &key).await;
    assert!(snaps.len() >= 2, "created and member events: {snaps:?}");
    for (kind, acl) in snaps {
        assert_eq!(acl["data_classes"], json!(both()), "{kind}: {acl}");
    }
}

#[tokio::test]
async fn a_loop_run_thread_with_two_classes_stores_both_on_its_graph_entity() {
    let fx = Fx::new().await;
    people(&fx).await;
    let mut s = spec(RUN);
    s.data_classes = vec!["crm.pii".to_owned(), "revenue".to_owned()];
    let key = super::loop_runs::start(&fx, s).await;
    assert_eq!(
        entity_classes(&fx, 1).await,
        (Some("revenue".to_owned()), both())
    );
    for (kind, acl) in thread_snapshots(&fx, &key).await {
        assert_eq!(acl["data_classes"], json!(both()), "{kind}: {acl}");
    }
}

#[tokio::test]
async fn the_acl_sweep_restores_a_class_set_the_graph_lost() {
    let fx = Fx::new().await;
    let key = two_class_thread(&fx).await;
    // The state before the migration: the graph holds the primary only.
    sqlx::query("UPDATE graph.entity SET data_classes = ARRAY[data_class] WHERE prefix = 'TH'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(entity_classes(&fx, 1).await.1, vec!["revenue".to_owned()]);
    let before = acl_changed(&fx, &key).await.len();
    wrapt_threads::acl_sweep::sweep(&fx.deps).await.unwrap();
    assert_eq!(
        entity_classes(&fx, 1).await,
        (Some("revenue".to_owned()), both())
    );
    let events = acl_changed(&fx, &key).await;
    assert_eq!(events.len(), before + 1, "the repair publishes once");
    assert_eq!(events.last().unwrap()["data_classes"], json!(both()));
    // A second run finds nothing to repair.
    wrapt_threads::acl_sweep::sweep(&fx.deps).await.unwrap();
    assert_eq!(acl_changed(&fx, &key).await.len(), before + 1);
}

#[tokio::test]
async fn a_context_ref_to_a_two_class_thread_raises_the_thread_by_both_classes() {
    let fx = Fx::new().await;
    // Ann starts a thread while she holds one class (TH-1), then gains the second and starts a
    // two-class thread (TH-2); attaching TH-2 to TH-1 must raise TH-1 by both of its classes.
    fx.hold(1, DataClass::Revenue).await;
    let one = fx.cx(with_classes(member(1), &[DataClass::Revenue]));
    let key = fx
        .service
        .create(&one, input(json!({"goal": "follow up"})))
        .await
        .unwrap()
        .summary
        .key;
    assert_eq!(entity_classes(&fx, 1).await.1, vec!["revenue".to_owned()]);
    fx.hold(1, DataClass::CrmPii).await;
    let ann = fx.cx(with_classes(member(1), &BOTH));
    let source = fx
        .service
        .create(&ann, input(json!({"goal": "numbers"})))
        .await
        .unwrap()
        .summary
        .key;
    assert_eq!(entity_classes(&fx, 2).await.1, both());
    fx.service
        .add_context(
            &ann,
            &key,
            AddContext {
                reference: source,
                note: None,
            },
        )
        .await
        .unwrap();
    let stored: Vec<String> =
        sqlx::query_scalar("SELECT classes FROM threads.thread WHERE number = 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(stored, both());
    assert_eq!(entity_classes(&fx, 1).await.1, both());
}
