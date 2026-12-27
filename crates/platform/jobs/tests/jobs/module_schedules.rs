//! The module schedule API (AG7 D2): dynamic schedules a module owns, upserted by name, read back
//! by owner and fired by the scheduler with `args.fire_at`. The manual clock decides every
//! scheduling question.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::sched::{SEnv, sched, senv, ts};
use support::system_cx;
use wrapt_jobs::{JobsError, Misfire, ModuleSchedule, Overlap, UpsertOutcome, next_fires};

const START: &str = "2026-06-10T09:00:30Z";

fn ms(name: &str, cron: &str) -> ModuleSchedule {
    ModuleSchedule {
        name: name.to_owned(),
        owner_module: "fx".to_owned(),
        owner_ref: "L-1".to_owned(),
        cron: cron.to_owned(),
        timezone: "UTC".to_owned(),
        kind: "fx.ok".to_owned(),
        args: json!({"loop": "L-1"}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Queue,
        enabled: true,
    }
}

async fn upsert(env: &SEnv, s: ModuleSchedule) -> Result<UpsertOutcome, JobsError> {
    env.jobs
        .module_schedules()
        .upsert(&env.db, &system_cx(env.clock.clone()), s)
        .await
}

async fn env() -> SEnv {
    senv(
        START,
        vec![sched(
            "fx.static",
            "0 3 * * *",
            "UTC",
            Misfire::RunOnce,
            Overlap::Skip,
        )],
    )
    .await
}

async fn raw(env: &SEnv, name: &str) -> (String, String, bool) {
    sqlx::query_as::<_, (String, String, bool)>(
        "SELECT source, cron, enabled FROM jobs.schedule WHERE name = $1",
    )
    .bind(name)
    .fetch_one(env.admin())
    .await
    .unwrap()
}

async fn updated_at(env: &SEnv, name: &str) -> wrapt_core::time::Timestamp {
    sqlx::query_scalar("SELECT updated_at FROM jobs.schedule WHERE name = $1")
        .bind(name)
        .fetch_one(env.admin())
        .await
        .unwrap()
}

fn invalid(r: Result<UpsertOutcome, JobsError>) -> String {
    match r {
        Err(JobsError::Invalid(m) | JobsError::UnknownKind(m) | JobsError::UnknownQueue(m)) => m,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn upsert_creates_a_dynamic_row_with_the_next_occurrence() {
    let env = env().await;
    let out = upsert(&env, ms("loop-trigger:a", "*/15 * * * *"))
        .await
        .unwrap();
    assert_eq!(out, UpsertOutcome::Created);
    assert_eq!(raw(&env, "loop-trigger:a").await.0, "dynamic");
    let row = env.state_of("loop-trigger:a").await;
    assert_eq!(row.next_run_at, ts("2026-06-10T09:15:00Z"));
    assert_eq!(row.next_fire_local, "2026-06-10T09:15:00");
    assert_eq!(row.actor["type"], "system");
}

#[tokio::test]
async fn a_second_identical_upsert_changes_nothing() {
    let env = env().await;
    upsert(&env, ms("loop-trigger:a", "*/15 * * * *"))
        .await
        .unwrap();
    let before = support::snapshot(env.admin(), "jobs.schedule").await;
    env.set_clock("2026-06-10T09:07:00Z");
    let out = upsert(&env, ms("loop-trigger:a", "*/15 * * * *"))
        .await
        .unwrap();
    assert_eq!(out, UpsertOutcome::Unchanged);
    assert_eq!(
        support::snapshot(env.admin(), "jobs.schedule").await,
        before
    );
}

#[tokio::test]
async fn a_changed_cron_or_zone_recomputes_the_next_occurrence_other_changes_do_not() {
    let env = env().await;
    upsert(&env, ms("loop-trigger:a", "*/15 * * * *"))
        .await
        .unwrap();
    env.set_clock("2026-06-10T09:07:00Z");

    // Args and misfire change; the position stays.
    let mut s = ms("loop-trigger:a", "*/15 * * * *");
    s.args = json!({"loop": "L-1", "v": 2});
    s.misfire = Misfire::RunOnce;
    assert_eq!(upsert(&env, s).await.unwrap(), UpsertOutcome::Updated);
    assert_eq!(
        env.state_of("loop-trigger:a").await.next_run_at,
        ts("2026-06-10T09:15:00Z")
    );

    // Cron changes: recomputed after now.
    let out = upsert(&env, ms("loop-trigger:a", "0 * * * *"))
        .await
        .unwrap();
    assert_eq!(out, UpsertOutcome::Updated);
    assert_eq!(
        env.state_of("loop-trigger:a").await.next_run_at,
        ts("2026-06-10T10:00:00Z")
    );

    // Zone changes: recomputed in the new zone (Kolkata is UTC+5:30).
    let mut s = ms("loop-trigger:a", "0 * * * *");
    s.timezone = "Asia/Kolkata".to_owned();
    upsert(&env, s).await.unwrap();
    assert_eq!(
        env.state_of("loop-trigger:a").await.next_run_at,
        ts("2026-06-10T09:30:00Z")
    );
}

#[tokio::test]
async fn disabling_keeps_the_position_and_enabling_again_computes_a_fresh_one() {
    let env = env().await;
    upsert(&env, ms("loop-trigger:a", "*/15 * * * *"))
        .await
        .unwrap();
    let mut off = ms("loop-trigger:a", "*/15 * * * *");
    off.enabled = false;
    upsert(&env, off).await.unwrap();
    assert!(!raw(&env, "loop-trigger:a").await.2);
    assert_eq!(
        env.state_of("loop-trigger:a").await.next_run_at,
        ts("2026-06-10T09:15:00Z")
    );

    // A disabled schedule never fires, however long the downtime.
    env.set_clock("2026-06-10T12:00:00Z");
    assert_eq!(env.scheduler().tick().await.unwrap().fired, 0);

    upsert(&env, ms("loop-trigger:a", "*/15 * * * *"))
        .await
        .unwrap();
    assert!(raw(&env, "loop-trigger:a").await.2);
    assert_eq!(
        env.state_of("loop-trigger:a").await.next_run_at,
        ts("2026-06-10T12:15:00Z")
    );
}

#[tokio::test]
async fn delete_removes_dynamic_rows_only() {
    let env = env().await;
    upsert(&env, ms("loop-trigger:a", "* * * * *"))
        .await
        .unwrap();
    let cx = system_cx(env.clock.clone());
    let api = env.jobs.module_schedules();
    assert!(api.delete(&env.db, &cx, "loop-trigger:a").await.unwrap());
    assert!(!api.delete(&env.db, &cx, "loop-trigger:a").await.unwrap());
    // The static schedule survives a delete by its name.
    assert!(!api.delete(&env.db, &cx, "fx.static").await.unwrap());
    assert_eq!(raw(&env, "fx.static").await.0, "static");
}

#[tokio::test]
async fn refusals() {
    let env = env().await;
    // A name a static schedule uses (a row exists).
    let m = invalid(upsert(&env, ms("fx.static", "* * * * *")).await);
    assert!(m.contains("static"), "{m}");
    // An unregistered kind, and a kind of another module.
    assert!(matches!(
        upsert(
            &env,
            ModuleSchedule {
                kind: "fx.nope".to_owned(),
                ..ms("d1", "* * * * *")
            }
        )
        .await,
        Err(JobsError::UnknownKind(_))
    ));
    let m = invalid(
        upsert(
            &env,
            ModuleSchedule {
                owner_module: "loops".to_owned(),
                ..ms("d2", "* * * * *")
            },
        )
        .await,
    );
    assert!(m.contains("loops."), "{m}");
    // An unknown queue.
    assert!(matches!(
        upsert(
            &env,
            ModuleSchedule {
                queue: Some("nope".to_owned()),
                ..ms("d3", "* * * * *")
            }
        )
        .await,
        Err(JobsError::UnknownQueue(_))
    ));
    // Bad cron, bad zone.
    invalid(upsert(&env, ms("d4", "* * * *")).await);
    invalid(
        upsert(
            &env,
            ModuleSchedule {
                timezone: "Mars/Base".to_owned(),
                ..ms("d5", "* * * * *")
            },
        )
        .await,
    );
    // Args that are not an object, or contain fire_at.
    invalid(
        upsert(
            &env,
            ModuleSchedule {
                args: json!([1]),
                ..ms("d6", "* * * * *")
            },
        )
        .await,
    );
    let m = invalid(
        upsert(
            &env,
            ModuleSchedule {
                args: json!({"fire_at": "x"}),
                ..ms("d7", "* * * * *")
            },
        )
        .await,
    );
    assert!(m.contains("fire_at"), "{m}");
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs.schedule WHERE source = 'dynamic'")
        .fetch_one(env.admin())
        .await
        .unwrap();
    assert_eq!(n, 0, "a refused upsert writes nothing");
}

#[tokio::test]
async fn the_same_name_updates_even_for_another_owner_ref() {
    let env = env().await;
    upsert(&env, ms("loop-trigger:a", "* * * * *"))
        .await
        .unwrap();
    let mut s = ms("loop-trigger:a", "* * * * *");
    s.owner_ref = "L-2".to_owned();
    assert_eq!(upsert(&env, s).await.unwrap(), UpsertOutcome::Updated);
    let api = env.jobs.module_schedules();
    let cx = system_cx(env.clock.clone());
    assert!(
        api.list_for_owner(&env.db, &cx, "L-1")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        api.list_for_owner(&env.db, &cx, "L-2").await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn list_for_owner_returns_that_owners_dynamic_rows_sorted_by_name() {
    let env = env().await;
    upsert(&env, ms("loop-trigger:b", "0 * * * *"))
        .await
        .unwrap();
    upsert(&env, ms("loop-trigger:a", "*/15 * * * *"))
        .await
        .unwrap();
    let mut other = ms("loop-trigger:c", "* * * * *");
    other.owner_ref = "L-2".to_owned();
    upsert(&env, other).await.unwrap();
    let rows = env
        .jobs
        .module_schedules()
        .list_for_owner(&env.db, &system_cx(env.clock.clone()), "L-1")
        .await
        .unwrap();
    let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["loop-trigger:a", "loop-trigger:b"]);
    let a = &rows[0];
    assert_eq!(
        (a.cron.as_str(), a.timezone.as_str()),
        ("*/15 * * * *", "UTC")
    );
    assert_eq!(a.kind, "fx.ok");
    assert_eq!(a.args, json!({"loop": "L-1"}));
    assert_eq!(a.misfire, Misfire::Skip);
    assert_eq!(a.overlap, Overlap::Queue);
    assert!(a.enabled);
    assert_eq!(a.next_run_at, ts("2026-06-10T09:15:00Z"));
}

#[tokio::test]
async fn the_scheduler_fires_a_dynamic_schedule_once_per_occurrence_with_fire_at() {
    let env = env().await;
    upsert(&env, ms("loop-trigger:a", "* * * * *"))
        .await
        .unwrap();
    for (clock, fire_at) in [
        ("2026-06-10T09:01:00Z", "2026-06-10T09:01:00Z"),
        ("2026-06-10T09:02:00Z", "2026-06-10T09:02:00Z"),
    ] {
        env.set_clock(clock);
        let report = env.scheduler().tick().await.unwrap();
        assert_eq!((report.processed, report.fired), (1, 1));
        // A second tick at the same instant adds nothing.
        assert_eq!(env.scheduler().tick().await.unwrap().fired, 0);
        let jobs = env.jobs_of("loop-trigger:a").await;
        let last = jobs.last().unwrap();
        assert_eq!(last.args, json!({"loop": "L-1", "fire_at": fire_at}));
    }
    assert_eq!(env.jobs_of("loop-trigger:a").await.len(), 2);
}

#[tokio::test]
async fn a_static_schedules_args_are_unchanged() {
    let env = env().await;
    env.set_clock("2026-06-11T03:00:00Z");
    env.scheduler().tick().await.unwrap();
    let jobs = env.jobs_of("fx.static").await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].args, json!({"scope": "all"}));
}

#[tokio::test]
async fn fire_at_is_the_occurrence_instant_in_utc_for_a_zone() {
    let env = env().await;
    let mut s = ms("loop-trigger:z", "0 9 * * *");
    s.timezone = "Europe/Berlin".to_owned();
    upsert(&env, s).await.unwrap();
    // 09:00 CEST = 07:00Z.
    env.set_clock("2026-06-11T07:00:00Z");
    env.scheduler().tick().await.unwrap();
    let jobs = env.jobs_of("loop-trigger:z").await;
    assert_eq!(jobs[0].args["fire_at"], "2026-06-11T07:00:00Z");
}

#[tokio::test]
async fn misfire_skip_fires_nothing_after_downtime_and_run_once_fires_once() {
    let env = env().await;
    upsert(&env, ms("loop-trigger:skip", "* * * * *"))
        .await
        .unwrap();
    let mut once = ms("loop-trigger:once", "* * * * *");
    once.misfire = Misfire::RunOnce;
    upsert(&env, once).await.unwrap();
    // Down for an hour.
    env.set_clock("2026-06-10T10:00:00Z");
    let report = env.scheduler().tick().await.unwrap();
    assert_eq!(
        (report.processed, report.fired, report.skipped_misfire),
        (2, 1, 1)
    );
    assert!(env.jobs_of("loop-trigger:skip").await.is_empty());
    let jobs = env.jobs_of("loop-trigger:once").await;
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].args["fire_at"], "2026-06-10T10:00:00Z");
}

