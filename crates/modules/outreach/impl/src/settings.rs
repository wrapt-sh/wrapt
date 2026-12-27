//! Runtime settings (module author guide section 11).

use wrapt_settings::{Gate, SettingKey, SettingSpec};

/// Client-visible kill switch, on by default and enforced first by every service operation. Off:
/// REST send and drafts answer `503 mail_disabled` and the MCP tools refuse; the consumers, the
/// sweeper and the privacy handler keep running.
pub const ENABLED: SettingKey<Gate> = SettingKey::new("outreach.enabled", Gate::on);

/// Runtime settings registered by the root-owned Outreach adapter.
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ENABLED
            .spec()
            .admin_only(false)
            .description("Kill switch for the Mail (Outreach) module")
            .build(),
    ]
}
