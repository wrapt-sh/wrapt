//! System consumer and dead-letter administration.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_events::admin::{self, DeadLetterFilter, DeadLetterState};
use wrapt_events::{Events, SCHEMA};
use wrapt_testkit::TestDb;

#[tokio::test]
async fn statuses_include_unregistered_consumers_and_transactional_changes_rollback() {
    let t = TestDb::new().await.unwrap();
    let cx = support::ctx();
    support::ok(t.admin(), "INSERT INTO events.consumer(name,last_feed_seq,state,blocked_reason,last_error) VALUES ('retired.consumer',3,'blocked','failed','private')").await;
    let events = Events::builder().build().unwrap();
    let rows = admin::consumer_statuses(&events, t.db(), &cx)
        .await
        .unwrap();
    let row = rows.iter().find(|r| r.name == "retired.consumer").unwrap();
    assert!(!row.registered);
    assert_eq!(row.lag, 0);
    assert_eq!(row.state, "blocked");
    let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
    assert!(
        admin::unblock_in(&mut tx, "retired.consumer")
            .await
            .unwrap()
    );
    assert!(
        !admin::unblock_in(&mut tx, "retired.consumer")
            .await
            .unwrap()
    );
    tx.rollback().await.unwrap();
    assert_eq!(
        admin::consumer_statuses(&events, t.db(), &cx)
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.name == "retired.consumer")
            .unwrap()
            .state,
        "blocked"
    );
}

#[tokio::test]
async fn active_consumer_statuses_omit_stale_errors() {
    let t = TestDb::new().await.unwrap();
    let cx = support::ctx();
    support::ok(t.admin(), "INSERT INTO events.consumer(name,state,last_error) VALUES ('retired.consumer','active','fictional-secret')").await;
    let events = Events::builder().build().unwrap();
    let row = admin::consumer_statuses(&events, t.db(), &cx)
        .await
        .unwrap()
        .into_iter()
        .find(|r| r.name == "retired.consumer")
        .unwrap();
    assert_eq!(row.state, "active");
    assert!(
        row.last_error.is_none(),
        "active consumer exposed a stale error"
    );
    assert!(row.error_event.is_none());
}

#[tokio::test]
async fn dead_letter_filters_keysets_skip_and_reset_bounds() {
    let t = TestDb::new().await.unwrap();
    let cx = support::ctx();
    for n in 1..=3u128 {
        sqlx::query("INSERT INTO events.dead_letter(id,consumer,event_id,feed_seq,reason,error,attempts,parked_at,resolved_at) VALUES($1,'retired.consumer',$1,$2,'failed','private',1,'2026-10-25T12:00:00Z',CASE WHEN $2=3 THEN now() END)")
        .bind(Uuid::from_u128(n)).bind(i64::try_from(n).unwrap()).execute(t.admin()).await.unwrap();
    }
    let resolved = DeadLetterFilter {
        consumer: Some("retired.consumer".into()),
        state: DeadLetterState::Resolved,
    };
    assert_eq!(
        admin::dead_letters(t.db(), &cx, &resolved, None, 100)
            .await
            .unwrap()
            .len(),
        1
    );
    let all = DeadLetterFilter {
        consumer: None,
        state: DeadLetterState::All,
    };
    assert_eq!(
        admin::dead_letters(t.db(), &cx, &all, None, 100)
            .await
            .unwrap()
            .len(),
        3
    );
    let filter = DeadLetterFilter {
        consumer: Some("retired.consumer".into()),
        state: DeadLetterState::Open,
    };
    let rows = admin::dead_letters(t.db(), &cx, &filter, None, 1)
        .await
        .unwrap();
    assert_eq!(rows[0].id, Uuid::from_u128(2));
    let after = rows[0].cursor();
    assert_eq!(
        admin::dead_letters(t.db(), &cx, &filter, Some(after), 1)
            .await
            .unwrap()[0]
            .id,
        Uuid::from_u128(1)
    );
    let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
    assert!(matches!(
        admin::skip_dead_letter_in(&mut tx, Uuid::from_u128(1)).await,
        Err(admin::AdminError::Conflict)
    ));
    tx.rollback().await.unwrap();
    let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
    assert!(
        admin::reset_cursor_in(&mut tx, "retired.consumer", -1)
            .await
            .is_err()
    );
    assert!(
        admin::reset_cursor_in(&mut tx, "retired.consumer", 1)
            .await
            .is_err()
    );
    tx.rollback().await.unwrap();
}

