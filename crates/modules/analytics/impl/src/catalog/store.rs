//! Statements of the metric catalog. `analytics.metric_version` rows are immutable (plan D4):
//! this module only inserts into it and selects from it, and a test scans the crate's sources
//! for any other statement on that table. Rows of `analytics.metric` change under a row lock
//! and bump `row_version`.

use sqlx::Row;
use sqlx::postgres::{PgConnection, PgRow};
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, CertificationRecord, MetricSpec};
use wrapt_core::{FieldError, Timestamp, Version};

use crate::project::Term;
use crate::service::unavailable;

pub(crate) fn write_error(error: sqlx::Error) -> AnalyticsError {
    if let sqlx::Error::Database(db) = &error {
        match (db.code().as_deref(), db.constraint()) {
            (Some("23505"), Some("metric_namespace_slug_key")) => {
                return AnalyticsError::Conflict(
                    "a metric with this slug already exists in the namespace".to_owned(),
                );
            }
            (Some("23503"), Some(constraint)) if constraint.contains("owner") => {
                return AnalyticsError::Invalid(vec![FieldError::new(
                    "/owner",
                    "unknown_user",
                    "the owner is not a known user",
                )]);
            }
            _ => {}
        }
    }
    unavailable(error)
}

/// A row of `analytics.metric`.
#[derive(Debug, Clone)]
pub(crate) struct MetricRow {
    pub id: Uuid,
    pub key: String,
    pub namespace: String,
    pub slug: String,
    pub source: String,
    pub name: String,
    pub description: String,
    pub format: String,
    pub direction: String,
    pub owner_id: Option<Uuid>,
    pub tags: Vec<String>,
    pub status: String,
    pub current_version: i32,
    pub certified_version: Option<i32>,
    pub precompute_segments: Vec<String>,
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub deprecated_at: Option<Timestamp>,
    pub row_version: Version,
}

fn row(r: &PgRow) -> Result<MetricRow, AnalyticsError> {
    let read = || -> Result<MetricRow, sqlx::Error> {
        Ok(MetricRow {
            id: r.try_get("id")?,
            key: r.try_get("key")?,
            namespace: r.try_get("namespace")?,
            slug: r.try_get("slug")?,
            source: r.try_get("source")?,
            name: r.try_get("name")?,
            description: r.try_get("description")?,
            format: r.try_get("format")?,
            direction: r.try_get("direction")?,
            owner_id: r.try_get("owner_id")?,
            tags: r.try_get("tags")?,
            status: r.try_get("status")?,
            current_version: r.try_get("current_version")?,
            certified_version: r.try_get("certified_version")?,
            precompute_segments: r.try_get("precompute_segments")?,
            created_by: r.try_get("created_by")?,
            created_at: r.try_get("created_at")?,
            updated_at: r.try_get("updated_at")?,
            deprecated_at: r.try_get("deprecated_at")?,
            row_version: r.try_get("row_version")?,
        })
    };
    read().map_err(unavailable)
}

pub(crate) async fn insert_metric(
    conn: &mut PgConnection,
    m: &MetricRow,
) -> Result<(), AnalyticsError> {
    sqlx::query(
        "INSERT INTO analytics.metric
             (id, key, namespace, slug, source, name, description, format, direction, owner_id,
              tags, status, current_version, certified_version, precompute_segments, created_by,
              created_at, updated_at, deprecated_at, row_version)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18,
                 $19, $20)",
    )
    .bind(m.id)
    .bind(&m.key)
    .bind(&m.namespace)
    .bind(&m.slug)
    .bind(&m.source)
    .bind(&m.name)
    .bind(&m.description)
    .bind(&m.format)
    .bind(&m.direction)
    .bind(m.owner_id)
    .bind(&m.tags)
    .bind(&m.status)
    .bind(m.current_version)
    .bind(m.certified_version)
    .bind(&m.precompute_segments)
    .bind(m.created_by)
    .bind(m.created_at)
    .bind(m.updated_at)
    .bind(m.deprecated_at)
    .bind(m.row_version)
    .execute(conn)
    .await
    .map_err(write_error)?;
    Ok(())
}

