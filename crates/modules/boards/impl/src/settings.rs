//! The module's kill switch (module author guide section 11).

use wrapt_settings::{Gate, SettingKey, SettingSpec};

/// Boards' client-visible kill switch, on by default; every service method checks it.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("boards.enabled", Gate::on);

/// Runtime keys the composition root registers for this module.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description(
                "Kill switch for the Boards module: when off, every boards call answers 503",
            )
            .build(),
    ]
}
