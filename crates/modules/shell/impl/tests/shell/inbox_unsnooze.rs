//! The `inbox.unsnooze` job (plan D8).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use support::{ASSIGNED, Fx, OVERDUE, draft, user};
use wrapt_jobs::JobDraft;
use wrapt_shell::inbox_service;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

async fn run_job(fx: &Fx) {
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.system_ctx())
        .await
        .unwrap();
    fx.jobs
        .enqueue(
            &mut tx,
            JobDraft::new("inbox.unsnooze", &serde_json::json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(&fx.jobs, &fx.deps.db, DrainOptions::new())
        .await
        .unwrap();
}

async fn snooze(fx: &Fx, id: uuid::Uuid, hours: i64) {
    sqlx::query("UPDATE shell.inbox_item SET prior_state = state, prior_snoozed_until = snoozed_until, prior_seen_at = seen_at, version = version + 1, state = 'snoozed', snoozed_until = $2, seen_at = now() WHERE id = $1")
        .bind(id)
        .bind(fx.in_hours(hours))
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn assert_lifecycle(fx: &Fx, id: uuid::Uuid, version: i64, prior: Option<&str>) {
    let row: (i64, Option<String>, Option<wrapt_core::time::Timestamp>, Option<wrapt_core::time::Timestamp>) = sqlx::query_as(
        "SELECT version, prior_state, prior_snoozed_until, prior_seen_at FROM shell.inbox_item WHERE id = $1",
    ).bind(id).fetch_one(fx.test.admin()).await.unwrap();
    assert_eq!(row.0, version);
    assert_eq!(row.1.as_deref(), prior);
    if prior.is_none() {
        assert!(row.2.is_none() && row.3.is_none());
    }
}

#[tokio::test]
async fn an_event_item_reopens_when_its_time_comes() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let out = svc
        .raise(&fx.ctx(1), draft(ASSIGNED, &[user(2)], None, "later"))
        .await
        .unwrap();
    let id = out.raised[0].item_id.as_uuid();
    snooze(&fx, id, 2).await;
    run_job(&fx).await;
    assert_eq!(fx.items_of(2).await[0].state, "snoozed", "not yet");
    assert_lifecycle(&fx, id, 2, Some("open")).await;
    fx.clock.advance(jiff::SignedDuration::from_hours(3));
    run_job(&fx).await;
    let item = &fx.items_of(2).await[0];
    assert_eq!(item.state, "open");
    assert!(!item.seen, "it comes back unread");
    assert_lifecycle(&fx, id, 3, None).await;
    assert!(
        fx.event_types()
            .await
            .contains(&"inbox.item.reopened".to_owned())
    );
}

#[tokio::test]
async fn a_condition_item_asks_its_check_under_the_recipients_context() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let subject = fx.entity("host").await;
    let mut d = draft(OVERDUE, &[user(2), user(3)], Some(&subject), "disk full");
    d.dedupe_key = Some("disk".to_owned());
    d.source_ref = Some("check:7".to_owned());
    svc.raise(&fx.ctx(1), d).await.unwrap();
    for n in [2, 3] {
        let item = &fx.items_of(n).await[0];
        snooze(&fx, item.id, 1).await;
    }
    fx.clock.advance(jiff::SignedDuration::from_hours(2));

    // false: resolved with condition_cleared
    fx.probe.answer.store(false, Ordering::SeqCst);
    run_job(&fx).await;
    for n in [2, 3] {
        let item = &fx.items_of(n).await[0];
        assert_eq!(item.state, "resolved");
        assert_eq!(item.resolved_reason.as_deref(), Some("condition_cleared"));
        assert_lifecycle(&fx, item.id, 3, None).await;
    }
    {
        let seen = fx.probe.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        let (item, who) = &seen[0];
        assert_eq!(item.type_id, OVERDUE);
        assert_eq!(item.dedupe_key.as_deref(), Some("disk"));
        assert_eq!(item.source_ref.as_deref(), Some("check:7"));
        assert_eq!(item.subject_ref.as_ref().unwrap().to_string(), "tx:host");
        assert!([user(2), user(3)].contains(who));
    }
    let types = fx.event_types().await;
    assert_eq!(
        types.iter().filter(|t| *t == "inbox.item.resolved").count(),
        2
    );

    // true: reopened
    let mut d = draft(OVERDUE, &[user(2)], Some(&subject), "disk full again");
    d.dedupe_key = Some("disk".to_owned());
    svc.raise(&fx.ctx(1), d).await.unwrap();
    let id = fx.items_of(2).await[1].id;
    snooze(&fx, id, 1).await;
    fx.clock.advance(jiff::SignedDuration::from_hours(2));
    fx.probe.answer.store(true, Ordering::SeqCst);
    run_job(&fx).await;
    assert_eq!(fx.items_of(2).await[1].state, "open");
    assert_lifecycle(&fx, id, 3, None).await;
}

