//! Saved views (plan D12): `shell.saved_view` per collection, owned by one user, optionally
//! shared with members and admins (never guests). The `query` is ADR-0004's `QueryRequest`;
//! the module that owns the collection checks its field names when it runs the view.

use async_trait::async_trait;
use serde_json::Value;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_core::query::QueryRequest;
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, Version};
use wrapt_db::Db;
use wrapt_db::Tx;
use wrapt_shell_api::ShellError;
use wrapt_shell_api::{SavedView, SavedViewReader};

use crate::access::{Level, require_personal};
use crate::inbox::internal;
use crate::{SCHEMA, ShellDeps};

/// The longest `layout`, in bytes of its JSON text (the table's check).
pub(crate) const MAX_LAYOUT_BYTES: usize = 16 * 1024;
/// The most views one person may own.
const MAX_OWNED: i64 = 500;
/// The most views a list returns.
const MAX_LISTED: i64 = 1000;

/// A saved view.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct ViewRow {
    pub id: Uuid,
    pub collection: String,
    pub owner_id: Uuid,
    pub shared: bool,
    pub name: String,
    pub query: Value,
    pub layout: Value,
    pub rank: i64,
    pub version: Version,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

const COLUMNS: &str = "v.id, v.collection, v.owner_id, v.shared, v.name, v.query, v.layout, \
    v.rank, v.version, v.created_at, v.updated_at";

struct Reader(Db);

/// Read-only saved queries for collection tools, using the shell's owner/shared visibility.
#[must_use]
pub fn saved_view_reader(db: Db) -> Arc<dyn SavedViewReader> {
    Arc::new(Reader(db))
}

#[async_trait]
impl SavedViewReader for Reader {
    async fn read(
        &self,
        cx: &Ctx,
        collection: &str,
        selector: &str,
    ) -> Result<Option<SavedView>, ShellError> {
        if cx.principal().role == Role::Guest {
            return Ok(None);
        }
        // This internal seam deliberately does not use require_personal: MCP agents may
        // read their person's query, while the personal REST endpoints still refuse agents.
        let mut tx = Tx::begin(&self.0, SCHEMA, cx).await.map_err(internal)?;
        let id = selector.parse::<Uuid>().ok();
        let row: Option<(Value, Value)> = sqlx::query_as(
            "SELECT v.query, v.layout FROM shell.saved_view v \
             WHERE v.collection=$1 AND (v.owner_id=$2 OR v.shared) \
             AND (($3::uuid IS NOT NULL AND v.id=$3) OR ($3::uuid IS NULL AND v.name=$4)) \
             ORDER BY (v.owner_id=$2) DESC, v.rank, v.created_at, v.id LIMIT 1",
        )
        .bind(collection)
        .bind(cx.principal().user_id.as_uuid())
        .bind(id)
        .bind(selector)
        .fetch_optional(&mut *tx)
        .await
        .map_err(internal)?;
        tx.rollback().await.map_err(internal)?;
        row.map(|(query, layout)| {
            Ok(SavedView {
                query: serde_json::from_value(query).map_err(internal)?,
                layout,
            })
        })
        .transpose()
    }
}

/// A view to create.
#[derive(Debug, Clone)]
pub(crate) struct NewView {
    pub collection: String,
    pub name: String,
    pub query: Value,
    pub layout: Value,
    pub shared: bool,
    pub rank: i64,
}

/// A change to a view; absent members keep their value.
#[derive(Debug, Clone, Default)]
pub(crate) struct ViewPatch {
    pub name: Option<String>,
    pub query: Option<Value>,
    pub layout: Option<Value>,
    pub shared: Option<bool>,
    pub rank: Option<i64>,
}

/// Checks that `query` is a [`QueryRequest`].
pub(crate) fn query_is_valid(query: &Value) -> bool {
    query.is_object() && serde_json::from_value::<QueryRequest>(query.clone()).is_ok()
}

/// Checks that `layout` is an object of at most [`MAX_LAYOUT_BYTES`].
pub(crate) fn layout_is_valid(layout: &Value) -> bool {
    layout.is_object() && layout.to_string().len() <= MAX_LAYOUT_BYTES
}

/// Applies the RFC 7396 merge patch `patch` to `target`: an object member merges recursively,
/// a `null` member removes the key, and any other value (arrays included) replaces.
pub(crate) fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(members) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(serde_json::Map::new());
    }
    if let Value::Object(map) = target {
        for (key, value) in members {
            if value.is_null() {
                map.remove(key);
            } else {
                merge_patch(map.entry(key.clone()).or_insert(Value::Null), value);
            }
        }
    }
}

/// A collection name: `[a-z][a-z0-9_]{0,63}`.
pub(crate) fn collection_is_valid(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 64
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn sees_shared(cx: &Ctx) -> bool {
    cx.principal().role != Role::Guest
}

async fn begin(deps: &ShellDeps, cx: &Ctx) -> Result<Tx, ShellError> {
    Tx::begin(&deps.db, SCHEMA, cx).await.map_err(internal)
}

/// The caller's views and the shared ones, by rank.
pub(crate) async fn list(
    deps: &ShellDeps,
    cx: &Ctx,
    collection: Option<&str>,
) -> Result<Vec<ViewRow>, ShellError> {
    require_personal(cx, Level::Read)?;
    let mut tx = begin(deps, cx).await?;
    let rows = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM shell.saved_view v \
         WHERE (v.owner_id = $1 OR (v.shared AND $2)) AND ($3::text IS NULL OR v.collection = $3) \
         ORDER BY v.rank, v.created_at, v.id LIMIT $4"
    )))
    .bind(cx.actor().user_id().as_uuid())
    .bind(sees_shared(cx))
    .bind(collection)
    .bind(MAX_LISTED)
    .fetch_all(&mut *tx)
    .await
    .map_err(internal)?;
    tx.rollback().await.map_err(internal)?;
    Ok(rows)
}

