//! What a server reads from the `relocation` schema before it builds anything (plan D8, D9): the
//! single instance row and the sealed imported keys, over a migrator connection. The app's startup
//! uses these so no other crate touches this schema's tables (ADR-0002).

use sqlx::{PgConnection, Row};
use wrapt_core::Ctx;
use wrapt_core::time::SystemClock;
use wrapt_db::migrate::{MigrationPlan, run_all};
use wrapt_db::{Db, Tx};
use wrapt_relocation_api::Mode;

use crate::crypto::Sealed;

/// The instance row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceRow {
    /// The mode.
    pub mode: Mode,
    /// Where it moved, once moved.
    pub moved_to: Option<String>,
    /// Whether the key overlay applies at every start.
    pub imported_keys_active: bool,
}

/// Whether the `relocation` schema exists (a server that was never migrated has none).
///
/// # Errors
/// A message without credentials.
pub async fn schema_present(conn: &mut PgConnection) -> Result<bool, String> {
    sqlx::query_scalar("SELECT to_regclass('relocation.instance') IS NOT NULL")
        .fetch_one(conn)
        .await
        .map_err(|e| e.to_string())
}

/// Runs the `relocation` migrator alone, and only when it has something pending, so an ordinary
/// start never takes the migration lock.
///
/// # Errors
/// A migration failure, as text.
pub async fn migrate_pending(conn: &mut PgConnection) -> Result<(), String> {
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM relocation._sqlx_migrations WHERE success")
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| e.to_string())?;
    let pending = crate::MIGRATOR
        .iter()
        .filter(|m| !m.migration_type.is_down_migration())
        .any(|m| !applied.contains(&m.version));
    if !pending {
        return Ok(());
    }
    let plan = MigrationPlan::declared([crate::migrator_spec()]).map_err(|e| e.to_string())?;
    run_all(conn, &plan).await.map_err(|e| e.to_string())?;
    Ok(())
}

/// The instance row.
///
/// # Errors
/// A message without credentials.
pub async fn read_instance(conn: &mut PgConnection) -> Result<InstanceRow, String> {
    let row = sqlx::query(
        "SELECT mode, moved_to, imported_keys_active FROM relocation.instance WHERE singleton",
    )
    .fetch_one(conn)
    .await
    .map_err(|e| e.to_string())?;
    let mode: String = row.try_get("mode").map_err(|e| e.to_string())?;
    Ok(InstanceRow {
        mode: Mode::parse(&mode).ok_or("the instance mode is unknown")?,
        moved_to: row.try_get("moved_to").map_err(|e| e.to_string())?,
        imported_keys_active: row
            .try_get("imported_keys_active")
            .map_err(|e| e.to_string())?,
    })
}

/// The sealed imported keys, by registry name. Group D2's restore writes them with
/// `Sealer::seal("imported-key", "relocation.key", name, value)`.
///
/// # Errors
/// A message without credentials.
pub async fn read_imported_keys(conn: &mut PgConnection) -> Result<Vec<(String, Sealed)>, String> {
    let rows =
        sqlx::query("SELECT name, value_sealed, value_nonce FROM relocation.key ORDER BY name")
            .fetch_all(conn)
            .await
            .map_err(|e| e.to_string())?;
    rows.iter()
        .map(|row| {
            Ok((
                row.try_get("name")
                    .map_err(|e: sqlx::Error| e.to_string())?,
                Sealed {
                    ciphertext: row.try_get("value_sealed").map_err(|e| e.to_string())?,
                    nonce: row.try_get("value_nonce").map_err(|e| e.to_string())?,
                },
            ))
        })
        .collect()
}

/// When the copy a moved computer keeps is deleted and whether the new server confirmed the
/// move: the extensions of the 410 `moved` answer. Unreadable is "not confirmed, no date".
pub async fn moved_extra(db: &Db) -> (Option<String>, bool) {
    let cx = Ctx::system("relocation.moved", std::sync::Arc::new(SystemClock));
    let read = async {
        let mut tx = Tx::begin(db, crate::SCHEMA, &cx).await.ok()?;
        let row = sqlx::query(
            "SELECT fallback_delete_at, commit_acked_at FROM relocation.instance WHERE singleton",
        )
        .fetch_one(&mut *tx)
        .await
        .ok()?;
        let _ = tx.rollback().await;
        let at: Option<wrapt_core::time::Timestamp> = row.try_get("fallback_delete_at").ok()?;
        let acked: Option<wrapt_core::time::Timestamp> = row.try_get("commit_acked_at").ok()?;
        Some((at.map(|t| t.to_string()), acked.is_some()))
    };
    read.await.unwrap_or((None, false))
}

/// The instance mode as the database says now (`None` when it cannot be read).
pub async fn current_mode(db: &Db) -> Option<Mode> {
    let cx = Ctx::system("relocation.moved", std::sync::Arc::new(SystemClock));
    let mut tx = Tx::begin(db, crate::SCHEMA, &cx).await.ok()?;
    let mode: String = sqlx::query_scalar("SELECT mode FROM relocation.instance WHERE singleton")
        .fetch_one(&mut *tx)
        .await
        .ok()?;
    let _ = tx.rollback().await;
    Mode::parse(&mode)
}
