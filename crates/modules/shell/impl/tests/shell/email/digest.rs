//! The digest (plan SV8c G4): `shell.digest_sweep` decides each minute who is due, `shell.digest`
//! composes, freezes and sends one email per person and local date through the fake sender.
//! Tests that need a time of day set the fixture clock to exact instants; in October 2026 Berlin
//! is on CEST (UTC+2) until 2026-10-25 03:00 and on CET (UTC+1) after, New York on EDT (UTC-4).

use jiff::SignedDuration;
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;
use wrapt_events::Visibility;
use wrapt_jobs::JobDraft;
use wrapt_mail_api::{EmailMessage, codes};
use wrapt_shell::{
    DIGEST_CONTENT_BUDGET, DigestContent, ItemLine, effective_channels, fit_digest, freeze_title,
};
use wrapt_shell_api::{Channel, InboxClass};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

use crate::support::email::Scripted;
use crate::support::{
    DIG_ACTION, DIG_ACTION_B, DIG_ALERT, DIG_GROUP, DIG_MENTION, Entity, Fx, SUGGESTED, draft, user,
};

/// A Monday, before every digest time used below.
const MON_EARLY: &str = "2026-10-26T06:00:00Z";
const WEEKDAYS: [i64; 5] = [1, 2, 3, 4, 5];

// ---------------------------------------------------------------------------------- helpers

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

#[derive(Debug, sqlx::FromRow)]
struct Row {
    key: String,
    channel: String,
    status: String,
    reason: Option<String>,
    content_null: bool,
    item_ids: Vec<Uuid>,
    user_id: Uuid,
}