#[tokio::test]
async fn an_item_nobody_can_say_anything_about_stays_snoozed() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let subject = fx.entity("host").await;
    let of = |n, title| draft(OVERDUE, &[user(n)], Some(&subject), title);
    svc.raise(&fx.ctx(1), of(2, "disk full")).await.unwrap();
    svc.raise(&fx.ctx(1), of(3, "disk full")).await.unwrap();
    let out = svc
        .raise(&fx.ctx(1), draft(ASSIGNED, &[user(4)], None, "later"))
        .await
        .unwrap();
    let ids = [
        fx.items_of(2).await[0].id,
        fx.items_of(3).await[0].id,
        out.raised[0].item_id.as_uuid(),
    ];
    for id in ids {
        snooze(&fx, id, 1).await;
    }
    fx.clock.advance(jiff::SignedDuration::from_hours(2));
    fx.probe.away.store(true, Ordering::SeqCst);
    run_job(&fx).await;
    assert_eq!(fx.items_of(2).await[0].state, "snoozed");
    assert_eq!(fx.items_of(3).await[0].state, "snoozed");
    assert_eq!(
        fx.probe.seen.lock().unwrap().len(),
        1,
        "asked once in a run"
    );
    // It holds up nothing else.
    assert_eq!(fx.items_of(4).await[0].state, "open");

    fx.probe.away.store(false, Ordering::SeqCst);
    run_job(&fx).await;
    for n in [2, 3] {
        let item = &fx.items_of(n).await[0];
        assert_eq!(item.resolved_reason.as_deref(), Some("condition_cleared"));
    }
}

#[tokio::test]
async fn a_change_made_before_the_job_wins() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let out = svc
        .raise(&fx.ctx(1), draft(ASSIGNED, &[user(2)], None, "x"))
        .await
        .unwrap();
    let id = out.raised[0].item_id.as_uuid();
    snooze(&fx, id, 1).await;
    sqlx::query("UPDATE shell.inbox_item SET state = 'done', snoozed_until = NULL")
        .execute(fx.test.admin())
        .await
        .unwrap();
    fx.clock.advance(jiff::SignedDuration::from_hours(2));
    run_job(&fx).await;
    assert_eq!(fx.items_of(2).await[0].state, "done");
}

#[tokio::test]
async fn a_newer_snooze_made_while_the_check_runs_survives_a_false_answer() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let subject = fx.entity("host-2").await;
    let mut d = draft(OVERDUE, &[user(2)], Some(&subject), "disk full");
    d.dedupe_key = Some("disk-2".to_owned());
    svc.raise(&fx.ctx(1), d).await.unwrap();
    let id = fx.items_of(2).await[0].id;
    snooze(&fx, id, 1).await;
    fx.clock.advance(jiff::SignedDuration::from_hours(2));
    fx.probe.answer.store(false, Ordering::SeqCst);
    fx.probe.block.store(true, Ordering::SeqCst);
    let later = fx.in_hours(6);
    let controller = async {
        fx.probe.entered.notified().await;
        // the user snoozes it again while the check is out
        sqlx::query(
            "UPDATE shell.inbox_item SET snoozed_until = $2, updated_at = $3 WHERE id = $1",
        )
        .bind(id)
        .bind(later)
        .bind(fx.now())
        .execute(fx.test.admin())
        .await
        .unwrap();
        fx.probe.release.notify_one();
    };
    tokio::join!(run_job(&fx), controller);
    let item = &fx.items_of(2).await[0];
    assert_eq!(item.state, "snoozed", "the newer snooze wins");
    assert_eq!(item.snoozed_until, Some(later));
    assert!(
        !fx.event_types()
            .await
            .contains(&"inbox.item.resolved".to_owned())
    );
}

#[tokio::test]
async fn an_event_item_changed_while_the_job_holds_it_stays_snoozed() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let out = svc
        .raise(&fx.ctx(1), draft(ASSIGNED, &[user(2)], None, "later"))
        .await
        .unwrap();
    let id = out.raised[0].item_id.as_uuid();
    snooze(&fx, id, 2).await;
    fx.clock.advance(jiff::SignedDuration::from_hours(3));
    // hold the row: the job reads it, then waits for this lock at its update
    let mut held = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM shell.inbox_item WHERE id = $1 FOR UPDATE")
        .bind(id)
        .execute(&mut *held)
        .await
        .unwrap();
    let changed = fx.in_hours(-1);
    let controller = async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' \
                 AND query LIKE 'UPDATE shell.inbox_item SET state = ''open''%'",
            )
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        // another deadline that is also past, set after the job read the row
        sqlx::query(
            "UPDATE shell.inbox_item SET snoozed_until = $2, updated_at = $3 WHERE id = $1",
        )
        .bind(id)
        .bind(changed)
        .bind(fx.now())
        .execute(&mut *held)
        .await
        .unwrap();
        held.commit().await.unwrap();
    };
    tokio::join!(run_job(&fx), controller);
    let item = &fx.items_of(2).await[0];
    assert_eq!(item.state, "snoozed", "the change made after the read wins");
    assert!(
        !fx.event_types()
            .await
            .contains(&"inbox.item.reopened".to_owned())
    );
}

