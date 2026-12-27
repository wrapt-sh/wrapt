//! The immediate email channel (plan SV8c G3): scheduled by the `shell.email` consumer on
//! `inbox.item.created`, sent by the `shell.deliver` job through the fake sender, which behaves
//! like SV4's service.

use std::collections::HashMap;
use std::time::Duration;

use jiff::SignedDuration;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;
use wrapt_events::Visibility;
use wrapt_jobs::{JobDraft, JobState};
use wrapt_mail_api::{EmailMessage, codes};
use wrapt_shell::inbox_service;
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle, jobs_of_kind};

use crate::support::email::Scripted;
use crate::support::http::Api;
use crate::support::{
    EV_MAILED, Entity, Fx, MAILED, MAILED_B, MAILED_NOISY, Payload, draft, raise_for, user,
};

const DELIVER: &str = "shell.deliver";
const PREFS: &str = "/api/v1/me/preferences";
/// The plan's delay (D4), spelled out so the test does not depend on the constant under test.
const FIFTEEN: SignedDuration = SignedDuration::from_mins(15);

// ---------------------------------------------------------------------------------- helpers

fn plus(ts: Timestamp, d: SignedDuration) -> Timestamp {
    Timestamp::from_jiff(ts.as_jiff().checked_add(d).unwrap())
}

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn key(item: Uuid) -> String {
    format!("shell.deliver:{item}:email_immediate")
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    key: String,
    channel: String,
    status: String,
    reason: Option<String>,
    content_null: bool,
    email_id: Option<Uuid>,
    provider_id: Option<String>,
    mail_generation: i64,
    item_ids: Vec<Uuid>,
    user_id: Uuid,
    sent_at: Option<Timestamp>,
}

