//! Privacy functions of the events schema (ADR-0006 "Privacy and erasure", ADR-0019, SV7 G4):
//! outbox payloads and facets, activity summaries and data, and the error text of consumers and
//! dead letters. Plain functions; the composition root wraps them into the C15 handler.
//!
//! Redaction never emits events or activity. Candidate rows are selected with
//! `ILIKE ANY(patterns)` on the text of the column and rewritten in Rust.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::privacy::{
    Done, DoneKind, ExportedRow, ExportedSection, Found, PrivacyFailure, RedactJson, RedactText,
    count,
};
use wrapt_core::time::Timestamp;
use wrapt_db::{Db, Tx};

use crate::SCHEMA;

const OUTBOX: &str = "events.outbox";
const ACTIVITY: &str = "events.activity";
const DEAD_LETTER: &str = "events.dead_letter";

fn db(e: &dyn std::fmt::Display) -> PrivacyFailure {
    PrivacyFailure::unavailable(e)
}

async fn begin(db_: &Db, cx: &Ctx) -> Result<Tx, PrivacyFailure> {
    Tx::begin(db_, SCHEMA, cx).await.map_err(|e| db(&e))
}

/// Rows whose outbox payload or facets, activity summary or data, or error text match
/// `like_patterns`, plus the activity of the users `user_ids`.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn find(
    db_: &Db,
    cx: &Ctx,
    like_patterns: &[String],
    user_ids: &[Uuid],
) -> Result<Vec<Found>, PrivacyFailure> {
    let mut tx = begin(db_, cx).await?;
    let c: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT
           (SELECT count(*) FROM events.outbox
             WHERE payload::text ILIKE ANY($1) OR facets::text ILIKE ANY($1)),
           (SELECT count(*) FROM events.activity
             WHERE summary ILIKE ANY($1) OR data::text ILIKE ANY($1)),
           (SELECT count(*) FROM events.activity WHERE actor_user_id = ANY($2)),
           (SELECT count(*) FROM events.dead_letter WHERE error ILIKE ANY($1))
           + (SELECT count(*) FROM events.consumer WHERE last_error ILIKE ANY($1))",
    )
    .bind(like_patterns)
    .bind(user_ids)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| db(&e))?;
    tx.rollback().await.map_err(|e| db(&e))?;
    let mut out = vec![
        Found::new(OUTBOX, "text", count(c.0)),
        Found::new(ACTIVITY, "text", count(c.1)),
        Found::new(ACTIVITY, "actor", count(c.2)),
        Found::new(DEAD_LETTER, "text", count(c.3)),
    ];
    out.retain(|f| f.count > 0);
    Ok(out)
}

/// The activity of the users `user_ids` (type, summary, subject, time), each row with the ACL of
/// its entry.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn export(
    db_: &Db,
    cx: &Ctx,
    user_ids: &[Uuid],
) -> Result<Vec<ExportedSection>, PrivacyFailure> {
    let mut tx = begin(db_, cx).await?;
    #[derive(sqlx::FromRow)]
    struct Raw {
        kind: String,
        summary: String,
        subject_ref: String,
        subject_id: Uuid,
        occurred_at: Timestamp,
        visibility: String,
        acl_principals: Vec<Uuid>,
        data_class: Option<String>,
        data_classes: Vec<String>,
    }
    let rows: Vec<Raw> = sqlx::query_as(
        "SELECT kind, summary, subject_ref, subject_id, occurred_at, visibility, acl_principals, data_class, data_classes
         FROM events.activity WHERE actor_user_id = ANY($1) ORDER BY occurred_at, id",
    )
    .bind(user_ids)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| db(&e))?;
    tx.rollback().await.map_err(|e| db(&e))?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let rows = rows
        .into_iter()
        .map(|r| ExportedRow {
            access: Some(wrapt_core::privacy::RowAccess {
                restricted: r.visibility == "restricted",
                principals: r.acl_principals,
                data_class: r.data_class,
                data_classes: r.data_classes,
                // The activity's entity (its subject), re-checked at download.
                entity_id: Some(r.subject_id),
            }),
            data: json!({
                "type": r.kind,
                "summary": r.summary,
                "subject": r.subject_ref,
                "occurred_at": r.occurred_at,
            }),
        })
        .collect();
    Ok(vec![ExportedSection {
        store: ACTIVITY,
        rows,
    }])
}