/// Creates a view owned by the caller.
pub(crate) async fn create(
    deps: &ShellDeps,
    cx: &Ctx,
    new: NewView,
) -> Result<ViewRow, ShellError> {
    require_personal(cx, Level::Write)?;
    let owner = cx.actor().user_id().as_uuid();
    let mut tx = begin(deps, cx).await?;
    let owned: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.saved_view WHERE owner_id = $1")
            .bind(owner)
            .fetch_one(&mut *tx)
            .await
            .map_err(internal)?;
    if owned >= MAX_OWNED {
        return Err(ShellError::Invalid(format!(
            "a person may keep at most {MAX_OWNED} saved views"
        )));
    }
    let row = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO shell.saved_view AS v \
         (id, collection, owner_id, shared, name, query, layout, rank, created_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9) RETURNING {COLUMNS}"
    )))
    .bind(Uuid::now_v7())
    .bind(&new.collection)
    .bind(owner)
    .bind(new.shared)
    .bind(&new.name)
    .bind(&new.query)
    .bind(&new.layout)
    .bind(new.rank)
    .bind(cx.now())
    .fetch_one(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(row)
}

/// Locks a view the caller may see (hers, or a shared one when she sees shared views).
async fn lock_visible(tx: &mut Tx, cx: &Ctx, id: Uuid) -> Result<ViewRow, ShellError> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM shell.saved_view v \
         WHERE v.id = $1 AND (v.owner_id = $2 OR (v.shared AND $3)) FOR UPDATE OF v"
    )))
    .bind(id)
    .bind(cx.actor().user_id().as_uuid())
    .bind(sees_shared(cx))
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?
    .ok_or(ShellError::NotFound)
}

/// Changes the caller's own view.
pub(crate) async fn update(
    deps: &ShellDeps,
    cx: &Ctx,
    id: Uuid,
    patch: ViewPatch,
    expected: Option<Version>,
) -> Result<ViewRow, ShellError> {
    require_personal(cx, Level::Write)?;
    let mut tx = begin(deps, cx).await?;
    let row = lock_visible(&mut tx, cx, id).await?;
    if row.owner_id != cx.actor().user_id().as_uuid() {
        return Err(ShellError::Forbidden);
    }
    if expected.is_some_and(|v| v != row.version) {
        return Err(ShellError::VersionConflict);
    }
    // The stored `query` and `layout` take the patch as an RFC 7396 merge, and the merged result
    // is what must be valid.
    let query = match &patch.query {
        None => None,
        Some(fragment) => {
            let mut merged = row.query.clone();
            merge_patch(&mut merged, fragment);
            if !query_is_valid(&merged) {
                return Err(ShellError::Invalid(
                    "the query after the patch is not a QueryRequest".to_owned(),
                ));
            }
            Some(merged)
        }
    };
    let layout = match &patch.layout {
        None => None,
        Some(fragment) => {
            let mut merged = row.layout.clone();
            merge_patch(&mut merged, fragment);
            if !layout_is_valid(&merged) {
                return Err(ShellError::Invalid(format!(
                    "the layout after the patch must be an object of at most {MAX_LAYOUT_BYTES} bytes"
                )));
            }
            Some(merged)
        }
    };
    let updated = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE shell.saved_view AS v SET \
         name = COALESCE($2, v.name), query = COALESCE($3, v.query), \
         layout = COALESCE($4, v.layout), shared = COALESCE($5, v.shared), \
         rank = COALESCE($6, v.rank), version = v.version + 1, updated_at = $7 \
         WHERE v.id = $1 RETURNING {COLUMNS}"
    )))
    .bind(id)
    .bind(patch.name)
    .bind(query)
    .bind(layout)
    .bind(patch.shared)
    .bind(patch.rank)
    .bind(cx.now())
    .fetch_one(&mut *tx)
    .await
    .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(updated)
}

/// Deletes a view: the owner's, or any shared one for an admin.
pub(crate) async fn delete(
    deps: &ShellDeps,
    cx: &Ctx,
    id: Uuid,
    expected: Option<Version>,
) -> Result<(), ShellError> {
    require_personal(cx, Level::Write)?;
    let mut tx = begin(deps, cx).await?;
    let row = lock_visible(&mut tx, cx, id).await?;
    let owner = row.owner_id == cx.actor().user_id().as_uuid();
    if !owner && cx.principal().role != Role::Admin {
        return Err(ShellError::Forbidden);
    }
    if expected.is_some_and(|v| v != row.version) {
        return Err(ShellError::VersionConflict);
    }
    sqlx::query("DELETE FROM shell.saved_view WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    tx.commit().await.map_err(internal)?;
    Ok(())
}