async fn rows(fx: &Fx) -> Vec<Row> {
    sqlx::query_as(
        "SELECT key, channel, status, reason, content IS NULL AS content_null, email_id, \
         provider_id, mail_generation, item_ids, user_id, sent_at \
         FROM shell.delivery ORDER BY created_at, key",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn row_of(fx: &Fx, item: Uuid) -> Row {
    rows(fx)
        .await
        .into_iter()
        .find(|r| r.key == key(item))
        .unwrap_or_else(|| panic!("no delivery row for {item}"))
}

async fn only_row(fx: &Fx) -> Row {
    let mut all = rows(fx).await;
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

async fn deliver_jobs(fx: &Fx) -> Vec<wrapt_jobs::JobRow> {
    jobs_of_kind(&fx.jobs, &fx.deps.db, DELIVER).await.unwrap()
}

async fn run(fx: &Fx) -> DrainReport {
    drain_until_idle(&fx.jobs, &fx.deps.db, DrainOptions::new())
        .await
        .unwrap()
}

/// Runs the jobs, advancing the fake clock through backoffs and snoozes.
async fn run_through(fx: &Fx) -> DrainReport {
    drain_until_idle(
        &fx.jobs,
        &fx.deps.db,
        DrainOptions::new().with_clock(fx.clock.clone()),
    )
    .await
    .unwrap()
}

async fn item_created(fx: &Fx, item: Uuid) -> Timestamp {
    sqlx::query_scalar("SELECT created_at FROM shell.inbox_item WHERE id = $1")
        .bind(item)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn set_state(fx: &Fx, item: Uuid, state: &str, reason: Option<&str>) {
    sqlx::query(
        "UPDATE shell.inbox_item SET state = $2, resolved_reason = $3, updated_at = $4 \
         WHERE id = $1",
    )
    .bind(item)
    .bind(state)
    .bind(reason)
    .bind(fx.now())
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn mark_seen(fx: &Fx, item: Uuid) {
    let now = fx.now();
    sqlx::query("UPDATE shell.inbox_item SET seen_at = $2 WHERE id = $1")
        .bind(item)
        .bind(now)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn set_pref(fx: &Fx, n: u128, type_or_class: &str, channel: &str, enabled: bool) {
    sqlx::query(
        "INSERT INTO shell.notification_pref (user_id, type_or_class, channel, enabled) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (user_id, type_or_class, channel) DO UPDATE SET enabled = $4",
    )
    .bind(user(n).as_uuid())
    .bind(type_or_class)
    .bind(channel)
    .bind(enabled)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn set_quiet(fx: &Fx, n: u128, zone: &str, start: &str, end: &str) {
    sqlx::query(
        "INSERT INTO shell.user_pref (user_id, time_zone, quiet_hours, updated_at) \
         VALUES ($1, $2, $3, now()) \
         ON CONFLICT (user_id) DO UPDATE SET time_zone = $2, quiet_hours = $3",
    )
    .bind(user(n).as_uuid())
    .bind(zone)
    .bind(json!({"start": start, "end": end}))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn raise_item(fx: &Fx, n: u128, subject: &Entity, title: &str) -> Uuid {
    raise_for(fx, n, MAILED, Some(subject), title)
        .await
        .parse()
        .unwrap()
}

/// A world with one item for user 2 about a readable subject, its event consumed (so the job is
/// scheduled) and nothing sent.
struct Case {
    fx: Fx,
    subject: Entity,
    item: Uuid,
}

async fn case() -> Case {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    let item = raise_item(&fx, 2, &subject, "Review the plan").await;
    fx.drain().await;
    Case { fx, subject, item }
}

fn advance(fx: &Fx, d: SignedDuration) {
    fx.clock.advance(d);
}

/// The first attempt of the only job: freezes the content and fails `Transient`; the job waits
/// for its retry (the clock is not advanced). Returns the case.
async fn after_transient_attempt() -> Case {
    let c = case().await;
    c.fx.mail.script([Scripted::Transient(codes::CONNECTION)]);
    advance(&c.fx, FIFTEEN);
    run(&c.fx).await;
    assert_eq!(c.fx.mail.calls().len(), 1, "the first attempt reached send");
    let row = only_row(&c.fx).await;
    assert_eq!(row.status, "pending");
    assert!(!row.content_null, "the content is frozen");
    c
}

async fn finish_retry(c: &Case) {
    run_through(&c.fx).await;
}

fn link_in(message: &EmailMessage, label: &str) -> String {
    message
        .text
        .lines()
        .find_map(|l| l.strip_prefix(label))
        .unwrap_or_else(|| panic!("no `{label}` line in {:?}", message.text))
        .to_owned()
}

// ----------------------------------------------------------------------------------- test 1

#[tokio::test]
async fn an_unseen_item_is_emailed_fifteen_minutes_after_it_was_created() {
    let c = case().await;
    let fx = &c.fx;
    // The manual clock is days away from the database's time, so a deadline taken from the
    // event's database timestamp would not equal the item's created_at plus 15 minutes.
    let created = item_created(fx, c.item).await;
    assert_eq!(created, fx.now());
    let jobs = deliver_jobs(fx).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].queue, "mail");
    assert_eq!(jobs[0].state, JobState::Available);
    assert_eq!(jobs[0].run_at, plus(created, FIFTEEN));
    assert_eq!(jobs[0].unique_key.as_deref(), Some(key(c.item).as_str()));
    assert_eq!(
        jobs[0].args,
        json!({"item_id": c.item.to_string(), "channel": "email_immediate"})
    );
    let row = only_row(fx).await;
    assert_eq!(row.key, key(c.item));
    assert_eq!(row.channel, "email_immediate");
    assert_eq!(row.status, "pending");
    assert_eq!(row.item_ids, vec![c.item]);
    assert_eq!(row.user_id, user(2).as_uuid());

    run(fx).await;
    assert!(fx.mail.calls().is_empty(), "nothing is sent at creation");
    advance(fx, SignedDuration::from_mins(14));
    run(fx).await;
    assert!(fx.mail.calls().is_empty(), "nothing at 14 minutes");
    advance(fx, SignedDuration::from_mins(1));
    run(fx).await;

    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to.address(), "user2@wrapt.example");
    assert_eq!(sent[0].subject, "Review the plan");
    assert_eq!(sent[0].idempotency_key, key(c.item));
    assert_eq!(sent[0].template, "shell.notification");
    assert!(sent[0].text.contains("https://wrapt.example/r/tx:T-205"));
    let row = only_row(fx).await;
    assert_eq!(row.status, "sent");
    assert!(row.email_id.is_some());
    assert!(row.provider_id.is_some());
    assert_eq!(row.sent_at, Some(fx.now()));
    assert!(row.content_null);
    assert_eq!(row.reason, None);
    assert_eq!(deliver_jobs(fx).await[0].state, JobState::Completed);
}

#[tokio::test]
async fn a_describer_item_is_due_fifteen_minutes_after_its_source_event() {
    let fx = Fx::new().await;
    let db_now: Timestamp = sqlx::query_scalar("SELECT now()")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    fx.clock.set(db_now);
    let subject = fx.entity("T-9").await;
    fx.emit(
        EV_MAILED,
        &subject,
        &Payload::to(&[user(2)], "Mentioned you"),
    )
    .await;
    // The consumers run ten minutes after the source event.
    advance(&fx, SignedDuration::from_mins(10));
    fx.drain().await;

    let item = fx.items_of(2).await.remove(0).id;
    let created = item_created(&fx, item).await;
    let jobs = deliver_jobs(&fx).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].run_at, plus(created, FIFTEEN));
    let wait = jobs[0].run_at.as_jiff().duration_since(fx.now().as_jiff());
    assert!(
        wait >= SignedDuration::from_mins(5) && wait < SignedDuration::from_mins(6),
        "due about 5 minutes after the item appeared, not 15: {wait}"
    );
    run(&fx).await;
    assert!(fx.mail.calls().is_empty());
    advance(&fx, wait);
    run(&fx).await;
    assert_eq!(fx.mail.delivered().len(), 1);
}

#[tokio::test]
async fn a_late_email_consumer_enqueues_a_job_that_is_due_at_once() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    let item = raise_item(&fx, 2, &subject, "Late consumer").await;
    let created = item_created(&fx, item).await;
    advance(&fx, SignedDuration::from_mins(20));
    fx.drain().await;
    let jobs = deliver_jobs(&fx).await;
    assert_eq!(
        jobs[0].run_at,
        plus(created, FIFTEEN),
        "a deadline already past"
    );
    run(&fx).await;
    assert_eq!(fx.mail.delivered().len(), 1, "sent on the next drain");
}

// ----------------------------------------------------------------------------------- test 2

#[tokio::test]
async fn a_seen_done_snoozed_or_resolved_item_is_not_emailed() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    let seen = raise_item(&fx, 2, &subject, "seen").await;
    let done = raise_item(&fx, 2, &subject, "done").await;
    let snoozed = raise_item(&fx, 2, &subject, "snoozed").await;
    let resolved = raise_item(&fx, 2, &subject, "resolved").await;
    fx.drain().await;
    mark_seen(&fx, seen).await;
    set_state(&fx, done, "done", None).await;
    let until = fx.in_hours(5);
    sqlx::query("UPDATE shell.inbox_item SET state = 'snoozed', snoozed_until = $2 WHERE id = $1")
        .bind(snoozed)
        .bind(until)
        .execute(fx.test.admin())
        .await
        .unwrap();
    set_state(&fx, resolved, "resolved", Some("condition_cleared")).await;
    advance(&fx, FIFTEEN);
    run(&fx).await;

    assert!(fx.mail.calls().is_empty());
    for (item, reason) in [
        (seen, "seen"),
        (done, "not_open"),
        (snoozed, "not_open"),
        (resolved, "not_open"),
    ] {
        let row = row_of(&fx, item).await;
        assert_eq!(
            (row.status.as_str(), row.reason.as_deref()),
            ("skipped", Some(reason)),
            "{item}"
        );
        assert!(row.content_null);
    }
}

// ----------------------------------------------------------------------------------- test 3

async fn quiet_world() -> (Fx, Uuid) {
    let fx = Fx::new().await;
    set_quiet(&fx, 2, "Europe/Berlin", "22:00", "07:00").await;
    // 21:50 in Berlin (CEST, UTC+2)
    fx.clock.set(ts("2026-10-20T19:50:00Z"));
    let subject = fx.entity("T-205").await;
    let item = raise_item(&fx, 2, &subject, "Late evening").await;
    fx.drain().await;
    assert_eq!(
        deliver_jobs(&fx).await[0].run_at,
        ts("2026-10-20T20:05:00Z")
    );
    // 22:05 local: inside the quiet hours
    fx.clock.set(ts("2026-10-20T20:05:00Z"));
    run(&fx).await;
    (fx, item)
}

#[tokio::test]
async fn quiet_hours_defer_the_email_to_their_end_without_using_an_attempt() {
    let (fx, _item) = quiet_world().await;
    assert!(fx.mail.calls().is_empty());
    let jobs = deliver_jobs(&fx).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, JobState::Available);
    // 07:00 the next day in Berlin
    assert_eq!(jobs[0].run_at, ts("2026-10-21T05:00:00Z"));
    assert_eq!(jobs[0].attempt, 0, "a snooze uses no attempt");
    let row = only_row(&fx).await;
    assert_eq!(row.status, "pending");
    assert!(row.content_null, "nothing was frozen");

    fx.clock.set(ts("2026-10-21T04:59:00Z"));
    run(&fx).await;
    assert!(fx.mail.calls().is_empty());
    fx.clock.set(ts("2026-10-21T05:00:00Z"));
    run(&fx).await;
    assert_eq!(fx.mail.delivered().len(), 1);
    assert_eq!(only_row(&fx).await.status, "sent");
}

