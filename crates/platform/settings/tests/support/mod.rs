//! Shared fixtures for runtime settings integration tests.

#![allow(dead_code, clippy::expect_used)]

use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_core::{Ctx, Timestamp};
use wrapt_settings::{Gate, SettingKey, SettingValue, Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

pub const FLAG: SettingKey<bool> = SettingKey::new("tasks.flag", || false);
pub const LIMIT: SettingKey<u32> = SettingKey::new("tasks.limit", || 10);
pub const ENABLED: SettingKey<Gate> = SettingKey::new("tasks.enabled", Gate::on);
pub const ALPHA: SettingKey<Gate> = SettingKey::new("tasks.alpha", Gate::off);
pub const HIDDEN: SettingKey<String> = SettingKey::new("tasks.hidden", || "private".into());
pub const PRIVATE_GATE: SettingKey<Gate> = SettingKey::new("tasks.private", Gate::on);
pub const NOTICE: SettingKey<Notice> = SettingKey::new("tasks.notice", Notice::default);
pub const OPTIONAL: SettingKey<Option<String>> = SettingKey::new("tasks.optional", || None);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Notice {
    pub active: bool,
    pub message: String,
}

impl Default for Notice {
    fn default() -> Self {
        Self {
            active: false,
            message: "No maintenance".into(),
        }
    }
}

impl SettingValue for Notice {}

pub fn registry() -> SettingsRegistry {
    SettingsRegistry::build(
        vec![
            FLAG.spec()
                .description("A public flag")
                .admin_only(false)
                .build(),
            LIMIT.spec().admin_only(false).build(),
            ENABLED.spec().admin_only(false).build(),
            ALPHA.spec().admin_only(false).build(),
            HIDDEN.spec().build(),
            PRIVATE_GATE.spec().build(),
            NOTICE.spec().build(),
            OPTIONAL.spec().build(),
        ]
        .into_iter()
        .map(|spec| ("tasks".into(), spec))
        .collect(),
    )
    .expect("valid settings registry")
}

pub struct Fixture {
    pub test: TestDb,
    pub settings: Settings,
    pub clock: Arc<ManualClock>,
    pub cx: Ctx,
}

impl Fixture {
    pub async fn new() -> Self {
        Self::with_config(SettingsConfig::default()).await
    }

    pub async fn with_config(config: SettingsConfig) -> Self {
        let test = TestDb::new().await.expect("test database");
        // The composition root owns deploy-time grants; reproduce its audit grant
        // on this test database without changing platform migrations.
        sqlx::raw_sql("GRANT USAGE ON SCHEMA audit TO harness_settings; GRANT INSERT ON audit.entry TO harness_settings")
            .execute(test.admin()).await.expect("settings audit grants");
        let clock = manual_clock();
        let principal = Principal::new(UserId::new(), Role::Admin, PrincipalKind::Session)
            .with_auth_time(clock.now());
        let cx = ctx_for(principal, clock.clone());
        let settings = Settings::new(test.db().clone(), clock.clone(), registry(), config);
        Self {
            test,
            settings,
            clock,
            cx,
        }
    }

    pub fn other(&self, config: SettingsConfig) -> Settings {
        self.other_with(registry(), config)
    }

    pub fn other_with(&self, registry: SettingsRegistry, config: SettingsConfig) -> Settings {
        Settings::new(self.test.db().clone(), self.clock.clone(), registry, config)
    }
}

pub fn at() -> Timestamp {
    "2026-10-20T13:06:11Z".parse().expect("fixed timestamp")
}

pub async fn seed(pool: &PgPool, key: &str, value: Option<Value>, version: i64) {
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_at) VALUES ($1, $2, $3, $4) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = EXCLUDED.version, updated_at = EXCLUDED.updated_at")
        .bind(key).bind(value).bind(version).bind(at()).execute(pool).await.expect("seed setting");
}

pub async fn audit_count(test: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM audit.entry")
        .fetch_one(test.admin())
        .await
        .expect("audit count")
}
