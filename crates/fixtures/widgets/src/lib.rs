//! Fixture crate `wrapt-fixture-widgets`: a migrating schema, `fx_widgets`, with compile-checked
//! queries, for the whole-path tests of ADR-0003 (migrations, type overrides, role isolation and
//! optimistic concurrency).

#[cfg(feature = "http")]
pub mod http;

use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_core::time::{Date, Timestamp};
use wrapt_core::{Version, id};
use wrapt_db::migrate::MigratorSpec;
use wrapt_db::occ::{VersionedTable, finish_update};
use wrapt_db::{DbError, Schema, Tx};

id!(
    /// Id of a widget (`fx_widgets.widget`).
    pub WidgetId
);

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("fx_widgets");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

const WIDGET: VersionedTable = VersionedTable::new("fx_widgets.widget");

/// A row of `fx_widgets.widget`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Widget {
    /// The id.
    pub id: WidgetId,
    /// The optimistic-concurrency version.
    pub version: Version,
    /// The title.
    pub title: String,
    /// The optional due date.
    pub due_on: Option<Date>,
    /// When the row was created (microsecond precision).
    pub created_at: Timestamp,
    /// The optional note.
    pub note: Option<String>,
}

/// Inserts a widget at version 1 and returns its id.
///
/// # Errors
/// The database's error, classified as for any [`DbError`].
pub async fn insert(
    tx: &mut Tx,
    title: &str,
    due_on: Option<Date>,
    created_at: Timestamp,
) -> Result<WidgetId, DbError> {
    let id = WidgetId::new();
    sqlx::query!(
        "INSERT INTO fx_widgets.widget (id, title, due_on, created_at) VALUES ($1, $2, $3, $4)",
        id.as_uuid(),
        title,
        due_on as Option<Date>,
        created_at as Timestamp,
    )
    .execute(&mut **tx)
    .await?;
    Ok(id)
}

/// Reads a widget.
///
/// # Errors
/// [`DbError::NotFound`] when there is no such widget; otherwise the database's error.
pub async fn get(tx: &mut Tx, id: WidgetId) -> Result<Widget, DbError> {
    let widget = sqlx::query_as!(
        Widget,
        r#"SELECT id as "id: WidgetId", version as "version: Version", title, due_on, created_at, note
           FROM fx_widgets.widget WHERE id = $1"#,
        id.as_uuid(),
    )
    .fetch_optional(&mut **tx)
    .await?;
    widget.ok_or(DbError::NotFound)
}

/// Renames a widget when `expected` is `None` or matches its version, and returns the new version.
///
/// # Errors
/// [`DbError::VersionConflict`] when `expected` is stale; [`DbError::NotFound`] when there is no
/// such widget.
pub async fn rename(
    tx: &mut Tx,
    id: WidgetId,
    expected: Option<Version>,
    title: &str,
) -> Result<Version, DbError> {
    let uuid: Uuid = id.as_uuid();
    let returned: Option<Version> = query_scalar!(
        r#"UPDATE fx_widgets.widget SET title = $3, version = version + 1, updated_at = now()
           WHERE id = $1 AND ($2::int8 IS NULL OR version = $2)
           RETURNING version as "version: Version""#,
        uuid,
        expected as Option<Version>,
        title,
    )
    .fetch_optional(&mut **tx)
    .await?;
    finish_update(tx, WIDGET, uuid, expected, returned).await
}

/// A widget as a collection query sees it: every column of `fx_widgets.widget`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidgetRow {
    /// The id.
    pub id: WidgetId,
    /// The optimistic-concurrency version.
    pub version: Version,
    /// The title.
    pub title: String,
    /// The optional note.
    pub note: Option<String>,
    /// The optional due date.
    pub due_on: Option<Date>,
    /// When the row was created (microsecond precision).
    pub created_at: Timestamp,
    /// When the row last changed.
    pub updated_at: Timestamp,
    /// The human key number (`WG-<number>`), when the widget has one.
    pub number: Option<i64>,
    /// `todo`, `doing` or `done`.
    pub status: String,
    /// The optional priority.
    pub priority: Option<i64>,
    /// Free labels.
    pub labels: Vec<String>,
    /// The assigned user, when any.
    pub assignee: Option<Uuid>,
    /// The gadget this widget belongs to, when any.
    pub gadget_id: Option<Uuid>,
    /// When the widget was archived.
    pub archived_at: Option<Timestamp>,
    /// When the widget was moved to the trash.
    pub deleted_at: Option<Timestamp>,
    /// `org` or `restricted` (ADR-0003 standard columns).
    pub visibility: String,
    /// The principals named by a restricted widget's ACL.
    pub acl_principals: Vec<Uuid>,
    /// The data class that gates the content, when any.
    pub data_class: Option<String>,
}