use futures_core::future::BoxFuture;
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use wrapt_events::{
    ConsumerSpec, Emitter, Event, EventFilter, EventHandler, EventSpec, HandlerCtx, HandlerError,
    ModuleEvents,
};
struct Handler {
    pool: sqlx::PgPool,
    calls: AtomicUsize,
    fail: bool,
    pause_second: bool,
    entered: tokio::sync::Notify,
    was_locked: std::sync::atomic::AtomicBool,
}
impl EventHandler for Handler {
    fn handle<'a>(
        &'a self,
        _: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            // Nobody may hold the dead letter's row lock while the handler runs.
            let free =
                sqlx::query("SELECT id FROM events.dead_letter WHERE id=$1 FOR UPDATE NOWAIT")
                    .bind(event.id.as_uuid())
                    .fetch_all(&self.pool)
                    .await
                    .is_ok();
            if !free {
                self.was_locked.store(true, Ordering::SeqCst);
            }
            let requests:i64=sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action IN ('events.consumer.replay_requested','events.dead_letter.retry_requested')").fetch_one(&self.pool).await.unwrap();
            assert!(requests > 0, "request must commit before handler runs");
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.pause_second && n == 1 {
                self.entered.notify_one();
                std::future::pending::<()>().await;
            }
            if self.fail {
                Err(HandlerError::permanent("new fictional failure"))
            } else {
                Ok(())
            }
        })
    }
}
async fn parked(fail: bool, pause_second: bool) -> (TestDb, Events, Arc<Handler>) {
    let t = TestDb::new().await.unwrap();
    support::ok(t.admin(),"GRANT USAGE ON SCHEMA audit TO harness_events; GRANT INSERT ON audit.entry TO harness_events").await;
    let h = Arc::new(Handler {
        pool: t.admin().clone(),
        calls: AtomicUsize::new(0),
        fail,
        pause_second,
        entered: tokio::sync::Notify::new(),
        was_locked: std::sync::atomic::AtomicBool::new(false),
    });
    let events = Events::builder()
        .without_platform_consumers()
        .module(ModuleEvents {
            schema: support::WIDGETS,
            module: "widgets",
            emitter: Emitter::Module,
            events: vec![
                EventSpec::new(support::WIDGET_CREATED).version::<support::WidgetCreated>(1),
            ],
            describer: None,
        })
        .consumer(ConsumerSpec::new("fx.retry", EventFilter::All, h.clone()))
        .build()
        .unwrap();
    for n in 1..=2i64 {
        let id = Uuid::from_u128(u128::try_from(n).unwrap());
        sqlx::query("INSERT INTO events.outbox(id,occurred_at,type,schema_version,module,actor,subject_ref,subject_id,payload,acl,correlation_id,feed_seq) VALUES($1,'2026-10-25T12:00:00Z','widgets.widget.created',1,'widgets',$2,'WG-1',$1,$3,$4,$1,$5)")
            .bind(id).bind(json!({"type":"user","user_id":support::USER})).bind(json!({"title":"Fictional widget"})).bind(json!({"visibility":"org","principals":[],"data_class":null})).bind(n).execute(t.admin()).await.unwrap();
        sqlx::query("INSERT INTO events.dead_letter(id,consumer,event_id,feed_seq,reason,error,attempts) VALUES($1,'fx.retry',$1,$2,'failed','old fictional failure',1)").bind(id).bind(n).execute(t.admin()).await.unwrap();
    }
    (t, events, h)
}
async fn audit_rows(t: &TestDb, action: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action=$1")
        .bind(action)
        .fetch_one(t.admin())
        .await
        .unwrap()
}
#[tokio::test]
async fn retry_resolves_or_updates_the_error_and_refuses_missing_resolved_and_expired() {
    for fail in [false, true] {
        let (t, events, h) = parked(fail, false).await;
        let cx = support::ctx();
        let id = Uuid::from_u128(1);
        let outcome = admin::retry_dead_letter(&events, t.db(), &cx, id)
            .await
            .unwrap();
        assert_eq!(outcome.resolved, !fail);
        assert_eq!(h.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            audit_rows(&t, "events.dead_letter.retry_requested").await,
            1
        );
        assert_eq!(audit_rows(&t, "events.dead_letter.retried").await, 1);
        if fail {
            assert_eq!(outcome.dead_letter.error, "new fictional failure");
        } else {
            assert!(matches!(
                admin::retry_dead_letter(&events, t.db(), &cx, id).await,
                Err(admin::AdminError::Conflict)
            ));
        }
        assert!(matches!(
            admin::retry_dead_letter(&events, t.db(), &cx, Uuid::from_u128(99)).await,
            Err(admin::AdminError::NotFound)
        ));
        sqlx::query("DELETE FROM events.outbox WHERE id=$1")
            .bind(Uuid::from_u128(2))
            .execute(t.admin())
            .await
            .unwrap();
        assert!(matches!(
            admin::retry_dead_letter(&events, t.db(), &cx, Uuid::from_u128(2)).await,
            Err(admin::AdminError::Conflict)
        ));
    }
}
#[tokio::test]
async fn a_retry_holds_no_row_lock_while_the_handler_runs() {
    let (t, events, h) = parked(false, false).await;
    let cx = support::ctx();
    admin::retry_dead_letter(&events, t.db(), &cx, Uuid::from_u128(1))
        .await
        .unwrap();
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);
    assert!(
        !h.was_locked.load(Ordering::SeqCst),
        "the dead letter row was locked during delivery"
    );
}
#[tokio::test]
async fn request_audit_failure_runs_no_handler_and_result_audit_failure_rolls_back_only_that_result()
 {
    let (t, events, h) = parked(false, false).await;
    let cx = support::ctx();
    support::ok(
        t.admin(),
        "ALTER TABLE audit.entry ADD CONSTRAINT fail_first CHECK (action <> 'events.consumer.replay_requested')",
    )
    .await;
    assert!(
        admin::replay_parked(&events, t.db(), &cx, "fx.retry")
            .await
            .is_err()
    );
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
    support::ok(
        t.admin(),
        "ALTER TABLE audit.entry DROP CONSTRAINT fail_first",
    )
    .await;
    support::ok(t.admin(),"ALTER TABLE audit.entry ADD CONSTRAINT fail_second CHECK (action <> 'events.dead_letter.retried' OR details->>'dead_letter_id' <> '00000000-0000-0000-0000-000000000002')").await;
    assert!(
        admin::replay_parked(&events, t.db(), &cx, "fx.retry")
            .await
            .is_err()
    );
    assert!(
        admin::dead_letter(t.db(), &cx, Uuid::from_u128(1))
            .await
            .unwrap()
            .resolved_at
            .is_some()
    );
    assert!(
        admin::dead_letter(t.db(), &cx, Uuid::from_u128(2))
            .await
            .unwrap()
            .resolved_at
            .is_none()
    );
    assert_eq!(audit_rows(&t, "events.consumer.replay_requested").await, 1);
    assert_eq!(audit_rows(&t, "events.dead_letter.retried").await, 1);
}
#[tokio::test]
async fn interrupted_replay_keeps_each_finished_result_with_its_audit_and_unfinished_open() {
    let (t, events, h) = parked(false, true).await;
    let cx = support::ctx();
    {
        let replay = admin::replay_parked(&events, t.db(), &cx, "fx.retry");
        tokio::pin!(replay);
        tokio::select! {result=&mut replay=>panic!("unexpected finish: {result:?}"),()=h.entered.notified()=>{}}
    }
    assert!(
        admin::dead_letter(t.db(), &cx, Uuid::from_u128(1))
            .await
            .unwrap()
            .resolved_at
            .is_some()
    );
    assert!(
        admin::dead_letter(t.db(), &cx, Uuid::from_u128(2))
            .await
            .unwrap()
            .resolved_at
            .is_none()
    );
    assert_eq!(audit_rows(&t, "events.consumer.replay_requested").await, 1);
    assert_eq!(audit_rows(&t, "events.dead_letter.retried").await, 1);
}