#[tokio::test]
async fn sync_never_touches_dynamic_rows() {
    let env = env().await;
    upsert(&env, ms("loop-trigger:a", "*/15 * * * *"))
        .await
        .unwrap();
    let filter = |v: Vec<String>| -> Vec<String> {
        v.into_iter()
            .filter(|r| r.contains("loop-trigger"))
            .collect()
    };
    let before = filter(support::snapshot(env.admin(), "jobs.schedule").await);
    env.clock.advance(jiff::SignedDuration::from_hours(1));
    env.jobs
        .sync(
            &env.db,
            &system_cx(env.clock.clone()),
            wrapt_jobs::Generation(2),
        )
        .await
        .unwrap();
    assert_eq!(
        filter(support::snapshot(env.admin(), "jobs.schedule").await),
        before
    );
    // A schedule row of another source is not listed or deleted through the API either.
    assert_eq!(updated_at(&env, "loop-trigger:a").await, ts(START));
}

#[test]
fn next_fires_follows_the_scheduler_dst_rule_in_berlin() {
    let t = |s: &str| ts(s);
    // Spring forward: 02:30 does not exist on 29 March 2026; it fires at the transition (01:00Z).
    let got = next_fires("30 * * * *", "Europe/Berlin", t("2026-03-29T00:10:00Z"), 3).unwrap();
    assert_eq!(
        got,
        [
            t("2026-03-29T00:30:00Z"),
            t("2026-03-29T01:00:00Z"),
            t("2026-03-29T01:30:00Z"),
        ]
    );
    // Fall back: 02:30 happens twice on 25 October 2026 and fires once, at the first instant.
    let got = next_fires("30 2 * * *", "Europe/Berlin", t("2026-10-24T12:00:00Z"), 2).unwrap();
    assert_eq!(got, [t("2026-10-25T00:30:00Z"), t("2026-10-26T01:30:00Z")]);
    // Strictly after `after`.
    let got = next_fires("0 * * * *", "UTC", t("2026-06-10T09:00:00Z"), 2).unwrap();
    assert_eq!(got, [t("2026-06-10T10:00:00Z"), t("2026-06-10T11:00:00Z")]);
    assert!(
        next_fires("0 * * * *", "UTC", t("2026-06-10T09:00:00Z"), 0)
            .unwrap()
            .is_empty()
    );
    assert!(next_fires("bad", "UTC", t("2026-06-10T09:00:00Z"), 1).is_err());
    assert!(next_fires("0 * * * *", "Nope/Zone", t("2026-06-10T09:00:00Z"), 1).is_err());
}
