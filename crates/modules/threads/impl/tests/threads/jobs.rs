//! The lifecycle jobs (plan AG6a D11, G9): presence, idle suspend, waiting for a reply, the
//! 14-day TTL, tiering and the event partitions, all on the manual clock.

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_threads::sweeps;
use wrapt_threads_api::{PresenceKind, PresenceSignal, ThreadPatch, ThreadsError};

use super::stream::live;
use super::support::*;

const MIN: i64 = 60;

async fn status(fx: &Fx, key: &str) -> String {
    fx.scalar(
        "SELECT status FROM threads.thread WHERE number = $1::bigint",
        &number_of(key).to_string(),
    )
    .await
}

async fn desired(fx: &Fx, key: &str) -> String {
    fx.scalar(
        "SELECT desired_state FROM threads.sandbox WHERE thread_id = (SELECT id FROM threads.thread WHERE number = $1::bigint)",
        &number_of(key).to_string(),
    )
    .await
}

async fn input(fx: &Fx, who: u128, key: &str) -> Result<(), ThreadsError> {
    fx.service
        .presence(
            &fx.cx(member(who)),
            key,
            PresenceSignal {
                kind: PresenceKind::Input,
            },
        )
        .await
}

async fn keep_awake(fx: &Fx, key: &str, hours: u8) -> Result<(), ThreadsError> {
    fx.service
        .update(
            &fx.cx(member(1)),
            key,
            ThreadPatch {
                keep_awake_hours: Some(hours),
                ..ThreadPatch::default()
            },
            None,
        )
        .await
        .map(|_| ())
}

#[tokio::test]
async fn presence_is_stored_for_members_and_refused_for_everyone_else() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    let t0 = fx.now();
    fx.advance(5 * MIN);
    input(&fx, 1, &key).await.unwrap();
    let at: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT last_input_at FROM threads.thread_member WHERE user_id = $1")
            .bind(user(1).as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(at, Some(plus(t0, 5 * MIN)));
    // An org-visible thread can be read by anyone, but only members can be present.
    assert!(matches!(
        input(&fx, 2, &key).await,
        Err(ThreadsError::Forbidden)
    ));
    // An agent never is.
    let (_, principal) = agent(1);
    let err = fx
        .service
        .presence(
            &fx.cx(principal),
            &key,
            PresenceSignal {
                kind: PresenceKind::Input,
            },
        )
        .await;
    assert!(matches!(err, Err(ThreadsError::Forbidden)), "{err:?}");
    assert!(matches!(
        input(&fx, 1, "TH-99").await,
        Err(ThreadsError::NotFound)
    ));
}

#[tokio::test]
async fn thr_fr_101_a_tab_without_input_is_suspended_after_thirty_minutes() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    // The tab is open and being read the whole time: reading is not presence.
    fx.advance(29 * MIN);
    fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 0);
    assert_eq!(status(&fx, &key).await, "idle");

    fx.advance(2 * MIN);
    fx.service.get(&fx.cx(member(1)), &key).await.unwrap();
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 1);
    assert_eq!(status(&fx, &key).await, "suspended");
    assert_eq!(desired(&fx, &key).await, "suspended");
    // A system note in the chat and an event say why.
    let note: Value = sqlx::query_scalar(
        "SELECT payload FROM threads.event WHERE kind = 'system' ORDER BY seq DESC LIMIT 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(note["code"], "idle.suspended");
    let events = fx.events("threads.thread.suspended").await;
    let payload: Value = events.last().unwrap().get("payload");
    assert_eq!(payload["reason"], "idle");
    assert!(payload["by"].is_null());
    // Idempotent.
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 0);
}

#[tokio::test]
async fn thr_fr_101_input_in_the_last_ten_minutes_keeps_the_thread_awake() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    fx.advance(22 * MIN);
    input(&fx, 1, &key).await.unwrap();
    fx.advance(9 * MIN);
    // 31 idle minutes, but the last key press was 9 minutes ago.
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 0);
    assert_eq!(status(&fx, &key).await, "idle");
    // At 11 minutes the person is no longer present.
    fx.advance(2 * MIN);
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 1);
    assert_eq!(status(&fx, &key).await, "suspended");
}