#[tokio::test]
async fn startup_reports_missing_events_and_jobs_audit_grants() {
    let t = TestDb::new().await.unwrap();
    let err = wrapt_events::check_database(t.db(), &[SCHEMA, wrapt_jobs::SCHEMA])
        .await
        .unwrap_err();
    for role in ["harness_events", "harness_jobs"] {
        assert!(err.problems.iter().any(|p|matches!(p,wrapt_events::StartupProblem::MissingSchemaPrivilege{role:r,schema,..} if r==role && schema=="audit")));
        assert!(err.problems.iter().any(|p|matches!(p,wrapt_events::StartupProblem::MissingTablePrivilege{role:r,table,privilege} if r==role && table=="audit.entry" && privilege=="INSERT")));
    }
}

#[tokio::test]
async fn registered_statuses_lag_counts_reset_commit_and_skip_without_handler() {
    let (t, events, h) = parked(false, false).await;
    let cx = support::ctx();
    let row = admin::consumer_statuses(&events, t.db(), &cx)
        .await
        .unwrap()
        .remove(0);
    assert!(row.registered);
    assert_eq!(row.state, "not_started");
    assert_eq!(row.last_feed_seq, None);
    assert_eq!(
        (row.head_feed_seq, row.lag, row.open_dead_letters),
        (2, 2, 2)
    );
    let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
    assert_eq!(
        admin::reset_cursor_in(&mut tx, "fx.retry", 0)
            .await
            .unwrap(),
        Some(0)
    );
    tx.commit().await.unwrap();
    let row = admin::consumer_statuses(&events, t.db(), &cx)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(row.state, "active");
    assert_eq!(row.last_feed_seq, Some(0));
    let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
    assert_eq!(
        admin::reset_cursor_in(&mut tx, "fx.retry", 2)
            .await
            .unwrap(),
        Some(0)
    );
    tx.rollback().await.unwrap();
    assert_eq!(
        admin::consumer_statuses(&events, t.db(), &cx)
            .await
            .unwrap()[0]
            .lag,
        2
    );
    let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
    admin::skip_dead_letter_in(&mut tx, Uuid::from_u128(1))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(
        admin::dead_letter(t.db(), &cx, Uuid::from_u128(1))
            .await
            .unwrap()
            .resolved_at
            .is_none()
    );
    let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
    admin::skip_dead_letter_in(&mut tx, Uuid::from_u128(1))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
    assert!(matches!(
        admin::skip_dead_letter_in(&mut tx, Uuid::from_u128(1)).await,
        Err(admin::AdminError::Conflict)
    ));
    assert!(matches!(
        admin::skip_dead_letter_in(&mut tx, Uuid::from_u128(99)).await,
        Err(admin::AdminError::NotFound)
    ));
    tx.rollback().await.unwrap();
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        admin::consumer_statuses(&events, t.db(), &cx)
            .await
            .unwrap()[0]
            .open_dead_letters,
        1
    );
}

