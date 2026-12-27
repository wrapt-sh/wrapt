//! D10: rate limit, circuit breaker and `Retry-After`.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use std::time::Duration;

use support::World;
use wrapt_integrations::{BASE_COOLDOWN_SECS, MAX_COOLDOWN_SECS, cooldown_secs};
use wrapt_integrations_api::sdk::{CallOutcome, ConnectorError, parse_retry_after};

async fn fail(gate: &dyn wrapt_integrations_api::sdk::CallGate, times: usize) {
    for _ in 0..times {
        gate.record(CallOutcome::Failure).await;
    }
}

#[test]
fn cooldown_doubles_up_to_fifteen_minutes() {
    let steps: Vec<i64> = (1..=7).map(cooldown_secs).collect();
    assert_eq!(steps, [60, 120, 240, 480, 900, 900, 900]);
    assert_eq!((BASE_COOLDOWN_SECS, MAX_COOLDOWN_SECS), (60, 900));
}

#[tokio::test]
async fn breaker_opens_after_five_failures_and_emits_degraded_once() {
    let w = World::new().await;
    let gate = w.svc.gate("fake");
    fail(gate.as_ref(), 4).await;
    assert!(
        gate.admit("fake:k", 100).await.is_ok(),
        "four failures: still closed"
    );
    assert!(w.emitted("integrations.provider.degraded").await.is_empty());
    fail(gate.as_ref(), 1).await;
    let until = w.svc.breaker_open_until("fake").await.unwrap().unwrap();
    assert_eq!(
        until.as_jiff().as_second() - w.now().as_jiff().as_second(),
        60
    );
    // more failures while it is open do not emit again
    fail(gate.as_ref(), 3).await;
    let degraded = w.emitted("integrations.provider.degraded").await;
    assert_eq!(degraded.len(), 1);
    assert_eq!(degraded[0].0, "integrations:provider:fake");
    assert_eq!(degraded[0].1["provider"], "fake");
    assert_eq!(degraded[0].1["consecutive_failures"], 5);
    assert!(degraded[0].1["until"].as_str().is_some());
}

#[tokio::test]
async fn breaker_rejects_while_open_then_half_opens() {
    let w = World::new().await;
    let gate = w.svc.gate("fake");
    fail(gate.as_ref(), 5).await;
    let err = gate.admit("fake:k", 100).await.unwrap_err();
    let ConnectorError::Unavailable { until } = err else {
        panic!("expected Unavailable, got {err:?}");
    };
    assert_eq!(
        until,
        w.svc.breaker_open_until("fake").await.unwrap().unwrap()
    );
    // another provider is not affected
    assert!(w.svc.gate("github").admit("github:k", 100).await.is_ok());

    w.advance(61);
    assert!(
        gate.admit("fake:k", 100).await.is_ok(),
        "half-open: the next call goes through"
    );
    // it fails: the breaker re-opens for twice as long, and says so again
    fail(gate.as_ref(), 1).await;
    let until = w.svc.breaker_open_until("fake").await.unwrap().unwrap();
    assert_eq!(
        until.as_jiff().as_second() - w.now().as_jiff().as_second(),
        120
    );
    assert_eq!(w.emitted("integrations.provider.degraded").await.len(), 2);
    assert!(gate.admit("fake:k", 100).await.is_err());

    w.advance(121);
    assert!(gate.admit("fake:k", 100).await.is_ok());
    gate.record(CallOutcome::Ok).await;
    assert_eq!(w.svc.breaker_open_until("fake").await.unwrap(), None);
    // the success reset the count: four failures keep it closed
    fail(gate.as_ref(), 4).await;
    assert!(gate.admit("fake:k", 100).await.is_ok());
}

#[tokio::test]
async fn rate_limited_is_not_a_failure() {
    let w = World::new().await;
    let gate = w.svc.gate("fake");
    for _ in 0..20 {
        gate.record(CallOutcome::RateLimited {
            retry_after: Duration::from_secs(5),
        })
        .await;
    }
    assert!(gate.admit("fake:k", 100).await.is_ok());
    assert!(w.emitted("integrations.provider.degraded").await.is_empty());
    assert_eq!(w.svc.breaker_open_until("fake").await.unwrap(), None);
}

#[tokio::test]
async fn admit_takes_a_token_per_call_and_waits_when_empty() {
    let w = World::new().await;
    let gate = w.svc.gate("fake");
    assert!(gate.admit("fake:limited", 2).await.is_ok());
    assert!(gate.admit("fake:limited", 2).await.is_ok());
    let err = gate.admit("fake:limited", 2).await.unwrap_err();
    let ConnectorError::RateLimited { retry_after } = err else {
        panic!("expected RateLimited, got {err:?}");
    };
    assert!(
        retry_after > Duration::ZERO && retry_after <= Duration::from_secs(30),
        "{retry_after:?}"
    );
    // the limiter is shared by key, not by gate
    assert!(w.svc.gate("fake").admit("fake:other", 2).await.is_ok());
    w.advance(30);
    assert!(
        gate.admit("fake:limited", 2).await.is_ok(),
        "one token accrued in 30 s"
    );
}

#[test]
fn retry_after_parses_seconds_and_http_date() {
    let now = wrapt_core::time::Timestamp::from_jiff("2026-10-26T12:00:00Z".parse().unwrap());
    assert_eq!(parse_retry_after("90", now), Some(Duration::from_secs(90)));
    assert_eq!(
        parse_retry_after("Mon, 26 Oct 2026 12:02:00 GMT", now),
        Some(Duration::from_secs(120))
    );
    assert_eq!(
        parse_retry_after("Mon, 26 Oct 2026 11:00:00 GMT", now),
        Some(Duration::ZERO)
    );
    assert_eq!(parse_retry_after("later", now), None);
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `integrations` table.
#[tokio::test]
async fn integrations_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: [(&str, &[&str]); 3] = [
        (
            "integrations.sync_cursor",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "integrations.provider_state",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
        (
            "integrations.webhook_delivery",
            &["autovacuum_vacuum_scale_factor=0.02", "fillfactor=80"],
        ),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
    }
}