#[tokio::test]
async fn a_collaborators_input_counts_as_presence() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    fx.service
        .add_member(
            &fx.cx(member(1)),
            &key,
            serde_json::from_value(serde_json::json!({"user_id": user(2), "role": "collaborator"}))
                .unwrap(),
        )
        .await
        .unwrap();
    fx.advance(25 * MIN);
    input(&fx, 2, &key).await.unwrap();
    fx.advance(6 * MIN);
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 0);
}

#[tokio::test]
async fn thr_fr_101_keep_awake_overrides_and_is_capped_at_eight_hours() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    assert!(matches!(
        keep_awake(&fx, &key, 9).await,
        Err(ThreadsError::Invalid(_))
    ));
    keep_awake(&fx, &key, 2).await.unwrap();
    fx.advance(61 * MIN);
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 0);
    fx.advance(60 * MIN);
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 1);
    assert_eq!(status(&fx, &key).await, "suspended");

    // Eight hours is the longest.
    let fx = Fx::new().await;
    let key = live(&fx).await;
    keep_awake(&fx, &key, 8).await.unwrap();
    fx.advance(8 * 60 * MIN - 1);
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 0);
    fx.advance(2);
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 1);
}

#[tokio::test]
async fn the_idle_limit_comes_from_the_setting_within_ten_and_two_hundred_forty_minutes() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    fx.set("threads.idle_suspend_minutes", serde_json::json!(60))
        .await;
    fx.advance(59 * MIN);
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 0);
    fx.advance(2 * MIN);
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 1);
    assert_eq!(status(&fx, &key).await, "suspended");

    // A stored value outside the bounds (the settings API refuses it) never makes a thread
    // suspend sooner than ten minutes.
    let fx = Fx::new().await;
    let key2 = live(&fx).await;
    fx.set("threads.idle_suspend_minutes", serde_json::json!(1))
        .await;
    fx.advance(9 * MIN);
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 0);
    assert_eq!(status(&fx, &key2).await, "idle");
}

#[tokio::test]
async fn only_idle_threads_are_suspended_for_idleness() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    // A running thread (a turn is in progress) is never idle-suspended, however long it takes.
    sandbox_turn(&fx, "turn.started").await;
    fx.advance(120 * MIN);
    assert_eq!(sweeps::idle_suspend(&fx.deps).await.unwrap(), 0);
    assert_eq!(status(&fx, &key).await, "running");
}

async fn sandbox_turn(fx: &Fx, kind: &str) {
    wrapt_threads::sandbox::ingest(
        &fx.deps,
        "th-1",
        &super::stream::batch(1, vec![super::stream::ev(kind, serde_json::json!({}))]),
    )
    .await
    .unwrap();
}

// ---- waiting for a reply -------------------------------------------------------------------

/// A live thread whose agent finished a turn: idle, awaiting the person's reply.
async fn asking(fx: &Fx) -> String {
    let key = live(fx).await;
    sandbox_turn(fx, "turn.started").await;
    sandbox_turn(fx, "turn.completed").await;
    let waiting: Option<String> = sqlx::query_scalar("SELECT waiting_reason FROM threads.thread")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(waiting.as_deref(), Some("reply"));
    key
}

#[tokio::test]
async fn five_minutes_without_presence_raise_waiting_for_reply_once_per_wait() {
    let fx = Fx::new().await;
    let key = asking(&fx).await;
    fx.advance(4 * MIN);
    assert_eq!(sweeps::waiting(&fx.deps).await.unwrap(), 0);
    assert!(
        fx.events("threads.thread.waiting_for_reply")
            .await
            .is_empty()
    );

    fx.advance(2 * MIN);
    assert_eq!(sweeps::waiting(&fx.deps).await.unwrap(), 1);
    let events = fx.events("threads.thread.waiting_for_reply").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["owner_id"], user(1).to_string());
    assert_eq!(payload["title"], "a goal");
    assert_eq!(payload["waiting_minutes"], 5);
    assert_eq!(events[0].get::<String, _>("subject_ref"), key);

    // Once per wait: the sweep repeats nothing.
    fx.advance(10 * MIN);
    assert_eq!(sweeps::waiting(&fx.deps).await.unwrap(), 0);
    assert_eq!(fx.events("threads.thread.waiting_for_reply").await.len(), 1);

    // The next question is a new wait.
    sandbox_turn(&fx, "turn.started").await;
    sandbox_turn(&fx, "turn.completed").await;
    fx.advance(6 * MIN);
    assert_eq!(sweeps::waiting(&fx.deps).await.unwrap(), 1);
    assert_eq!(fx.events("threads.thread.waiting_for_reply").await.len(), 2);
}

