//! Retention of the CRM bookkeeping tables (retention plan D1): `feed_event` and `web_day_asof`
//! (90 days, past the replay bound and with no outstanding Web delivery job) and
//! `match_decision` (365 days). The guard rows are replayed under the real feed.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_config::RetentionConfig;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_crm::retention_logs::{Report, purge_logs};
use wrapt_crm_api::{CompanyFact, FeedOutcome, SignalFeed};

use crate::support::{Fx, cmd, member};

const DOMAIN: &str = "kestrel-robotics.example";
/// The job kind of the Web module that carries company events into the CRM; the composition root
/// hands it to the retention job.
const WEB_KIND: &str = "web.company_signals";
/// The Web job that hands an identified visitor to the CRM intake; it dedupes through
/// `crm.feed_event` (part `web.intake`) too.
const INTAKE_KIND: &str = "web.crm_intake";
const DAY: i64 = 86_400;

fn at(fx: &Fx, when: &str) {
    fx.clock.set(when.parse().unwrap());
}

fn ago(fx: &Fx, days: i64) -> Timestamp {
    Timestamp::from_microsecond(fx.clock.now().as_microsecond() - days * DAY * 1_000_000).unwrap()
}

fn event(n: u128) -> Uuid {
    Uuid::from_u128(0x0193_1000_0000_7000_8000_0000_0000_0000 + n)
}

/// A company whose domain the web facts name, and the clock at 2026-11-02 12:00 UTC (a Monday).
async fn world() -> Fx {
    let fx = Fx::new().await;
    fx.service
        .create_company(
            &fx.cx(member(1)),
            cmd(json!({"name": "Kestrel Robotics", "website": DOMAIN, "deal": {}})),
        )
        .await
        .unwrap();
    at(&fx, "2026-11-02T12:00:00Z");
    fx
}

fn feed(fx: &Fx) -> std::sync::Arc<dyn SignalFeed> {
    wrapt_crm::signal_feed(fx.deps.clone())
}

fn web_day(id: Uuid, date: &str, as_of: &str) -> CompanyFact {
    cmd(json!({
        "kind": "web_day", "fact_id": {"event_id": id}, "company": {"domain": DOMAIN},
        "date": date, "people": 3, "pageviews": 9, "key_pages": ["/pricing"],
        "sources": ["identified"], "as_of": as_of,
    }))
}

/// Applies the fact with the clock at `when`, as the feed would on that day.
async fn apply_at(fx: &Fx, when: &str, fact: CompanyFact) -> FeedOutcome {
    let now = fx.clock.now();
    at(fx, when);
    let outcome = feed(fx).apply(&fx.system_cx(), fact).await.unwrap();
    fx.clock.set(now);
    outcome
}

async fn run(fx: &Fx, cfg: &RetentionConfig, kinds: &[&str]) -> Report {
    purge_logs(fx.test.db(), &fx.system_cx(), cfg, Some(&fx.jobs), kinds)
        .await
        .unwrap()
}

async fn feed_ids(fx: &Fx) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT event_id FROM crm.feed_event ORDER BY event_id")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

async fn asof_days(fx: &Fx) -> Vec<String> {
    sqlx::query_scalar("SELECT day::text FROM crm.web_day_asof ORDER BY day")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
}

