//! Web Push storage (OS3f T1, T2): subscriptions are per person and idempotent by endpoint, the
//! VAPID key is created once and rotated by retiring it with the subscriptions bound to it, and
//! the private key never reaches a log line.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use jiff::SignedDuration;
use support::{Fx, user};
use uuid::Uuid;
use wrapt_shell::push::{
    NewSubscription, PushError, SUBSCRIPTION_IDLE_DAYS, Upserted, active_key, delete_by_id,
    list_subscriptions, record_success, remove, rotate, sweep_idle, upsert,
};

fn sub(endpoint: &str, key: &[u8]) -> NewSubscription {
    NewSubscription {
        endpoint: format!("https://push.example/{endpoint}"),
        p256dh: vec![4; 65],
        auth: vec![7; 16],
        user_agent: Some("Firefox on Linux".to_owned()),
        vapid_public_key: key.to_vec(),
    }
}

async fn count(fx: &Fx, n: u128) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM shell.push_subscription WHERE user_id = $1")
        .bind(user(n).as_uuid())
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

// ------------------------------------------------------------------------------------- T1

#[tokio::test]
async fn upsert_is_idempotent_per_person_and_endpoint() {
    let fx = Fx::new().await;
    let key = active_key(&fx.deps).await.unwrap().public_key;
    let first = upsert(&fx.deps, user(2), sub("a", &key)).await.unwrap();
    assert!(matches!(first, Upserted::Created(_)));
    let mut again = sub("a", &key);
    again.p256dh = vec![5; 65];
    again.user_agent = Some("Firefox 200".to_owned());
    let second = upsert(&fx.deps, user(2), again).await.unwrap();
    let (Upserted::Created(a), Upserted::Updated(b)) = (first, second) else {
        panic!("expected created then updated");
    };
    assert_eq!(a, b, "the row is kept");
    let rows = list_subscriptions(&fx.deps, user(2)).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].p256dh, vec![5; 65]);
    assert_eq!(rows[0].user_agent.as_deref(), Some("Firefox 200"));
    // The same endpoint for another person is another row.
    upsert(&fx.deps, user(3), sub("a", &key)).await.unwrap();
    assert_eq!(count(&fx, 3).await, 1);
}

#[tokio::test]
async fn remove_deletes_only_the_callers_row() {
    let fx = Fx::new().await;
    let key = active_key(&fx.deps).await.unwrap().public_key;
    upsert(&fx.deps, user(2), sub("shared", &key))
        .await
        .unwrap();
    upsert(&fx.deps, user(3), sub("shared", &key))
        .await
        .unwrap();
    let endpoint = "https://push.example/shared";
    assert_eq!(remove(&fx.deps, user(2), endpoint).await.unwrap(), 1);
    assert_eq!(count(&fx, 2).await, 0);
    assert_eq!(count(&fx, 3).await, 1, "the other person's row survives");
    // Unknown or someone else's endpoint: nothing happens, no error.
    assert_eq!(remove(&fx.deps, user(2), endpoint).await.unwrap(), 0);
    assert_eq!(count(&fx, 3).await, 1);
}

#[tokio::test]
async fn a_dead_endpoint_is_pruned_by_id() {
    let fx = Fx::new().await;
    let key = active_key(&fx.deps).await.unwrap().public_key;
    let Upserted::Created(id) = upsert(&fx.deps, user(2), sub("gone", &key)).await.unwrap() else {
        panic!("created");
    };
    assert!(delete_by_id(&fx.deps, id).await.unwrap());
    assert!(!delete_by_id(&fx.deps, id).await.unwrap());
    assert_eq!(count(&fx, 2).await, 0);
}

#[tokio::test]
async fn the_sweeper_removes_subscriptions_idle_for_ninety_days() {
    let fx = Fx::new().await;
    let key = active_key(&fx.deps).await.unwrap().public_key;
    let ids = [
        // never sent, created long ago: falls back to created_at
        upsert(&fx.deps, user(2), sub("old-unsent", &key))
            .await
            .unwrap(),
        upsert(&fx.deps, user(2), sub("old-sent", &key))
            .await
            .unwrap(),
    ];
    fx.clock.advance(SignedDuration::from_hours(
        24 * (SUBSCRIPTION_IDLE_DAYS - 1),
    ));
    let Upserted::Created(recent) = upsert(&fx.deps, user(2), sub("recent", &key))
        .await
        .unwrap()
    else {
        panic!("created");
    };
    let Upserted::Created(old_sent) = ids[1] else {
        panic!("created");
    };
    record_success(&fx.deps, old_sent).await.unwrap();
    fx.clock.advance(SignedDuration::from_hours(24 * 2));
    // old-unsent is 91 days old, old-sent last succeeded 2 days ago, recent is 2 days old.
    let cutoff = wrapt_core::time::Timestamp::from_jiff(
        fx.now()
            .as_jiff()
            .checked_sub(SignedDuration::from_hours(24 * SUBSCRIPTION_IDLE_DAYS))
            .unwrap(),
    );
    assert_eq!(
        sweep_idle(&fx.deps, &fx.system_ctx(), cutoff)
            .await
            .unwrap(),
        1
    );
    let left: Vec<Uuid> = list_subscriptions(&fx.deps, user(2))
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert!(left.contains(&old_sent) && left.contains(&recent));
    assert_eq!(left.len(), 2);
}