/// Redacts matching outbox payloads and facets, activity summaries and data, and consumer and
/// dead-letter error text, in place. Idempotent.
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
    let mut tx = begin(db_, cx).await?;
    let (mut outbox, mut activity, mut errors) = (0_u64, 0_u64, 0_u64);

    let rows: Vec<(Uuid, Timestamp, Value, Option<Value>)> = sqlx::query_as(
        "SELECT id, occurred_at, payload, facets FROM events.outbox
         WHERE payload::text ILIKE ANY($1) OR facets::text ILIKE ANY($1)",
    )
    .bind(like_patterns)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| db(&e))?;
    for (id, at, mut payload, mut facets) in rows {
        let a = redact_json(&mut payload);
        let b = facets.as_mut().is_some_and(redact_json);
        if a || b {
            sqlx::query(
                "UPDATE events.outbox SET payload = $3, facets = $4 WHERE id = $1 AND occurred_at = $2",
            )
            .bind(id)
            .bind(at)
            .bind(payload)
            .bind(facets)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?;
            outbox += 1;
        }
    }

    let rows: Vec<(Uuid, String, Value)> = sqlx::query_as(
        "SELECT id, summary, data FROM events.activity
         WHERE summary ILIKE ANY($1) OR data::text ILIKE ANY($1)",
    )
    .bind(like_patterns)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| db(&e))?;
    for (id, summary, mut data) in rows {
        let new_summary = redact_text(&summary);
        let data_changed = redact_json(&mut data);
        if new_summary.is_some() || data_changed {
            sqlx::query("UPDATE events.activity SET summary = $2, data = $3 WHERE id = $1")
                .bind(id)
                .bind(new_summary.unwrap_or(summary))
                .bind(data)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?;
            activity += 1;
        }
    }

    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, error FROM events.dead_letter WHERE error ILIKE ANY($1)")
            .bind(like_patterns)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| db(&e))?;
    for (id, error) in rows {
        if let Some(new) = redact_text(&error) {
            sqlx::query("UPDATE events.dead_letter SET error = $2 WHERE id = $1")
                .bind(id)
                .bind(new)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?;
            errors += 1;
        }
    }
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT name, last_error FROM events.consumer WHERE last_error ILIKE ANY($1)",
    )
    .bind(like_patterns)
    .fetch_all(&mut *tx)
    .await
    .map_err(|e| db(&e))?;
    for (name, error) in rows {
        if let Some(new) = redact_text(&error) {
            sqlx::query("UPDATE events.consumer SET last_error = $2 WHERE name = $1")
                .bind(name)
                .bind(new)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?;
            errors += 1;
        }
    }
    tx.commit().await.map_err(|e| db(&e))?;
    Ok(vec![
        Done::new(OUTBOX, DoneKind::Redacted, outbox),
        Done::new(ACTIVITY, DoneKind::Redacted, activity),
        Done::new(DEAD_LETTER, DoneKind::Redacted, errors),
    ])
}

/// Free-text payload fields of one event type that an erasure removes whole.
///
/// Literal redaction cannot find free text that names no identifier, so a field that holds a
/// person's own words is dropped for every event whose `subject_field` the redactor has already
/// replaced with `marker`.
#[derive(Debug, Clone, Copy)]
pub struct FreeText<'a> {
    /// The outbox event type.
    pub event_type: &'a str,
    /// The payload field that names the subject (redacted before this runs).
    pub subject_field: &'a str,
    /// What the redactor replaced the subject's reference with.
    pub marker: &'a str,
    /// The payload keys to remove.
    pub fields: &'a [&'a str],
}

/// Removes the free-text fields of already-redacted outbox payloads. Idempotent.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn erase_free_text(
    db_: &Db,
    cx: &Ctx,
    rules: &[FreeText<'_>],
) -> Result<Vec<Done>, PrivacyFailure> {
    let mut tx = begin(db_, cx).await?;
    let mut changed = 0_u64;
    for rule in rules {
        for field in rule.fields {
            let done = sqlx::query(
                "UPDATE events.outbox SET payload = payload - $4
                 WHERE type = $1 AND payload ->> $2 = $3 AND payload ? $4",
            )
            .bind(rule.event_type)
            .bind(rule.subject_field)
            .bind(rule.marker)
            .bind(*field)
            .execute(&mut *tx)
            .await
            .map_err(|e| db(&e))?;
            changed += done.rows_affected();
        }
    }
    tx.commit().await.map_err(|e| db(&e))?;
    Ok(vec![Done::new(OUTBOX, DoneKind::Redacted, changed)])
}