async fn items(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM crm.timeline_item WHERE kind = 'web.day'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

/// Three web days applied 100, 89 and 1 days before the clock.
async fn three_days(fx: &Fx) {
    for (n, date, when) in [
        (1, "2026-07-25", "2026-07-25T12:00:00Z"),
        (2, "2026-08-04", "2026-08-05T12:00:00Z"),
        (3, "2026-11-01", "2026-11-01T12:00:00Z"),
    ] {
        let outcome = apply_at(fx, when, web_day(event(n), date, when)).await;
        assert_eq!(outcome, FeedOutcome::Applied);
    }
}

#[tokio::test]
async fn guard_rows_past_90_days_go_when_nothing_can_replay_them() {
    let fx = world().await;
    three_days(&fx).await;
    assert_eq!(feed_ids(&fx).await, [event(1), event(2), event(3)]);
    let report = run(&fx, &RetentionConfig::approved(), &[WEB_KIND]).await;
    assert_eq!(report.feed_event.deleted, 1, "{report:?}");
    assert_eq!(report.web_day_asof.deleted, 1, "{report:?}");
    assert!(!report.guard_held);
    assert_eq!(feed_ids(&fx).await, [event(2), event(3)]);
    assert_eq!(asof_days(&fx).await, ["2026-08-04", "2026-11-01"]);
    // The timeline items are the CRM's content and are not touched.
    assert_eq!(items(&fx).await, 3);
}

#[tokio::test]
async fn a_row_whose_event_can_still_replay_stays_and_the_replay_changes_nothing() {
    let fx = world().await;
    three_days(&fx).await;
    // A lagging consumer keeps the outbox partition of Monday 2026-07-27: the replay bound is
    // 2026-07-26 00:00, so the row of 2026-07-25 is out of the feed.
    let partition = wrapt_events::partitions::weekly_outbox("2026-07-27".parse().unwrap()).unwrap();
    as_migrator(&fx, &partition.sql).await;
    // A fourth row, 97 days old (past 90) but inside the retained range: stays.
    let retained = apply_at(
        &fx,
        "2026-07-28T12:00:00Z",
        web_day(event(4), "2026-07-28", "2026-07-28T12:00:00Z"),
    )
    .await;
    assert_eq!(retained, FeedOutcome::Applied);
    let before = items(&fx).await;
    let report = run(&fx, &RetentionConfig::approved(), &[WEB_KIND]).await;
    assert_eq!(report.feed_event.deleted, 1, "{report:?}");
    assert_eq!(report.web_day_asof.deleted, 1, "{report:?}");
    assert_eq!(feed_ids(&fx).await, [event(2), event(3), event(4)]);
    assert_eq!(
        asof_days(&fx).await,
        ["2026-07-28", "2026-08-04", "2026-11-01"]
    );
    // Replaying the retained event (and an older fact for its day) changes nothing.
    let cx = fx.system_cx();
    let again = feed(&fx)
        .apply(&cx, web_day(event(4), "2026-07-28", "2026-07-28T12:00:00Z"))
        .await
        .unwrap();
    assert_eq!(again, FeedOutcome::Duplicate);
    let older = feed(&fx)
        .apply(
            &cx,
            web_day(event(40), "2026-07-28", "2026-07-28T06:00:00Z"),
        )
        .await
        .unwrap();
    assert_eq!(older, FeedOutcome::Stale);
    assert_eq!(items(&fx).await, before);
    // Once the lagging partition is gone the retained range starts later and the row may go.
    sqlx::query("DROP TABLE events.outbox_p20260727")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let report = run(&fx, &RetentionConfig::approved(), &[WEB_KIND]).await;
    assert_eq!(report.feed_event.deleted, 1, "{report:?}");
    // (The stale replay recorded its own id today.)
    assert_eq!(feed_ids(&fx).await, [event(2), event(3), event(40)]);
}

async fn as_migrator(fx: &Fx, sql: &str) {
    let mut tx = fx.test.admin().begin().await.unwrap();
    sqlx::query("SET LOCAL ROLE harness_migrator")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn web_job(fx: &Fx, state: &str) -> Uuid {
    job_of(fx, WEB_KIND, state).await
}

async fn job_of(fx: &Fx, kind: &str, state: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO jobs.job (id, queue, kind, args, state, run_at, actor, correlation_id, \
           created_at, updated_at) \
         VALUES ($1, 'maintenance', $2, $3, $4, $5, '{}', $6, $5, $5)",
    )
    .bind(id)
    .bind(kind)
    .bind(json!({"event_id": event(1), "event_type": "web.company.visited"}))
    .bind(state)
    .bind(ago(fx, 120))
    .bind(Uuid::now_v7())
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

/// The delayed delivery of plan D1: the Web module copied the event into a durable job that
/// waits (for example while Web is off) for longer than the horizon, the outbox row is long gone,
/// and the job applies the fact once Web is back.
#[tokio::test]
async fn an_outstanding_web_delivery_job_holds_the_guard_rows() {
    let fx = world().await;
    three_days(&fx).await;
    for state in ["available", "running", "retryable"] {
        let job = web_job(&fx, state).await;
        let report = run(&fx, &RetentionConfig::approved(), &[WEB_KIND]).await;
        assert!(report.guard_held, "{state}: {report:?}");
        assert_eq!(report.feed_event.deleted + report.web_day_asof.deleted, 0);
        assert_eq!(feed_ids(&fx).await.len(), 3, "{state}");
        assert_eq!(asof_days(&fx).await.len(), 3, "{state}");
        // The delayed job now applies its (old) fact: still a duplicate, nothing restored.
        let delayed = feed(&fx)
            .apply(
                &fx.system_cx(),
                web_day(event(1), "2026-07-25", "2026-07-25T12:00:00Z"),
            )
            .await
            .unwrap();
        assert_eq!(delayed, FeedOutcome::Duplicate, "{state}");
        assert_eq!(items(&fx).await, 3);
        sqlx::query("DELETE FROM jobs.job WHERE id = $1")
            .bind(job)
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
    // Finished jobs and jobs of other kinds hold nothing.
    web_job(&fx, "completed").await;
    let other = job_of(&fx, "crm.hygiene", "available").await;
    let report = run(&fx, &RetentionConfig::approved(), &[WEB_KIND]).await;
    assert!(!report.guard_held, "{report:?}");
    assert_eq!(report.feed_event.deleted, 1);
    assert_eq!(report.web_day_asof.deleted, 1);
    let _ = other;
}

/// An identified-visitor intake that was applied but not acknowledged is redelivered from its
/// durable job; its receipt must survive while the job exists.
#[tokio::test]
async fn an_outstanding_intake_job_holds_the_guard_rows() {
    let fx = world().await;
    three_days(&fx).await;
    let kinds = [WEB_KIND, INTAKE_KIND];
    let job = job_of(&fx, INTAKE_KIND, "available").await;
    let report = run(&fx, &RetentionConfig::approved(), &kinds).await;
    assert!(report.guard_held, "{report:?}");
    assert_eq!(feed_ids(&fx).await.len(), 3);
    assert_eq!(asof_days(&fx).await.len(), 3);
    sqlx::query("DELETE FROM jobs.job WHERE id = $1")
        .bind(job)
        .execute(fx.test.admin())
        .await
        .unwrap();
    let report = run(&fx, &RetentionConfig::approved(), &kinds).await;
    assert!(!report.guard_held, "{report:?}");
    assert_eq!(report.feed_event.deleted, 1);
}

/// `Jobs::retry` requeues cancelled and discarded jobs, so they still guard their rows; the
/// retried delivery is a duplicate, not a second application.
#[tokio::test]
async fn a_cancelled_or_discarded_delivery_holds_the_guard_rows_until_retried() {
    let fx = world().await;
    three_days(&fx).await;
    for state in ["cancelled", "discarded"] {
        let job = web_job(&fx, state).await;
        let report = run(&fx, &RetentionConfig::approved(), &[WEB_KIND]).await;
        assert!(report.guard_held, "{state}: {report:?}");
        assert_eq!(feed_ids(&fx).await.len(), 3, "{state}");
        assert_eq!(asof_days(&fx).await.len(), 3, "{state}");
        fx.jobs
            .retry(
                fx.test.db(),
                &fx.system_cx(),
                wrapt_jobs::JobId::from_uuid(job),
            )
            .await
            .unwrap();
        let delayed = feed(&fx)
            .apply(
                &fx.system_cx(),
                web_day(event(1), "2026-07-25", "2026-07-25T12:00:00Z"),
            )
            .await
            .unwrap();
        assert_eq!(delayed, FeedOutcome::Duplicate, "{state}");
        assert_eq!(items(&fx).await, 3);
        sqlx::query("DELETE FROM jobs.job WHERE id = $1")
            .bind(job)
            .execute(fx.test.admin())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn without_a_jobs_handle_or_a_kind_the_guard_rows_are_left_alone() {
    let fx = world().await;
    three_days(&fx).await;
    let cfg = RetentionConfig::approved();
    let report = purge_logs(fx.test.db(), &fx.system_cx(), &cfg, None, &[WEB_KIND])
        .await
        .unwrap();
    assert!(report.guard_held, "{report:?}");
    assert_eq!(feed_ids(&fx).await.len(), 3);
    assert_eq!(asof_days(&fx).await.len(), 3);
}

#[tokio::test]
async fn an_unreadable_replay_bound_leaves_the_guard_rows_alone() {
    let fx = world().await;
    three_days(&fx).await;
    // A partition bound this code cannot read makes the bound unknown.
    as_migrator(
        &fx,
        "CREATE TABLE events.outbox_odd PARTITION OF events.outbox \
         FOR VALUES FROM (MINVALUE) TO ('2020-01-01 00:00:00+00')",
    )
    .await;
    let report = run(&fx, &RetentionConfig::approved(), &[WEB_KIND]).await;
    assert!(report.guard_held, "{report:?}");
    assert_eq!(feed_ids(&fx).await.len(), 3);
}

#[tokio::test]
async fn horizon_zero_keeps_every_table() {
    let fx = world().await;
    three_days(&fx).await;
    match_decision(&fx, "old@kestrel-robotics.example", 900).await;
    let cfg = RetentionConfig {
        crm_feed_event_days: 0,
        crm_web_day_asof_days: 0,
        crm_match_decision_days: 0,
        ..RetentionConfig::approved()
    };
    let report = run(&fx, &cfg, &[WEB_KIND]).await;
    assert!(report.feed_event.kept && report.web_day_asof.kept && report.match_decision.kept);
    assert_eq!(feed_ids(&fx).await.len(), 3);
    assert_eq!(asof_days(&fx).await.len(), 3);
    assert_eq!(decisions(&fx).await.len(), 1);
}

async fn match_decision(fx: &Fx, key: &str, days: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO crm.match_decision (id, subject_kind, subject_key, caller, caller_ref, \
           result_ref, rule, at) \
         VALUES ($1, 'email', $2, 'agent', NULL, NULL, 'exact_company_domain', $3)",
    )
    .bind(id)
    .bind(key)
    .bind(ago(fx, days))
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn decisions(fx: &Fx) -> Vec<String> {
    sqlx::query("SELECT subject_key FROM crm.match_decision ORDER BY subject_key")
        .fetch_all(fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<String, _>(0))
        .collect()
}

#[tokio::test]
async fn match_decisions_go_after_365_days_erased_ones_too() {
    let fx = world().await;
    match_decision(&fx, "a-old@kestrel-robotics.example", 366).await;
    match_decision(&fx, "b-recent@kestrel-robotics.example", 364).await;
    // An erased subject: the erase pseudonymised the key; the row is evidence of nothing.
    match_decision(&fx, "External participant", 500).await;
    match_decision(&fx, "c-new@kestrel-robotics.example", 1).await;
    let report = run(&fx, &RetentionConfig::approved(), &[WEB_KIND]).await;
    assert_eq!(report.match_decision.deleted, 2, "{report:?}");
    assert_eq!(
        decisions(&fx).await,
        [
            "b-recent@kestrel-robotics.example",
            "c-new@kestrel-robotics.example"
        ]
    );
}

#[tokio::test]
async fn a_match_decision_an_erasure_is_rewriting_is_skipped_not_waited_for() {
    let fx = world().await;
    let held = match_decision(&fx, "locked@kestrel-robotics.example", 400).await;
    match_decision(&fx, "free@kestrel-robotics.example", 400).await;
    // The erase pseudonymises a row inside its transaction: the purge passes over it.
    let mut tx = fx.test.admin().begin().await.unwrap();
    sqlx::query("UPDATE crm.match_decision SET subject_key = 'External participant' WHERE id = $1")
        .bind(held)
        .execute(&mut *tx)
        .await
        .unwrap();
    let report = run(&fx, &RetentionConfig::approved(), &[WEB_KIND]).await;
    assert_eq!(report.match_decision.deleted, 1, "{report:?}");
    tx.commit().await.unwrap();
    assert_eq!(decisions(&fx).await, ["External participant"]);
}
