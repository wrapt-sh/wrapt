//! Statements of the annotation registry (plan DT6 D2). Rows are inserted, read and archived;
//! nothing else changes them.

use sqlx::postgres::{PgConnection, PgRow};
use sqlx::types::Json;
use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, AnnotationKind, AnnotationOrigin, AnnotationScope, AnnotationSource,
};
use wrapt_core::Timestamp;

use crate::project::Term;
use crate::service::unavailable;

/// A row of `analytics.annotation`.
#[derive(Debug, Clone)]
pub(crate) struct AnnotationRow {
    pub id: Uuid,
    pub namespace: Option<String>,
    pub kind: AnnotationKind,
    pub at: Timestamp,
    pub ends_at: Option<Timestamp>,
    pub scope: AnnotationScope,
    pub reference: Option<String>,
    pub label: String,
    pub source: AnnotationSource,
    pub origin: AnnotationOrigin,
    pub dedupe_key: Option<String>,
    pub source_entity_id: Option<Uuid>,
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub archived_at: Option<Timestamp>,
    /// The home project (ADR-0112).
    pub project_id: Option<Uuid>,
}

const COLUMNS: &str = "id, namespace, kind, at, ends_at, scope, ref, label, source, origin, \
                       dedupe_key, source_entity_id, created_by, created_at, archived_at, project_id";

fn parse<T>(text: &str, parse: fn(&str) -> Option<T>) -> Result<T, AnalyticsError> {
    parse(text).ok_or_else(|| unavailable(format!("unknown annotation value `{text}`")))
}

fn row(r: &PgRow) -> Result<AnnotationRow, AnalyticsError> {
    let read = || -> Result<(AnnotationRow, String, String, String), sqlx::Error> {
        let scope: Json<AnnotationScope> = r.try_get("scope")?;
        Ok((
            AnnotationRow {
                id: r.try_get("id")?,
                namespace: r.try_get("namespace")?,
                kind: AnnotationKind::Release,
                at: r.try_get("at")?,
                ends_at: r.try_get("ends_at")?,
                scope: scope.0,
                reference: r.try_get("ref")?,
                label: r.try_get("label")?,
                source: AnnotationSource::Auto,
                origin: AnnotationOrigin::Manual,
                dedupe_key: r.try_get("dedupe_key")?,
                source_entity_id: r.try_get("source_entity_id")?,
                created_by: r.try_get("created_by")?,
                created_at: r.try_get("created_at")?,
                archived_at: r.try_get("archived_at")?,
                project_id: r.try_get("project_id")?,
            },
            r.try_get("kind")?,
            r.try_get("source")?,
            r.try_get("origin")?,
        ))
    };
    let (mut out, kind, source, origin) = read().map_err(unavailable)?;
    out.kind = parse(&kind, AnnotationKind::parse)?;
    out.source = parse(&source, AnnotationSource::parse)?;
    out.origin = parse(&origin, AnnotationOrigin::parse)?;
    Ok(out)
}

/// Inserts a row; with a dedupe key that exists already nothing is written and `false` comes
/// back.
pub(crate) async fn insert(
    conn: &mut PgConnection,
    a: &AnnotationRow,
) -> Result<bool, AnalyticsError> {
    let done = sqlx::query(
        "INSERT INTO analytics.annotation
             (id, namespace, kind, at, ends_at, scope, ref, label, source, origin, dedupe_key,
              source_entity_id, created_by, created_at, project_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (dedupe_key) DO NOTHING",
    )
    .bind(a.id)
    .bind(&a.namespace)
    .bind(a.kind.as_str())
    .bind(a.at)
    .bind(a.ends_at)
    .bind(Json(&a.scope))
    .bind(&a.reference)
    .bind(&a.label)
    .bind(a.source.as_str())
    .bind(a.origin.as_str())
    .bind(&a.dedupe_key)
    .bind(a.source_entity_id)
    .bind(a.created_by)
    .bind(a.created_at)
    .bind(a.project_id)
    .execute(conn)
    .await
    .map_err(unavailable)?;
    Ok(done.rows_affected() == 1)
}

/// One row by id, locked for update when `lock` is set.
pub(crate) async fn fetch(
    conn: &mut PgConnection,
    id: Uuid,
    lock: bool,
) -> Result<Option<AnnotationRow>, AnalyticsError> {
    let sql = format!(
        "SELECT {COLUMNS} FROM analytics.annotation WHERE id = $1{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    let found = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(conn)
        .await
        .map_err(unavailable)?;
    found.as_ref().map(row).transpose()
}

/// Every annotation (archived or not) made from one source task.
pub(crate) async fn by_source(
    conn: &mut PgConnection,
    source: Uuid,
) -> Result<Vec<AnnotationRow>, AnalyticsError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM analytics.annotation WHERE source_entity_id = $1 ORDER BY id"
    )))
    .bind(source)
    .fetch_all(conn)
    .await
    .map_err(unavailable)?;
    rows.iter().map(row).collect()
}