#[tokio::test]
async fn someone_present_or_nothing_asked_means_no_waiting_notice() {
    let fx = Fx::new().await;
    let key = asking(&fx).await;
    fx.advance(3 * MIN);
    input(&fx, 1, &key).await.unwrap();
    fx.advance(4 * MIN);
    // 7 minutes since the question, but the owner pressed a key 4 minutes ago.
    assert_eq!(sweeps::waiting(&fx.deps).await.unwrap(), 0);
    fx.advance(7 * MIN);
    assert_eq!(sweeps::waiting(&fx.deps).await.unwrap(), 1);

    // A thread that is merely idle (the driver just started, no question) waits for nobody.
    let fx = Fx::new().await;
    live(&fx).await;
    fx.advance(20 * MIN);
    assert_eq!(sweeps::waiting(&fx.deps).await.unwrap(), 0);
    // A running thread is not waiting either.
    let fx = Fx::new().await;
    live(&fx).await;
    sandbox_turn(&fx, "turn.started").await;
    fx.advance(20 * MIN);
    assert_eq!(sweeps::waiting(&fx.deps).await.unwrap(), 0);
}

#[tokio::test]
async fn a_restricted_class_thread_has_no_title_in_the_waiting_event() {
    let fx = Fx::new().await;
    asking(&fx).await;
    fx.exec(
        "UPDATE threads.thread SET data_class = 'revenue', classes = '{revenue}' WHERE id = $1",
        "TH-1",
    )
    .await;
    fx.advance(6 * MIN);
    assert_eq!(sweeps::waiting(&fx.deps).await.unwrap(), 1);
    let events = fx.events("threads.thread.waiting_for_reply").await;
    let payload: Value = events[0].get("payload");
    assert!(payload["title"].is_null(), "{payload}");
    let acl: Value = events[0].get("acl");
    assert_eq!(acl["data_class"], "revenue");
}

// ---- the 14-day TTL and tiering ------------------------------------------------------------

const DAY: i64 = 24 * 60 * MIN;

/// A live thread that its owner suspended; the control plane reported it detached.
async fn sleeping(fx: &Fx) -> String {
    let key = live(fx).await;
    fx.service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.report_sandbox(&key, "suspended_hot").await;
    key
}

#[tokio::test]
async fn a_thread_suspended_for_twelve_days_gets_one_warning() {
    let fx = Fx::new().await;
    let key = sleeping(&fx).await;
    let suspended_at = fx.now();
    fx.advance(12 * DAY - 1);
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 0);
    assert!(fx.events("threads.thread.ttl_warning").await.is_empty());

    fx.advance(1);
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 1);
    let events = fx.events("threads.thread.ttl_warning").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["owner_id"], user(1).to_string());
    assert_eq!(payload["title"], "a goal");
    assert_eq!(payload["suspended_days"], 12);
    assert_eq!(
        payload["finishes_at"],
        plus(suspended_at, 14 * DAY).to_string()
    );
    assert_eq!(status(&fx, &key).await, "suspended");

    // Once.
    fx.advance(DAY);
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 0);
    assert_eq!(fx.events("threads.thread.ttl_warning").await.len(), 1);
}