async fn rows(fx: &Fx) -> Vec<Row> {
    sqlx::query_as(
        "SELECT key, channel, status, reason, content IS NULL AS content_null, item_ids, user_id \
         FROM shell.delivery WHERE channel = 'email_digest' ORDER BY created_at, key",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap()
}

async fn only_row(fx: &Fx) -> Row {
    let mut all = rows(fx).await;
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

fn key(n: u128, date: &str) -> String {
    format!("shell.digest:{}:{date}", user(n).as_uuid())
}

async fn enqueue(fx: &Fx, kind: &str) {
    let mut tx = wrapt_db::Tx::begin(&fx.deps.db, wrapt_shell::SCHEMA, &fx.system_ctx())
        .await
        .unwrap();
    fx.jobs
        .enqueue(&mut tx, JobDraft::new(kind, &serde_json::json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn drain(fx: &Fx) {
    drain_until_idle(&fx.jobs, &fx.deps.db, DrainOptions::new())
        .await
        .unwrap();
}

/// Runs one sweep at the current clock and everything it enqueues.
async fn sweep(fx: &Fx) {
    enqueue(fx, "shell.digest_sweep").await;
    drain(fx).await;
}

async fn sweep_at(fx: &Fx, at: &str) {
    fx.clock.set(ts(at));
    sweep(fx).await;
}

/// Runs the jobs, advancing the fake clock through backoffs.
async fn run_through(fx: &Fx) {
    drain_until_idle(
        &fx.jobs,
        &fx.deps.db,
        DrainOptions::new().with_clock(fx.clock.clone()),
    )
    .await
    .unwrap();
}

async fn set_prefs(fx: &Fx, n: u128, zone: &str, digest_time: &str, days: &[i64]) {
    sqlx::query(
        "INSERT INTO shell.user_pref (user_id, time_zone, working_days, digest_time, updated_at) \
         VALUES ($1, $2, $3, $4::time, now()) \
         ON CONFLICT (user_id) DO UPDATE SET time_zone = $2, working_days = $3, \
         digest_time = $4::time",
    )
    .bind(user(n).as_uuid())
    .bind(zone)
    .bind(days.to_vec())
    .bind(digest_time)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn set_digest_time(fx: &Fx, n: u128, digest_time: &str) {
    sqlx::query("UPDATE shell.user_pref SET digest_time = $2::time WHERE user_id = $1")
        .bind(user(n).as_uuid())
        .bind(digest_time)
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

/// Raises an item for user `n` and moves the clock one minute on, so creation order is exact.
async fn raise(fx: &Fx, n: u128, ty: &str, subject: Option<&Entity>, title: &str) -> Uuid {
    let id = crate::support::raise_for(fx, n, ty, subject, title)
        .await
        .parse()
        .unwrap();
    fx.clock.advance(SignedDuration::from_mins(1));
    id
}

async fn raise_group(fx: &Fx, n: u128, subject: &Entity, title: &str, group: &str) -> Uuid {
    let mut d = draft(DIG_GROUP, &[user(n)], Some(subject), title);
    d.group_vars = [("g".to_owned(), group.to_owned())].into();
    let svc = wrapt_shell::inbox_service(fx.deps.clone());
    let out = svc.raise(&fx.system_ctx(), d).await.unwrap();
    fx.clock.advance(SignedDuration::from_mins(1));
    out.raised[0].item_id.to_string().parse().unwrap()
}

async fn set_state(fx: &Fx, item: Uuid, state: &str) {
    sqlx::query("UPDATE shell.inbox_item SET state = $2 WHERE id = $1")
        .bind(item)
        .bind(state)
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

fn recipients(fx: &Fx) -> Vec<String> {
    fx.mail
        .delivered()
        .iter()
        .map(|m| m.to.address().to_owned())
        .collect()
}

fn html_of(message: &EmailMessage) -> String {
    message.html.as_ref().unwrap().as_str().to_owned()
}

fn pos(text: &str, needle: &str) -> usize {
    text.find(needle)
        .unwrap_or_else(|| panic!("`{needle}` not in {text:?}"))
}

/// A Berlin user with the default digest time, an org subject and one open action item.
async fn simple_world() -> Fx {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let s = fx.entity("T-205").await;
    raise(&fx, 2, DIG_ACTION, Some(&s), "Review the plan").await;
    fx
}

// ----------------------------------------------------------------------------------- test 1

#[tokio::test]
async fn the_digest_lists_open_needs_action_and_unseen_mentions_in_the_tab_orders() {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let s = fx.entity("T-205").await;
    let s7 = fx.entity("T-7").await;
    let plan = raise(
        &fx,
        2,
        DIG_ACTION,
        Some(&s),
        "Plan <script>alert(1)</script> & co",
    )
    .await;
    let disk = raise(&fx, 2, DIG_ALERT, Some(&s), "Disk \"full\"").await;
    let mention = raise(&fx, 2, DIG_MENTION, Some(&s7), "Ada mentioned you").await;
    let seen = raise(&fx, 2, DIG_MENTION, Some(&s7), "Seen mention").await;
    mark_seen(&fx, seen).await;
    let done = raise(&fx, 2, DIG_ACTION, Some(&s), "Done item").await;
    set_state(&fx, done, "done").await;
    raise(&fx, 2, SUGGESTED, Some(&s), "Not for the digest").await;

    sweep_at(&fx, "2026-10-26T07:30:00Z").await;

    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    let m = &sent[0];
    assert_eq!(m.to.address(), "user2@wrapt.example");
    assert_eq!(m.template, "shell.digest");
    assert_eq!(m.subject, "Wrapt digest: 2 need action, 1 mentions");
    assert_eq!(m.idempotency_key, key(2, "2026-10-26"));
    // Needs action: severity first (the alert, though older items exist), then the rest.
    assert!(pos(&m.text, "Disk \"full\"") < pos(&m.text, "Plan <script>"));
    assert!(pos(&m.text, "Needs action") < pos(&m.text, "Mentions"));
    assert!(pos(&m.text, "Disk") < pos(&m.text, "Mentions"));
    assert!(pos(&m.text, "Mentions") < pos(&m.text, "Ada mentioned you"));
    for absent in ["Done item", "Seen mention", "Not for the digest"] {
        assert!(!m.text.contains(absent), "{absent}");
    }
    assert!(m.text.contains("https://wrapt.example/r/tx:T-205"));
    assert!(m.text.contains("https://wrapt.example/r/tx:T-7"));
    let html = html_of(m);
    assert!(html.contains("Plan &lt;script&gt;alert(1)&lt;/script&gt; &amp; co"));
    assert!(!html.contains("<script>"));
    assert!(html.contains("href=\"https://wrapt.example/r/tx:T-205\""));
    assert!(
        m.text
            .contains("/settings/notifications?channel=email_digest")
    );

    let row = only_row(&fx).await;
    assert_eq!(row.key, key(2, "2026-10-26"));
    assert_eq!(row.channel, "email_digest");
    assert_eq!((row.status.as_str(), row.reason.as_deref()), ("sent", None));
    assert!(row.content_null);
    assert_eq!(row.user_id, user(2).as_uuid());
    let mut ids = row.item_ids.clone();
    ids.sort();
    let mut want = vec![plan, disk, mention];
    want.sort();
    assert_eq!(ids, want);
}

#[tokio::test]
async fn a_grouped_pair_shows_once_and_mentions_are_newest_first() {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let s = fx.entity("T-205").await;
    raise_group(&fx, 2, &s, "Group one", "a").await;
    let two = raise_group(&fx, 2, &s, "Group two", "a").await;
    let newest = raise(&fx, 2, DIG_MENTION, Some(&s), "Newest mention").await;

    sweep_at(&fx, "2026-10-26T07:30:00Z").await;

    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].subject, "Wrapt digest: 0 need action, 2 mentions");
    assert!(!sent[0].text.contains("Group one"));
    assert!(pos(&sent[0].text, "Newest mention") < pos(&sent[0].text, "Group two"));
    let mut ids = only_row(&fx).await.item_ids;
    ids.sort();
    let mut want = vec![two, newest];
    want.sort();
    assert_eq!(ids, want);
}

#[tokio::test]
async fn needs_action_is_ordered_by_due_date_after_severity() {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let s = fx.entity("T-205").await;
    raise(&fx, 2, DIG_ACTION, Some(&s), "No due date").await;
    for (title, due) in [
        ("Due late", "2026-11-20T00:00:00Z"),
        ("Due soon", "2026-10-30T00:00:00Z"),
    ] {
        let mut d = draft(DIG_ACTION, &[user(2)], Some(&s), title);
        d.due_at = Some(ts(due));
        let svc = wrapt_shell::inbox_service(fx.deps.clone());
        svc.raise(&fx.system_ctx(), d).await.unwrap();
        fx.clock.advance(SignedDuration::from_mins(1));
    }
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    let text = &fx.mail.delivered()[0].text;
    assert!(pos(text, "Due soon") < pos(text, "Due late"));
    assert!(pos(text, "Due late") < pos(text, "No due date"));
}

// ----------------------------------------------------------------------------------- test 2

#[tokio::test]
async fn a_candidate_with_only_digest_off_items_is_skipped_as_empty_and_others_get_no_row() {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    set_prefs(&fx, 3, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let s = fx.entity("T-205").await;
    raise(&fx, 2, SUGGESTED, Some(&s), "Digest is off for this type").await;
    let seen = raise(&fx, 3, DIG_MENTION, Some(&s), "A seen mention").await;
    mark_seen(&fx, seen).await;
    let done = raise(&fx, 3, DIG_ACTION, Some(&s), "A done item").await;
    set_state(&fx, done, "done").await;

    sweep_at(&fx, "2026-10-26T07:30:00Z").await;

    assert!(fx.mail.calls().is_empty());
    let row = only_row(&fx).await;
    assert_eq!(row.key, key(2, "2026-10-26"));
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("skipped", Some("empty"))
    );
    assert!(row.content_null);
}

// ----------------------------------------------------------------------------------- test 3

#[tokio::test]
async fn each_person_gets_the_digest_at_their_own_local_time() {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    set_prefs(&fx, 3, "America/New_York", "08:30", &WEEKDAYS).await;
    let s = fx.entity("T-205").await;
    raise(&fx, 2, DIG_ACTION, Some(&s), "For Berlin").await;
    raise(&fx, 3, DIG_ACTION, Some(&s), "For New York").await;

    sweep_at(&fx, "2026-10-26T07:29:00Z").await;
    assert!(rows(&fx).await.is_empty(), "07:29 UTC is 08:29 in Berlin");
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    assert_eq!(recipients(&fx), ["user2@wrapt.example"]);
    sweep_at(&fx, "2026-10-26T12:29:00Z").await;
    assert_eq!(recipients(&fx).len(), 1, "nothing new at 12:29");
    sweep_at(&fx, "2026-10-26T12:30:00Z").await;
    assert_eq!(
        recipients(&fx),
        ["user2@wrapt.example", "user3@wrapt.example"]
    );
    assert_eq!(rows(&fx).await.len(), 2);
}

#[tokio::test]
async fn a_saturday_sends_nothing_with_monday_to_friday() {
    let fx = Fx::new().await;
    fx.clock.set(ts("2026-10-24T06:00:00Z"));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let s = fx.entity("T-205").await;
    raise(&fx, 2, DIG_ACTION, Some(&s), "Weekend").await;
    for at in [
        "2026-10-24T07:30:00Z",
        "2026-10-24T12:30:00Z",
        "2026-10-24T21:59:00Z",
        "2026-10-25T12:30:00Z",
    ] {
        sweep_at(&fx, at).await;
    }
    assert!(rows(&fx).await.is_empty());
    assert!(fx.mail.calls().is_empty());
}

#[tokio::test]
async fn a_custom_digest_time_and_working_days_are_respected() {
    let fx = Fx::new().await;
    fx.clock.set(ts("2026-10-24T06:00:00Z"));
    set_prefs(&fx, 2, "Europe/Berlin", "17:45", &[6, 7]).await;
    let s = fx.entity("T-205").await;
    raise(&fx, 2, DIG_ACTION, Some(&s), "Weekend work").await;
    // Saturday 17:45 CEST is 15:45 UTC.
    sweep_at(&fx, "2026-10-24T15:44:00Z").await;
    assert!(rows(&fx).await.is_empty());
    sweep_at(&fx, "2026-10-24T15:45:00Z").await;
    assert_eq!(fx.mail.delivered().len(), 1);
    // Monday is not a working day for this person.
    sweep_at(&fx, "2026-10-26T18:00:00Z").await;
    assert_eq!(rows(&fx).await.len(), 1);
    // Sunday is.
    sweep_at(&fx, "2026-10-25T17:45:00Z").await;
    assert_eq!(rows(&fx).await.len(), 2);
}

#[tokio::test]
async fn a_digest_time_changed_later_the_same_day_sends_nothing_new() {
    let fx = simple_world().await;
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    assert_eq!(fx.mail.delivered().len(), 1);
    set_digest_time(&fx, 2, "09:00").await;
    sweep_at(&fx, "2026-10-26T11:00:00Z").await;
    set_digest_time(&fx, 2, "07:00").await;
    sweep_at(&fx, "2026-10-26T11:01:00Z").await;
    assert_eq!(fx.mail.delivered().len(), 1);
    assert_eq!(rows(&fx).await.len(), 1);
}

#[tokio::test]
async fn a_missed_tick_is_caught_up_later_the_same_day() {
    let fx = simple_world().await;
    // The worker was down at 07:30; the first sweep after it runs at 11:00 UTC.
    sweep_at(&fx, "2026-10-26T11:00:00Z").await;
    assert_eq!(fx.mail.delivered().len(), 1);
    assert_eq!(only_row(&fx).await.key, key(2, "2026-10-26"));
}

// ----------------------------------------------------------------------------------- test 4

#[tokio::test]
async fn two_sweeps_in_one_minute_and_a_sweep_after_completion_send_one_digest() {
    let fx = simple_world().await;
    fx.clock.set(ts("2026-10-26T07:30:00Z"));
    enqueue(&fx, "shell.digest_sweep").await;
    enqueue(&fx, "shell.digest_sweep").await;
    drain(&fx).await;
    assert_eq!(fx.mail.delivered().len(), 1);
    sweep(&fx).await;
    sweep_at(&fx, "2026-10-26T07:31:00Z").await;
    assert_eq!(fx.mail.delivered().len(), 1);
    assert_eq!(rows(&fx).await.len(), 1);
}

#[tokio::test]
async fn a_digest_retried_after_a_transient_failure_is_sent_once() {
    let fx = simple_world().await;
    fx.mail.script([Scripted::Transient(codes::CONNECTION)]);
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    assert!(fx.mail.delivered().is_empty());
    assert_eq!(only_row(&fx).await.status, "pending");
    run_through(&fx).await;
    assert_eq!(fx.mail.delivered().len(), 1);
    assert_eq!(only_row(&fx).await.status, "sent");
    assert_eq!(fx.mail.calls().len(), 2);
    assert_eq!(
        fx.mail.calls()[0],
        fx.mail.calls()[1],
        "same key, same content"
    );
}

#[tokio::test]
async fn the_next_working_day_gets_a_new_digest() {
    let fx = simple_world().await;
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    sweep_at(&fx, "2026-10-27T07:30:00Z").await;
    assert_eq!(fx.mail.delivered().len(), 2);
    let keys: Vec<String> = rows(&fx).await.into_iter().map(|r| r.key).collect();
    assert_eq!(keys, [key(2, "2026-10-26"), key(2, "2026-10-27")]);
}

#[tokio::test]
async fn a_late_catch_up_digest_does_not_delay_the_next_morning() {
    let fx = simple_world().await;
    // Monday 23:00 in Berlin (CET) is 22:00 UTC.
    sweep_at(&fx, "2026-10-26T22:00:00Z").await;
    assert_eq!(fx.mail.delivered().len(), 1);
    sweep_at(&fx, "2026-10-27T07:30:00Z").await;
    assert_eq!(
        fx.mail.delivered().len(),
        2,
        "Tuesday 08:30 is not suppressed"
    );
}

#[tokio::test]
async fn a_digest_time_moved_earlier_applies_to_the_next_day() {
    let fx = simple_world().await;
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    set_digest_time(&fx, 2, "06:00").await;
    // Tuesday 06:00 CET is 05:00 UTC.
    sweep_at(&fx, "2026-10-27T04:59:00Z").await;
    assert_eq!(fx.mail.delivered().len(), 1);
    sweep_at(&fx, "2026-10-27T05:00:00Z").await;
    assert_eq!(fx.mail.delivered().len(), 2);
}

// ----------------------------------------------------------------------------------- test 5

#[tokio::test]
async fn an_item_the_recipient_can_no_longer_read_is_not_listed() {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let open = fx.entity("T-1").await;
    let closed = fx.entity("T-2").await;
    let readable = raise(&fx, 2, DIG_ACTION, Some(&open), "Readable item").await;
    raise(&fx, 2, DIG_ACTION, Some(&closed), "Secret item").await;
    fx.restrict(&closed, &[user(3)]).await;

    sweep_at(&fx, "2026-10-26T07:30:00Z").await;

    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].text.contains("Readable item"));
    assert!(!sent[0].text.contains("Secret item"));
    assert_eq!(sent[0].subject, "Wrapt digest: 1 need action, 0 mentions");
    assert_eq!(only_row(&fx).await.item_ids, vec![readable]);
}

#[tokio::test]
async fn the_digest_is_empty_when_its_only_item_became_unreadable() {
    let fx = simple_world().await;
    let s = fx.entity("T-1").await;
    // Replace the world's readable item by one on a subject the person cannot read.
    sqlx::query("DELETE FROM shell.inbox_item")
        .execute(fx.test.admin())
        .await
        .unwrap();
    raise(&fx, 2, DIG_ACTION, Some(&s), "Only item").await;
    fx.restrict(&s, &[user(3)]).await;
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    assert!(fx.mail.calls().is_empty());
    let row = only_row(&fx).await;
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("skipped", Some("empty"))
    );
}

#[tokio::test]
async fn a_data_class_subject_shows_the_module_and_never_the_title() {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let revenue = fx
        .entity_in(
            "mrr",
            "revenue",
            Visibility::Org,
            &[],
            Some(DataClass::Revenue),
        )
        .await;
    fx.grant(2, DataClass::Revenue).await;
    raise(
        &fx,
        2,
        DIG_ACTION,
        Some(&revenue),
        "Churn of Fictional Corp",
    )
    .await;
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].text.contains("An item in Revenue"));
    assert!(!sent[0].text.contains("Fictional Corp"));
    assert!(!html_of(&sent[0]).contains("Fictional Corp"));
}

// ----------------------------------------------------------------------------------- test 6

struct Frozen {
    fx: Fx,
    main: Entity,
    old: Entity,
}

/// 21 needs-action items: the oldest (type B, its own subject) is the omitted 21st. The first
/// attempt froze the digest and failed `Transient`; the job waits for its retry.
async fn after_transient_attempt() -> Frozen {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let main = fx.entity("T-205").await;
    let old = fx.entity("T-300").await;
    raise(&fx, 2, DIG_ACTION_B, Some(&old), "The omitted one").await;
    for i in 0..20 {
        raise(&fx, 2, DIG_ACTION, Some(&main), &format!("Listed {i}")).await;
    }
    fx.mail.script([Scripted::Transient(codes::CONNECTION)]);
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    let calls = fx.mail.calls();
    assert_eq!(calls.len(), 1, "the first attempt reached send");
    assert!(calls[0].text.contains("+1 more in your Inbox"));
    assert!(!calls[0].text.contains("The omitted one"));
    let row = only_row(&fx).await;
    assert_eq!(row.status, "pending");
    assert!(!row.content_null, "the content is frozen");
    assert_eq!(row.item_ids.len(), 21, "the omitted item is recorded too");
    Frozen { fx, main, old }
}

fn assert_stopped(row: &Row, reason: &str) {
    assert_eq!(
        (row.status.as_str(), row.reason.as_deref()),
        ("skipped", Some(reason))
    );
    assert!(row.content_null, "the frozen content is gone");
}

async fn assert_stops(c: &Frozen, reason: &str) {
    run_through(&c.fx).await;
    assert_eq!(c.fx.mail.calls().len(), 1, "no further send");
    assert!(c.fx.mail.delivered().is_empty());
    assert_stopped(&only_row(&c.fx).await, reason);
}

#[tokio::test]
async fn read_access_to_a_listed_item_revoked_stops_the_digest() {
    let c = after_transient_attempt().await;
    c.fx.restrict(&c.main, &[user(3)]).await;
    assert_stops(&c, "not_readable").await;
}

#[tokio::test]
async fn read_access_to_the_omitted_item_revoked_stops_the_digest() {
    let c = after_transient_attempt().await;
    c.fx.restrict(&c.old, &[user(3)]).await;
    assert_stops(&c, "not_readable").await;
}

#[tokio::test]
async fn an_omitted_item_deleted_stops_the_digest() {
    let c = after_transient_attempt().await;
    sqlx::query("DELETE FROM shell.inbox_item WHERE title = 'The omitted one'")
        .execute(c.fx.test.admin())
        .await
        .unwrap();
    assert_stops(&c, "gone").await;
}

#[tokio::test]
async fn opting_out_of_an_omitted_items_type_stops_the_digest() {
    let c = after_transient_attempt().await;
    set_pref(&c.fx, 2, DIG_ACTION_B, "email_digest", false).await;
    assert_stops(&c, "channel_off").await;
}

#[tokio::test]
async fn opting_out_of_a_listed_items_type_stops_the_digest() {
    let c = after_transient_attempt().await;
    set_pref(&c.fx, 2, DIG_ACTION, "email_digest", false).await;
    assert_stops(&c, "channel_off").await;
}

#[tokio::test]
async fn a_listed_subject_that_gained_a_data_class_stops_the_digest() {
    let c = after_transient_attempt().await;
    // Still readable by the recipient, so only the redaction rule can stop it.
    c.fx.grant(2, DataClass::Revenue).await;
    c.fx.set_data_class(&c.main, DataClass::Revenue).await;
    assert_stops(&c, "redaction_changed").await;
}

#[tokio::test]
async fn an_address_change_stops_the_digest() {
    let c = after_transient_attempt().await;
    sqlx::query("UPDATE identity.\"user\" SET email = 'moved2@wrapt.example' WHERE id = $1")
        .bind(user(2).as_uuid())
        .execute(c.fx.test.admin())
        .await
        .unwrap();
    assert_stops(&c, "address_changed").await;
}

#[tokio::test]
async fn a_suspended_recipient_stops_the_digest() {
    let c = after_transient_attempt().await;
    sqlx::query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(user(2).as_uuid())
        .execute(c.fx.test.admin())
        .await
        .unwrap();
    assert_stops(&c, "recipient_inactive").await;
}

#[tokio::test]
async fn a_listed_item_marked_done_does_not_change_or_stop_the_frozen_digest() {
    let c = after_transient_attempt().await;
    set_state(&c.fx, ids_of(&c).await, "done").await;
    run_through(&c.fx).await;
    let sent = c.fx.mail.delivered();
    assert_eq!(sent.len(), 1, "sent once");
    assert_eq!(
        sent[0],
        c.fx.mail.calls()[0],
        "the frozen content, unchanged"
    );
    assert_eq!(only_row(&c.fx).await.status, "sent");
}

async fn ids_of(c: &Frozen) -> Uuid {
    sqlx::query_scalar("SELECT id FROM shell.inbox_item WHERE title = 'Listed 0'")
        .fetch_one(c.fx.test.admin())
        .await
        .unwrap()
}

// ----------------------------------------------------------------------------------- test 7

#[tokio::test]
async fn twenty_rows_are_listed_and_the_rest_are_counted() {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let s = fx.entity("T-205").await;
    for i in 0..25 {
        raise(&fx, 2, DIG_ACTION, Some(&s), &format!("Item {i}")).await;
    }
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].subject, "Wrapt digest: 25 need action, 0 mentions");
    let listed = sent[0]
        .text
        .lines()
        .filter(|l| l.starts_with("- ") && l.contains("/r/tx:T-205"))
        .count();
    assert_eq!(listed, 20);
    assert!(
        sent[0]
            .text
            .contains("- +5 more in your Inbox (https://wrapt.example/inbox)")
    );
    // The newest are listed; the five oldest are counted.
    assert!(sent[0].text.contains("Item 24") && !sent[0].text.contains("Item 4\n"));
    assert_eq!(only_row(&fx).await.item_ids.len(), 25);
}