/// Writes the mutable columns of a metric and bumps its row version (the caller holds the row
/// lock). Returns the new row version.
pub(crate) async fn save_metric(
    conn: &mut PgConnection,
    m: &MetricRow,
) -> Result<Version, AnalyticsError> {
    let version: Version = sqlx::query_scalar(
        "UPDATE analytics.metric
            SET name = $2, description = $3, format = $4, direction = $5, owner_id = $6,
                tags = $7, status = $8, current_version = $9, certified_version = $10,
                precompute_segments = $11, updated_at = $12, deprecated_at = $13,
                row_version = row_version + 1
          WHERE id = $1
      RETURNING row_version",
    )
    .bind(m.id)
    .bind(&m.name)
    .bind(&m.description)
    .bind(&m.format)
    .bind(&m.direction)
    .bind(m.owner_id)
    .bind(&m.tags)
    .bind(&m.status)
    .bind(m.current_version)
    .bind(m.certified_version)
    .bind(&m.precompute_segments)
    .bind(m.updated_at)
    .bind(m.deprecated_at)
    .fetch_one(conn)
    .await
    .map_err(write_error)?;
    Ok(version)
}

/// The metric with `key`, locked for update when `lock` is set.
pub(crate) async fn fetch(
    conn: &mut PgConnection,
    key: &str,
    lock: bool,
) -> Result<Option<MetricRow>, AnalyticsError> {
    let sql = if lock {
        concat!(
            "SELECT id, key, namespace, slug, source, name, description, format, direction, ",
            "owner_id, tags, status, current_version, certified_version, precompute_segments, ",
            "created_by, created_at, updated_at, deprecated_at, row_version ",
            "FROM analytics.metric WHERE key = $1 FOR UPDATE"
        )
    } else {
        concat!(
            "SELECT id, key, namespace, slug, source, name, description, format, direction, ",
            "owner_id, tags, status, current_version, certified_version, precompute_segments, ",
            "created_by, created_at, updated_at, deprecated_at, row_version ",
            "FROM analytics.metric WHERE key = $1"
        )
    };
    let found = sqlx::query(sql)
        .bind(key)
        .fetch_optional(conn)
        .await
        .map_err(unavailable)?;
    found.as_ref().map(row).transpose()
}

/// A stored version.
#[derive(Debug, Clone)]
pub(crate) struct StoredVersion {
    pub version: i32,
    pub spec: MetricSpec,
    pub hash: Vec<u8>,
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
}

pub(crate) async fn insert_version(
    conn: &mut PgConnection,
    metric_id: Uuid,
    version: i32,
    spec: &MetricSpec,
    hash: &[u8; 32],
    created_by: Option<Uuid>,
    at: Timestamp,
) -> Result<(), AnalyticsError> {
    let json = serde_json::to_value(spec).map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO analytics.metric_version
             (metric_id, version, spec, computation_hash, created_by, created_at)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(metric_id)
    .bind(version)
    .bind(json)
    .bind(hash.as_slice())
    .bind(created_by)
    .bind(at)
    .execute(conn)
    .await
    .map_err(unavailable)?;
    Ok(())
}

fn stored(r: &PgRow) -> Result<StoredVersion, AnalyticsError> {
    let spec: serde_json::Value = r.try_get("spec").map_err(unavailable)?;
    Ok(StoredVersion {
        version: r.try_get("version").map_err(unavailable)?,
        spec: serde_json::from_value(spec).map_err(unavailable)?,
        hash: r.try_get("computation_hash").map_err(unavailable)?,
        created_by: r.try_get("created_by").map_err(unavailable)?,
        created_at: r.try_get("created_at").map_err(unavailable)?,
    })
}

pub(crate) async fn version(
    conn: &mut PgConnection,
    metric_id: Uuid,
    version: i32,
) -> Result<Option<StoredVersion>, AnalyticsError> {
    let found = sqlx::query(
        "SELECT version, spec, computation_hash, created_by, created_at
           FROM analytics.metric_version WHERE metric_id = $1 AND version = $2",
    )
    .bind(metric_id)
    .bind(version)
    .fetch_optional(conn)
    .await
    .map_err(unavailable)?;
    found.as_ref().map(stored).transpose()
}

pub(crate) async fn versions(
    conn: &mut PgConnection,
    metric_id: Uuid,
) -> Result<Vec<StoredVersion>, AnalyticsError> {
    let rows = sqlx::query(
        "SELECT version, spec, computation_hash, created_by, created_at
           FROM analytics.metric_version WHERE metric_id = $1 ORDER BY version",
    )
    .bind(metric_id)
    .fetch_all(conn)
    .await
    .map_err(unavailable)?;
    rows.iter().map(stored).collect()
}