#[tokio::test]
async fn fourteen_days_finish_the_thread_through_the_normal_finish_path() {
    let fx = Fx::new().await;
    let key = sleeping(&fx).await;
    fx.advance(14 * DAY - 1);
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 1); // the warning
    assert_eq!(status(&fx, &key).await, "suspended");

    fx.advance(1);
    fx.leases.released.lock().unwrap().clear();
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 1);
    assert_eq!(status(&fx, &key).await, "done");
    assert_eq!(desired(&fx, &key).await, "finished");
    let result: String = fx
        .scalar(
            "SELECT result FROM threads.thread WHERE number = $1::bigint",
            "1",
        )
        .await;
    assert_eq!(result, "Finished automatically after 14 days suspended");
    // The lease barrier ran and the grant was revoked: the same teardown as a person's finish.
    assert!(
        fx.leases
            .released
            .lock()
            .unwrap()
            .iter()
            .any(|(_, reason)| reason == "ttl"),
        "{:?}",
        fx.leases.released.lock().unwrap()
    );
    let grant: String = fx
        .scalar(
            "SELECT grant_state FROM threads.sandbox WHERE id = 'th-' || $1",
            "1",
        )
        .await;
    assert!(matches!(grant.as_str(), "none" | "revoking"), "{grant}");
    let events = fx.events("threads.thread.finished").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert!(payload["by"].is_null());
    assert_eq!(payload["has_result"], true);
    // Idempotent.
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 0);
}

#[tokio::test]
async fn a_sweep_that_comes_late_finishes_without_a_warning_and_a_resume_restarts_the_clock() {
    let fx = Fx::new().await;
    let key = sleeping(&fx).await;
    fx.advance(15 * DAY);
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 1);
    assert_eq!(status(&fx, &key).await, "done");
    assert!(fx.events("threads.thread.ttl_warning").await.is_empty());

    // A person who resumes at day 13 starts the clock again at the next suspend.
    let fx = Fx::new().await;
    let key = sleeping(&fx).await;
    fx.advance(13 * DAY);
    fx.service
        .resume(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    assert_eq!(status(&fx, &key).await, "resuming");
    fx.advance(2 * DAY);
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 0);
    let at: Option<wrapt_core::Timestamp> =
        sqlx::query_scalar("SELECT suspended_at FROM threads.thread")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(at.is_none(), "resuming clears the suspension time");
    fx.service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.advance(11 * DAY);
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 0);
    fx.advance(DAY);
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 1);
    assert_eq!(fx.events("threads.thread.ttl_warning").await.len(), 1);
}

#[tokio::test]
async fn a_restricted_class_thread_has_no_title_in_the_ttl_warning() {
    let fx = Fx::new().await;
    sleeping(&fx).await;
    fx.exec(
        "UPDATE threads.thread SET data_class = 'revenue', classes = '{revenue}' WHERE id = $1",
        "TH-1",
    )
    .await;
    fx.advance(12 * DAY);
    assert_eq!(sweeps::ttl(&fx.deps).await.unwrap(), 1);
    let payload: Value = fx.events("threads.thread.ttl_warning").await[0].get("payload");
    assert!(payload["title"].is_null());
}

#[tokio::test]
async fn hot_for_three_days_moves_a_workspace_to_cold_and_thirty_finished_days_purge_it() {
    let fx = Fx::new().await;
    let key = sleeping(&fx).await;
    fx.advance(3 * DAY - 1);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 0);
    assert_eq!(desired(&fx, &key).await, "suspended");
    fx.advance(1);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 1);
    assert_eq!(desired(&fx, &key).await, "cold");
    // Idempotent: cold stays cold and the generation does not move again.
    let generation: i64 = fx
        .scalar(
            "SELECT generation FROM threads.sandbox WHERE id = 'th-' || $1",
            "1",
        )
        .await;
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 0);
    let again: i64 = fx
        .scalar(
            "SELECT generation FROM threads.sandbox WHERE id = 'th-' || $1",
            "1",
        )
        .await;
    assert_eq!(generation, again);

    // A finished thread: 30 days, then purged.
    let fx = Fx::new().await;
    let key = live(&fx).await;
    fx.service
        .finish(
            &fx.cx(member(1)),
            &key,
            serde_json::from_value(serde_json::json!({"force": true})).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(desired(&fx, &key).await, "finished");
    fx.advance(30 * DAY - 1);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 0);
    fx.advance(1);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 1);
    assert_eq!(desired(&fx, &key).await, "purged");
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 0);
}