// ------------------------------------------------------------------------------------- T2

#[tokio::test]
async fn the_first_call_creates_the_key_and_the_second_returns_it() {
    let fx = Fx::new().await;
    let a = active_key(&fx.deps).await.unwrap();
    let b = active_key(&fx.deps).await.unwrap();
    assert_eq!(a.id, b.id);
    assert_eq!(a.public_key, b.public_key);
    assert_eq!(a.public_key.len(), 65);
    assert_eq!(a.public_key[0], 4, "an uncompressed P-256 point");
}

#[tokio::test]
async fn concurrent_first_calls_end_with_one_active_key() {
    let fx = Fx::new().await;
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let deps = fx.deps.clone();
        tasks.push(tokio::spawn(
            async move { active_key(&deps).await.unwrap().id },
        ));
    }
    let mut ids = Vec::new();
    for t in tasks {
        ids.push(t.await.unwrap());
    }
    assert!(ids.windows(2).all(|w| w[0] == w[1]), "{ids:?}");
    let active: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.push_vapid_key WHERE retired_at IS NULL")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(active, 1);
}

#[tokio::test]
async fn rotate_retires_the_key_and_deletes_its_subscriptions() {
    let fx = Fx::new().await;
    let old = active_key(&fx.deps).await.unwrap();
    upsert(&fx.deps, user(2), sub("a", &old.public_key))
        .await
        .unwrap();
    upsert(&fx.deps, user(3), sub("b", &old.public_key))
        .await
        .unwrap();
    let rotated = rotate(&fx.deps).await.unwrap();
    assert_eq!(rotated.retired, Some(old.id));
    assert_eq!(rotated.deleted_subscriptions, 2);
    assert_ne!(rotated.key.id, old.id);
    assert_ne!(rotated.key.public_key, old.public_key);
    assert_eq!(active_key(&fx.deps).await.unwrap().id, rotated.key.id);
    assert_eq!(count(&fx, 2).await + count(&fx, 3).await, 0);
    let retired: Option<bool> =
        sqlx::query_scalar("SELECT retired_at IS NOT NULL FROM shell.push_vapid_key WHERE id = $1")
            .bind(old.id)
            .fetch_optional(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(retired, Some(true));
}

#[tokio::test]
async fn registering_with_a_rotated_key_is_refused_and_never_binds_to_the_new_one() {
    let fx = Fx::new().await;
    let a = active_key(&fx.deps).await.unwrap();
    rotate(&fx.deps).await.unwrap();
    let e = upsert(&fx.deps, user(2), sub("late", &a.public_key)).await;
    assert_eq!(e.unwrap_err(), PushError::KeyChanged);
    assert_eq!(count(&fx, 2).await, 0);
    // Before any key exists, nothing can be registered either.
    let fresh = Fx::new().await;
    let e = upsert(&fresh.deps, user(2), sub("x", &[4; 65])).await;
    assert_eq!(e.unwrap_err(), PushError::KeyChanged);
}

#[tokio::test]
async fn debug_never_prints_the_private_key() {
    let fx = Fx::new().await;
    let key = active_key(&fx.deps).await.unwrap();
    let private: Vec<u8> = sqlx::query_scalar("SELECT private_key FROM shell.push_vapid_key")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let text = format!("{key:?} {:#?}", rotate(&fx.deps).await.unwrap());
    let b64 = {
        use base64::Engine;
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&private)
    };
    assert!(!text.contains(&b64));
    assert!(!text.contains(&format!("{private:?}")));
    assert!(text.contains("redacted"));
}

#[tokio::test]
async fn a_subscription_debug_hides_the_endpoint_and_keys() {
    let fx = Fx::new().await;
    let key = active_key(&fx.deps).await.unwrap().public_key;
    upsert(&fx.deps, user(2), sub("secret-endpoint", &key))
        .await
        .unwrap();
    let rows = list_subscriptions(&fx.deps, user(2)).await.unwrap();
    let text = format!("{:?}", rows[0]);
    assert!(!text.contains("secret-endpoint"), "{text}");
    assert!(!text.contains("[4, 4"), "{text}");
}
