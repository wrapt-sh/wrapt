//! The `projects.isolation` workspace setting (ADR-0112 "Rollout gate"): off by default, guarded
//! so that only `:activateIsolation` writes it.

use wrapt_settings::{SettingKey, SettingSpec};

/// `projects.isolation`: whether the project term, module switches and member sets apply.
pub const ISOLATION: SettingKey<bool> = SettingKey::new("projects.isolation", || false);

/// The registrations this crate adds to the settings registry: `(owner module, spec)`.
#[must_use]
pub fn setting_specs() -> Vec<(String, SettingSpec)> {
    vec![(
        "projects".to_owned(),
        ISOLATION
            .spec()
            .description(
                "Whether projects isolate modules and data (off until every module has adopted \
                 projects). Written only by the activation endpoint.",
            )
            .guarded()
            .build(),
    )]
}
