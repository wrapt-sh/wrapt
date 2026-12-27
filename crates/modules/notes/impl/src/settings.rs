//! The module's kill switch (plan D22, module author guide §11).

use wrapt_settings::{Gate, SettingKey, SettingSpec};

/// Notes' client-visible kill switch, on by default; every service method checks it.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("notes.enabled", Gate::on);

/// Runtime keys the composition root registers for this module.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the Notes module: when off, every notes call answers 503")
            .build(),
    ]
}
