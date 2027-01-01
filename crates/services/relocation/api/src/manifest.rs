//! The manifest of the move bundle `wrapt-move-bundle.v1` (plan D4, D5): the first entry of every
//! bundle. It carries versions, counts and key check values, never key material.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// One applied migration of a schema: its version and the checksum of its text (lowercase hex,
/// as stored in `<schema>._sqlx_migrations`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MigrationEntry {
    /// The migration's version.
    pub version: i64,
    /// The checksum, lowercase hex.
    pub checksum: String,
}

/// One object-store bucket in the bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketEntry {
    /// The bucket's name (equal on both sides, plan D4).
    pub name: String,
    /// The number of objects.
    pub objects: u64,
    /// Their total size in bytes.
    pub bytes: u64,
}

/// One key of the key registry (plan D5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyEntry {
    /// The key's registry name, such as `privacy_pepper`.
    pub name: String,
    /// Whether the source has the key configured.
    pub configured: bool,
    /// `HMAC-SHA256(key, "wrapt-move.v1/check/<name>")`, first 16 bytes, hex. Empty when the key
    /// is not configured.
    pub check: String,
}

/// One store a key protects (plan D5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreEntry {
    /// The store's name, such as `identity.auth_provider_secret`.
    pub name: String,
    /// The registry name of the key that protects it.
    pub key: String,
    /// Whether the store holds rows on the source.
    pub has_rows: bool,
}

/// A sign-in provider as the source had it (OV4g plan D6): what the new server needs to list the
/// callback address the provider's console must learn. No client id, secret or issuer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InventorySignIn {
    /// The provider's row id on the source.
    pub id: String,
    /// `google` or `oidc`.
    pub kind: String,
    /// The provider's slug.
    pub slug: String,
    /// The name on the sign-in page.
    pub name: String,
    /// The callback path (`/auth/callback` or `/auth/oidc/<slug>/callback`).
    pub callback_path: String,
    /// Whether people could sign in with it on the source.
    pub configured: bool,
    /// Whether it passed its test at the new address during the move.
    pub tested_at_new_origin: bool,
}

/// A registration at an integration provider that held the source's address (OV4g plan D6): an
/// OAuth redirect, a webhook or Google Calendar push. The path is a template: a webhook's
/// endpoint token is never here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InventoryBinding {
    /// The provider id.
    pub provider: String,
    /// The provider's display name.
    pub name: String,
    /// `oauth_redirect`, `webhook` or `push`.
    pub kind: String,
    /// The path without any token, such as `/v1/github/{token}`.
    pub path: String,
    /// How many connections the registration serves.
    pub connections: u32,
    /// Whether the source held what the provider needs (an OAuth app, a push address).
    pub configured: bool,
    /// The connection a webhook belongs to (its id, not a secret).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
}

/// What held the source's address, for the new server's reconnect list (OV4g plan D6).
/// Sanitised: ids, names, paths and counts, never a secret, token or client id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OriginInventoryV1 {
    /// The sign-in providers.
    pub sign_in: Vec<InventorySignIn>,
    /// The integration registrations.
    pub integrations: Vec<InventoryBinding>,
}

/// A home reservation the source leaves behind (OV4g3): the pairing and the server row the
/// reservation was made for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftHomeV1 {
    /// The pairing id.
    pub pairing: Uuid,
    /// The `relocation.server` row of the source the reservation was made for.
    pub server: Uuid,
}

/// The manifest (plan D4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Always [`crate::BUNDLE_FORMAT`].
    pub format: String,
    /// The source's release.
    pub source_release: String,
    /// The source's public origin.
    pub source_origin: String,
    /// When the bundle was made (RFC 3339).
    pub created_at: String,
    /// The applied migrations of each dumped schema, in order.
    pub migrations: BTreeMap<String, Vec<MigrationEntry>>,
    /// The buckets the bundle carries.
    pub buckets: Vec<BucketEntry>,
    /// The queues the move paused (the target resumes exactly these).
    pub queues_paused_by_move: Vec<String>,
    /// The key registry as the source sees it.
    pub keys: Vec<KeyEntry>,
    /// The stores the keys protect.
    pub stores: Vec<StoreEntry>,
    /// The people the target issues one-time links for (user ids; the links are not here).
    pub one_time_link_users: Vec<String>,
    /// What held the source's address (OV4g plan D6). Absent in a bundle of an older release,
    /// which still restores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_inventory: Option<OriginInventoryV1>,
    /// The home reservations this source leaves (OV4g3): every reserved pairing of the source
    /// except the one this move installs Wrapt on. `None` from a source that predates it, or
    /// when the source could not tell which reservation is the move's own; the new Wrapt then
    /// clears nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_homes: Option<Vec<LeftHomeV1>>,
    /// The plugins that are programs of their own. Each has a `package` and a `plugin_db` entry
    /// in the bundle. Only for a target that said what it can run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<MovedPlugin>,
}

/// A plugin in the bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedPlugin {
    /// Its id.
    pub id: String,
    /// Its name for people.
    pub name: String,
    /// The installed version.
    pub version: String,
    /// Its database schema.
    pub schema: String,
    /// The platform its package is built for: the target's.
    pub platform: String,
    /// The space its package takes there, packed and unpacked.
    pub bytes: u64,
}

/// Whether `value` looks like a check value: 32 lowercase hex digits.
#[must_use]
pub fn check_value_is_well_formed(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
