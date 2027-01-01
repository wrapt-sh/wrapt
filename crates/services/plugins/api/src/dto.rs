//! The plugins service's data types.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Timestamp;

/// Where a plugin stands (`plugins.plugin.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    /// Installed and running.
    Enabled,
    /// Switched off: routes, tools, jobs and search providers are gated, data is kept, privacy
    /// handlers and retention keep running.
    Disabled,
    /// Removed, data kept: like `disabled`, and the only state a purge starts from.
    Maintenance,
    /// Its data was deleted through its purge handler.
    Purged,
}

impl PluginState {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
            Self::Maintenance => "maintenance",
            Self::Purged => "purged",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "enabled" => Some(Self::Enabled),
            "disabled" => Some(Self::Disabled),
            "maintenance" => Some(Self::Maintenance),
            "purged" => Some(Self::Purged),
            _ => None,
        }
    }

    /// Whether the plugin's routes, tools, jobs, search providers and review handlers run.
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

/// An installed plugin as the admin sees it. The `removable` and `core` flags and the `requires`
/// list come from the plugin's manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PluginView {
    /// The plugin id (`meetings`, `ab-tests`).
    pub id: String,
    /// The display name.
    pub name: String,
    /// The installed version.
    pub version: String,
    /// `native`, `service`, `content` or `process`.
    pub tier: String,
    /// `module`, `skin`, `harness`, ...
    pub kind: String,
    /// The current state.
    pub state: PluginState,
    /// Whether the manifest allows removal.
    pub removable: bool,
    /// A core plugin never changes state.
    pub core: bool,
    /// The plugins this one requires (ids).
    pub requires: Vec<String>,
    /// Shared records other plugins build on (a foundation): switching it off takes its
    /// dependents with it. Left out of the JSON unless true.
    #[serde(default, skip_serializing_if = "is_false")]
    pub foundation: bool,
    /// The plugins this one uses when they are installed (`dependencies.optional`). Left out of
    /// the JSON when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional: Vec<String>,
    /// The foundation whose switch-off disabled this plugin; cleared on its next state change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cascade_from: Option<String>,
    /// The marketplace it came from (`first-party` for the monorepo).
    pub marketplace: String,
    /// The last state change.
    pub updated_at: Timestamp,
    /// A service plugin's token and signing secret, present only in the install, upgrade, enable
    /// and rotate answers that minted them (shown once, never stored in an idempotency record).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credentials: Option<crate::service_tier::ServiceCredentials>,
    /// The program of a plugin that is a program of its own (`process`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<Box<PluginProgram>>,
    /// A newer version in its marketplace that this Wrapt can run, as of the last check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<String>,
    /// Its marketplace took the installed version back. Left out of the JSON unless true.
    #[serde(default, skip_serializing_if = "is_false")]
    pub withdrawn: bool,
}

/// What is known about the program of a process plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PluginProgram {
    /// `running`, `starting`, `stopped`, `failed` (it starts again after a pause), `paused` (an
    /// update is under way), `maintenance` (the plugin is off and the program works on its
    /// data: a privacy request, retention) or `purging` (its data is being deleted).
    pub state: String,
    /// The version that runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// The version of an installation or update that is under way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changing_to: Option<String>,
    /// Why it does not run, or why the last update was taken back. Only for administrators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

// serde's `skip_serializing_if` takes a function over a reference.
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(b: &bool) -> bool {
    !*b
}

/// The optional body of `POST /plugins/{id}:disable` and `:remove`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginChangeRequest {
    /// Also switch off the foundation's dependents, if the foundation's enabled dependents are
    /// exactly the ones the admin saw. Only a foundation takes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cascade: Option<CascadeRequest>,
}

/// What the admin saw before confirming a cascade.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CascadeRequest {
    /// The ids of the enabled dependents (every enabled plugin that requires the foundation,
    /// directly or through others), compared as a set.
    pub expected: Vec<String>,
}

/// The optional body of `POST /plugins/{id}:enable`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PluginEnableRequest {
    /// Also enable the target's requirements that are off, if they are exactly these ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub with_requirements: Option<Vec<String>>,
    /// Enabling a foundation: also enable these plugins, which were switched off with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<Vec<String>>,
}

/// `POST /plugins/{id}:purge`: the plugin id typed again, so a purge is never an accident.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PurgeRequest {
    /// Must equal the plugin id.
    pub confirm: String,
}

/// One plugin's state and nothing else: what the shell needs to hide a disabled module. Readable
/// by any signed-in person, guests included (`GET /plugins/availability`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PluginAvailability {
    /// The plugin id.
    pub id: String,
    /// The current state.
    pub state: PluginState,
    /// The iframe panels of an enabled service plugin, in manifest order. Empty, and left out of
    /// the JSON, for every other plugin (native, content, runner, disabled, removed, purged).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panels: Vec<PanelRef>,
}

/// One iframe panel of a service plugin: what the host needs to embed it (PL8-2). No token,
/// secret or health data is ever part of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PanelRef {
    /// The panel id, unique within the plugin.
    pub id: String,
    /// The title shown in the host.
    pub title: String,
    /// The absolute iframe source: the approved `service.endpoint` joined with the panel path,
    /// with no query and no fragment.
    pub url: String,
}

/// One of the caller's preferences for a plugin's screens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PluginPref {
    /// The key: 1 to 64 characters of `[a-z0-9_.-]`.
    pub key: String,
    /// The JSON value, at most 16 KiB serialized.
    pub value: serde_json::Value,
    /// When it was last written.
    pub updated_at: Timestamp,
}
