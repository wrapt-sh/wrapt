//! Privacy functions of the graph schema (ADR-0006 "Privacy and erasure", ADR-0008, ADR-0019,
//! SV7 G4): entity titles and aliases. User mentions and links keep user ids (pseudonymous), so
//! they are only counted. Titles are exported by their modules, so nothing is exported here.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::privacy::{Done, DoneKind, Found, PrivacyFailure, RedactText, count};
use wrapt_db::{Db, Tx};

use crate::SCHEMA;

const ENTITY: &str = "graph.entity";
const ALIAS: &str = "graph.alias";
const MENTION: &str = "graph.user_mention";
const LINK: &str = "graph.link";

fn db(e: &dyn std::fmt::Display) -> PrivacyFailure {
    PrivacyFailure::unavailable(e)
}

/// Titles and aliases matching `like_patterns`, mentions of the users and links they created.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn find(
    db_: &Db,
    cx: &Ctx,
    like_patterns: &[String],
    user_ids: &[Uuid],
) -> Result<Vec<Found>, PrivacyFailure> {
    let mut tx = Tx::begin(db_, SCHEMA, cx).await.map_err(|e| db(&e))?;
    let c: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM graph.entity WHERE title ILIKE ANY($1)),
                (SELECT count(*) FROM graph.alias WHERE alias ILIKE ANY($1)),
                (SELECT count(*) FROM graph.user_mention WHERE user_id = ANY($2)),
                (SELECT count(*) FROM graph.link WHERE created_by = ANY($2))",
    )
    .bind(like_patterns)
    .bind(user_ids)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| db(&e))?;
    tx.rollback().await.map_err(|e| db(&e))?;
    let mut out = vec![
        Found::new(ENTITY, "text", count(c.0)),
        Found::new(ALIAS, "text", count(c.1)),
        Found::new(MENTION, "mentioned", count(c.2)),
        Found::new(LINK, "created_by", count(c.3)),
    ];
    out.retain(|f| f.count > 0);
    Ok(out)
}

/// Redacts matching titles and deletes matching aliases. Idempotent.
///
/// # Errors
/// [`PrivacyFailure::Unavailable`] on a database failure.
pub async fn erase(
    db_: &Db,
    cx: &Ctx,
    like_patterns: &[String],
    redact: RedactText<'_>,
) -> Result<Vec<Done>, PrivacyFailure> {
    if like_patterns.is_empty() {
        return Ok(Vec::new());
    }
    let mut tx = Tx::begin(db_, SCHEMA, cx).await.map_err(|e| db(&e))?;
    let (mut titles, mut aliases) = (0_u64, 0_u64);
    let rows: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, title FROM graph.entity WHERE title ILIKE ANY($1)")
            .bind(like_patterns)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| db(&e))?;
    for (id, title) in rows {
        if let Some(new) = redact(&title) {
            sqlx::query("UPDATE graph.entity SET title = $2 WHERE id = $1")
                .bind(id)
                .bind(new)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?;
            titles += 1;
        }
    }
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT alias FROM graph.alias WHERE alias ILIKE ANY($1)")
            .bind(like_patterns)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| db(&e))?;
    for alias in rows {
        if redact(&alias).is_some() {
            aliases += sqlx::query("DELETE FROM graph.alias WHERE alias = $1")
                .bind(alias)
                .execute(&mut *tx)
                .await
                .map_err(|e| db(&e))?
                .rows_affected();
        }
    }
    tx.commit().await.map_err(|e| db(&e))?;
    Ok(vec![
        Done::new(ENTITY, DoneKind::Redacted, titles),
        Done::new(ALIAS, DoneKind::Deleted, aliases),
    ])
}