// ------------------------------------------------------------ the content CHECK (G2 test 4)

#[tokio::test]
async fn worst_case_digest_content_is_accepted_by_the_delivery_check() {
    let fx = Fx::new().await;
    let reference = format!("T-{}", "9".repeat(40));
    for (i, raw) in [
        "\u{1F600}".repeat(300),
        "\"".repeat(300),
        "\u{1b}".repeat(300),
    ]
    .into_iter()
    .enumerate()
    {
        let (title, _) = freeze_title(&raw, InboxClass::Mention, None);
        let line = |n: usize| ItemLine {
            item_id: Uuid::now_v7(),
            subject_id: Some(Uuid::now_v7()),
            type_id: format!("tasks.{}", "t".repeat(60 + n)),
            title: title.clone(),
            reference: Some(reference.clone()),
            redacted: false,
        };
        let mut content = DigestContent {
            to_address: format!("{}@wrapt.example", "a".repeat(64)),
            to_name: Some("N".repeat(100)),
            origin: "https://wrapt.example".to_owned(),
            needs_action: (0..20).map(line).collect(),
            needs_action_more: 980,
            needs_action_capped: true,
            mentions: (0..20).map(line).collect(),
            mentions_more: 980,
            mentions_capped: true,
        };
        fit_digest(&mut content, DIGEST_CONTENT_BUDGET);
        let value = serde_json::to_value(&content).unwrap();
        sqlx::query(
            "INSERT INTO shell.delivery (id, user_id, channel, key, item_ids, status, content, \
             created_at, updated_at) VALUES ($1, $2, 'email_digest', $3, '{}', 'pending', $4, $5, $5)",
        )
        .bind(Uuid::now_v7())
        .bind(user(2).as_uuid())
        .bind(format!("shell.digest:worst:{i}"))
        .bind(&value)
        .bind(fx.now())
        .execute(fx.test.admin())
        .await
        .unwrap_or_else(|e| panic!("variant {i}: {e}"));
        let stored: i32 = sqlx::query_scalar(
            "SELECT octet_length(content::text) FROM shell.delivery WHERE key = $1",
        )
        .bind(format!("shell.digest:worst:{i}"))
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        assert!(stored <= 262_144, "variant {i}: {stored} bytes");
    }
}

