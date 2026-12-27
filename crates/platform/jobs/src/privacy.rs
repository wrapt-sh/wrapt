//! Privacy functions of the jobs schema (ADR-0006 "Privacy and erasure", ADR-0007, ADR-0019,
//! SV7 G4). Finished jobs and workflow runs that carry the subject's text are
//! deleted. Pending and running ones are not exempt: their `args`, `errors`, `progress`, workflow
//! `data`, step outcomes and signal payloads are redacted string by string, ids and keys intact,
//! so they still run.

use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::privacy::{Done, DoneKind, Found, PrivacyFailure, RedactJson, RedactText, count};
use wrapt_db::{Db, Tx};

use crate::SCHEMA;

const JOB: &str = "jobs.job";
const RUN: &str = "jobs.workflow_run";
const STEP: &str = "jobs.workflow_step";
const SIGNAL: &str = "jobs.workflow_signal";

const JOB_MATCH: &str = "(args::text ILIKE ANY($1) OR errors::text ILIKE ANY($1)
                          OR progress::text ILIKE ANY($1))";
const RUN_MATCH: &str = "(data::text ILIKE ANY($1) OR error ILIKE ANY($1)
      OR id IN (SELECT run_id FROM jobs.workflow_step
                 WHERE outcome::text ILIKE ANY($1) OR error ILIKE ANY($1))
      OR id IN (SELECT run_id FROM jobs.workflow_signal WHERE payload::text ILIKE ANY($1)))";

fn db(e: &dyn std::fmt::Display) -> PrivacyFailure {
    PrivacyFailure::unavailable(e)
}

/// Jobs, workflow runs and signals whose text matches `like_patterns`.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn find(
    db_: &Db,
    cx: &Ctx,
    like_patterns: &[String],
) -> Result<Vec<Found>, PrivacyFailure> {
    let mut tx = Tx::begin(db_, SCHEMA, cx).await.map_err(|e| db(&e))?;
    let sql = format!(
        "SELECT (SELECT count(*) FROM jobs.job WHERE {JOB_MATCH}),
                (SELECT count(*) FROM jobs.workflow_run WHERE {RUN_MATCH}),
                (SELECT count(*) FROM jobs.workflow_signal WHERE payload::text ILIKE ANY($1))"
    );
    let c: (i64, i64, i64) = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(like_patterns)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| db(&e))?;
    tx.rollback().await.map_err(|e| db(&e))?;
    let mut out = vec![
        Found::new(JOB, "text", count(c.0)),
        Found::new(RUN, "text", count(c.1)),
        Found::new(SIGNAL, "text", count(c.2)),
    ];
    out.retain(|f| f.count > 0);
    Ok(out)
}

