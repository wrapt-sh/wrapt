//! What the shell removes when a plugin that is a program of its own is purged.

use wrapt_core::Ctx;
use wrapt_db::{Db, DbError, Tx};

use crate::SCHEMA;

/// Removes the Inbox items of a purged plugin and what people chose for them. `module` is the
/// first part of the plugin's Inbox types. Items of Wrapt itself about a record of the plugin, such
/// as an answer to a comment, go too: `prefixes` are those of its record keys. Comments stay with the empty records, as after the
/// purge of a compiled-in plugin. Idempotent.
///
/// # Errors
/// A database error.
pub async fn purge_module(
    db: &Db,
    cx: &Ctx,
    module: &str,
    prefixes: &[String],
) -> Result<(), DbError> {
    let own = format!("{module}.");
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    for statement in [
        "DELETE FROM shell.inbox_occurrence WHERE starts_with(type_id, $1)",
        "DELETE FROM shell.inbox_item WHERE starts_with(type_id, $1)",
        "DELETE FROM shell.notification_pref WHERE starts_with(type_or_class, $1)",
    ] {
        sqlx::query(statement)
            .bind(&own)
            .execute(&mut *tx)
            .await
            .map_err(DbError::from_sqlx)?;
    }
    sqlx::query("DELETE FROM shell.inbox_item WHERE split_part(subject_ref, '-', 1) = ANY($1)")
        .bind(prefixes)
        .execute(&mut *tx)
        .await
        .map_err(DbError::from_sqlx)?;
    tx.commit().await
}