/// PL7-0 Major 4: a snoozed notice of a module that is not enabled does not call the module's
/// condition reader and does not error; it stays snoozed, and comes back once the module is on.
#[tokio::test]
async fn a_condition_item_of_a_module_that_is_not_enabled_is_left_snoozed_without_asking() {
    let fx = Fx::new().await;
    let enabled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let enabled = enabled.clone();
        fx.deps
            .registry
            .set_kind_gate(std::sync::Arc::new(move |name| {
                !name.starts_with("tasks.") || enabled.load(Ordering::SeqCst)
            }));
    }
    let svc = inbox_service(fx.deps.clone());
    let subject = fx.entity("host").await;
    let mut d = draft(OVERDUE, &[user(2)], Some(&subject), "disk full");
    d.dedupe_key = Some("disk".to_owned());
    svc.raise(&fx.ctx(1), d).await.unwrap();
    let id = fx.items_of(2).await[0].id;
    snooze(&fx, id, 1).await;
    fx.clock.advance(jiff::SignedDuration::from_hours(2));

    fx.probe.answer.store(false, Ordering::SeqCst);
    run_job(&fx).await;
    assert!(
        fx.probe.seen.lock().unwrap().is_empty(),
        "the Tasks condition reader was not called"
    );
    assert_eq!(fx.items_of(2).await[0].state, "snoozed");

    // Enabled again, the check runs and the cleared condition resolves the item.
    enabled.store(true, Ordering::SeqCst);
    run_job(&fx).await;
    assert_eq!(fx.probe.seen.lock().unwrap().len(), 1);
    assert_eq!(fx.items_of(2).await[0].state, "resolved");
}

/// PL7-0 review Major 1: gated items kept snoozed must not fill the batch for good; a due item of
/// an enabled module behind more than one full batch of them still reopens.
#[tokio::test]
async fn gated_items_filling_a_batch_do_not_starve_later_due_items() {
    let fx = Fx::new().await;
    fx.deps.registry.set_kind_gate(std::sync::Arc::new(|name| {
        !name.starts_with("tasks.overdue")
    }));
    let svc = inbox_service(fx.deps.clone());
    let subject = fx.entity("host").await;
    let mut d = draft(OVERDUE, &[user(2)], Some(&subject), "disk full");
    d.dedupe_key = Some("disk-0".to_owned());
    svc.raise(&fx.ctx(1), d).await.unwrap();
    // More than one full batch of the same gated item, cloned past the per-type rate limit.
    sqlx::query("INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, severity, subject_ref, subject_id, source_ref, actor, title, body_md, group_key, dedupe_key, primary_action, lifecycle, state, snoozed_until, seen_at, due_at, resolved_reason, overflow, created_at, updated_at, version) SELECT gen_random_uuid(), recipient_id, type_id, class, severity, subject_ref, subject_id, source_ref, actor, title, body_md, group_key, 'disk-' || g, primary_action, lifecycle, state, snoozed_until, seen_at, due_at, resolved_reason, overflow, created_at, updated_at, version FROM shell.inbox_item, generate_series(1, 204) g WHERE dedupe_key = 'disk-0'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let out = svc
        .raise(&fx.ctx(1), draft(ASSIGNED, &[user(2)], None, "later"))
        .await
        .unwrap();
    let wanted = out.raised[0].item_id.as_uuid();
    sqlx::query("UPDATE shell.inbox_item SET prior_state = state, prior_snoozed_until = snoozed_until, prior_seen_at = seen_at, version = version + 1, state = 'snoozed', snoozed_until = $1, seen_at = now() WHERE type_id = $2")
        .bind(fx.in_hours(1))
        .bind(OVERDUE)
        .execute(fx.test.admin())
        .await
        .unwrap();
    snooze(&fx, wanted, 2).await;
    fx.clock.advance(jiff::SignedDuration::from_hours(3));
    run_job(&fx).await;
    let items = fx.items_of(2).await;
    let reopened = items.iter().find(|i| i.id == wanted).unwrap();
    assert_eq!(reopened.state, "open", "the enabled module's item reopens");
    assert!(
        items
            .iter()
            .filter(|i| i.id != wanted)
            .all(|i| i.state == "snoozed"),
        "the gated items stay snoozed"
    );
}