#[tokio::test]
async fn an_item_seen_during_quiet_hours_is_not_emailed_afterwards() {
    let (fx, item) = quiet_world().await;
    mark_seen(&fx, item).await;
    fx.clock.set(ts("2026-10-21T05:00:00Z"));
    run(&fx).await;
    assert!(fx.mail.calls().is_empty());
    let row = only_row(&fx).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("skipped", Some("seen"))
    );
}

// ----------------------------------------------------------------------------------- test 4

#[tokio::test]
async fn a_transient_failure_then_success_sends_one_email_in_two_attempts() {
    let c = after_transient_attempt().await;
    finish_retry(&c).await;
    let fx = &c.fx;
    assert_eq!(fx.mail.delivered().len(), 1);
    let calls = fx.mail.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1], "the same message under the same key");
    let jobs = deliver_jobs(fx).await;
    assert_eq!(jobs[0].state, JobState::Completed);
    assert_eq!(jobs[0].attempt, 2);
    assert_eq!(only_row(fx).await.status, "sent");
}

async fn put_back_to_pending(fx: &Fx) {
    sqlx::query(
        "UPDATE shell.delivery SET status = 'pending', reason = NULL, sent_at = NULL, \
         finished_at = NULL",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn rerun_job(fx: &Fx, item: Uuid) {
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.system_ctx())
        .await
        .unwrap();
    fx.jobs
        .enqueue(
            &mut tx,
            JobDraft::new(
                DELIVER,
                &json!({"item_id": item.to_string(), "channel": "email_immediate"}),
            ),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    run(fx).await;
}

#[tokio::test]
async fn a_crash_before_recording_gives_no_second_delivery() {
    let c = case().await;
    let fx = &c.fx;
    advance(fx, FIFTEEN);
    run(fx).await;
    assert_eq!(fx.mail.delivered().len(), 1);
    put_back_to_pending(fx).await;
    rerun_job(fx, c.item).await;
    assert_eq!(fx.mail.delivered().len(), 1, "no second delivery");
    let row = only_row(fx).await;
    assert_eq!(row.status, "sent");
    assert!(row.email_id.is_some());
}

#[tokio::test]
async fn a_title_changed_through_the_dedupe_key_between_attempts_keeps_the_frozen_title() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    let svc = inbox_service(fx.deps.clone());
    let mut first = draft(MAILED, &[user(2)], Some(&subject), "Old title");
    first.dedupe_key = Some("k1".to_owned());
    svc.raise(&fx.system_ctx(), first).await.unwrap();
    fx.drain().await;
    fx.mail.script([Scripted::Transient(codes::CONNECTION)]);
    advance(&fx, FIFTEEN);
    run(&fx).await;
    assert_eq!(fx.mail.calls().len(), 1);

    let mut second = draft(MAILED, &[user(2)], Some(&subject), "New title");
    second.dedupe_key = Some("k1".to_owned());
    svc.raise(&fx.system_ctx(), second).await.unwrap();
    assert_eq!(
        fx.items_of(2).await[0].title,
        "New title",
        "the item changed"
    );
    fx.drain().await;
    run_through(&fx).await;

    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].subject, "Old title", "the frozen title");
    let row = only_row(&fx).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("sent", None),
        "not content_changed"
    );
    assert_eq!(fx.mail.calls().len(), 2);
}

