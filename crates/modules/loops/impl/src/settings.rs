//! The Loops kill switch (module author guide §11): `loops.enabled`, checked first by every
//! service method and by the module's jobs.

use wrapt_settings::{Gate, SettingKey, SettingSpec};

/// Client-visible kill switch, on by default.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("loops.enabled", Gate::on);

/// Runtime settings registered by the root-owned Loops adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the Loops module")
            .build(),
    ]
}
