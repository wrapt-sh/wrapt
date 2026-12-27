//! Runtime gate and housekeeping window (plan D16 and module author guide §11).

use wrapt_core::FieldError;
use wrapt_settings::{Gate, SettingKey, SettingSpec};

/// Client-visible kill switch, on by default and enforced first by every service operation.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("tasks.enabled", Gate::on);
/// Admin-only age in days after which closed tasks are auto-archived (1 through 3650).
pub const ARCHIVE_AFTER_DAYS: SettingKey<u32> = SettingKey::new("tasks.archive_after_days", || 180);

fn archive_days(value: &u32) -> Result<(), Vec<FieldError>> {
    if (1..=3650).contains(value) {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "out_of_range",
            "Archive age must be between 1 and 3650 days.",
        )])
    }
}

/// Runtime settings registered by the root-owned Tasks adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the Tasks module")
            .build(),
        ARCHIVE_AFTER_DAYS
            .spec()
            .description("Days after completion or cancellation before automatic archiving")
            .validate(archive_days)
            .build(),
        crate::github::settings::spec(),
    ]
}