#[tokio::test]
async fn replaying_the_creation_event_schedules_one_row_and_one_job() {
    let c = case().await;
    c.fx.replay("shell.email").await;
    assert_eq!(rows(&c.fx).await.len(), 1);
    assert_eq!(deliver_jobs(&c.fx).await.len(), 1);
    advance(&c.fx, FIFTEEN);
    run(&c.fx).await;
    c.fx.replay("shell.email").await;
    assert_eq!(rows(&c.fx).await.len(), 1);
    assert_eq!(
        deliver_jobs(&c.fx).await.len(),
        1,
        "no second job after the send"
    );
    run(&c.fx).await;
    assert_eq!(c.fx.mail.delivered().len(), 1);
}

// ----------------------------------------------------------------------------------- test 5

#[tokio::test]
async fn preferences_decide_whether_an_email_is_scheduled() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    // user 2: the type is off; user 3: the class is off; user 4: the class is off but the type
    // is on; user 5: scheduled, then turned off.
    set_pref(&fx, 2, MAILED, "email_immediate", false).await;
    set_pref(&fx, 3, "action_item", "email_immediate", false).await;
    set_pref(&fx, 4, "action_item", "email_immediate", false).await;
    set_pref(&fx, 4, MAILED, "email_immediate", true).await;
    let mut items = HashMap::new();
    for n in 2..=5u128 {
        items.insert(n, raise_item(&fx, n, &subject, &format!("for {n}")).await);
    }
    fx.drain().await;
    let keys: Vec<String> = rows(&fx).await.into_iter().map(|r| r.key).collect();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert!(keys.contains(&key(items[&4])));
    assert!(keys.contains(&key(items[&5])));
    assert_eq!(deliver_jobs(&fx).await.len(), 2);

    set_pref(&fx, 5, MAILED, "email_immediate", false).await;
    advance(&fx, FIFTEEN);
    run(&fx).await;
    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to.address(), "user4@wrapt.example");
    let row = row_of(&fx, items[&5]).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("skipped", Some("channel_off"))
    );
}