/// Deletes matching finished jobs and runs, redacts matching live ones. Idempotent.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn erase(
    db_: &Db,
    cx: &Ctx,
    like_patterns: &[String],
    redact_text: RedactText<'_>,
    redact_json: RedactJson<'_>,
) -> Result<Vec<Done>, PrivacyFailure> {
    if like_patterns.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = Tx::begin(db_, SCHEMA, cx).await.map_err(|e| db(&e))?;
    let (mut jobs_deleted, mut runs_deleted, mut steps_deleted, mut signals_deleted) =
        (0_u64, 0_u64, 0_u64, 0_u64);
    let (mut jobs_redacted, mut runs_redacted, mut steps_redacted, mut signals_redacted) =
        (0_u64, 0_u64, 0_u64, 0_u64);

    // Finished runs first, with their steps and signals.
    let finished_runs: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM jobs.workflow_run
         WHERE state IN ('completed', 'failed', 'cancelled') AND {RUN_MATCH}"
    )))
    .bind(like_patterns)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| db(&e))?;
    if !finished_runs.is_empty() {
        signals_deleted += sqlx::query("DELETE FROM jobs.workflow_signal WHERE run_id = ANY($1)")
            .bind(&finished_runs)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?
            .rows_affected();
        steps_deleted += sqlx::query("DELETE FROM jobs.workflow_step WHERE run_id = ANY($1)")
            .bind(&finished_runs)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?
            .rows_affected();
        runs_deleted += sqlx::query("DELETE FROM jobs.workflow_run WHERE id = ANY($1)")
            .bind(&finished_runs)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?
            .rows_affected();
    }

    // Finished jobs.
    jobs_deleted += sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM jobs.job
         WHERE state IN ('completed', 'discarded', 'cancelled') AND {JOB_MATCH}"
    )))
    .bind(like_patterns)
    .execute(&mut *tx)
    .await
    .map_err(|e| db(&e))?
    .rows_affected();

    // Live jobs: redact in place.
    let rows: Vec<(Uuid, Value, Value, Option<Value>)> =
        sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT id, args, errors, progress FROM jobs.job
         WHERE state IN ('available', 'running', 'retryable') AND {JOB_MATCH}"
        )))
        .bind(like_patterns)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| db(&e))?;
    for (id, mut args, mut errors, mut progress) in rows {
        let a = redact_json(&mut args);
        let b = redact_json(&mut errors);
        let c = progress.as_mut().is_some_and(redact_json);
        if a || b || c {
            sqlx::query("UPDATE jobs.job SET args = $2, errors = $3, progress = $4 WHERE id = $1")
                .bind(id)
                .bind(args)
                .bind(errors)
                .bind(progress)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?;
            jobs_redacted += 1;
        }
    }

    // Live runs (running, waiting): data, error, step outcomes and errors, signal payloads.
    let rows: Vec<(Uuid, Value, Option<String>)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT id, data, error FROM jobs.workflow_run
         WHERE state IN ('running', 'waiting') AND {RUN_MATCH}"
    )))
    .bind(like_patterns)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| db(&e))?;
    for (id, mut data, error) in rows {
        let a = redact_json(&mut data);
        let new_error = error.as_deref().and_then(redact_text);
        if a || new_error.is_some() {
            sqlx::query("UPDATE jobs.workflow_run SET data = $2, error = $3 WHERE id = $1")
                .bind(id)
                .bind(data)
                .bind(new_error.or(error))
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?;
            runs_redacted += 1;
        }
        let steps: Vec<(i64, Option<Value>, Option<String>)> = sqlx::query_as(
            "SELECT seq, outcome, error FROM jobs.workflow_step
             WHERE run_id = $2 AND (outcome::text ILIKE ANY($1) OR error ILIKE ANY($1))",
        )
        .bind(like_patterns)
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| db(&e))?;
        for (seq, mut outcome, error) in steps {
            let a = outcome.as_mut().is_some_and(redact_json);
            let new_error = error.as_deref().and_then(redact_text);
            if a || new_error.is_some() {
                sqlx::query(
                    "UPDATE jobs.workflow_step SET outcome = $3, error = $4
                     WHERE run_id = $1 AND seq = $2",
                )
                .bind(id)
                .bind(seq)
                .bind(outcome)
                .bind(new_error.or(error))
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?;
                steps_redacted += 1;
            }
        }
        let signals: Vec<(Uuid, Value)> = sqlx::query_as(
            "SELECT id, payload FROM jobs.workflow_signal
             WHERE run_id = $2 AND payload::text ILIKE ANY($1)",
        )
        .bind(like_patterns)
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| db(&e))?;
        for (signal, mut payload) in signals {
            if redact_json(&mut payload) {
                sqlx::query("UPDATE jobs.workflow_signal SET payload = $2 WHERE id = $1")
                    .bind(signal)
                    .bind(payload)
                    .execute(&mut *tx)
                    .await
                    .map_err(|e| db(&e))?;
                signals_redacted += 1;
            }
        }
    }
    tx.commit().await.map_err(|e| db(&e))?;
    Ok(vec![
        Done::new(JOB, DoneKind::Deleted, jobs_deleted),
        Done::new(JOB, DoneKind::Redacted, jobs_redacted),
        Done::new(RUN, DoneKind::Deleted, runs_deleted),
        Done::new(RUN, DoneKind::Redacted, runs_redacted),
        Done::new(STEP, DoneKind::Deleted, steps_deleted),
        Done::new(STEP, DoneKind::Redacted, steps_redacted),
        Done::new(SIGNAL, DoneKind::Deleted, signals_deleted),
        Done::new(SIGNAL, DoneKind::Redacted, signals_redacted),
    ])
}
