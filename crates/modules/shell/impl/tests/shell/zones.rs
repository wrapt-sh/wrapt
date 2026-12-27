//! Effective user time zones share the notification email fallback rule.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::{Fx, http::Api, user};
use wrapt_shell_api::ShellError;

const PREFS: &str = "/api/v1/me/preferences";

async fn identity_zone(fx: &Fx, name: &str) {
    sqlx::query("UPDATE identity.\"user\" SET timezone = $2 WHERE id = $1")
        .bind(user(1).as_uuid())
        .bind(name)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn preference(api: &Api, zone: Value) {
    let reply = api
        .call_with(
            "u1-session",
            "PATCH",
            PREFS,
            PREFS,
            Some(json!({"time_zone": zone})),
            "application/merge-patch+json",
            &[],
        )
        .await;
    assert_eq!(reply.status, 200, "{:?}", reply.body);
}

#[tokio::test]
async fn preference_wins_over_identity_time_zone() {
    let fx = Fx::comments().await;
    identity_zone(&fx, "America/New_York").await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    preference(&api, json!("Pacific/Kiritimati")).await;
    let zones = wrapt_shell::time_zones(
        fx.deps.db.clone(),
        fx.deps.identity.clone(),
        fx.deps.zone_cache.clone(),
    );
    assert_eq!(
        zones.time_zone(user(1)).await.unwrap(),
        "Pacific/Kiritimati"
    );
}

#[tokio::test]
async fn valid_time_zone_names_keep_their_spelling() {
    let fx = Fx::comments().await;
    identity_zone(&fx, "america/NEW_YORK").await;
    let zones = wrapt_shell::time_zones(
        fx.deps.db.clone(),
        fx.deps.identity.clone(),
        fx.deps.zone_cache.clone(),
    );
    assert_eq!(zones.time_zone(user(1)).await.unwrap(), "america/NEW_YORK");
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    for name in ["pacific/KIRITIMATI", "US/Eastern", "UTC"] {
        preference(&api, json!(name)).await;
        assert_eq!(zones.time_zone(user(1)).await.unwrap(), name);
    }
}

#[tokio::test]
async fn cleared_preference_falls_back_to_identity_time_zone() {
    let fx = Fx::comments().await;
    identity_zone(&fx, "America/New_York").await;
    let zones = wrapt_shell::time_zones(
        fx.deps.db.clone(),
        fx.deps.identity.clone(),
        fx.deps.zone_cache.clone(),
    );
    assert_eq!(zones.time_zone(user(1)).await.unwrap(), "America/New_York");
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    preference(&api, json!("Pacific/Kiritimati")).await;
    assert_eq!(
        zones.time_zone(user(1)).await.unwrap(),
        "Pacific/Kiritimati"
    );
    preference(&api, Value::Null).await;
    assert_eq!(zones.time_zone(user(1)).await.unwrap(), "America/New_York");
}

#[tokio::test]
async fn invalid_identity_time_zone_falls_back_to_utc() {
    let fx = Fx::comments().await;
    identity_zone(&fx, "Fictional/Invalid").await;
    let zones = wrapt_shell::time_zones(
        fx.deps.db.clone(),
        fx.deps.identity.clone(),
        fx.deps.zone_cache.clone(),
    );
    assert_eq!(zones.time_zone(user(1)).await.unwrap(), "UTC");
}

#[tokio::test]
async fn invalid_preference_falls_back_to_identity_time_zone() {
    let fx = Fx::comments().await;
    identity_zone(&fx, "America/New_York").await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    preference(&api, json!("Pacific/Kiritimati")).await;
    sqlx::query("UPDATE shell.user_pref SET time_zone = 'Fictional/Invalid' WHERE user_id = $1")
        .bind(user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let zones = wrapt_shell::time_zones(
        fx.deps.db.clone(),
        fx.deps.identity.clone(),
        fx.deps.zone_cache.clone(),
    );
    assert_eq!(zones.time_zone(user(1)).await.unwrap(), "America/New_York");
}

#[tokio::test]
async fn unknown_user_time_zone_is_utc() {
    let fx = Fx::comments().await;
    let zones = wrapt_shell::time_zones(
        fx.deps.db.clone(),
        fx.deps.identity.clone(),
        fx.deps.zone_cache.clone(),
    );
    assert_eq!(zones.time_zone(user(999)).await.unwrap(), "UTC");
}

#[tokio::test]
async fn closed_preference_pool_makes_time_zones_unavailable() {
    let fx = Fx::comments().await;
    let zones = wrapt_shell::time_zones(
        fx.deps.db.clone(),
        fx.deps.identity.clone(),
        fx.deps.zone_cache.clone(),
    );
    fx.deps.db.pool().close().await;
    assert!(matches!(
        zones.time_zone(user(1)).await,
        Err(ShellError::Unavailable(_))
    ));
}

#[tokio::test]
async fn closed_identity_pool_makes_time_zones_unavailable() {
    let fx = Fx::comments().await;
    let zones = wrapt_shell::time_zones(
        fx.test.db().clone(),
        fx.deps.identity.clone(),
        fx.deps.zone_cache.clone(),
    );
    fx.deps.db.pool().close().await;
    assert!(matches!(
        zones.time_zone(user(1)).await,
        Err(ShellError::Unavailable(_))
    ));
}

#[tokio::test]
async fn a_resolved_zone_is_reused_until_a_preference_update_evicts_it() {
    let fx = Fx::comments().await;
    identity_zone(&fx, "America/New_York").await;
    let zones = wrapt_shell::time_zones(
        fx.deps.db.clone(),
        fx.deps.identity.clone(),
        fx.deps.zone_cache.clone(),
    );
    assert_eq!(zones.time_zone(user(1)).await.unwrap(), "America/New_York");
    // The second read issues no statement.
    let capture = wrapt_testkit::statements::capture();
    assert_eq!(zones.time_zone(user(1)).await.unwrap(), "America/New_York");
    let statements = capture.finish();
    assert!(statements.is_empty(), "{statements:#?}");
    // A preference update evicts, so the next read is the new zone, then cached again.
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    preference(&api, json!("Pacific/Kiritimati")).await;
    assert_eq!(
        zones.time_zone(user(1)).await.unwrap(),
        "Pacific/Kiritimati"
    );
    let capture = wrapt_testkit::statements::capture();
    assert_eq!(
        zones.time_zone(user(1)).await.unwrap(),
        "Pacific/Kiritimati"
    );
    assert!(capture.finish().is_empty());
}

#[tokio::test]
async fn an_expired_entry_is_read_again() {
    let fx = Fx::comments().await;
    identity_zone(&fx, "America/New_York").await;
    let zones = wrapt_shell::time_zones(
        fx.deps.db.clone(),
        fx.deps.identity.clone(),
        wrapt_shell::ZoneCache::with_ttl(std::time::Duration::ZERO),
    );
    assert_eq!(zones.time_zone(user(1)).await.unwrap(), "America/New_York");
    identity_zone(&fx, "Europe/Berlin").await;
    assert_eq!(zones.time_zone(user(1)).await.unwrap(), "Europe/Berlin");
}