// ----------------------------------------------------------------------------------- test 6

#[tokio::test]
async fn a_recipient_who_lost_read_access_is_not_emailed() {
    let c = case().await;
    c.fx.restrict(&c.subject, &[user(3)]).await;
    advance(&c.fx, FIFTEEN);
    run(&c.fx).await;
    assert!(c.fx.mail.calls().is_empty());
    let row = only_row(&c.fx).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("skipped", Some("not_readable"))
    );
}

#[tokio::test]
async fn an_overflow_item_whose_folded_subjects_became_unreadable_is_not_emailed() {
    let fx = Fx::new().await;
    let svc = inbox_service(fx.deps.clone());
    let mut subjects = Vec::new();
    for i in 0..4 {
        let s = fx.entity(&format!("n{i}")).await;
        svc.raise(
            &fx.system_ctx(),
            draft(MAILED_NOISY, &[user(2)], Some(&s), &format!("noise {i}")),
        )
        .await
        .unwrap();
        subjects.push(s);
    }
    let items = fx.items_of(2).await;
    assert_eq!(items.len(), 3, "two items and the overflow item");
    let overflow = items.iter().find(|i| i.overflow).unwrap().id;
    fx.drain().await;
    assert_eq!(rows(&fx).await.len(), 3, "overflow items are items too");
    // Every folded occurrence (subjects 2 and 3) becomes unreadable; the first two items stay.
    for s in &subjects[2..] {
        fx.restrict(s, &[user(3)]).await;
    }
    advance(&fx, FIFTEEN);
    run(&fx).await;
    assert_eq!(fx.mail.delivered().len(), 2);
    let row = row_of(&fx, overflow).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("skipped", Some("not_readable"))
    );
}

