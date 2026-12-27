//! Per-plugin login roles (ADR-0115, PL1b-2 section 3.4).
//!
//! Every plugin that owns schemas has a role `workplace_plugin_<id>` (the id with `-` as `_`). The
//! migrator bootstrap creates it `NOLOGIN` with no password and makes it a member (`SET`, no
//! inherit) of the schema roles of that plugin's schemas and of nothing else; `harness_app` is not
//! a member of it. An operator enables it with `ALTER ROLE ... LOGIN PASSWORD` and puts the login
//! in `[db.plugin_pools.<id>]`. PostgreSQL checks `SET ROLE` against the session user, so a pool
//! that logs in as the plugin role cannot become another plugin's schema role.

use std::collections::BTreeMap;

use crate::Schema;
use crate::migrate::MigrationOrder;

/// The prefix of every plugin login role.
pub const PLUGIN_ROLE_PREFIX: &str = "workplace_plugin_";

/// The longest plugin id: `workplace_plugin_<id>` must fit in Postgres's 63-byte identifier limit.
pub const MAX_PLUGIN_ID_LEN: usize = 63 - PLUGIN_ROLE_PREFIX.len();

/// The login role of plugin `id`: `workplace_plugin_` plus the id with `-` as `_`.
#[must_use]
pub fn plugin_role(id: &str) -> String {
    format!("{PLUGIN_ROLE_PREFIX}{}", id.replace('-', "_"))
}

/// Whether `id` is a plugin id: `[a-z][a-z0-9-]*`, short enough for [`plugin_role`].
#[must_use]
pub fn is_plugin_id(id: &str) -> bool {
    let mut chars = id.chars();
    id.len() <= MAX_PLUGIN_ID_LEN
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The schemas of each plugin of `order`, by plugin id, in run order.
pub(crate) fn schemas_by_plugin(order: &MigrationOrder) -> BTreeMap<String, Vec<Schema>> {
    let mut out: BTreeMap<String, Vec<Schema>> = BTreeMap::new();
    for entry in order.entries() {
        if let Some(plugin) = &entry.plugin {
            out.entry(plugin.clone())
                .or_default()
                .push(entry.schema.clone());
        }
    }
    out
}
