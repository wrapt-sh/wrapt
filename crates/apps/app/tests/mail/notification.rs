//! Notification email through the composed app (SV8c G5): the immediate email and the
//! digest reach the lane's Mailpit, and a message the mail service abandoned during a
//! quiet-hours snooze is recovered under the next key generation (plan D8, G5 tests 3 and 4).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures_core::future::BoxFuture;
use serde_json::{Value, json};
use sqlx::Row as _;
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_http::HttpApp;
use wrapt_jobs::{Generation, JobDraft, JobState};
use wrapt_mail::testing::{Mailpit, fresh_recipient};
use wrapt_mail::{OutgoingEmail, Transport, TransportError, TransportReceipt};
use wrapt_mail_api::{EmailId, codes};
use wrapt_testkit::TestDb;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle, jobs_of_kind};

use crate::support::{
    MAYA, TOM, TestApp, app_pool, authenticate, body_json, config, grant_platform_roles, http_app,
    load_fixture_people, send, sign_in,
};

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

struct Browser {
    cookie: String,
    csrf: String,
}

async fn browser(t: &TestApp, app: &HttpApp, user: UserId) -> Browser {
    let cookie = sign_in(app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

async fn call(
    app: &HttpApp,
    br: &Browser,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, &br.cookie);
    if method != "GET" {
        b = b
            .header(header::ORIGIN, crate::support::APP_ORIGIN)
            .header("x-csrf-token", &br.csrf);
    }
    let req = match body {
        Some(json) => {
            let bytes = serde_json::to_vec(json).unwrap();
            b.header(header::CONTENT_TYPE, "application/json")
                .header(header::CONTENT_LENGTH, bytes.len())
                .body(Body::from(bytes))
                .unwrap()
        }
        None => b.body(Body::empty()).unwrap(),
    };
    let res = send(app, req, None).await;
    let status = res.status();
    (status, body_json(res).await)
}

/// The composed app on its own database, mail enabled, and a clock set to `now`.
async fn world(
    now: &str,
    smtp: Option<&Mailpit>,
    transport: Option<Arc<dyn Transport>>,
    clock: Arc<ManualClock>,
) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut settings: Vec<(&str, String)> = Vec::new();
    if let Some(mailpit) = smtp {
        let smtp = mailpit.smtp_config();
        settings.push(("WRAPT__MAIL__SMTP__HOST", smtp.host.clone()));
        settings.push(("WRAPT__MAIL__SMTP__PORT", smtp.port.to_string()));
        settings.push(("WRAPT__MAIL__SMTP__TLS", "none".to_owned()));
    }
    let refs: Vec<(&str, &str)> = settings.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let cfg = config(&test, &refs);
    assert!(cfg.is_development());
    clock.set(ts(now));
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let app = build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(app_pool(&test).await),
            clock: Some(dyn_clock),
            mail_transport: transport,
            ..Overrides::default()
        },
    )
    .await
    .unwrap();
    let t = TestApp { test, app, clock };
    let cx = Ctx::system("notification.test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    t.app
        .jobs
        .sync(t.test.db(), &cx, Generation(1))
        .await
        .unwrap();
    load_fixture_people(&t).await;
    t
}

/// Gives Tom the address `address`.
async fn readdress_tom(t: &TestApp, address: &str) {
    sqlx::query("UPDATE identity.\"user\" SET email = $2 WHERE id = $1")
        .bind(TOM.as_uuid())
        .bind(address)
        .execute(t.test.admin())
        .await
        .unwrap();
}

async fn drain_events(t: &TestApp) {
    let report = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert!(report.blocked.is_empty(), "{report:?}");
}