#[tokio::test]
async fn a_suspended_recipient_is_not_emailed() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    let item = raise_item(&fx, 3, &subject, "for a suspended user").await;
    fx.drain().await;
    sqlx::query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(user(3).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    advance(&fx, FIFTEEN);
    run(&fx).await;
    assert!(fx.mail.calls().is_empty());
    let row = row_of(&fx, item).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("skipped", Some("recipient_inactive"))
    );
}

#[tokio::test]
async fn a_data_class_subject_shows_the_module_and_never_the_title() {
    let fx = Fx::new().await;
    let subject = fx
        .entity_in(
            "mrr",
            "revenue",
            Visibility::Org,
            &[],
            Some(DataClass::Revenue),
        )
        .await;
    fx.grant(2, DataClass::Revenue).await;
    let item = raise_item(&fx, 2, &subject, "Churn of Fictional Corp").await;
    fx.drain().await;
    advance(&fx, FIFTEEN);
    run(&fx).await;
    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].subject, "An item in Revenue");
    assert!(sent[0].text.contains("An item in Revenue"));
    assert!(!sent[0].text.contains("Fictional Corp"));
    assert!(!format!("{:?}", sent[0].html.as_ref().unwrap().as_str()).contains("Fictional Corp"));
    assert_eq!(row_of(&fx, item).await.status, "sent");
}

// ----------------------------------------------------------------------------------- test 7

fn assert_stopped(row: &Row, reason: &str) {
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("skipped", Some(reason))
    );
    assert!(row.content_null, "the frozen content is gone");
}

#[tokio::test]
async fn read_access_revoked_after_a_failed_attempt_stops_the_email() {
    let c = after_transient_attempt().await;
    c.fx.restrict(&c.subject, &[user(3)]).await;
    finish_retry(&c).await;
    assert_eq!(c.fx.mail.calls().len(), 1, "no further send");
    assert_stopped(&only_row(&c.fx).await, "not_readable");
}

#[tokio::test]
async fn an_opt_out_after_a_failed_attempt_stops_the_email() {
    let c = after_transient_attempt().await;
    set_pref(&c.fx, 2, MAILED, "email_immediate", false).await;
    finish_retry(&c).await;
    assert_eq!(c.fx.mail.calls().len(), 1);
    assert_stopped(&only_row(&c.fx).await, "channel_off");
}

#[tokio::test]
async fn a_subject_that_gained_a_data_class_after_a_failed_attempt_stops_the_email() {
    let c = after_transient_attempt().await;
    // Still readable by the recipient, so only the redaction rule can stop it.
    c.fx.grant(2, DataClass::Revenue).await;
    c.fx.set_data_class(&c.subject, DataClass::Revenue).await;
    finish_retry(&c).await;
    assert_eq!(c.fx.mail.calls().len(), 1);
    assert_stopped(&only_row(&c.fx).await, "redaction_changed");
}

#[tokio::test]
async fn an_address_change_after_a_failed_attempt_stops_the_email() {
    let c = after_transient_attempt().await;
    sqlx::query("UPDATE identity.\"user\" SET email = 'moved2@wrapt.example' WHERE id = $1")
        .bind(user(2).as_uuid())
        .execute(c.fx.test.admin())
        .await
        .unwrap();
    finish_retry(&c).await;
    assert_eq!(c.fx.mail.calls().len(), 1);
    assert_stopped(&only_row(&c.fx).await, "address_changed");
}

#[tokio::test]
async fn a_benign_change_after_a_failed_attempt_still_sends_the_frozen_content_once() {
    let c = after_transient_attempt().await;
    sqlx::query("UPDATE shell.inbox_item SET title = 'A better title' WHERE id = $1")
        .bind(c.item)
        .execute(c.fx.test.admin())
        .await
        .unwrap();
    finish_retry(&c).await;
    let sent = c.fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].subject, "Review the plan");
    assert_eq!(only_row(&c.fx).await.status, "sent");
}

// ----------------------------------------------------------------------------------- test 8

async fn scripted(result: Scripted) -> Case {
    let c = case().await;
    c.fx.mail.script([result]);
    advance(&c.fx, FIFTEEN);
    c
}

