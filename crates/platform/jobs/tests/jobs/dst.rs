//! The scheduler across the 2026 `Europe/Berlin` transitions (plan T12): spring forward on
//! 29 March 02:00 -> 03:00, fall back on 25 October 03:00 -> 02:00. The schedule is driven tick
//! by tick, each tick at the instant the schedule says it is next due.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::sched::{sched, senv};
use wrapt_jobs::{Misfire, Overlap};

fn berlin(cron: &'static str) -> wrapt_jobs::StaticSchedule {
    sched(
        "t.dst",
        cron,
        "Europe/Berlin",
        Misfire::RunOnce,
        Overlap::Queue,
    )
}

#[tokio::test]
async fn quarter_hours_through_the_fall_back_never_repeat_a_wall_clock_time() {
    // 01:20 CEST on 25 October.
    let env = senv("2026-10-24T23:20:00Z", vec![berlin("*/15 * * * *")]).await;
    // Until 03:30 CET (02:30Z).
    let reports = env.drive("t.dst", "2026-10-25T02:30:00Z").await;
    assert_eq!(reports.len(), 9);
    assert_eq!(
        env.keys_of("t.dst").await,
        [
            "2026-10-25T01:30:00",
            "2026-10-25T01:45:00",
            "2026-10-25T02:00:00",
            "2026-10-25T02:15:00",
            "2026-10-25T02:30:00",
            "2026-10-25T02:45:00",
            "2026-10-25T03:00:00",
            "2026-10-25T03:15:00",
            "2026-10-25T03:30:00",
        ]
    );
}

#[tokio::test]
async fn quarter_hours_through_the_spring_forward_fire_the_gap_once() {
    // 01:20 CET on 29 March.
    let env = senv("2026-03-29T00:20:00Z", vec![berlin("*/15 * * * *")]).await;
    // Until 03:30 CEST (01:30Z).
    env.drive("t.dst", "2026-03-29T01:30:00Z").await;
    assert_eq!(
        env.keys_of("t.dst").await,
        [
            "2026-03-29T01:30:00",
            "2026-03-29T01:45:00",
            "2026-03-29T03:00:00",
            "2026-03-29T03:15:00",
            "2026-03-29T03:30:00",
        ]
    );
}

#[tokio::test]
async fn a_half_past_pattern_fires_the_missing_2_30_at_the_transition() {
    let env = senv("2026-03-29T00:10:00Z", vec![berlin("30 * * * *")]).await;
    env.drive("t.dst", "2026-03-29T01:30:00Z").await;
    assert_eq!(
        env.keys_of("t.dst").await,
        [
            "2026-03-29T01:30:00", // CET
            "2026-03-29T02:30:00", // missing: fires at 03:00 CEST
            "2026-03-29T03:30:00", // CEST
        ]
    );
    // The gap occurrence fired at the transition instant, 03:00 CEST = 01:00Z.
    let id = env.schedule_id("t.dst").await;
    let at: wrapt_core::time::Timestamp =
        sqlx::query_scalar("SELECT created_at FROM jobs.job WHERE unique_key = $1")
            .bind(format!("sched:{id}:2026-03-29T02:30:00"))
            .fetch_one(env.admin())
            .await
            .unwrap();
    assert_eq!(at, "2026-03-29T01:00:00Z".parse().unwrap());
}