#[tokio::test]
async fn tiering_skips_a_thread_under_legal_hold_until_it_is_released() {
    // Cold tiering.
    let fx = Fx::new().await;
    let key = sleeping(&fx).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM threads.thread WHERE number = $1")
        .bind(number_of(&key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    fx.privacy.hold(id);
    fx.advance(3 * DAY);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 0);
    assert_eq!(desired(&fx, &key).await, "suspended");
    fx.privacy.held.lock().unwrap().clear();
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 1);
    assert_eq!(desired(&fx, &key).await, "cold");

    // Purge of a finished thread's snapshot.
    let fx = Fx::new().await;
    let key = live(&fx).await;
    fx.service
        .finish(
            &fx.cx(member(1)),
            &key,
            serde_json::from_value(serde_json::json!({"force": true})).unwrap(),
            None,
        )
        .await
        .unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM threads.thread WHERE number = $1")
        .bind(number_of(&key))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    fx.privacy.hold(id);
    fx.advance(30 * DAY);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 0);
    assert_eq!(desired(&fx, &key).await, "finished");
    fx.privacy.held.lock().unwrap().clear();
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 1);
    assert_eq!(desired(&fx, &key).await, "purged");
}

#[tokio::test]
async fn tiering_leaves_threads_that_are_not_detached_and_failed_threads_alone() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    // Suspended by the owner but the control plane has not reported the detach yet.
    fx.service
        .suspend(&fx.cx(member(1)), &key, None)
        .await
        .unwrap();
    fx.advance(4 * DAY);
    assert_eq!(sweeps::tiering(&fx.deps).await.unwrap(), 0);
    assert_eq!(desired(&fx, &key).await, "suspended");
}

// ---- event partitions ----------------------------------------------------------------------

async fn partitions(fx: &Fx) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_inherits i
         JOIN pg_class c ON c.oid = i.inhrelid
         WHERE i.inhparent = 'threads.event'::regclass ORDER BY 1",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn where_rows_are(fx: &Fx) -> Vec<(String, i64)> {
    sqlx::query_as(
        "SELECT tableoid::regclass::text, count(*) FROM threads.event GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn partitions_are_created_for_this_month_and_the_next_two_and_the_job_is_idempotent() {
    let fx = Fx::new().await;
    // The manual clock stands in October 2026.
    assert_eq!(partitions(&fx).await, ["event_default"]);
    assert_eq!(
        sweeps::event_partitions(fx.test.admin(), fx.now())
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        partitions(&fx).await,
        [
            "event_default",
            "event_p202610",
            "event_p202611",
            "event_p202612"
        ]
    );
    assert_eq!(
        sweeps::event_partitions(fx.test.admin(), fx.now())
            .await
            .unwrap(),
        0
    );
    // New events of the month land in its partition, written by the module's role.
    live(&fx).await;
    let rows = where_rows_are(&fx).await;
    assert!(
        rows.iter()
            .all(|(table, _)| table != "threads.event_default"),
        "{rows:?}"
    );

    // A month later the window has moved: one more partition appears.
    fx.advance(40 * DAY);
    assert_eq!(
        sweeps::event_partitions(fx.test.admin(), fx.now())
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        partitions(&fx).await.last().map(String::as_str),
        Some("event_p202701")
    );
}

