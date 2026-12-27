//! Defaults, decoding and client-visible snapshots (KR11 S4).

#![allow(clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::json;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use support::{ALPHA, ENABLED, FLAG, Fixture, LIMIT, registry, seed};
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_db::Db;
use wrapt_settings::{SettingKey, Settings, SettingsConfig};
use wrapt_testkit::manual_clock;

fn lazy_settings() -> (Settings, PgPool) {
    let pool = PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool");
    let settings = Settings::new(
        Db::from_pool(pool.clone(), Duration::from_secs(1)),
        manual_clock(),
        registry(),
        SettingsConfig::default(),
    );
    (settings, pool)
}

#[tokio::test]
async fn new_uses_defaults_at_version_one_without_connecting() {
    let (settings, pool) = lazy_settings();
    assert_eq!(settings.registry().len(), 8);
    assert!(!settings.get(&FLAG));
    assert_eq!(settings.get(&LIMIT), 10);
    assert_eq!(settings.get(&ENABLED), wrapt_settings::Gate::on());
    for spec in settings.registry().iter() {
        let entry = settings.entry(spec.key()).expect("registered default");
        assert_eq!(entry.version, Version::INITIAL);
        assert_eq!(entry.updated_at, None);
        assert!(!entry.invalid);
    }
    assert_eq!(pool.size(), 0);
    assert!(settings.entry("tasks.missing").is_none());
}

#[tokio::test]
async fn stored_value_wins_after_load_and_clones_share_the_snapshot() {
    let f = Fixture::new().await;
    seed(f.test.admin(), LIMIT.name(), Some(json!(42)), 2).await;
    assert_eq!(f.settings.get(&LIMIT), 10);
    let clone = f.settings.clone();
    f.settings.load().await.expect("load");
    assert_eq!(clone.get(&LIMIT), 42);
    let entry = clone.entry(LIMIT.name()).expect("entry");
    assert_eq!(entry.effective, json!(42));
    assert_eq!(entry.version.get(), 2);
    assert_eq!(entry.updated_at, Some(support::at()));
    assert!(!entry.invalid);
}

#[tokio::test]
async fn stored_invalid_value_falls_back_to_the_default_and_is_marked_invalid() {
    let f = Fixture::new().await;
    seed(
        f.test.admin(),
        ENABLED.name(),
        Some(json!({"percentage": 101})),
        3,
    )
    .await;
    f.settings.load().await.expect("load invalid override");
    assert_eq!(f.settings.get(&ENABLED), wrapt_settings::Gate::on());
    let entry = f.settings.entry(ENABLED.name()).expect("entry");
    assert!(entry.invalid);
    assert_eq!(entry.version.get(), 3);
    assert_eq!(
        entry.effective,
        serde_json::to_value(ENABLED.default_value()).expect("default JSON")
    );
}

#[tokio::test]
async fn stored_null_uses_the_default_and_preserves_row_metadata() {
    let f = Fixture::new().await;
    seed(f.test.admin(), LIMIT.name(), None, 4).await;
    f.settings.load().await.expect("load reset override");
    assert_eq!(f.settings.get(&LIMIT), 10);
    let entry = f.settings.entry(LIMIT.name()).expect("entry");
    assert_eq!(entry.version.get(), 4);
    assert_eq!(entry.updated_at, Some(support::at()));
    assert!(!entry.invalid);
}

#[tokio::test]
async fn an_initial_version_row_is_read_with_its_metadata() {
    let f = Fixture::new().await;
    seed(f.test.admin(), LIMIT.name(), None, 1).await;
    f.settings.load().await.expect("load initial row");
    let entry = f.settings.entry(LIMIT.name()).expect("entry");
    assert_eq!(entry.version, Version::INITIAL);
    assert_eq!(entry.updated_at, Some(support::at()));
}

#[tokio::test]
async fn unregistered_rows_are_ignored() {
    let f = Fixture::new().await;
    seed(f.test.admin(), "retired.enabled", Some(json!(false)), 8).await;
    f.settings.load().await.expect("load with retired key");
    assert!(f.settings.entry("retired.enabled").is_none());
    assert_eq!(f.settings.get(&LIMIT), 10);
}

#[tokio::test]
async fn client_view_selects_visible_values_and_sorted_gates_for_each_user() {
    let f = Fixture::new().await;
    let group = Uuid::from_u128(7);
    let one =
        Principal::new(UserId::new(), Role::Member, PrincipalKind::Session).with_groups([group]);
    let two = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session);
    seed(
        f.test.admin(),
        ENABLED.name(),
        Some(json!({"all":false,"users":[one.user_id]})),
        2,
    )
    .await;
    seed(
        f.test.admin(),
        ALPHA.name(),
        Some(json!({"groups":[group]})),
        2,
    )
    .await;
    seed(f.test.admin(), LIMIT.name(), Some(json!(25)), 2).await;
    f.settings.load().await.expect("load client settings");
    let view = f.settings.client_view(&one);
    assert_eq!(
        view.settings,
        json!({"tasks.flag":false,"tasks.limit":25})
            .as_object()
            .expect("object")
            .clone()
    );
    assert_eq!(view.features, ["tasks.alpha", "tasks.enabled"]);
    assert!(f.settings.is_on(&ENABLED, &one));
    assert!(!f.settings.is_on(&ENABLED, &two));
    let other = f.settings.client_view(&two);
    assert_eq!(other.settings, view.settings);
    assert!(other.features.is_empty());
}

#[cfg(debug_assertions)]
#[tokio::test]
#[should_panic(expected = "not registered")]
async fn get_asserts_on_a_forgotten_registration_in_debug_builds() {
    const MISSING: SettingKey<bool> = SettingKey::new("tasks.missing", || true);
    let (settings, _) = lazy_settings();
    let _ = settings.get(&MISSING);
}