/// Maya creates a task and mentions Tom; the events are consumed. Returns Tom's one item.
async fn tom_is_mentioned(t: &TestApp, app: &HttpApp) -> Value {
    let maya = browser(t, app, MAYA).await;
    let (status, task) = call(
        app,
        &maya,
        "POST",
        "/api/v1/tasks",
        Some(&json!({"title": "Quarterly plan"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{task}");
    let (status, comment) = call(
        app,
        &maya,
        "POST",
        "/api/v1/comments",
        Some(&json!({"subject": "T-1", "body_md": "Look at this, @tom"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{comment}");
    drain_events(t).await;
    let tom = browser(t, app, TOM).await;
    let (status, list) = call(app, &tom, "GET", "/api/v1/inbox/items", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{list}");
    items[0].clone()
}

/// The Inbox stamps `created_at` with the database clock, not the app's, so the scheduled
/// email would be due 15 minutes after the real time. Pins the item to `at` and its
/// `shell.deliver` job to 15 minutes later, as a test with a manual clock needs.
async fn pin_item_time(t: &TestApp, item_id: &str, at: Timestamp) {
    let due = Timestamp::from_jiff(
        at.as_jiff()
            .checked_add(jiff::SignedDuration::from_mins(15))
            .unwrap(),
    );
    let item: uuid::Uuid = item_id.parse().unwrap();
    let moved = sqlx::query("UPDATE shell.inbox_item SET created_at = $2 WHERE id = $1")
        .bind(item)
        .bind(at)
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(moved.rows_affected(), 1);
    let moved = sqlx::query(
        "UPDATE jobs.job SET run_at = $2 WHERE kind = 'shell.deliver' AND args->>'item_id' = $1",
    )
    .bind(item_id)
    .bind(due)
    .execute(t.test.admin())
    .await
    .unwrap();
    assert_eq!(moved.rows_affected(), 1);
}

async fn set_prefs(t: &TestApp, zone: &str, quiet: Option<Value>) {
    sqlx::query(
        "INSERT INTO shell.user_pref (user_id, time_zone, quiet_hours, updated_at) \
         VALUES ($1, $2, $3, now()) \
         ON CONFLICT (user_id) DO UPDATE SET time_zone = $2, quiet_hours = $3",
    )
    .bind(TOM.as_uuid())
    .bind(zone)
    .bind(quiet)
    .execute(t.test.admin())
    .await
    .unwrap();
}

async fn drain_jobs(t: &TestApp, advance: bool) -> wrapt_testkit::jobs::DrainReport {
    let mut opts = DrainOptions::new().with_guard(Arc::new(t.app.actor_guard()));
    if advance {
        opts = opts.with_clock(t.clock.clone());
    }
    drain_until_idle(&t.app.jobs, t.test.db(), opts)
        .await
        .unwrap()
}

/// The statuses of all deliveries, with their reasons in the failure message.
async fn assert_deliveries(t: &TestApp, expected: &[&str]) {
    let rows: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT channel, status, reason FROM shell.delivery ORDER BY created_at")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    let statuses: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    assert_eq!(statuses, expected, "{rows:?}");
}

fn subject_ref(item: &Value) -> String {
    item["subject"]["ref"]
        .as_str()
        .or_else(|| item["subject_ref"].as_str())
        .unwrap_or_else(|| panic!("no subject ref in {item}"))
        .to_owned()
}

#[tokio::test]
async fn a_mention_is_emailed_fifteen_minutes_later_to_the_lane_mailpit() {
    let Some(mailpit) =
        Mailpit::require("a_mention_is_emailed_fifteen_minutes_later_to_the_lane_mailpit")
    else {
        return;
    };
    let clock = wrapt_testkit::manual_clock();
    let t = world("2026-10-20T13:06:11Z", Some(&mailpit), None, clock).await;
    let address = fresh_recipient();
    let app = http_app(&t);
    let item = tom_is_mentioned(&t, &app).await;
    // After the sign-ins: the development sign-in re-seeds the user's address.
    readdress_tom(&t, &address).await;
    let title = item["title"].as_str().unwrap().to_owned();
    let reference = subject_ref(&item);

    let created = t.clock.now();
    pin_item_time(&t, item["id"].as_str().unwrap(), created).await;
    // Nothing is sent before the 15 minutes are over.
    let early = drain_jobs(&t, false).await;
    assert!(early.by_kind.is_empty(), "{early:?}");
    assert_deliveries(&t, &["pending"]).await;
    assert!(mailpit.search_to(&address).await.is_empty());
    let report = drain_jobs(&t, true).await;
    assert_eq!(report.by_kind.get("shell.deliver"), Some(&1), "{report:?}");
    assert_eq!(report.discarded, 0, "{report:?}");
    assert_eq!(
        t.clock.now().as_jiff().duration_since(created.as_jiff()),
        jiff::SignedDuration::from_mins(15),
        "the clock advanced to the job's run_at"
    );

    assert_deliveries(&t, &["sent"]).await;
    let messages = mailpit
        .wait_for_to(&address, 1, Duration::from_secs(5))
        .await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].subject.contains(&title), "{messages:?}");
    let message = mailpit.message(&messages[0].id).await;
    assert!(
        message.text.contains(&format!("/r/{reference}")),
        "{}",
        message.text
    );
    assert!(
        message
            .text
            .contains("/settings/notifications?type=comments.mention&channel=email_immediate"),
        "{}",
        message.text
    );
    // nothing more arrives: the delivery is final
    let status: String = sqlx::query_scalar("SELECT status FROM shell.delivery")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "sent");
}

#[tokio::test]
async fn the_digest_reaches_the_lane_mailpit_at_the_users_digest_time() {
    let Some(mailpit) =
        Mailpit::require("the_digest_reaches_the_lane_mailpit_at_the_users_digest_time")
    else {
        return;
    };
    let clock = wrapt_testkit::manual_clock();
    // Tuesday 2026-10-20, 15:06 in Berlin.
    let t = world("2026-10-20T13:06:11Z", Some(&mailpit), None, clock).await;
    let address = fresh_recipient();
    set_prefs(&t, "Europe/Berlin", None).await;
    // Only the digest: the immediate email is switched off for the mention.
    sqlx::query(
        "INSERT INTO shell.notification_pref (user_id, type_or_class, channel, enabled) \
         VALUES ($1, 'comments.mention', 'email_immediate', false)",
    )
    .bind(TOM.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    let app = http_app(&t);
    let item = tom_is_mentioned(&t, &app).await;
    // After the sign-ins: the development sign-in re-seeds the user's address.
    readdress_tom(&t, &address).await;
    let title = item["title"].as_str().unwrap().to_owned();
    let reference = subject_ref(&item);

    // Wednesday 08:30 in Berlin (CEST) is 06:30 UTC.
    t.clock.set(ts("2026-10-21T06:30:00Z"));
    let cx = Ctx::system("notification.test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_shell::SCHEMA, &cx)
        .await
        .unwrap();
    t.app
        .jobs
        .enqueue(&mut tx, JobDraft::new("shell.digest_sweep", &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = drain_jobs(&t, false).await;
    assert_eq!(
        report.by_kind.get("shell.digest_sweep"),
        Some(&1),
        "{report:?}"
    );
    assert_eq!(report.by_kind.get("shell.digest"), Some(&1), "{report:?}");

    let messages = mailpit
        .wait_for_to(&address, 1, Duration::from_secs(5))
        .await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].subject.starts_with("Wrapt digest: "),
        "{messages:?}"
    );
    let message = mailpit.message(&messages[0].id).await;
    assert!(message.text.contains(&title), "{}", message.text);
    assert!(
        message.text.contains(&format!("/r/{reference}")),
        "{}",
        message.text
    );
    assert!(
        message
            .text
            .contains("/settings/notifications?channel=email_digest"),
        "{}",
        message.text
    );
}

/// Fails every call before `healthy_from` with a transient error and records each call.
struct Flaky {
    clock: Arc<ManualClock>,
    healthy_from: Timestamp,
    calls: Mutex<Vec<(Timestamp, EmailId, bool)>>,
}

impl Transport for Flaky {
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>> {
        let now = self.clock.now();
        let ok = now >= self.healthy_from;
        self.calls.lock().unwrap().push((now, email.id, ok));
        Box::pin(std::future::ready(if ok {
            Ok(TransportReceipt {
                provider_message_id: Some("flaky-1".to_owned()),
            })
        } else {
            Err(TransportError::Transient {
                code: codes::CONNECTION,
                smtp_status: None,
            })
        }))
    }
}

async fn message_row(t: &TestApp, key: &str) -> Option<(String, Option<String>, Timestamp)> {
    sqlx::query(
        "SELECT status, last_error_code, updated_at FROM mail.message WHERE idempotency_key = $1",
    )
    .bind(key)
    .fetch_optional(t.test.admin())
    .await
    .unwrap()
    .map(|r| (r.get(0), r.get(1), r.get(2)))
}

#[tokio::test]
async fn a_message_abandoned_during_a_quiet_hours_snooze_is_recovered_under_the_next_key() {
    let clock = wrapt_testkit::manual_clock();
    let flaky = Arc::new(Flaky {
        clock: clock.clone(),
        healthy_from: ts("2026-10-25T03:42:00Z"),
        calls: Mutex::new(Vec::new()),
    });
    // The item is created at 02:45 UTC, so its email is due at 03:00 UTC = 05:00 CEST, the one
    // minute (05:00 to 05:01) outside the quiet hours.
    let t = world("2026-10-24T02:45:00Z", None, Some(flaky.clone()), clock).await;
    let address = fresh_recipient();
    set_prefs(
        &t,
        "Europe/Berlin",
        Some(json!({"start": "05:01", "end": "05:00"})),
    )
    .await;
    let app = http_app(&t);
    let item = tom_is_mentioned(&t, &app).await;
    // After the sign-ins: the development sign-in re-seeds the user's address.
    readdress_tom(&t, &address).await;
    let item_id = item["id"].as_str().unwrap().to_owned();
    pin_item_time(&t, &item_id, ts("2026-10-24T02:45:00Z")).await;
    let key = format!("shell.deliver:{item_id}:email_immediate");

    // Phase 1: the transport fails transiently while the job retries inside the one-minute
    // window; the first retry after 05:01 CEST snoozes until 05:00 CET the next day.
    t.clock.set(ts("2026-10-24T03:00:00Z"));
    let day_two = ts("2026-10-25T00:00:00Z");
    for _ in 0..20 {
        drain_jobs(&t, false).await;
        let jobs = jobs_of_kind(&t.app.jobs, t.test.db(), "shell.deliver")
            .await
            .unwrap();
        assert_eq!(jobs.len(), 1);
        if jobs[0].run_at >= day_two {
            assert_eq!(jobs[0].state, JobState::Available);
            assert_eq!(jobs[0].run_at, ts("2026-10-25T04:00:00Z"), "05:00 CET");
            break;
        }
        t.clock.set(jobs[0].run_at);
    }
    let jobs = jobs_of_kind(&t.app.jobs, t.test.db(), "shell.deliver")
        .await
        .unwrap();
    let failed: Vec<_> = flaky.calls.lock().unwrap().clone();
    assert!(!failed.is_empty(), "the transport was tried: {jobs:?}");
    for (at, _, ok) in &failed {
        assert!(!ok);
        assert!(
            *at >= ts("2026-10-24T03:00:00Z") && *at < ts("2026-10-24T03:01:00Z"),
            "{at}"
        );
    }
    let (status, code, last_attempt) = message_row(&t, &key).await.unwrap();
    assert_eq!(
        (status.as_str(), code.as_deref()),
        ("pending", Some("connection"))
    );
    assert!(last_attempt < ts("2026-10-24T03:01:00Z"));
    let original = failed[0].1;
    assert!(failed.iter().all(|(_, id, _)| *id == original));

    // Phase 2: mail's purge, 24 h 40 min after the last attempt, abandons the pending message.
    t.clock.set(ts("2026-10-25T03:41:00Z"));
    let cx = Ctx::system("notification.test", t.clock.clone());
    let cutoff = Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24 * 90))
            .unwrap(),
    );
    let purged = t.app.platform.mail.core().sweep(&cx, cutoff).await.unwrap();
    assert_eq!((purged.deleted, purged.abandoned), (0, 1));
    assert_eq!(
        message_row(&t, &key).await.unwrap().1.as_deref(),
        Some("abandoned")
    );

    // Phase 3: the snoozed job wakes at 04:00 UTC, gets `abandoned` and bumps the generation.
    // Its retry backoff (5 s * 2^attempt, at least 64 s from the fourth attempt) falls after
    // 05:01 CET, back inside the quiet hours, so the `:g1` send happens at the next 05:00.
    let report = drain_jobs(&t, true).await;
    assert_eq!(report.discarded, 0, "{report:?}");
    assert_eq!(report.by_kind.get("shell.deliver"), Some(&1), "{report:?}");
    let (status, code, _) = message_row(&t, &key).await.unwrap();
    assert_eq!(
        (status.as_str(), code.as_deref()),
        ("failed", Some("abandoned"))
    );
    let (status, code, _) = message_row(&t, &format!("{key}:g1")).await.unwrap();
    assert_eq!((status.as_str(), code), ("sent", None));
    let messages: i64 = sqlx::query_scalar("SELECT count(*) FROM mail.message")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(messages, 2, "the original and generation 1, nothing else");

    // Every transport call is accounted for: the failed ones on the original, one success.
    let calls = flaky.calls.lock().unwrap().clone();
    let successes: Vec<_> = calls.iter().filter(|c| c.2).collect();
    assert_eq!(successes.len(), 1, "{calls:?}");
    assert_eq!(calls.len(), failed.len() + 1, "{calls:?}");
    assert_ne!(successes[0].1, original);
    assert!(successes[0].0 >= ts("2026-10-25T04:00:00Z"));

    let row = sqlx::query(
        "SELECT status, mail_generation, content IS NULL, email_id::text FROM shell.delivery \
         WHERE key = $1",
    )
    .bind(&key)
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>(0), "sent");
    assert_eq!(row.get::<i64, _>(1), 1);
    assert!(row.get::<bool, _>(2));
    let g1_id: String =
        sqlx::query_scalar("SELECT id::text FROM mail.message WHERE idempotency_key = $1")
            .bind(format!("{key}:g1"))
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(row.get::<Option<String>, _>(3), Some(g1_id));
}
