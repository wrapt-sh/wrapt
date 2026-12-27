//! The Revenue Inbox (plan DT7c J3): sync and check failures reach the revenue admins once per
//! incident and end on recovery; the weekly digest names the largest unmapped customers and is
//! skipped when there are none.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_revenue::{
    CHECKS_FAILED, SYNC_FAILED, UNMAPPED_DIGEST, condition_checks, inbox_types,
    send_unmapped_digest,
};
use wrapt_revenue_api::{
    BuildFailedV1, BuildPublishedV1, SourceResumedV1, SyncFailedV1, TestsFailedV1,
};
use wrapt_shell_api::{ConditionItem, Lifecycle};

use crate::mapping::{CUS, CUS2, customer, setup, state};
use crate::support::{World, user};

/// Emits a Revenue event the way the module does: its own emitter, the `revenue` class on the ACL.
async fn emit(
    w: &World,
    event_type: &str,
    kind: &str,
    key: &str,
    id: Uuid,
    payload: &impl serde::Serialize,
) {
    use wrapt_core::principal::{DataClass, DataClassSet};
    use wrapt_core::refs::{ExternalRef, Ref};
    use wrapt_events::{AclSnapshot, EventDraft, Subject};
    let cx = w.system_cx();
    let mut tx = wrapt_db::Tx::begin(&w.deps.db, wrapt_revenue::SCHEMA, &cx)
        .await
        .unwrap();
    let draft = EventDraft::new(
        event_type,
        Subject {
            reference: Ref::External(
                ExternalRef::new("revenue", &format!("{kind}-{key}")).unwrap(),
            ),
            id,
            version: None,
        },
        payload,
        AclSnapshot::org().with_classes(DataClassSet::from_iter([DataClass::Revenue])),
    )
    .unwrap();
    w.events.emit(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

fn maya() -> UserId {
    user(11)
}
fn tom() -> UserId {
    user(12)
}

async fn world() -> (World, wrapt_revenue::raw::SourceRef) {
    let w = World::new().await;
    w.admins.set(&[maya(), tom()]);
    let src = w.bare_source("toucan").await;
    sqlx::query("UPDATE revenue.source SET label = 'Toucan billing' WHERE id = $1")
        .bind(src.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    (w, src)
}

async fn sync_failed(w: &World, src: &wrapt_revenue::raw::SourceRef, kind: &str) {
    emit(
        w,
        "revenue.sync.failed",
        "source",
        &src.key,
        src.id,
        &SyncFailedV1 {
            source_id: src.id,
            key: src.key.clone(),
            kind: kind.to_owned(),
            consecutive_failures: 3,
            drift_ratio: (kind == "drift").then_some(0.07),
            since: w.clock_now(),
        },
    )
    .await;
    wrapt_testkit::events::drain(&w.events, w.test.db())
        .await
        .unwrap();
}

async fn build(w: &World, number: i64, kind: &str, status: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO revenue.build (id, number, database, kind, status, trigger, started_at)
         VALUES ($1, $2, $3, $4, $5, 'dirty', now())",
    )
    .bind(id)
    .bind(number)
    .bind(format!("revenue_build_{number}"))
    .bind(kind)
    .bind(status)
    .execute(w.test.admin())
    .await
    .unwrap();
    id
}

#[test]
fn the_types_are_registered_with_the_right_lifecycles() {
    let types = inbox_types();
    let by = |id: &str| types.iter().find(|t| t.id == id).unwrap();
    assert_eq!(by(SYNC_FAILED).lifecycle, Lifecycle::Condition);
    assert_eq!(by(CHECKS_FAILED).lifecycle, Lifecycle::Condition);
    assert_eq!(by(UNMAPPED_DIGEST).lifecycle, Lifecycle::Event);
    assert!(types.iter().all(|t| t.id.starts_with("revenue.")));
}

#[tokio::test]
async fn a_sync_failure_reaches_each_revenue_admin_once_per_incident() {
    let (w, src) = world().await;
    sync_failed(&w, &src, "credentials").await;
    let open = w.inbox.open(SYNC_FAILED);
    assert_eq!(open.len(), 2, "{open:?}");
    let recipients: Vec<_> = open.iter().map(|i| i.recipient).collect();
    assert!(recipients.contains(&maya()) && recipients.contains(&tom()));
    // Names, never ids or emails.
    assert!(
        open[0].title.contains("Toucan billing"),
        "{}",
        open[0].title
    );
    assert!(!open[0].title.contains('@') && !open[0].body.contains('@'));

    // The same incident again (another kind, a later event) updates the open items.
    sync_failed(&w, &src, "drift").await;
    assert_eq!(w.inbox.items().len(), 2, "{:?}", w.inbox.items());
    assert!(w.inbox.open(SYNC_FAILED)[0].body.contains("7%"));

    // Nobody to tell: nothing is raised and the event is not retried forever.
    w.admins.set(&[]);
    let other = w.bare_source("other").await;
    sync_failed(&w, &other, "credentials").await;
    assert_eq!(w.inbox.items().len(), 2);
}

#[tokio::test]
async fn a_resumed_source_resolves_its_item_and_the_condition_check_agrees() {
    let (w, src) = world().await;
    sync_failed(&w, &src, "credentials").await;
    sqlx::query("UPDATE revenue.source SET status = 'invalid_credentials', consecutive_failures = 1 WHERE id = $1")
        .bind(src.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    let checks = condition_checks(w.late.clone());
    let check = &checks.iter().find(|(id, _)| *id == SYNC_FAILED).unwrap().1;
    let item = ConditionItem {
        type_id: SYNC_FAILED.to_owned(),
        subject_ref: None,
        source_ref: None,
        dedupe_key: Some("sync:toucan".to_owned()),
    };
    let cx = w.system_cx();
    assert!(check.still_true(&cx, &item).await, "paused: still failing");

    sqlx::query(
        "UPDATE revenue.source SET status = 'active', consecutive_failures = 0 WHERE id = $1",
    )
    .bind(src.id)
    .execute(w.test.admin())
    .await
    .unwrap();
    assert!(!check.still_true(&cx, &item).await, "healthy again");

    emit(
        &w,
        "revenue.source.resumed",
        "source",
        &src.key,
        src.id,
        &SourceResumedV1 {
            source_id: src.id,
            key: src.key.clone(),
        },
    )
    .await;
    wrapt_testkit::events::drain(&w.events, w.test.db())
        .await
        .unwrap();
    assert!(
        w.inbox.open(SYNC_FAILED).is_empty(),
        "{:?}",
        w.inbox.items()
    );
}

#[tokio::test]
async fn a_failed_build_and_failing_tests_are_one_item_until_a_later_build_publishes() {
    let (w, _src) = world().await;
    let id = build(&w, 7, "incremental", "failed").await;
    emit(
        &w,
        "revenue.build.failed",
        "build",
        "7",
        id,
        &BuildFailedV1 {
            build_id: id,
            number: 7,
            error_code: "dbt_run_failed".to_owned(),
            error_summary: "model facts failed".to_owned(),
        },
    )
    .await;
    emit(
        &w,
        "revenue.tests.failed",
        "build",
        "7",
        id,
        &TestsFailedV1 {
            build_id: id,
            number: 7,
            tests_failed: 2,
            failed: vec![
                "unique_movement_id".to_owned(),
                "mrr_not_negative".to_owned(),
            ],
        },
    )
    .await;
    wrapt_testkit::events::drain(&w.events, w.test.db())
        .await
        .unwrap();
    let open = w.inbox.open(CHECKS_FAILED);
    assert_eq!(open.len(), 2, "one item per admin, not per event: {open:?}");
    assert!(open[0].title.contains("#7"), "{}", open[0].title);
    assert!(
        open[0].body.contains("mrr_not_negative"),
        "{}",
        open[0].body
    );

    // A nightly build publishing does not end an incremental incident.
    let nightly = build(&w, 8, "nightly", "published").await;
    publish_event(&w, nightly, 8, "nightly").await;
    assert_eq!(w.inbox.open(CHECKS_FAILED).len(), 2);

    // The condition check follows the newest finished build of the kind.
    let checks = condition_checks(w.late.clone());
    let check = &checks.iter().find(|(t, _)| *t == CHECKS_FAILED).unwrap().1;
    let item = ConditionItem {
        type_id: CHECKS_FAILED.to_owned(),
        subject_ref: None,
        source_ref: None,
        dedupe_key: Some("checks:incremental".to_owned()),
    };
    assert!(check.still_true(&w.system_cx(), &item).await);

    let next = build(&w, 9, "incremental", "published").await;
    assert!(!check.still_true(&w.system_cx(), &item).await);
    publish_event(&w, next, 9, "incremental").await;
    assert!(
        w.inbox.open(CHECKS_FAILED).is_empty(),
        "{:?}",
        w.inbox.items()
    );
}

async fn publish_event(w: &World, id: Uuid, number: i64, kind: &str) {
    emit(
        w,
        "revenue.build.published",
        "build",
        &number.to_string(),
        id,
        &BuildPublishedV1 {
            build_id: id,
            number,
            kind: kind.to_owned(),
            data_through: w.clock_now(),
            models_ok: 10,
            tests_passed: 5,
            tests_warned: 0,
        },
    )
    .await;
    wrapt_testkit::events::drain(&w.events, w.test.db())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_digest_lists_the_largest_unmapped_customers_by_name_and_is_skipped_when_empty() {
    let Some((w, src)) = setup("inbox_digest").await else {
        return;
    };
    w.admins.set(&[maya(), tom()]);
    // Nothing unmapped: nothing is sent.
    assert_eq!(
        send_unmapped_digest(&w.deps, &w.late_inbox())
            .await
            .unwrap(),
        0
    );
    assert!(w.inbox.items().is_empty());

    customer(&w, &src, CUS, json!({"name": "Kestrel Robotics"})).await;
    customer(&w, &src, CUS2, json!({"name": "Heron Analytics"})).await;
    state(&w, &src, CUS, 40_000).await;
    state(&w, &src, CUS2, 90_000).await;
    let sent = send_unmapped_digest(&w.deps, &w.late_inbox())
        .await
        .unwrap();
    assert_eq!(sent, 2);
    let open = w.inbox.open(UNMAPPED_DIGEST);
    assert_eq!(open.len(), 2);
    let body = &open[0].body;
    let heron = body.find("Heron Analytics").expect(body);
    let kestrel = body.find("Kestrel Robotics").expect(body);
    assert!(heron < kestrel, "largest MRR first: {body}");
    assert!(
        !body.contains(CUS) && !body.contains(CUS2),
        "names, not ids: {body}"
    );
    assert!(!open[0].title.contains("900"), "no amounts in the title");

    // The same week again updates, not duplicates.
    send_unmapped_digest(&w.deps, &w.late_inbox())
        .await
        .unwrap();
    assert_eq!(w.inbox.open(UNMAPPED_DIGEST).len(), 2);
}

// ---- REV-FR-32: webhook failures over 15 minutes, two failed builds -------------------------

fn tick_service(w: &World) -> wrapt_revenue::Service {
    wrapt_revenue::service(w.deps.clone())
}

/// A fetch request that has been failing for `minutes`.
async fn failing_fetch(w: &World, src: &wrapt_revenue::raw::SourceRef, id: &str, minutes: i64) {
    let since = w
        .clock_now()
        .as_jiff()
        .checked_sub(jiff::SignedDuration::from_mins(minutes))
        .unwrap();
    sqlx::query(
        "INSERT INTO revenue.fetch_request (source_id, kind, object_id, requested_gen, served_gen, requested_at, first_failed_at)
         VALUES ($1, 'invoice', $2, 1, 0, $3, $3)",
    )
    .bind(src.id)
    .bind(id)
    .bind(wrapt_core::Timestamp::from_jiff(since))
    .execute(w.test.admin())
    .await
    .unwrap();
}

async fn tick_and_drain(w: &World) {
    tick_service(w).run_build_tick().await.unwrap();
    wrapt_testkit::events::drain(&w.events, w.test.db())
        .await
        .unwrap();
}

#[tokio::test]
async fn fetches_failing_for_over_fifteen_minutes_raise_one_webhook_incident_that_ends_on_recovery()
{
    let (w, src) = world().await;
    failing_fetch(&w, &src, "in_DT7cWeb01", 10).await;
    tick_and_drain(&w).await;
    assert!(
        w.events_of("revenue.sync.failed").await.is_empty(),
        "10 minutes is under the threshold"
    );

    w.clock.advance(jiff::SignedDuration::from_mins(6));
    tick_and_drain(&w).await;
    let sent = w.events_of("revenue.sync.failed").await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["kind"], "webhook");
    assert_eq!(w.inbox.open(SYNC_FAILED).len(), 2, "{:?}", w.inbox.items());

    // Still failing: no second event while the incident lasts.
    w.clock.advance(jiff::SignedDuration::from_mins(5));
    tick_and_drain(&w).await;
    assert_eq!(w.events_of("revenue.sync.failed").await.len(), 1);

    let checks = condition_checks(w.late.clone());
    let check = &checks.iter().find(|(id, _)| *id == SYNC_FAILED).unwrap().1;
    let item = ConditionItem {
        type_id: SYNC_FAILED.to_owned(),
        subject_ref: None,
        source_ref: None,
        dedupe_key: Some("sync:toucan".to_owned()),
    };
    assert!(check.still_true(&w.system_cx(), &item).await);

    // The fetches succeed: the incident is over and the condition check says so.
    sqlx::query(
        "UPDATE revenue.fetch_request SET served_gen = requested_gen, first_failed_at = NULL",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    assert!(!check.still_true(&w.system_cx(), &item).await);
    tick_and_drain(&w).await;

    // A later, separate incident raises again.
    failing_fetch(&w, &src, "in_DT7cWeb02", 20).await;
    tick_and_drain(&w).await;
    assert_eq!(w.events_of("revenue.sync.failed").await.len(), 2);
}

#[tokio::test]
async fn a_paused_source_does_not_raise_a_webhook_incident() {
    let (w, src) = world().await;
    failing_fetch(&w, &src, "in_DT7cWeb03", 30).await;
    sqlx::query("UPDATE revenue.source SET status = 'paused' WHERE id = $1")
        .bind(src.id)
        .execute(w.test.admin())
        .await
        .unwrap();
    tick_and_drain(&w).await;
    assert!(w.events_of("revenue.sync.failed").await.is_empty());
}

async fn failed_event(w: &World, id: Uuid, number: i64) {
    emit(
        w,
        "revenue.build.failed",
        "build",
        &number.to_string(),
        id,
        &BuildFailedV1 {
            build_id: id,
            number,
            error_code: "dbt_run_failed".to_owned(),
            error_summary: "model facts failed".to_owned(),
        },
    )
    .await;
    wrapt_testkit::events::drain(&w.events, w.test.db())
        .await
        .unwrap();
}

#[tokio::test]
async fn one_failed_build_raises_nothing_two_in_a_row_raise_one_item_and_a_publish_resolves_it() {
    let (w, _src) = world().await;
    // The first failure of its kind (no earlier build) and a failure after a success: no item.
    let first = build(&w, 1, "incremental", "failed").await;
    failed_event(&w, first, 1).await;
    assert!(
        w.inbox.open(CHECKS_FAILED).is_empty(),
        "{:?}",
        w.inbox.items()
    );
    let ok = build(&w, 2, "incremental", "published").await;
    publish_event(&w, ok, 2, "incremental").await;
    let second = build(&w, 3, "incremental", "failed").await;
    failed_event(&w, second, 3).await;
    assert!(
        w.inbox.open(CHECKS_FAILED).is_empty(),
        "{:?}",
        w.inbox.items()
    );

    // A failure of another kind in between does not count as the previous build.
    let nightly = build(&w, 4, "nightly", "failed").await;
    failed_event(&w, nightly, 4).await;
    assert!(
        w.inbox.open(CHECKS_FAILED).is_empty(),
        "{:?}",
        w.inbox.items()
    );

    // The second consecutive failure of the kind raises one item per admin.
    let third = build(&w, 5, "incremental", "failed").await;
    failed_event(&w, third, 5).await;
    let open = w.inbox.open(CHECKS_FAILED);
    assert_eq!(open.len(), 2, "{open:?}");
    assert!(open[0].title.contains("#5"), "{}", open[0].title);

    let next = build(&w, 6, "incremental", "published").await;
    publish_event(&w, next, 6, "incremental").await;
    assert!(
        w.inbox.open(CHECKS_FAILED).is_empty(),
        "{:?}",
        w.inbox.items()
    );
}