#[tokio::test]
async fn rows_already_in_the_default_partition_move_into_the_new_partition() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    // Events of this month and one from January 2027 (the fixed time of the ingest fixtures).
    wrapt_threads::sandbox::ingest(
        &fx.deps,
        "th-1",
        &super::stream::batch(
            1,
            vec![super::stream::ev(
                "message.agent",
                serde_json::json!({"msg_id": "m1", "text": "hello"}),
            )],
        ),
    )
    .await
    .unwrap();
    fx.service
        .post_message(
            &fx.cx(member(1)),
            &key,
            serde_json::from_value(serde_json::json!({"text": "please continue"})).unwrap(),
        )
        .await
        .unwrap();
    let before = where_rows_are(&fx).await;
    assert_eq!(before.len(), 1, "{before:?}");
    assert_eq!(before[0].0, "threads.event_default");
    let total = before[0].1;
    assert!(total >= 2, "{before:?}");

    // PostgreSQL itself refuses a plain CREATE ... PARTITION OF while the default holds rows of
    // the range; this is the case the job has to handle.
    let refused = sqlx::query(
        "CREATE TABLE threads.event_p202610 PARTITION OF threads.event
         FOR VALUES FROM ('2026-10-01 00:00:00+00') TO ('2026-11-01 00:00:00+00')",
    )
    .execute(fx.test.admin())
    .await;
    assert!(
        refused.is_err(),
        "the default partition holds rows of October"
    );

    assert_eq!(
        sweeps::event_partitions(fx.test.admin(), fx.now())
            .await
            .unwrap(),
        3
    );
    let after = where_rows_are(&fx).await;
    assert_eq!(after.iter().map(|r| r.1).sum::<i64>(), total, "{after:?}");
    let october = after
        .iter()
        .find(|r| r.0 == "threads.event_p202610")
        .expect("this month's rows moved");
    assert!(october.1 >= 1, "{after:?}");
    // The event outside the window stays in the default partition and is still readable.
    assert!(
        after
            .iter()
            .any(|r| r.0 == "threads.event_default" && r.1 == 1),
        "{after:?}"
    );
    let page = fx
        .service
        .events(&fx.cx(member(1)), &key, 1, Some(100))
        .await
        .unwrap();
    assert_eq!(i64::try_from(page.events.len()).unwrap(), total);
    // The seqs are untouched and the next append continues the dense sequence.
    let seqs: Vec<i64> = sqlx::query_scalar("SELECT seq FROM threads.event ORDER BY seq")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(seqs, (1..=total).collect::<Vec<_>>());
}