// ------------------------------------------------------------------------ default channels

#[tokio::test]
async fn a_user_without_preferences_gets_the_mention_type_in_the_digest() {
    let fx = Fx::comments().await;
    for ty in [
        "comments.mention",
        "comments.reply",
        "review.request",
        "review.apply_failed",
    ] {
        let channels = effective_channels(&fx.deps, user(4), ty).await.unwrap();
        assert!(
            channels.contains(&Channel::EmailDigest),
            "{ty}: {channels:?}"
        );
        assert!(channels.contains(&Channel::InApp));
    }
    let channels = effective_channels(&fx.deps, user(4), "comments.mention")
        .await
        .unwrap();
    assert_eq!(
        channels,
        [
            Channel::InApp,
            Channel::EmailImmediate,
            Channel::EmailDigest
        ]
    );
}

// ------------------------------------------------------------ PR review fixes

/// A frozen, unredacted digest whose listed item's subject is then merged (the real
/// `graph.entity.merged` path and the `comments.merged` consumer) into a readable entity that has
/// a data class must not be sent with the old title.
#[tokio::test]
async fn a_subject_merged_into_a_data_class_entity_stops_the_frozen_digest() {
    let fx = Fx::comments().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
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
    raise(&fx, 2, DIG_ACTION, Some(&loser), "Churn of Fictional Corp").await;
    fx.mail.script([Scripted::Transient(codes::CONNECTION)]);
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;
    assert_eq!(fx.mail.calls().len(), 1);
    assert!(fx.mail.calls()[0].text.contains("Fictional Corp"));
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

/// An open, unseen item of a type this build does not register is never listed, whatever the
/// person's preferences say about it.
#[tokio::test]
async fn items_of_unregistered_types_are_not_listed() {
    let fx = Fx::new().await;
    fx.clock.set(ts(MON_EARLY));
    set_prefs(&fx, 2, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    set_prefs(&fx, 3, "Europe/Berlin", "08:30", &WEEKDAYS).await;
    let s = fx.entity("T-205").await;
    let kept = raise(&fx, 2, DIG_ACTION, Some(&s), "Registered").await;
    let gone = raise(&fx, 2, DIG_ACTION, Some(&s), "Renamed away").await;
    let only = raise(&fx, 3, DIG_ACTION, Some(&s), "Only unregistered").await;
    for id in [gone, only] {
        sqlx::query("UPDATE shell.inbox_item SET type_id = 'tasks.removed' WHERE id = $1")
            .bind(id)
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
    sweep_at(&fx, "2026-10-26T07:30:00Z").await;

    let sent = fx.mail.delivered();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].to.address(), "user2@wrapt.example");
    assert!(sent[0].text.contains("Registered"));
    assert!(!sent[0].text.contains("Renamed away"));
    assert_eq!(sent[0].subject, "Wrapt digest: 1 need action, 0 mentions");
    let all = rows(&fx).await;
    let row2 = all.iter().find(|r| r.user_id == user(2).as_uuid()).unwrap();
    assert_eq!(row2.item_ids, vec![kept]);
    let row3 = all.iter().find(|r| r.user_id == user(3).as_uuid()).unwrap();
    assert_eq!(
        (row3.status.as_str(), row3.reason.as_deref()),
        ("skipped", Some("empty"))
    );
}