/// The columns [`insert_full`] writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWidget {
    /// The title.
    pub title: String,
    /// The optional note.
    pub note: Option<String>,
    /// The optional due date.
    pub due_on: Option<Date>,
    /// When the row was created.
    pub created_at: Timestamp,
    /// The human key number, unique when present.
    pub number: Option<i64>,
    /// `todo`, `doing` or `done`.
    pub status: String,
    /// The optional priority.
    pub priority: Option<i64>,
    /// Free labels.
    pub labels: Vec<String>,
    /// The assigned user.
    pub assignee: Option<Uuid>,
    /// The gadget.
    pub gadget_id: Option<Uuid>,
    /// `org` or `restricted`.
    pub visibility: String,
    /// The principals named by the ACL.
    pub acl_principals: Vec<Uuid>,
    /// The data class.
    pub data_class: Option<String>,
}

impl NewWidget {
    /// A widget with the column defaults: status `todo`, org-visible, no labels, no ACL.
    #[must_use]
    pub fn new(title: impl Into<String>, created_at: Timestamp) -> Self {
        Self {
            title: title.into(),
            note: None,
            due_on: None,
            created_at,
            number: None,
            status: "todo".into(),
            priority: None,
            labels: Vec::new(),
            assignee: None,
            gadget_id: None,
            visibility: "org".into(),
            acl_principals: Vec::new(),
            data_class: None,
        }
    }
}

/// A partial update for [`update`]. `None` leaves a column alone; for a nullable column
/// `Some(None)` clears it (RFC 7396 merge-patch semantics).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WidgetPatch {
    /// New title.
    pub title: Option<String>,
    /// New note, or clear it.
    pub note: Option<Option<String>>,
    /// New due date, or clear it.
    pub due_on: Option<Option<Date>>,
    /// New status.
    pub status: Option<String>,
    /// New priority, or clear it.
    pub priority: Option<Option<i64>>,
    /// New labels.
    pub labels: Option<Vec<String>>,
    /// New assignee, or clear it.
    pub assignee: Option<Option<Uuid>>,
    /// New gadget, or clear it.
    pub gadget_id: Option<Option<Uuid>>,
    /// New visibility.
    pub visibility: Option<String>,
    /// New ACL principals.
    pub acl_principals: Option<Vec<Uuid>>,
    /// New data class, or clear it.
    pub data_class: Option<Option<String>>,
}

/// Inserts a widget at version 1 with every column given, and returns its id.
///
/// # Errors
/// The database's error: [`DbError::Conflict`] for a taken `number`, a check violation for an
/// unknown status or visibility.
pub async fn insert_full(tx: &mut Tx, new: NewWidget) -> Result<WidgetId, DbError> {
    let id = WidgetId::new();
    insert_with_id(tx, id, new).await?;
    Ok(id)
}