mod wake {
    use std::time::Duration;

    use sqlx::postgres::PgListener;
    use support::GADGET_UPDATED;
    use support::wired::{Seen, Wired, consumer, emit_gadget, events_with, eventually, publish};
    use wrapt_events::WAKE_CHANNEL;

    use super::*;

    /// An admin reset of a caught-up consumer wakes it at once (its fallback poll is 10 minutes).
    #[tokio::test]
    async fn a_reset_wakes_the_running_consumer() {
        let t = TestDb::new().await.unwrap();
        let seen = Seen::new();
        let events = events_with(vec![consumer("fx.a", &[GADGET_UPDATED], &seen)], None);
        let mut wired = Wired::new();
        wired.listener(&t);
        wired.runner(&t, &events, "fx.a", Duration::from_secs(600));
        wired.settle(&t, &["fx.a"]).await;

        emit_gadget(&t, &events).await;
        emit_gadget(&t, &events).await;
        publish(&t, &events).await;
        eventually("both events handled", || async {
            seen.handled().len() == 2
        })
        .await;
        // Caught up and idle: the reset is the only thing that can wake it.
        tokio::time::sleep(Duration::from_millis(300)).await;

        let cx = support::ctx();
        let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
        assert!(
            admin::reset_cursor_in(&mut tx, "fx.a", 0)
                .await
                .unwrap()
                .is_some()
        );
        tx.commit().await.unwrap();
        eventually("the events were handled again", || async {
            seen.handled().len() == 4
        })
        .await;
        wired.stop().await;
        t.close().await.unwrap();
    }