#[tokio::test]
async fn a_rejected_message_fails_without_a_retry() {
    let c = scripted(Scripted::Rejected(codes::SMTP_REJECTED)).await;
    let report = run(&c.fx).await;
    assert_eq!(report.retried, 0);
    assert_eq!(c.fx.mail.calls().len(), 1);
    let row = only_row(&c.fx).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("failed", Some("rejected"))
    );
    assert!(row.content_null);
    assert_eq!(deliver_jobs(&c.fx).await[0].state, JobState::Completed);
}

#[tokio::test]
async fn an_in_flight_attempt_snoozes_the_job_without_using_an_attempt() {
    let c = scripted(Scripted::InFlight(Duration::from_secs(30))).await;
    let report = run(&c.fx).await;
    assert_eq!(report.snoozed, 1);
    let jobs = deliver_jobs(&c.fx).await;
    assert_eq!(
        jobs[0].run_at,
        plus(c.fx.now(), SignedDuration::from_secs(30))
    );
    assert_eq!(jobs[0].attempt, 0);
    assert_eq!(only_row(&c.fx).await.status, "pending");
    advance(&c.fx, SignedDuration::from_secs(30));
    run(&c.fx).await;
    assert_eq!(c.fx.mail.delivered().len(), 1);
    assert_eq!(only_row(&c.fx).await.status, "sent");
}

#[tokio::test]
async fn disabled_mail_skips_the_delivery() {
    let c = scripted(Scripted::Disabled).await;
    let report = run(&c.fx).await;
    assert_eq!(report.retried, 0);
    let row = only_row(&c.fx).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("skipped", Some("mail_disabled"))
    );
    assert!(row.content_null);
}

#[tokio::test]
async fn a_transient_failure_on_the_last_attempt_records_gave_up() {
    let c = case().await;
    c.fx.mail
        .script(vec![Scripted::Transient(codes::CONNECTION); 12]);
    advance(&c.fx, FIFTEEN);
    run_through(&c.fx).await;
    assert_eq!(c.fx.mail.calls().len(), 12);
    let row = only_row(&c.fx).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("failed", Some("gave_up"))
    );
    assert!(row.content_null);
}

#[tokio::test]
async fn a_key_reused_with_other_content_fails_as_content_changed() {
    let c = after_transient_attempt().await;
    sqlx::query(
        "UPDATE shell.delivery SET content = jsonb_set(content, '{item,title}', '\"Tampered\"')",
    )
    .execute(c.fx.test.admin())
    .await
    .unwrap();
    finish_retry(&c).await;
    assert!(c.fx.mail.delivered().is_empty());
    let row = only_row(&c.fx).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("failed", Some("content_changed"))
    );
    assert!(row.content_null);
}

#[tokio::test]
async fn a_message_abandoned_by_mail_is_sent_under_the_next_generation_key() {
    let c = after_transient_attempt().await;
    let fx = &c.fx;
    fx.mail.abandon(&key(c.item));
    finish_retry(&c).await;
    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].idempotency_key, format!("{}:g1", key(c.item)));
    let row = only_row(fx).await;
    assert_eq!(row.status, "sent");
    assert_eq!(row.mail_generation, 1);
    assert_eq!(row.key, key(c.item), "the delivery key itself is unchanged");
}

// ----------------------------------------------------------------------------------- test 9

#[tokio::test]
async fn the_per_type_link_in_the_email_stops_the_next_email_of_that_type() {
    let c = case().await;
    let fx = &c.fx;
    advance(fx, FIFTEEN);
    run(fx).await;
    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    let url = link_in(&sent[0], "Stop emails like this: ");
    assert!(
        url.starts_with("https://wrapt.example/settings/notifications?"),
        "{url}"
    );
    let query = url.split_once('?').unwrap().1;
    let params: HashMap<String, String> = form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    assert_eq!(params["type"], MAILED);
    assert_eq!(params["channel"], "email_immediate");

    // The settings screen applies the link's parameters as this patch.
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    let reply = api
        .call_with(
            "u2-session",
            "PATCH",
            PREFS,
            PREFS,
            Some(json!({"notifications": {params["type"].clone(): {params["channel"].clone(): false}}})),
            "application/merge-patch+json",
            &[],
        )
        .await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);

    let again = raise_item(fx, 2, &c.subject, "Same type again").await;
    let other = raise_for(fx, 2, MAILED_B, Some(&c.subject), "Another type").await;
    fx.drain().await;
    let keys: Vec<String> = rows(fx).await.into_iter().map(|r| r.key).collect();
    assert!(!keys.contains(&key(again)), "the type is off now");
    assert!(
        keys.contains(&key(other.parse().unwrap())),
        "another type still schedules"
    );
    assert_eq!(keys.len(), 2);
}

