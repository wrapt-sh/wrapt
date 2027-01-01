//! Typed runtime settings and feature gates (ADR-0002; KR11).
//!
//! Modules declare [`SettingKey`] constants and register their [`SettingSpec`]s in
//! [`SettingsRegistry`]. Specs decode, normalize and validate values; [`Gate`] adds
//! deterministic user and group targeting. [`SCHEMA`] and [`migrator_spec`] expose
//! the schema for persisted overrides; [`merge_patch`] implements RFC 7396 updates.
//!
//! [`Settings`] serves synchronous cached reads and database-exact admin views.
//! Updates audit and notify atomically, then use the same serialized reload path
//! as startup, polling and the notification listener.

use wrapt_db::Schema;
use wrapt_db::migrate::MigratorSpec;

mod error;
mod gate;
mod key;
mod merge;
mod plugins;
mod refresh;
mod registry;
mod service;
mod settings;
mod snapshot;
mod spec;
mod value;

pub use error::SettingsError;
pub use gate::{Gate, MAX_GATE_GROUPS, MAX_GATE_USERS, bucket};
pub use key::{SettingKey, validate_key_name};
pub use merge::merge_patch;
pub use plugins::ChangeSetting;
pub use registry::SettingsRegistry;
pub use service::{GUARDED_WRITE_KEYS, GuardedWrite, SettingPatch, SettingView};
pub use settings::{ChangeHook, ClientView, ReloadPause, Settings, SettingsConfig};
pub use snapshot::CachedEntry;
pub use spec::{Decoded, DescribedSetting, SettingScope, SettingSpec, SpecBuilder};
pub use value::{SettingKind, SettingValue};

/// The schema containing runtime setting overrides and their versions.
pub const SCHEMA: Schema = Schema::new("settings");

/// The embedded settings migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The settings migrator registered with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}
