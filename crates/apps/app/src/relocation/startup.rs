//! What a server reads before it builds anything (OV4f Group D, plan D8 and D9): the instance mode
//! in `relocation.instance` and, for a server that runs with the keys of a moved instance, the key
//! overlay.
//!
//! [`prepare`] connects with the migrator credentials, runs the `relocation` migrator alone when it
//! has something pending, reads the single instance row and, when imported keys are active,
//! unseals them and sets them through the key registry's setters so the build that follows runs
//! with the moved instance's keys. A configured value that differs from an imported one logs a
//! warning with the key **name** only. If the imported keys cannot be unsealed (the seal key
//! changed), the process refuses to start: Wrapt never runs with the wrong keys.

use std::str::FromStr;

use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use wrapt_relocation::crypto::Sealer;
use wrapt_relocation::serve;
use wrapt_relocation_api::Mode;

use super::keys;
use crate::config::AppConfig;

/// The purpose and table a moved key is sealed under (the restore seals them the same way).
pub const KEY_PURPOSE: &str = "imported-key";
/// The table of the sealed keys.
pub const KEY_TABLE: &str = "relocation.key";

/// What the instance row says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceState {
    /// The mode.
    pub mode: Mode,
    /// Where it moved, once moved.
    pub moved_to: Option<String>,
    /// Whether the key overlay applies at every start.
    pub imported_keys_active: bool,
}

impl InstanceState {
    /// A server with no `relocation` schema yet (never migrated): normal.
    #[must_use]
    pub const fn normal() -> Self {
        Self {
            mode: Mode::Normal,
            moved_to: None,
            imported_keys_active: false,
        }
    }
}

/// What the overlay changed (names only).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OverlayReport {
    /// The keys the overlay set.
    pub applied: Vec<String>,
    /// The keys whose configured value differs from the imported one (the imported one wins).
    pub differing: Vec<String>,
}

/// Reads the instance mode and applies the key overlay to `config`.
///
/// # Errors
/// A message without credentials: the database cannot be reached, a `relocation` migration
/// failed, or the imported keys cannot be unsealed ("the move's seal key changed").
pub async fn prepare(config: &mut AppConfig) -> Result<InstanceState, String> {
    let options = PgConnectOptions::from_str(config.migrator_url().expose())
        .map_err(|_| "the migrator URL cannot be parsed".to_owned())?;
    let mut conn = PgConnection::connect_with(&options)
        .await
        .map_err(|e| format!("cannot connect with the migrator credentials: {e}"))?;
    let result = prepare_on(config, &mut conn).await;
    let _ = conn.close().await;
    result
}

async fn prepare_on(
    config: &mut AppConfig,
    conn: &mut PgConnection,
) -> Result<InstanceState, String> {
    if !serve::schema_present(conn).await? {
        return Ok(InstanceState::normal());
    }
    serve::migrate_pending(conn).await?;
    let row = serve::read_instance(conn).await?;
    let state = InstanceState {
        mode: row.mode,
        moved_to: row.moved_to,
        imported_keys_active: row.imported_keys_active,
    };
    if state.imported_keys_active {
        let report = apply_overlay(config, conn).await?;
        tracing::info!(
            keys = report.applied.len(),
            "move: running with the keys of the moved instance"
        );
    }
    Ok(state)
}

/// Unseals every imported key and sets it on `config` through the registry.
///
/// # Errors
/// The seal key is missing, or a key does not unseal: "the move's seal key changed".
pub async fn apply_overlay(
    config: &mut AppConfig,
    conn: &mut PgConnection,
) -> Result<OverlayReport, String> {
    let sealed_keys = serve::read_imported_keys(conn).await?;
    if sealed_keys.is_empty() {
        return Ok(OverlayReport::default());
    }
    let sealer = config
        .relocation
        .seal_key_required(config.env_name())
        .map(Sealer::new)
        .map_err(|e| format!("the moved instance's keys cannot be read: {e}"))?;
    let mut report = OverlayReport::default();
    for (name, sealed) in sealed_keys {
        let plain = sealer
            .open(KEY_PURPOSE, KEY_TABLE, &name, &sealed)
            .map_err(|_| {
                "the move's seal key changed: the imported keys cannot be read".to_owned()
            })?;
        let value = String::from_utf8(plain).map_err(|_| {
            "an imported key is not readable: the move's seal key changed".to_owned()
        })?;
        let Some(def) = keys::key(&name) else {
            tracing::warn!(key = %name, "move: an imported key has no place in this version; ignored");
            continue;
        };
        if (def.get)(config).is_some_and(|configured| configured != value) {
            tracing::warn!(
                key = %name,
                "move: the configured value of this key differs from the moved instance's; the moved instance's key is used"
            );
            report.differing.push(name.clone());
        }
        (def.set)(config, value);
        report.applied.push(name);
    }
    Ok(report)
}

/// The refusal a command prints in `moved` or `receiving` (exit code 2).
#[must_use]
pub fn refusal(mode: Mode, command: &str) -> String {
    match mode {
        Mode::Moved => format!(
            "`{command}` is not available: this Wrapt moved to another server and only says so. \
             To bring it back, use `wrapt-server move reopen`."
        ),
        _ => format!(
            "`{command}` is not available: this server is receiving a move and serves nothing \
             before the cutover. To release it, use `wrapt-server move discard`."
        ),
    }
}