    async fn next_wake(listener: &mut PgListener) -> Option<String> {
        tokio::time::timeout(Duration::from_millis(400), listener.recv())
            .await
            .ok()
            .map(|n| n.unwrap().payload().to_owned())
    }

    #[tokio::test]
    async fn unblock_and_reset_send_no_wake_when_nothing_changed() {
        let t = TestDb::new().await.unwrap();
        let cx = support::ctx();
        let mut listener = PgListener::connect_with(t.admin()).await.unwrap();
        listener.listen(WAKE_CHANNEL).await.unwrap();
        support::ok(
            t.admin(),
            "INSERT INTO events.consumer(name,last_feed_seq,state) VALUES ('fx.idle',0,'active')",
        )
        .await;

        // Nothing to change: no notification.
        let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
        assert!(!admin::unblock_in(&mut tx, "fx.idle").await.unwrap());
        assert!(
            admin::reset_cursor_in(&mut tx, "fx.idle", 0)
                .await
                .unwrap()
                .is_none()
        );
        tx.commit().await.unwrap();
        assert_eq!(next_wake(&mut listener).await, None);

        // A reset that changes the cursor addresses the consumer, delivered on commit.
        support::ok(
            t.admin(),
            "UPDATE events.consumer SET last_feed_seq=5 WHERE name='fx.idle'",
        )
        .await;
        let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
        assert!(
            admin::reset_cursor_in(&mut tx, "fx.idle", 0)
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(
            next_wake(&mut listener).await,
            None,
            "not before the commit"
        );
        tx.commit().await.unwrap();
        assert_eq!(
            next_wake(&mut listener).await.as_deref(),
            Some(r#"{"consumers":["fx.idle"]}"#)
        );

        // An unblock that changes something does too.
        support::ok(
            t.admin(),
            "UPDATE events.consumer SET state='blocked',blocked_reason='failed' WHERE name='fx.idle'",
        )
        .await;
        let mut tx = Tx::begin(t.db(), SCHEMA, &cx).await.unwrap();
        assert!(admin::unblock_in(&mut tx, "fx.idle").await.unwrap());
        tx.commit().await.unwrap();
        assert_eq!(
            next_wake(&mut listener).await.as_deref(),
            Some(r#"{"consumers":["fx.idle"]}"#)
        );
        t.close().await.unwrap();
    }
}