/// Records an approval; false when the user had already approved this version.
pub(crate) async fn add_approval(
    conn: &mut PgConnection,
    metric_id: Uuid,
    version: i32,
    user: Uuid,
    role: &str,
    at: Timestamp,
) -> Result<bool, AnalyticsError> {
    let done = sqlx::query(
        "INSERT INTO analytics.metric_certification (metric_id, version, user_id, role, at)
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
    )
    .bind(metric_id)
    .bind(version)
    .bind(user)
    .bind(role)
    .bind(at)
    .execute(conn)
    .await
    .map_err(unavailable)?;
    Ok(done.rows_affected() == 1)
}

pub(crate) async fn approvals(
    conn: &mut PgConnection,
    metric_id: Uuid,
    version: i32,
) -> Result<Vec<CertificationRecord>, AnalyticsError> {
    let rows = sqlx::query(
        "SELECT version, user_id, role, at FROM analytics.metric_certification
          WHERE metric_id = $1 AND version = $2 ORDER BY at, user_id",
    )
    .bind(metric_id)
    .bind(version)
    .fetch_all(conn)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            let version: i32 = r.try_get("version").map_err(unavailable)?;
            Ok(CertificationRecord {
                version: u32::try_from(version).map_err(unavailable)?,
                user_id: r.try_get("user_id").map_err(unavailable)?,
                role: r.try_get("role").map_err(unavailable)?,
                at: r.try_get("at").map_err(unavailable)?,
            })
        })
        .collect()
}

/// The filters of a list page.
pub(crate) struct ListQuery<'a> {
    pub namespace: Option<&'a str>,
    pub sources: Vec<String>,
    pub status: Option<&'a str>,
    pub tag: Option<&'a str>,
    pub pattern: Option<String>,
    pub after: i64,
    pub limit: i64,
    /// The project term of the caller (ADR-0112): metrics inherit their namespace's project.
    pub term: Term,
}

/// The SELECT of the metric list; with a project term the namespace condition goes before the
/// ORDER BY. [`Term::Legacy`] is the text of the list before projects.
fn list_sql(term: &Term) -> String {
    let namespace_term = term
        .namespace_clause("namespace", 8)
        .map(|clause| format!("AND {clause}\n            "));
    format!(
        "SELECT id, key, namespace, slug, source, name, description, format, direction,
                owner_id, tags, status, current_version, certified_version, precompute_segments,
                created_by, created_at, updated_at, deprecated_at, row_version,
                substr(key, 5)::bigint AS number
           FROM analytics.metric
          WHERE source = ANY($1::text[])
            AND ($2::text IS NULL OR namespace = $2)
            AND ($3::text IS NULL OR status = $3)
            AND ($4::text IS NULL OR $4 = ANY(tags))
            AND ($5::text IS NULL
                 OR key ILIKE $5 ESCAPE '\\' OR slug ILIKE $5 ESCAPE '\\'
                 OR name ILIKE $5 ESCAPE '\\' OR description ILIKE $5 ESCAPE '\\')
            AND substr(key, 5)::bigint > $6
            {}ORDER BY number
          LIMIT $7",
        namespace_term.unwrap_or_default()
    )
}

/// A page of metrics by key number, `limit` rows.
pub(crate) async fn list(
    conn: &mut PgConnection,
    q: &ListQuery<'_>,
) -> Result<Vec<(i64, MetricRow)>, AnalyticsError> {
    let mut query = sqlx::query(sqlx::AssertSqlSafe(list_sql(&q.term)));
    query = query
        .bind(&q.sources)
        .bind(q.namespace)
        .bind(q.status)
        .bind(q.tag)
        .bind(q.pattern.as_deref())
        .bind(q.after)
        .bind(q.limit);
    if q.term.namespace_clause("namespace", 8).is_some() {
        query = query.bind(q.term.ids());
    }
    let rows = query.fetch_all(conn).await.map_err(unavailable)?;
    rows.iter()
        .map(|r| Ok((r.try_get("number").map_err(unavailable)?, row(r)?)))
        .collect()
}
