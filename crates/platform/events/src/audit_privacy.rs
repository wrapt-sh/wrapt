//! Privacy functions of the audit schema (ADR-0006, ADR-0019 section 2, SV7 G4).
//!
//! The audit schema is append-only for its role, so reads use the audit role and the two
//! permitted writes (nulling `ip` and `user_agent`) run on the DDL pool as `harness_migrator`,
//! the pattern of `events.partitions` ([`crate::maintenance`]). Nothing here deletes a row or
//! touches any other column.

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::privacy::{
    Done, DoneKind, ExportedRow, ExportedSection, Found, PrivacyFailure, count,
};
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, ProcessKind, Tx, begin_bounded};

use crate::AUDIT_SCHEMA;

const ENTRY: &str = "audit.entry";
const AGENT_CALL: &str = "audit.agent_call";

fn db(e: &dyn std::fmt::Display) -> PrivacyFailure {
    PrivacyFailure::unavailable(e)
}

/// How many audit rows name the users `user_ids` as actor, by table.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn find(db_: &Db, cx: &Ctx, user_ids: &[Uuid]) -> Result<Vec<Found>, PrivacyFailure> {
    let mut tx = Tx::begin(db_, AUDIT_SCHEMA, cx).await.map_err(|e| db(&e))?;
    let c: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM audit.entry WHERE actor_user_id = ANY($1)),
                (SELECT count(*) FROM audit.agent_call WHERE actor_user_id = ANY($1))",
    )
    .bind(user_ids)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| db(&e))?;
    tx.rollback().await.map_err(|e| db(&e))?;
    let mut out = vec![
        Found::new(ENTRY, "actor", count(c.0)),
        Found::new(AGENT_CALL, "actor", count(c.1)),
    ];
    out.retain(|f| f.count > 0);
    Ok(out)
}

/// The users' audit entries: category, action, outcome, subject, time and details (content-free
/// by the audit content gate). Personal rows.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn export(
    db_: &Db,
    cx: &Ctx,
    user_ids: &[Uuid],
) -> Result<Vec<ExportedSection>, PrivacyFailure> {
    let mut tx = Tx::begin(db_, AUDIT_SCHEMA, cx).await.map_err(|e| db(&e))?;
    let mut sections = Vec::new();
    for (store, sql) in [
        (
            ENTRY,
            "SELECT jsonb_build_object('category', category, 'action', action, 'outcome', outcome,
                    'subject', subject_ref, 'occurred_at', occurred_at, 'details', details)
             FROM audit.entry WHERE actor_user_id = ANY($1) ORDER BY occurred_at, id",
        ),
        (
            AGENT_CALL,
            "SELECT jsonb_build_object('category', category, 'action', action, 'outcome', outcome,
                    'subject', subject_ref, 'occurred_at', occurred_at, 'details', details)
             FROM audit.agent_call WHERE actor_user_id = ANY($1) ORDER BY occurred_at, id",
        ),
    ] {
        let rows: Vec<Value> = sqlx::query_scalar(sql)
            .bind(user_ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| db(&e))?;
        if !rows.is_empty() {
            sections.push(ExportedSection {
                store,
                rows: rows.into_iter().map(ExportedRow::personal).collect(),
            });
        }
    }
    tx.rollback().await.map_err(|e| db(&e))?;
    Ok(sections)
}

async fn migrator_tx(
    ddl: &PgPool,
) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, PrivacyFailure> {
    // Runs in a job: the worker's statement timeout (60 s, ADR-0003).
    let mut tx = begin_bounded(ddl, ProcessKind::Worker.default_statement_timeout())
        .await
        .map_err(|e| db(&e))?;
    sqlx::query("SET LOCAL ROLE harness_migrator")
        .execute(&mut *tx)
        .await
        .map_err(|e| db(&e))?;
    sqlx::query("SET LOCAL lock_timeout = '5s'")
        .execute(&mut *tx)
        .await
        .map_err(|e| db(&e))?;
    Ok(tx)
}

/// Nulls `ip` and `user_agent` on the users' audit rows (the DDL pool, as `harness_migrator`).
/// The rows themselves stay (legitimate interest, ADR-0019 section 2). Idempotent.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn erase_network(ddl: &PgPool, user_ids: &[Uuid]) -> Result<Vec<Done>, PrivacyFailure> {
    let mut tx = migrator_tx(ddl).await?;
    let mut out = Vec::new();
    for (store, sql) in [
        (
            ENTRY,
            "UPDATE audit.entry SET ip = NULL, user_agent = NULL
             WHERE actor_user_id = ANY($1) AND (ip IS NOT NULL OR user_agent IS NOT NULL)",
        ),
        (
            AGENT_CALL,
            "UPDATE audit.agent_call SET ip = NULL, user_agent = NULL
             WHERE actor_user_id = ANY($1) AND (ip IS NOT NULL OR user_agent IS NOT NULL)",
        ),
    ] {
        let n = sqlx::query(sql)
            .bind(user_ids)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?
            .rows_affected();
        out.push(Done::new(store, DoneKind::Pseudonymized, n));
    }
    tx.commit().await.map_err(|e| db(&e))?;
    Ok(out)
}

/// Nulls `ip` and `user_agent` on every audit row older than `before` (rule `audit.network`),
/// on the DDL pool as `harness_migrator`. Returns the rows changed in `audit.entry` and
/// `audit.agent_call`.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn trim_network(ddl: &PgPool, before: Timestamp) -> Result<(u64, u64), PrivacyFailure> {
    let mut tx = migrator_tx(ddl).await?;
    let mut counts = [0_u64; 2];
    for (i, sql) in [
        "UPDATE audit.entry SET ip = NULL, user_agent = NULL
         WHERE occurred_at < $1 AND (ip IS NOT NULL OR user_agent IS NOT NULL)",
        "UPDATE audit.agent_call SET ip = NULL, user_agent = NULL
         WHERE occurred_at < $1 AND (ip IS NOT NULL OR user_agent IS NOT NULL)",
    ]
    .into_iter()
    .enumerate()
    {
        counts[i] = sqlx::query(sql)
            .bind(before)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?
            .rows_affected();
    }
    tx.commit().await.map_err(|e| db(&e))?;
    Ok((counts[0], counts[1]))
}

#[cfg(test)]
mod bounded_tests {
    use super::*;

    #[tokio::test]
    async fn the_migrator_transaction_carries_the_job_statement_timeout() {
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        let mut tx = migrator_tx(test.admin()).await.ok().unwrap();
        let seen: String = sqlx::query_scalar("SHOW statement_timeout")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(seen, "1min");
    }
}