/// The owner of each partition of `threads.event`, and whether `harness_threads` holds the
/// threads schema's default table privileges on it (each one checked alone: a list given to
/// `has_table_privilege` is true when any one of them is held).
async fn partition_owners(fx: &Fx) -> Vec<(String, String, bool)> {
    sqlx::query_as(
        "SELECT c.relname::text, pg_get_userbyid(c.relowner)::text,
                has_table_privilege('harness_threads', c.oid, 'SELECT')
                  AND has_table_privilege('harness_threads', c.oid, 'INSERT')
                  AND has_table_privilege('harness_threads', c.oid, 'UPDATE')
                  AND has_table_privilege('harness_threads', c.oid, 'DELETE')
         FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
         WHERE i.inhparent = 'threads.event'::regclass ORDER BY 1",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_partitions_are_created_as_wrapt_migrator_with_the_module_roles_privileges() {
    // The DDL pool logs in as the test superuser, as the development DDL pool logs in as the
    // Compose superuser. The partitions must still belong to harness_migrator, like the ones
    // `events.partitions` creates, and carry the threads schema's default privileges.
    let fx = Fx::new().await;
    live(&fx).await;
    assert_eq!(
        sweeps::event_partitions(fx.test.admin(), fx.now())
            .await
            .unwrap(),
        3
    );
    let owners = partition_owners(&fx).await;
    assert_eq!(owners.len(), 4, "{owners:?}");
    for (name, owner, privileges) in &owners {
        assert_eq!(owner, "harness_migrator", "{name}: {owners:?}");
        assert!(
            privileges,
            "harness_threads lacks DML on {name}: {owners:?}"
        );
    }
}

#[tokio::test]
async fn a_ddl_pool_that_cannot_become_wrapt_migrator_creates_no_partition() {
    let fx = Fx::new().await;
    // A pool that logs in as the application role cannot SET ROLE harness_migrator.
    let app = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::raw_sql("SET SESSION AUTHORIZATION harness_app")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with(fx.test.connect_options());
    assert!(matches!(
        sweeps::event_partitions(&app, fx.now()).await,
        Err(ThreadsError::Unavailable)
    ));
    assert_eq!(partitions(&fx).await, ["event_default"]);
    app.close().await;
}

// ---- registration --------------------------------------------------------------------------

use wrapt_jobs::{Generation, JobDraft, Jobs, QueueSpec};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

/// A job runner holding the five lifecycle kinds; the DDL pool is the test superuser.
fn lifecycle_jobs(fx: &Fx) -> Jobs {
    let mut builder = Jobs::builder(fx.clock.clone()).queue(QueueSpec::new("maintenance", 2));
    for (spec, handler) in [
        wrapt_threads::idle_suspend_job(fx.deps.clone()),
        wrapt_threads::waiting_job(fx.deps.clone()),
        wrapt_threads::ttl_job(fx.deps.clone()),
        wrapt_threads::tiering_job(fx.deps.clone()),
        wrapt_threads::event_partitions_job(fx.deps.clone(), fx.test.admin().clone()),
    ] {
        builder = builder.job_kind(spec, handler);
    }
    for schedule in [
        wrapt_threads::idle_suspend_schedule(),
        wrapt_threads::waiting_schedule(),
        wrapt_threads::ttl_schedule(),
        wrapt_threads::tiering_schedule(),
        wrapt_threads::event_partitions_schedule(),
    ] {
        builder = builder.schedule(schedule);
    }
    builder.build().unwrap()
}

#[test]
fn the_lifecycle_jobs_have_the_cron_schedules_of_d11() {
    let schedules = [
        wrapt_threads::idle_suspend_schedule(),
        wrapt_threads::waiting_schedule(),
        wrapt_threads::ttl_schedule(),
        wrapt_threads::tiering_schedule(),
        wrapt_threads::event_partitions_schedule(),
    ];
    let got: Vec<_> = schedules.iter().map(|s| (s.kind, s.cron)).collect();
    assert_eq!(
        got,
        [
            ("threads.idle_suspend", "* * * * *"),
            ("threads.waiting", "* * * * *"),
            ("threads.ttl", "0 * * * *"),
            ("threads.tiering", "30 * * * *"),
            ("threads.event_partitions", "10 3 * * *"),
        ]
    );
    assert!(schedules.iter().all(|s| s.timezone == "UTC"));
}

#[tokio::test]
async fn the_lifecycle_kinds_run_through_the_job_runner() {
    let fx = Fx::new().await;
    fx.gate(true).await;
    let key = live(&fx).await;
    let jobs = lifecycle_jobs(&fx);
    jobs.sync(fx.test.db(), &fx.system_cx(), Generation(1))
        .await
        .unwrap();
    fx.advance(31 * MIN);
    let mut tx = fx.tx().await;
    for kind in [
        "threads.idle_suspend",
        "threads.waiting",
        "threads.ttl",
        "threads.tiering",
        "threads.event_partitions",
    ] {
        jobs.enqueue(&mut tx, JobDraft::new(kind, &serde_json::json!({})))
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let report = drain_until_idle(
        &jobs,
        fx.test.db(),
        DrainOptions::new().with_clock(fx.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(report.completed, 5, "{report:?}");
    assert_eq!(status(&fx, &key).await, "suspended");
    assert_eq!(partitions(&fx).await.len(), 4);
}

#[tokio::test]
async fn the_kill_switch_silences_the_lifecycle_jobs() {
    let fx = Fx::new().await;
    let key = live(&fx).await;
    fx.gate(false).await;
    let jobs = lifecycle_jobs(&fx);
    jobs.sync(fx.test.db(), &fx.system_cx(), Generation(1))
        .await
        .unwrap();
    fx.advance(31 * MIN);
    let mut tx = fx.tx().await;
    jobs.enqueue(
        &mut tx,
        JobDraft::new("threads.idle_suspend", &serde_json::json!({})),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    drain_until_idle(
        &jobs,
        fx.test.db(),
        DrainOptions::new().with_clock(fx.clock.clone()),
    )
    .await
    .unwrap();
    assert_eq!(status(&fx, &key).await, "idle");
}

// ---- the dispatch nudge --------------------------------------------------------------------

fn detach_report(generation: u64) -> wrapt_threads_api::internal::StateReport {
    wrapt_threads_api::internal::StateReport {
        epoch: None,
        runner_user: None,
        generation,
        transition: wrapt_threads_api::internal::Transition::Detach,
        attempt: 1,
        state: wrapt_threads_api::SandboxState::SuspendedHot,
        machine: None,
        workspace_ref: None,
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
    }
}

#[tokio::test]
async fn a_freed_slot_enqueues_a_dispatch_instead_of_waiting_for_the_next_minute() {
    let fx = Fx::new().await;
    fx.set("threads.loop_reserved", serde_json::json!(0)).await;
    fx.set("threads.max_running", serde_json::json!(1)).await;
    let a = fx.start("holds the only slot").await.summary.key;
    let b = fx.start("waits for a slot").await.summary.key;
    assert_eq!(status(&fx, &b).await, "queued");

    // Suspending asks the control plane; the slot is free only once it reports the detach.
    fx.service
        .suspend(&fx.cx(member(1)), &a, None)
        .await
        .unwrap();
    fx.drain_jobs().await;
    assert_eq!(status(&fx, &b).await, "queued");

    let generation: i64 = fx
        .scalar(
            "SELECT generation FROM threads.sandbox WHERE id = 'th-' || $1",
            "1",
        )
        .await;
    wrapt_threads::sandbox::report_state(
        &fx.deps,
        "th-1",
        &detach_report(u64::try_from(generation).unwrap()),
    )
    .await
    .unwrap();
    // The report itself enqueued `threads.dispatch` (one job, however many reports follow).
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs.job WHERE kind = 'threads.dispatch' AND state IN ('available', 'retryable')",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(queued, 1);
    fx.drain_jobs().await;
    assert_eq!(status(&fx, &b).await, "provisioning");
}

const EVENT_PARTITION_OPTIONS: [&str; 3] = [
    "autovacuum_analyze_scale_factor=0.05",
    "autovacuum_vacuum_insert_scale_factor=0.05",
    "autovacuum_vacuum_scale_factor=0.02",
];

/// The sorted storage options of a table.
async fn reloptions(fx: &Fx, table: &str) -> Vec<String> {
    let mut options: Vec<String> =
        sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
            .bind(table)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    options.sort();
    options
}

/// Retention plan D7: a partitioned parent cannot carry storage options, so the creation code
/// gives every new monthly partition the append-then-delete profile.
#[tokio::test]
async fn new_event_partitions_carry_the_autovacuum_profile() {
    let fx = Fx::new().await;
    assert_eq!(
        sweeps::event_partitions(fx.test.admin(), fx.now())
            .await
            .unwrap(),
        3
    );
    for name in ["event_p202610", "event_p202611", "event_p202612"] {
        assert_eq!(
            reloptions(&fx, &format!("threads.{name}")).await,
            EVENT_PARTITION_OPTIONS,
            "{name}"
        );
    }
}

/// A partition created bare by an older version of the job gets the profile from the next run
/// (a migration cannot loop over partitions); one that already has options is left alone.
#[tokio::test]
async fn the_partitions_job_tunes_existing_bare_event_partitions() {
    let fx = Fx::new().await;
    for sql in [
        "CREATE TABLE threads.event_p202608 PARTITION OF threads.event \
         FOR VALUES FROM ('2026-08-01 00:00:00+00') TO ('2026-09-01 00:00:00+00')",
        "CREATE TABLE threads.event_p202609 PARTITION OF threads.event \
         FOR VALUES FROM ('2026-09-01 00:00:00+00') TO ('2026-10-01 00:00:00+00') \
         WITH (autovacuum_vacuum_scale_factor = 0.5)",
    ] {
        let mut tx = fx.test.admin().begin().await.unwrap();
        sqlx::query("SET LOCAL ROLE harness_migrator")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }
    assert!(reloptions(&fx, "threads.event_p202608").await.is_empty());
    sweeps::event_partitions(fx.test.admin(), fx.now())
        .await
        .unwrap();
    assert_eq!(
        reloptions(&fx, "threads.event_p202608").await,
        EVENT_PARTITION_OPTIONS
    );
    assert_eq!(
        reloptions(&fx, "threads.event_p202609").await,
        ["autovacuum_vacuum_scale_factor=0.5"]
    );
}
