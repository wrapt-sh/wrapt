//! Statements of the event registry (`analytics.event_definition`, `analytics.event_property`,
//! `analytics.tracking_plan_version`). Rows of the definition table change under a row lock and
//! bump `row_version`; a property list is replaced as a whole.

use std::collections::BTreeMap;

use sqlx::Row;
use sqlx::postgres::{PgConnection, PgRow};
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, EventPropertyDef, EventSource, EventStatus, PiiClass, PiiRule, PropertyType,
    RegistryEvent, RegistryProperty,
};
use wrapt_core::{FieldError, Timestamp, Version};

use crate::service::unavailable;

pub(crate) fn write_error(error: sqlx::Error) -> AnalyticsError {
    if let sqlx::Error::Database(db) = &error {
        match (db.code().as_deref(), db.constraint()) {
            (Some("23505"), Some("event_definition_namespace_name_key")) => {
                return AnalyticsError::Conflict(
                    "the event is already defined in the namespace".to_owned(),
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

/// A row of `analytics.event_definition`.
#[derive(Debug, Clone)]
pub(crate) struct DefRow {
    pub id: Uuid,
    pub namespace: String,
    pub name: String,
    pub description: String,
    pub status: EventStatus,
    pub owner_id: Option<Uuid>,
    pub source: EventSource,
    pub task_key: Option<String>,
    pub block_after: Option<Timestamp>,
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub deprecated_at: Option<Timestamp>,
    pub row_version: Version,
}

fn def(r: &PgRow) -> Result<DefRow, AnalyticsError> {
    let read = || -> Result<DefRow, AnalyticsError> {
        let status: String = r.try_get("status").map_err(unavailable)?;
        let source: String = r.try_get("source").map_err(unavailable)?;
        Ok(DefRow {
            id: r.try_get("id").map_err(unavailable)?,
            namespace: r.try_get("namespace").map_err(unavailable)?,
            name: r.try_get("name").map_err(unavailable)?,
            description: r.try_get("description").map_err(unavailable)?,
            status: EventStatus::parse(&status).ok_or(AnalyticsError::Internal)?,
            owner_id: r.try_get("owner_id").map_err(unavailable)?,
            source: EventSource::parse(&source).ok_or(AnalyticsError::Internal)?,
            task_key: r.try_get("task_key").map_err(unavailable)?,
            block_after: r.try_get("block_after").map_err(unavailable)?,
            created_by: r.try_get("created_by").map_err(unavailable)?,
            created_at: r.try_get("created_at").map_err(unavailable)?,
            updated_at: r.try_get("updated_at").map_err(unavailable)?,
            deprecated_at: r.try_get("deprecated_at").map_err(unavailable)?,
            row_version: r.try_get("row_version").map_err(unavailable)?,
        })
    };
    read()
}

pub(crate) async fn insert_definition(
    conn: &mut PgConnection,
    d: &DefRow,
) -> Result<(), AnalyticsError> {
    sqlx::query(
        "INSERT INTO analytics.event_definition
             (id, namespace, name, description, status, owner_id, source, task_key, block_after,
              created_by, created_at, updated_at, deprecated_at, row_version)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
    )
    .bind(d.id)
    .bind(&d.namespace)
    .bind(&d.name)
    .bind(&d.description)
    .bind(d.status.as_str())
    .bind(d.owner_id)
    .bind(d.source.as_str())
    .bind(&d.task_key)
    .bind(d.block_after)
    .bind(d.created_by)
    .bind(d.created_at)
    .bind(d.updated_at)
    .bind(d.deprecated_at)
    .bind(d.row_version)
    .execute(conn)
    .await
    .map_err(write_error)?;
    Ok(())
}

pub(crate) async fn save_definition(
    conn: &mut PgConnection,
    d: &DefRow,
) -> Result<Version, AnalyticsError> {
    sqlx::query_scalar(
        "UPDATE analytics.event_definition
            SET description = $2, status = $3, owner_id = $4, source = $5, task_key = $6,
                block_after = $7, updated_at = $8, deprecated_at = $9,
                row_version = row_version + 1
          WHERE id = $1
      RETURNING row_version",
    )
    .bind(d.id)
    .bind(&d.description)
    .bind(d.status.as_str())
    .bind(d.owner_id)
    .bind(d.source.as_str())
    .bind(&d.task_key)
    .bind(d.block_after)
    .bind(d.updated_at)
    .bind(d.deprecated_at)
    .fetch_one(conn)
    .await
    .map_err(write_error)
}

/// The definition `(namespace, name)`, locked for update when `lock` is set.
pub(crate) async fn fetch(
    conn: &mut PgConnection,
    namespace: &str,
    name: &str,
    lock: bool,
) -> Result<Option<DefRow>, AnalyticsError> {
    let sql = if lock {
        concat!(
            "SELECT id, namespace, name, description, status, owner_id, source, task_key, ",
            "block_after, created_by, created_at, updated_at, deprecated_at, row_version ",
            "FROM analytics.event_definition WHERE namespace = $1 AND name = $2 FOR UPDATE"
        )
    } else {
        concat!(
            "SELECT id, namespace, name, description, status, owner_id, source, task_key, ",
            "block_after, created_by, created_at, updated_at, deprecated_at, row_version ",
            "FROM analytics.event_definition WHERE namespace = $1 AND name = $2"
        )
    };
    sqlx::query(sql)
        .bind(namespace)
        .bind(name)
        .fetch_optional(conn)
        .await
        .map_err(unavailable)?
        .map(|r| def(&r))
        .transpose()
}

/// The definitions of a namespace (or of all), by namespace and name.
pub(crate) async fn list(
    conn: &mut PgConnection,
    namespace: Option<&str>,
    status: Option<EventStatus>,
) -> Result<Vec<DefRow>, AnalyticsError> {
    sqlx::query(concat!(
        "SELECT id, namespace, name, description, status, owner_id, source, task_key, ",
        "block_after, created_by, created_at, updated_at, deprecated_at, row_version ",
        "FROM analytics.event_definition ",
        "WHERE ($1::text IS NULL OR namespace = $1) AND ($2::text IS NULL OR status = $2) ",
        "ORDER BY namespace, name"
    ))
    .bind(namespace)
    .bind(status.map(EventStatus::as_str))
    .fetch_all(conn)
    .await
    .map_err(unavailable)?
    .iter()
    .map(def)
    .collect()
}

fn property(r: &PgRow) -> Result<(Uuid, EventPropertyDef), AnalyticsError> {
    let value_type: String = r.try_get("value_type").map_err(unavailable)?;
    let pii_class: String = r.try_get("pii_class").map_err(unavailable)?;
    let pii_rule: String = r.try_get("pii_rule").map_err(unavailable)?;
    Ok((
        r.try_get("definition_id").map_err(unavailable)?,
        EventPropertyDef {
            name: r.try_get("name").map_err(unavailable)?,
            value_type: PropertyType::parse(&value_type).ok_or(AnalyticsError::Internal)?,
            required: r.try_get("required").map_err(unavailable)?,
            allowed_values: r.try_get("allowed_values").map_err(unavailable)?,
            pii_class: PiiClass::parse(&pii_class).ok_or(AnalyticsError::Internal)?,
            pii_rule: PiiRule::parse(&pii_rule).ok_or(AnalyticsError::Internal)?,
            description: r.try_get("description").map_err(unavailable)?,
        },
    ))
}

/// The properties of the definitions `ids`, in declaration order.
pub(crate) async fn properties(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<BTreeMap<Uuid, Vec<EventPropertyDef>>, AnalyticsError> {
    let rows = sqlx::query(
        "SELECT definition_id, name, value_type, required, allowed_values, pii_class, pii_rule,
                description
           FROM analytics.event_property WHERE definition_id = ANY($1)
          ORDER BY definition_id, position",
    )
    .bind(ids)
    .fetch_all(conn)
    .await
    .map_err(unavailable)?;
    let mut out: BTreeMap<Uuid, Vec<EventPropertyDef>> = BTreeMap::new();
    for r in &rows {
        let (id, p) = property(r)?;
        out.entry(id).or_default().push(p);
    }
    Ok(out)
}

/// Replaces the whole property list of a definition.
pub(crate) async fn replace_properties(
    conn: &mut PgConnection,
    id: Uuid,
    list: &[EventPropertyDef],
) -> Result<(), AnalyticsError> {
    sqlx::query("DELETE FROM analytics.event_property WHERE definition_id = $1")
        .bind(id)
        .execute(&mut *conn)
        .await
        .map_err(unavailable)?;
    for (position, p) in list.iter().enumerate() {
        sqlx::query(
            "INSERT INTO analytics.event_property
                 (definition_id, name, position, value_type, required, allowed_values, pii_class,
                  pii_rule, description)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(id)
        .bind(&p.name)
        .bind(i64::try_from(position).map_err(unavailable)?)
        .bind(p.value_type.as_str())
        .bind(p.required)
        .bind(&p.allowed_values)
        .bind(p.pii_class.as_str())
        .bind(p.pii_rule.as_str())
        .bind(&p.description)
        .execute(&mut *conn)
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

/// The plan as the edge reads it: every definition of the namespace with its properties.
pub(crate) async fn plan_events(
    conn: &mut PgConnection,
    namespace: &str,
) -> Result<Vec<RegistryEvent>, AnalyticsError> {
    let defs = list(conn, Some(namespace), None).await?;
    let ids: Vec<Uuid> = defs.iter().map(|d| d.id).collect();
    let mut props = properties(conn, &ids).await?;
    Ok(defs
        .into_iter()
        .map(|d| RegistryEvent {
            name: d.name,
            status: d.status,
            block_after: d.block_after,
            properties: props
                .remove(&d.id)
                .unwrap_or_default()
                .into_iter()
                .map(|p| RegistryProperty {
                    name: p.name,
                    value_type: p.value_type,
                    required: p.required,
                    allowed_values: p.allowed_values,
                    pii_class: p.pii_class,
                    pii_rule: p.pii_rule,
                })
                .collect(),
        })
        .collect())
}

/// The newest plan version of a namespace and its strict flag; `(0, false)` without one.
pub(crate) async fn latest(
    conn: &mut PgConnection,
    namespace: &str,
) -> Result<(i64, bool), AnalyticsError> {
    let row = sqlx::query(
        "SELECT version, strict FROM analytics.tracking_plan_version
          WHERE namespace = $1 ORDER BY version DESC LIMIT 1",
    )
    .bind(namespace)
    .fetch_optional(conn)
    .await
    .map_err(unavailable)?;
    match row {
        None => Ok((0, false)),
        Some(r) => Ok((
            r.try_get("version").map_err(unavailable)?,
            r.try_get("strict").map_err(unavailable)?,
        )),
    }
}

/// Serializes plan changes of one namespace until the transaction ends.
pub(crate) async fn lock_plan(
    conn: &mut PgConnection,
    namespace: &str,
) -> Result<(), AnalyticsError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("analytics.tracking_plan:{namespace}"))
        .execute(conn)
        .await
        .map_err(unavailable)?;
    Ok(())
}

/// A plan version to store.
pub(crate) struct NewVersion<'a> {
    pub namespace: &'a str,
    pub version: i64,
    pub strict: bool,
    pub change: &'a str,
    pub events: &'a [RegistryEvent],
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
}

pub(crate) async fn insert_version(
    conn: &mut PgConnection,
    v: &NewVersion<'_>,
) -> Result<(), AnalyticsError> {
    sqlx::query(
        "INSERT INTO analytics.tracking_plan_version
             (namespace, version, strict, change, snapshot, created_by, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(v.namespace)
    .bind(v.version)
    .bind(v.strict)
    .bind(v.change)
    .bind(sqlx::types::Json(v.events))
    .bind(v.created_by)
    .bind(v.created_at)
    .execute(conn)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// A stored plan version.
pub(crate) struct VersionRow {
    pub namespace: String,
    pub version: i64,
    pub strict: bool,
    pub change: String,
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub events: Option<Vec<RegistryEvent>>,
}

fn version_row(r: &PgRow, with_plan: bool) -> Result<VersionRow, AnalyticsError> {
    let events = if with_plan {
        let json: sqlx::types::Json<Vec<RegistryEvent>> =
            r.try_get("snapshot").map_err(unavailable)?;
        Some(json.0)
    } else {
        None
    };
    Ok(VersionRow {
        namespace: r.try_get("namespace").map_err(unavailable)?,
        version: r.try_get("version").map_err(unavailable)?,
        strict: r.try_get("strict").map_err(unavailable)?,
        change: r.try_get("change").map_err(unavailable)?,
        created_by: r.try_get("created_by").map_err(unavailable)?,
        created_at: r.try_get("created_at").map_err(unavailable)?,
        events,
    })
}

pub(crate) async fn versions(
    conn: &mut PgConnection,
    namespace: &str,
) -> Result<Vec<VersionRow>, AnalyticsError> {
    sqlx::query(
        "SELECT namespace, version, strict, change, created_by, created_at
           FROM analytics.tracking_plan_version WHERE namespace = $1 ORDER BY version DESC",
    )
    .bind(namespace)
    .fetch_all(conn)
    .await
    .map_err(unavailable)?
    .iter()
    .map(|r| version_row(r, false))
    .collect()
}

pub(crate) async fn version(
    conn: &mut PgConnection,
    namespace: &str,
    version: i64,
) -> Result<Option<VersionRow>, AnalyticsError> {
    sqlx::query(
        "SELECT namespace, version, strict, change, snapshot, created_by, created_at
           FROM analytics.tracking_plan_version WHERE namespace = $1 AND version = $2",
    )
    .bind(namespace)
    .bind(version)
    .fetch_optional(conn)
    .await
    .map_err(unavailable)?
    .map(|r| version_row(&r, true))
    .transpose()
}

/// Whether some property of the namespace exists (a registry belongs to a real namespace).
pub(crate) async fn namespace_exists(
    conn: &mut PgConnection,
    namespace: &str,
) -> Result<bool, AnalyticsError> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM analytics.property WHERE namespace = $1)")
        .bind(namespace)
        .fetch_one(conn)
        .await
        .map_err(unavailable)
}

/// The name and status of every definition of the namespace, as `(name, status)`.
pub(crate) async fn statuses(
    conn: &mut PgConnection,
    namespace: &str,
) -> Result<BTreeMap<String, EventStatus>, AnalyticsError> {
    let rows =
        sqlx::query("SELECT name, status FROM analytics.event_definition WHERE namespace = $1")
            .bind(namespace)
            .fetch_all(conn)
            .await
            .map_err(unavailable)?;
    let mut out = BTreeMap::new();
    for r in &rows {
        let name: String = r.try_get("name").map_err(unavailable)?;
        let status: String = r.try_get("status").map_err(unavailable)?;
        out.insert(
            name,
            EventStatus::parse(&status).ok_or(AnalyticsError::Internal)?,
        );
    }
    Ok(out)
}
