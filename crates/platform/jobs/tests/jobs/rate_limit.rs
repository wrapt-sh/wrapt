//! Shared rate limits: `Jobs::rate_limit` and its token buckets (SV3 D9).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use jiff::SignedDuration;
use support::{Env, env};
use wrapt_db::Db;
use wrapt_jobs::{Jobs, RateLimit};

mod rate_limit_tests {
    use super::*;

    async fn take(e: &Env, key: &str, per_minute: u32) -> RateLimit {
        e.jobs
            .rate_limit(&e.db, &e.cx, key, per_minute)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn acquires_up_to_capacity_then_waits() {
        let e = env().await;
        for _ in 0..3 {
            assert_eq!(take(&e, "k", 3).await, RateLimit::Acquired);
        }
        assert!(matches!(take(&e, "k", 3).await, RateLimit::Wait(_)));
    }

    #[tokio::test]
    async fn refills_with_the_clock() {
        let e = env().await;
        for _ in 0..60 {
            assert_eq!(take(&e, "k", 60).await, RateLimit::Acquired);
        }
        assert!(matches!(take(&e, "k", 60).await, RateLimit::Wait(_)));
        e.clock.advance(SignedDuration::from_secs(10));
        for _ in 0..10 {
            assert_eq!(take(&e, "k", 60).await, RateLimit::Acquired);
        }
        assert!(matches!(take(&e, "k", 60).await, RateLimit::Wait(_)));
        // The bucket never holds more than one minute's worth.
        e.clock.advance(SignedDuration::from_secs(3600));
        for _ in 0..60 {
            assert_eq!(take(&e, "k", 60).await, RateLimit::Acquired);
        }
        assert!(matches!(take(&e, "k", 60).await, RateLimit::Wait(_)));
    }

    #[tokio::test]
    async fn wait_is_time_to_next_token() {
        let e = env().await;
        for _ in 0..6 {
            assert_eq!(take(&e, "k", 6).await, RateLimit::Acquired);
        }
        // 6 per minute: one token every 10 s.
        assert_eq!(
            take(&e, "k", 6).await,
            RateLimit::Wait(Duration::from_secs(10))
        );
        e.clock.advance(SignedDuration::from_secs(4));
        assert_eq!(
            take(&e, "k", 6).await,
            RateLimit::Wait(Duration::from_secs(6))
        );
        e.clock.advance(SignedDuration::from_secs(6));
        assert_eq!(take(&e, "k", 6).await, RateLimit::Acquired);
    }

    #[tokio::test]
    async fn keys_are_independent() {
        let e = env().await;
        assert_eq!(take(&e, "a", 1).await, RateLimit::Acquired);
        assert!(matches!(take(&e, "a", 1).await, RateLimit::Wait(_)));
        assert_eq!(take(&e, "b", 1).await, RateLimit::Acquired);
    }

    #[tokio::test]
    async fn invalid_arguments_are_refused() {
        let e = env().await;
        assert!(e.jobs.rate_limit(&e.db, &e.cx, "", 5).await.is_err());
        assert!(e.jobs.rate_limit(&e.db, &e.cx, "k", 0).await.is_err());
    }

    #[tokio::test]
    async fn four_workers_never_exceed_the_rate() {
        let e = env().await;
        let capacity: u32 = 20;
        let dbs: Vec<Db> = (0..4)
            .map(|_| {
                Db::from_pool(
                    Db::pool_options(4, Duration::from_secs(30))
                        .connect_lazy_with(e.test.connect_options()),
                    Duration::from_secs(60),
                )
            })
            .collect();

        async fn burst(jobs: &Jobs, dbs: &[Db], e: &Env, capacity: u32, attempts: usize) -> usize {
            let mut tasks = Vec::new();
            for db in dbs {
                let (jobs, db, cx) = (jobs.clone(), db.clone(), e.cx.clone());
                tasks.push(tokio::spawn(async move {
                    let mut got = 0;
                    for _ in 0..attempts {
                        if jobs.rate_limit(&db, &cx, "shared", capacity).await.unwrap()
                            == RateLimit::Acquired
                        {
                            got += 1;
                        }
                    }
                    got
                }));
            }
            let mut total = 0;
            for t in tasks {
                total += t.await.unwrap();
            }
            total
        }

        // 4 x 10 attempts against a bucket of 20: exactly the capacity is granted.
        let first = burst(&e.jobs, &dbs, &e, capacity, 10).await;
        assert_eq!(first, usize::try_from(capacity).unwrap());
        // Half a minute later exactly half the bucket has refilled.
        e.clock.advance(SignedDuration::from_secs(30));
        let second = burst(&e.jobs, &dbs, &e, capacity, 10).await;
        assert_eq!(second, usize::try_from(capacity / 2).unwrap());
    }
}
