//! Platform runtime settings (KR11 D13) registered with the module keys.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_core::{Ctx, FieldError};
use wrapt_settings::{SettingKey, SettingPatch, SettingSpec, SettingValue, SettingsError};

/// Read-only maintenance state shared with clients and the API write guard.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Maintenance {
    /// Whether writes are temporarily refused.
    pub read_only: bool,
    /// Optional short explanation shown to people.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl SettingValue for Maintenance {
    fn check(&self) -> Result<(), Vec<FieldError>> {
        if self.message.as_ref().is_some_and(|message| {
            message.chars().count() > 200 || message.chars().any(char::is_control)
        }) {
            return Err(vec![FieldError::new(
                "/value/message",
                "invalid",
                "The message must have at most 200 characters and no control characters",
            )]);
        }
        Ok(())
    }
}

/// The instance's display name (OS6c, ADR-0120 section 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InstanceName {
    /// What people see as the instance's name.
    pub name: String,
}

impl Default for InstanceName {
    fn default() -> Self {
        Self {
            name: "Wrapt".to_owned(),
        }
    }
}

impl SettingValue for InstanceName {
    fn check(&self) -> Result<(), Vec<FieldError>> {
        if (1..=80).contains(&self.name.chars().count()) && !self.name.chars().any(char::is_control)
        {
            return Ok(());
        }
        Err(vec![FieldError::new(
            "/value/name",
            "invalid",
            "The name must have 1 to 80 characters and no control characters",
        )])
    }
}

/// A deployed release to announce to instances still running another version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseAnnouncement {
    /// The deployed server version.
    pub server_version: String,
    /// The oldest client version accepted by the deployed server.
    pub min_client_version: String,
}

impl SettingValue for ReleaseAnnouncement {
    fn check(&self) -> Result<(), Vec<FieldError>> {
        let errors: Vec<_> = [
            ("server_version", &self.server_version),
            ("min_client_version", &self.min_client_version),
        ]
        .into_iter()
        .filter(|(_, value)| {
            !(1..=100).contains(&value.len())
                || !value.bytes().all(|byte| (b' '..=b'~').contains(&byte))
        })
        .map(|(field, _)| {
            FieldError::new(
                format!("/value/{field}"),
                "invalid",
                "A release version must have 1 to 100 printable ASCII characters",
            )
        })
        .collect();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

/// The maintenance switch; off by default and client-visible.
pub const MAINTENANCE: SettingKey<Maintenance> =
    SettingKey::new("system.maintenance", Maintenance::default);

/// The instance name (`system.instance_name`); "Wrapt" by default and client-visible.
pub const INSTANCE_NAME: SettingKey<InstanceName> =
    SettingKey::new("system.instance_name", InstanceName::default);

/// The instance's saved mail delivery (`system.mail_delivery`, OS6j); admin-only and guarded:
/// only the mail routes write it (version-checked), never the generic settings API.
pub const MAIL_DELIVERY: SettingKey<crate::mail_settings::MailDelivery> = SettingKey::new(
    "system.mail_delivery",
    crate::mail_settings::MailDelivery::default,
);

/// The last release announcement; absent by default and admin-only.
pub const RELEASE: SettingKey<Option<ReleaseAnnouncement>> =
    SettingKey::new("system.release", || None);

/// Announces this build after deployment, as the audited `deploy` system actor.
///
/// Loads settings without starting a refresher. Returns whether the persisted version changed;
/// announcing the same release twice writes nothing.
///
/// # Errors
/// A settings load, validation, database or audit failure.
pub async fn announce_release(app: &crate::App) -> Result<bool, SettingsError> {
    let platform = &app.platform;
    let settings = &platform.settings;
    settings.load().await?;
    let before = settings.entry(RELEASE.name()).map(|entry| entry.version);
    let updated = settings
        .update(
            &Ctx::system("deploy", platform.clock.clone()),
            RELEASE.name(),
            SettingPatch::Merge(serde_json::json!({
                "server_version": platform.release.version,
                "min_client_version": platform.release.min_client_version,
            })),
            None,
        )
        .await?;
    Ok(before != Some(updated.version))
}

pub(crate) fn specs() -> Vec<SettingSpec> {
    vec![
        MAINTENANCE
            .spec()
            .description("Read-only maintenance and its optional message")
            .admin_only(false)
            .build(),
        INSTANCE_NAME
            .spec()
            .description("The instance's display name")
            .admin_only(false)
            .build(),
        MAIL_DELIVERY
            .spec()
            .description("Outgoing mail of the instance: transport, sender, relay (no secrets)")
            .guarded()
            .build(),
        crate::terminal::gateway::SETTING
            .spec()
            .admin_only(true)
            .guarded()
            .description(
                "The service account of the gateway this server runs for the terminal of a \
                 thread; written only by the server",
            )
            .build(),
        RELEASE
            .spec()
            .description("Deployed release announcement for instances running another version")
            .build(),
    ]
}

/// One refresher owned by the process supervisor; building the task starts no IO.
pub(crate) fn refresher_task(settings: wrapt_settings::Settings) -> crate::supervise::Task {
    crate::supervise::Task::new("settings.refresher", move |token| async move {
        settings
            .spawn_refresher(token)
            .await
            .map_err(|error| format!("the settings refresher task failed: {error}"))
    })
}