/// Marks a row archived.
pub(crate) async fn archive(
    conn: &mut PgConnection,
    id: Uuid,
    at: Timestamp,
) -> Result<(), AnalyticsError> {
    sqlx::query("UPDATE analytics.annotation SET archived_at = $2 WHERE id = $1")
        .bind(id)
        .bind(at)
        .execute(conn)
        .await
        .map_err(unavailable)?;
    Ok(())
}

/// A decoded keyset position.
#[derive(Debug, Clone, Copy)]
pub(crate) struct After {
    pub at: Timestamp,
    pub id: Uuid,
}

/// The filters of a list page.
#[derive(Debug)]
pub(crate) struct ListQuery<'a> {
    pub namespace: Option<&'a str>,
    pub from: Option<Timestamp>,
    pub to: Option<Timestamp>,
    pub kind: Option<AnnotationKind>,
    pub reference: Option<&'a str>,
    pub after: Option<After>,
    pub descending: bool,
    pub limit: i64,
    /// The project term (ADR-0112); [`Term::Legacy`] adds nothing.
    pub term: &'a Term,
}

/// Unarchived annotations in `(at, id)` order. A namespace filter also matches rows without a
/// namespace.
pub(crate) async fn list(
    conn: &mut PgConnection,
    q: &ListQuery<'_>,
) -> Result<Vec<AnnotationRow>, AnalyticsError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {COLUMNS} FROM analytics.annotation WHERE archived_at IS NULL"
    ));
    match q.term {
        Term::Legacy => {}
        Term::In(ids) => {
            qb.push(" AND project_id = ANY(").push_bind(ids.clone());
            qb.push(")");
        }
        Term::NotIn(ids) => {
            qb.push(" AND (project_id <> ALL(").push_bind(ids.clone());
            qb.push("))");
        }
    }
    if let Some(ns) = q.namespace {
        qb.push(" AND (namespace = ").push_bind(ns.to_owned());
        qb.push(" OR namespace IS NULL)");
    }
    if let Some(from) = q.from {
        qb.push(" AND at >= ").push_bind(from);
    }
    if let Some(to) = q.to {
        qb.push(" AND at < ").push_bind(to);
    }
    if let Some(kind) = q.kind {
        qb.push(" AND kind = ").push_bind(kind.as_str());
    }
    if let Some(reference) = q.reference {
        qb.push(" AND ref = ").push_bind(reference.to_owned());
    }
    if let Some(after) = q.after {
        qb.push(if q.descending {
            " AND (at, id) < ("
        } else {
            " AND (at, id) > ("
        })
        .push_bind(after.at)
        .push(", ")
        .push_bind(after.id)
        .push(")");
    }
    qb.push(if q.descending {
        " ORDER BY at DESC, id DESC LIMIT "
    } else {
        " ORDER BY at, id LIMIT "
    })
    .push_bind(q.limit);
    let rows = qb.build().fetch_all(conn).await.map_err(unavailable)?;
    rows.iter().map(row).collect()
}
