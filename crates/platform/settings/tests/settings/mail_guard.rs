//! OS6j D1: the guarded, admin-only `system.mail_delivery` key. The generic update and reset
//! refuse it; only the owner path writes it, version-checked, with an audit row in the same
//! transaction; a member's client view never lists it.

#![allow(clippy::expect_used)]

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, HasErrorCode, Version};
use wrapt_settings::{
    GuardedWrite, SettingKey, SettingPatch, SettingValue, Settings, SettingsConfig, SettingsError,
    SettingsRegistry,
};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Delivery {
    transport: String,
    host: String,
}

impl Default for Delivery {
    fn default() -> Self {
        Self {
            transport: "off".into(),
            host: String::new(),
        }
    }
}

impl SettingValue for Delivery {}

const MAIL: SettingKey<Delivery> = SettingKey::new("system.mail_delivery", Delivery::default);
const PUBLIC: SettingKey<bool> = SettingKey::new("system.banner", || false);

struct F {
    test: TestDb,
    settings: Settings,
    cx: Ctx,
    clock: std::sync::Arc<wrapt_core::time::ManualClock>,
}

async fn fixture() -> F {
    let test = TestDb::new().await.expect("test database");
    sqlx::raw_sql(
        "GRANT USAGE ON SCHEMA audit TO harness_settings; \
         GRANT INSERT ON audit.entry TO harness_settings",
    )
    .execute(test.admin())
    .await
    .expect("audit grants");
    let clock = manual_clock();
    let principal = Principal::new(UserId::new(), Role::Admin, PrincipalKind::Session)
        .with_auth_time(clock.now());
    let cx = ctx_for(principal, clock.clone());
    let registry = SettingsRegistry::build(vec![
        ("platform".into(), MAIL.spec().guarded().build()),
        ("platform".into(), PUBLIC.spec().admin_only(false).build()),
    ])
    .expect("registry");
    let settings = Settings::new(
        test.db().clone(),
        clock.clone(),
        registry,
        SettingsConfig::default(),
    );
    F {
        test,
        settings,
        cx,
        clock,
    }
}

async fn stored(pool: &PgPool) -> Option<(Option<Value>, i64)> {
    sqlx::query_as("SELECT value, version FROM settings.value WHERE key = 'system.mail_delivery'")
        .fetch_optional(pool)
        .await
        .expect("read row")
}

fn smtp() -> Value {
    json!({"transport": "smtp", "host": "smtp.example"})
}

#[tokio::test]
async fn generic_update_and_reset_refuse_the_mail_key() {
    let f = fixture().await;
    for patch in [SettingPatch::Merge(smtp()), SettingPatch::Reset] {
        let err = f
            .settings
            .update(&f.cx, MAIL.name(), patch, None)
            .await
            .expect_err("guarded");
        assert!(matches!(err, SettingsError::Guarded(_)));
        // A neutral code: the projects-flavoured one names another module's endpoint.
        assert_eq!(err.error_code(), wrapt_core::ErrorCode::Conflict);
    }
    assert!(stored(f.test.admin()).await.is_none());
}

#[tokio::test]
async fn the_guarded_write_succeeds_with_the_mail_token() {
    let f = fixture().await;
    let token = GuardedWrite::for_key("system.mail_delivery").expect("token");
    let view = f
        .settings
        .write_guarded_checked(&f.cx, token, smtp(), Some(Version::INITIAL))
        .await
        .expect("guarded write");
    assert_eq!(view.effective, smtp());
    assert_eq!(f.settings.get(&MAIL).transport, "smtp");
    assert_eq!(stored(f.test.admin()).await, Some((Some(smtp()), 2)));
}

#[tokio::test]
async fn a_stale_expected_version_conflicts() {
    let f = fixture().await;
    let token = GuardedWrite::for_key("system.mail_delivery").expect("token");
    f.settings
        .write_guarded_checked(&f.cx, token, smtp(), Some(Version::INITIAL))
        .await
        .expect("first write");
    let err = f
        .settings
        .write_guarded_checked(
            &f.cx,
            token,
            json!({"transport": "ses", "host": ""}),
            Some(Version::INITIAL),
        )
        .await
        .expect_err("stale");
    assert!(matches!(err, SettingsError::VersionConflict { .. }));
    assert_eq!(stored(f.test.admin()).await, Some((Some(smtp()), 2)));
    // the right version writes
    f.settings
        .write_guarded_checked(
            &f.cx,
            token,
            json!({"transport": "ses", "host": ""}),
            Some(Version::INITIAL.next().expect("next")),
        )
        .await
        .expect("fresh");
}

#[tokio::test]
async fn the_guarded_write_audits_in_its_transaction_without_values() {
    let f = fixture().await;
    let token = GuardedWrite::for_key("system.mail_delivery").expect("token");
    f.settings
        .write_guarded_checked(&f.cx, token, smtp(), None)
        .await
        .expect("write");
    let rows: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT action, category, details FROM audit.entry WHERE action LIKE 'settings.value.%'",
    )
    .fetch_all(f.test.admin())
    .await
    .expect("audit");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "settings.value.updated");
    assert_eq!(rows[0].1, "security");
    assert_eq!(rows[0].2["key"], "system.mail_delivery");
    assert!(!rows[0].2.to_string().contains("smtp.example"));
    // a refused (stale) write leaves no row
    let _ = f.clock.now();
    let _ = f
        .settings
        .write_guarded_checked(
            &f.cx,
            token,
            json!({"transport": "ses", "host": ""}),
            Some(Version::INITIAL),
        )
        .await
        .expect_err("stale");
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action LIKE 'settings.value.%'")
            .fetch_one(f.test.admin())
            .await
            .expect("count");
    assert_eq!(n, 1);
}

#[tokio::test]
async fn a_member_never_sees_the_mail_key() {
    let f = fixture().await;
    let token = GuardedWrite::for_key("system.mail_delivery").expect("token");
    f.settings
        .write_guarded_checked(&f.cx, token, smtp(), None)
        .await
        .expect("write");
    let member = Principal::new(UserId::new(), Role::Member, PrincipalKind::Session);
    let view = f.settings.client_view(&member);
    assert!(view.settings.contains_key("system.banner"));
    assert!(!view.settings.contains_key("system.mail_delivery"));
    let cx = ctx_for(member, f.clock.clone());
    assert!(f.settings.list(&cx).await.is_err());
    assert!(f.settings.view(&cx, MAIL.name()).await.is_err());
}