/// [`insert_full`] with the id chosen by the caller, for a module that registers the entity in
/// the link graph first and gives the row the same id.
///
/// # Errors
/// As [`insert_full`]; [`DbError::Conflict`] also for a taken `id`.
pub async fn insert_with_id(tx: &mut Tx, id: WidgetId, new: NewWidget) -> Result<(), DbError> {
    sqlx::query!(
        "INSERT INTO fx_widgets.widget
            (id, title, note, due_on, created_at, updated_at, number, status, priority, labels,
             assignee, gadget_id, visibility, acl_principals, data_class)
         VALUES ($1, $2, $3, $4, $5, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        id.as_uuid(),
        new.title,
        new.note,
        new.due_on as Option<Date>,
        new.created_at as Timestamp,
        new.number,
        new.status,
        new.priority,
        &new.labels,
        new.assignee,
        new.gadget_id,
        new.visibility,
        &new.acl_principals,
        new.data_class,
    )
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Reads a widget by id, whatever its lifecycle state.
///
/// # Errors
/// [`DbError::NotFound`] when there is no such widget; otherwise the database's error.
pub async fn get_by_id(tx: &mut Tx, id: WidgetId) -> Result<WidgetRow, DbError> {
    let row = sqlx::query_as!(
        WidgetRow,
        r#"SELECT id as "id: WidgetId", version as "version: Version", title, note, due_on,
                  created_at, updated_at, number, status, priority,
                  labels as "labels!", assignee, gadget_id, archived_at, deleted_at, visibility,
                  acl_principals as "acl_principals!", data_class
           FROM fx_widgets.widget WHERE id = $1"#,
        id.as_uuid(),
    )
    .fetch_optional(&mut **tx)
    .await?;
    row.ok_or(DbError::NotFound)
}

/// Reads a widget by its human key number, whatever its lifecycle state.
///
/// # Errors
/// [`DbError::NotFound`] when no widget has the number; otherwise the database's error.
pub async fn get_by_number(tx: &mut Tx, number: i64) -> Result<WidgetRow, DbError> {
    let row = sqlx::query_as!(
        WidgetRow,
        r#"SELECT id as "id: WidgetId", version as "version: Version", title, note, due_on,
                  created_at, updated_at, number, status, priority,
                  labels as "labels!", assignee, gadget_id, archived_at, deleted_at, visibility,
                  acl_principals as "acl_principals!", data_class
           FROM fx_widgets.widget WHERE number = $1"#,
        number,
    )
    .fetch_optional(&mut **tx)
    .await?;
    row.ok_or(DbError::NotFound)
}

/// Applies a partial update when `expected` is `None` or matches the version, and returns the
/// new version.
///
/// # Errors
/// [`DbError::VersionConflict`] when `expected` is stale; [`DbError::NotFound`] when there is no
/// such widget; a check violation for an unknown status or visibility.
pub async fn update(
    tx: &mut Tx,
    id: WidgetId,
    expected: Option<Version>,
    patch: WidgetPatch,
) -> Result<Version, DbError> {
    let uuid: Uuid = id.as_uuid();
    let returned: Option<Version> = query_scalar!(
        r#"UPDATE fx_widgets.widget SET
               title = COALESCE($3, title),
               note = CASE WHEN $4 THEN $5 ELSE note END,
               due_on = CASE WHEN $6 THEN $7::date ELSE due_on END,
               status = COALESCE($8, status),
               priority = CASE WHEN $9 THEN $10 ELSE priority END,
               labels = COALESCE($11::text[], labels),
               assignee = CASE WHEN $12 THEN $13 ELSE assignee END,
               gadget_id = CASE WHEN $14 THEN $15 ELSE gadget_id END,
               visibility = COALESCE($16, visibility),
               acl_principals = COALESCE($17::uuid[], acl_principals),
               data_class = CASE WHEN $18 THEN $19 ELSE data_class END,
               version = version + 1,
               updated_at = now()
           WHERE id = $1 AND ($2::int8 IS NULL OR version = $2)
           RETURNING version as "version: Version""#,
        uuid,
        expected as Option<Version>,
        patch.title,
        patch.note.is_some(),
        patch.note.flatten(),
        patch.due_on.is_some(),
        patch.due_on.flatten() as Option<Date>,
        patch.status,
        patch.priority.is_some(),
        patch.priority.flatten(),
        patch.labels.as_deref(),
        patch.assignee.is_some(),
        patch.assignee.flatten(),
        patch.gadget_id.is_some(),
        patch.gadget_id.flatten(),
        patch.visibility,
        patch.acl_principals.as_deref(),
        patch.data_class.is_some(),
        patch.data_class.flatten(),
    )
    .fetch_optional(&mut **tx)
    .await?;
    finish_update(tx, WIDGET, uuid, expected, returned).await
}

/// Archives a widget (stamps `archived_at`, keeping an earlier stamp) when `expected` is `None`
/// or matches the version, and returns the new version.
///
/// # Errors
/// [`DbError::VersionConflict`] when `expected` is stale; [`DbError::NotFound`] when there is no
/// such widget.
pub async fn archive(
    tx: &mut Tx,
    id: WidgetId,
    expected: Option<Version>,
) -> Result<Version, DbError> {
    let uuid: Uuid = id.as_uuid();
    let returned: Option<Version> = query_scalar!(
        r#"UPDATE fx_widgets.widget
           SET archived_at = COALESCE(archived_at, now()), version = version + 1, updated_at = now()
           WHERE id = $1 AND ($2::int8 IS NULL OR version = $2)
           RETURNING version as "version: Version""#,
        uuid,
        expected as Option<Version>,
    )
    .fetch_optional(&mut **tx)
    .await?;
    finish_update(tx, WIDGET, uuid, expected, returned).await
}