// ---------------------------------------------------------------------------------- test 10

#[tokio::test]
async fn after_a_crash_the_retry_reuses_the_key_and_gets_the_recorded_delivery() {
    let c = case().await;
    let fx = &c.fx;
    advance(fx, FIFTEEN);
    run(fx).await;
    let first = only_row(fx).await;
    put_back_to_pending(fx).await;
    rerun_job(fx, c.item).await;
    let calls = fx.mail.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].idempotency_key, calls[1].idempotency_key);
    assert_eq!(calls[0], calls[1], "same key, same content");
    assert_eq!(fx.mail.delivered().len(), 1, "created: false, one delivery");
    let row = only_row(fx).await;
    assert_eq!(row.status, "sent");
    assert_eq!(row.email_id, first.email_id, "the recorded delivery");
}

#[tokio::test]
async fn an_accepted_but_unrecorded_send_is_retried_with_an_identical_message() {
    let c = case().await;
    let fx = &c.fx;
    fx.mail.script([Scripted::AcceptedThenTransient]);
    advance(fx, FIFTEEN);
    run_through(fx).await;
    let calls = fx.mail.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1], "the same key and an identical message");
    // SV4's acceptance-to-recording window is at least once: the transport saw it twice.
    assert_eq!(fx.mail.delivered().len(), 2);
    assert_eq!(only_row(fx).await.status, "sent");
}

// ---------------------------------------------------------------------------------- test 11

#[tokio::test]
async fn an_item_raised_by_an_agent_schedules_a_job_that_runs_as_the_system() {
    let fx = Fx::new().await;
    let subject = fx.entity("T-205").await;
    let svc = inbox_service(fx.deps.clone());
    let agent = fx.agent_ctx(1, "TH-1", &["tasks:read"]);
    let out = svc
        .raise(
            &agent,
            draft(MAILED, &[user(2)], Some(&subject), "From an agent"),
        )
        .await
        .unwrap();
    assert_eq!(out.raised.len(), 1);
    fx.drain().await;
    let jobs = deliver_jobs(&fx).await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].actor["type"], "system", "{:?}", jobs[0].actor);
    advance(&fx, FIFTEEN);
    run(&fx).await;
    assert_eq!(fx.mail.delivered().len(), 1);
}

// ----------------------------------------------------------------- PR review: entity merge

#[tokio::test]
async fn a_subject_merged_into_a_data_class_entity_stops_the_frozen_email() {
    let fx = Fx::comments().await;
    let loser = fx
        .entity_in("L-1", "shell", Visibility::Org, &[], None)
        .await;
    let winner = fx
        .entity_in(
            "W-1",
            "shell",
            Visibility::Org,
            &[],
            Some(DataClass::Revenue),
        )
        .await;
    fx.grant(2, DataClass::Revenue).await;
    raise_item(&fx, 2, &loser, "Churn of Fictional Corp").await;
    fx.drain().await;
    fx.mail.script([Scripted::Transient(codes::CONNECTION)]);
    advance(&fx, FIFTEEN);
    run(&fx).await;
    assert_eq!(fx.mail.calls().len(), 1);
    assert!(!only_row(&fx).await.content_null);

    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.system_ctx())
        .await
        .unwrap();
    fx.deps
        .graph
        .merge(&mut tx, loser.id, winner.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    fx.drain().await;
    run_through(&fx).await;

    assert_eq!(fx.mail.calls().len(), 1, "no further send");
    assert!(fx.mail.delivered().is_empty());
    assert_stopped(&only_row(&fx).await, "redaction_changed");
}
