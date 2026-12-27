//! The sign-in throttle (OS6a, ADR-0120 section 3): 5 consecutive failures lock an account key for
//! a minute, doubling per further failure to a 15-minute cap; the IP key allows 20; a success clears
//! the account key; never a permanent lock; rows idle for 24 hours are pruned. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sha2::{Digest, Sha256};
use sqlx::query_scalar;
use support::{Fixture, advance, fixture};
use wrapt_core::Clock as _;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_identity::SCHEMA;
use wrapt_identity::password::throttle::{Throttle, ThrottleKey};

fn secs_from_now(f: &Fixture, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

async fn tx(f: &Fixture) -> Tx {
    let cx = wrapt_testkit::system_ctx(f.clock.clone());
    Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap()
}

/// One failure in its own transaction; the lock it leaves, if any.
async fn fail(f: &Fixture, t: &Throttle, key: &ThrottleKey) -> Option<Timestamp> {
    let mut tx = tx(f).await;
    let state = t.record_failure(&mut tx, key).await.unwrap();
    tx.commit().await.unwrap();
    state.locked_until
}

async fn locked(f: &Fixture, t: &Throttle, key: &ThrottleKey) -> Option<Timestamp> {
    let mut tx = tx(f).await;
    let r = t.locked_until(&mut tx, key).await.unwrap();
    tx.rollback().await.unwrap();
    r
}

fn sha(text: &str) -> Vec<u8> {
    Sha256::digest(text.as_bytes()).to_vec()
}

#[tokio::test]
async fn four_failures_do_not_lock_and_the_fifth_locks_for_a_minute() {
    let f = fixture().await;
    let t = f.identity.throttle();
    let key = ThrottleKey::account("maya@wrapt.example");
    for _ in 0..4 {
        assert_eq!(fail(&f, &t, &key).await, None);
        assert_eq!(locked(&f, &t, &key).await, None);
    }
    let until = fail(&f, &t, &key).await.expect("locked on the fifth");
    assert_eq!(until, secs_from_now(&f, 60));
    assert_eq!(locked(&f, &t, &key).await, Some(until));
}

#[tokio::test]
async fn the_lock_expires_with_the_clock() {
    let f = fixture().await;
    let t = f.identity.throttle();
    let key = ThrottleKey::account("maya@wrapt.example");
    for _ in 0..5 {
        fail(&f, &t, &key).await;
    }
    advance(&f, 59);
    assert!(locked(&f, &t, &key).await.is_some());
    advance(&f, 1);
    assert_eq!(
        locked(&f, &t, &key).await,
        None,
        "at locked_until it is over"
    );
}

#[tokio::test]
async fn further_failures_double_the_lock_to_a_fifteen_minute_cap_and_stay_there() {
    let f = fixture().await;
    let t = f.identity.throttle();
    let key = ThrottleKey::account("maya@wrapt.example");
    for _ in 0..4 {
        fail(&f, &t, &key).await;
    }
    let mut seen = Vec::new();
    for _ in 0..8 {
        let until = fail(&f, &t, &key).await.unwrap();
        let wait = until
            .as_jiff()
            .duration_since(f.clock.now().as_jiff())
            .as_secs();
        seen.push(wait);
        // The next attempt happens after the lock ended.
        advance(&f, wait);
    }
    assert_eq!(seen, [60, 120, 240, 480, 900, 900, 900, 900]);
}

#[tokio::test]
async fn a_success_clears_the_account_key() {
    let f = fixture().await;
    let t = f.identity.throttle();
    let key = ThrottleKey::account("maya@wrapt.example");
    for _ in 0..5 {
        fail(&f, &t, &key).await;
    }
    assert!(locked(&f, &t, &key).await.is_some());
    let mut tx = tx(&f).await;
    t.clear(&mut tx, &key).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(locked(&f, &t, &key).await, None);
    // The count starts again: four more failures do not lock.
    for _ in 0..4 {
        assert_eq!(fail(&f, &t, &key).await, None);
    }
}

#[tokio::test]
async fn the_account_key_ignores_case_and_surrounding_space() {
    let f = fixture().await;
    let t = f.identity.throttle();
    let a = ThrottleKey::account("Maya@Wrapt.Example");
    let b = ThrottleKey::account(" maya@wrapt.example ");
    for _ in 0..4 {
        fail(&f, &t, &a).await;
    }
    assert!(fail(&f, &t, &b).await.is_some());
}

#[tokio::test]
async fn the_ip_key_is_independent_and_locks_at_twenty() {
    let f = fixture().await;
    let t = f.identity.throttle();
    let acct = ThrottleKey::account("maya@wrapt.example");
    let ip = ThrottleKey::ip("203.0.113.9");
    for _ in 0..19 {
        assert_eq!(fail(&f, &t, &ip).await, None);
    }
    assert_eq!(
        locked(&f, &t, &acct).await,
        None,
        "the account key is untouched"
    );
    let until = fail(&f, &t, &ip).await.expect("locked on the twentieth");
    assert_eq!(until, secs_from_now(&f, 60));
    assert_eq!(locked(&f, &t, &acct).await, None);
    // And the other way round: an account lock leaves the IP alone.
    let other = ThrottleKey::ip("203.0.113.10");
    for _ in 0..5 {
        fail(&f, &t, &acct).await;
    }
    assert_eq!(locked(&f, &t, &other).await, None);
}

#[tokio::test]
async fn keys_are_stored_as_sha256_never_in_clear() {
    let f = fixture().await;
    let t = f.identity.throttle();
    fail(&f, &t, &ThrottleKey::account("Maya@wrapt.example")).await;
    fail(&f, &t, &ThrottleKey::ip("203.0.113.9")).await;
    let mut keys: Vec<Vec<u8>> =
        query_scalar("SELECT key_hash FROM identity.auth_throttle ORDER BY key_hash")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    let mut want = vec![sha("acct:maya@wrapt.example"), sha("ip:203.0.113.9")];
    keys.sort();
    want.sort();
    assert_eq!(keys, want);
}

#[tokio::test]
async fn a_rolled_back_failure_leaves_no_trace() {
    let f = fixture().await;
    let t = f.identity.throttle();
    let key = ThrottleKey::account("maya@wrapt.example");
    let mut tx = tx(&f).await;
    t.record_failure(&mut tx, &key).await.unwrap();
    tx.rollback().await.unwrap();
    let n: i64 = query_scalar("SELECT count(*) FROM identity.auth_throttle")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn the_sweep_prunes_rows_idle_for_more_than_a_day_and_keeps_the_rest() {
    let f = fixture().await;
    let t = f.identity.throttle();
    let old = ThrottleKey::account("old@wrapt.example");
    let fresh = ThrottleKey::account("fresh@wrapt.example");
    fail(&f, &t, &old).await;
    advance(&f, 24 * 3_600 - 10);
    fail(&f, &t, &fresh).await;
    advance(&f, 20);
    // `old` was last touched 24 hours and 10 seconds ago, `fresh` 20 seconds ago.
    let cx = wrapt_testkit::system_ctx(f.clock.clone());
    let report = f.identity.prune_tokens(&cx).await.unwrap();
    assert_eq!(report.auth_throttles, 1);
    let left: Vec<Vec<u8>> = query_scalar("SELECT key_hash FROM identity.auth_throttle")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, vec![sha("acct:fresh@wrapt.example")]);
    // A second sweep deletes nothing.
    assert_eq!(
        f.identity.prune_tokens(&cx).await.unwrap().auth_throttles,
        0
    );
}
