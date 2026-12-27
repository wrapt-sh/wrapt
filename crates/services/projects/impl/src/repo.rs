//! The registry's SQL: one function per statement, all in the registry's own schema and run in
//! a transaction of the `harness_projects` role (or, for `add_member_in_tx`, identity's).

use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_core::id::UserId;
use wrapt_db::Tx;
use wrapt_projects_api::{
    Member, ModuleSetup, ModuleState, Project, ProjectId, ProjectRole, ProjectStatus,
    ResourceBinding, ResourceId,
};

use wrapt_core::Version;

/// A `projects.project` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct ProjectRow {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub currency: String,
    pub status: String,
    pub archived_at: Option<Timestamp>,
    pub currency_initialized: bool,
    pub members_initialized: bool,
    pub version: i64,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl ProjectRow {
    pub(crate) fn version(&self) -> Version {
        Version::try_from(self.version).unwrap_or(Version::INITIAL)
    }

    pub(crate) fn archived(&self) -> bool {
        self.status == "archived"
    }

    pub(crate) fn dto(&self) -> Project {
        Project {
            id: ProjectId::from_uuid(self.id),
            slug: self.slug.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            currency: self.currency.clone(),
            status: ProjectStatus::parse(&self.status).unwrap_or(ProjectStatus::Active),
            archived_at: self.archived_at,
            version: self.version(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

const PROJECT_COLUMNS: &str = "id, slug, name, description, currency, status, archived_at, \
     currency_initialized, members_initialized, version, created_at, updated_at";

/// A `projects.member` row.
#[derive(Debug, Clone, FromRow)]
pub(crate) struct MemberRow {
    pub project_id: Uuid,
    pub user_id: Uuid,
    pub role: String,
    pub added_by: Option<Uuid>,
    pub added_at: Timestamp,
}

impl MemberRow {
    pub(crate) fn role(&self) -> ProjectRole {
        ProjectRole::parse(&self.role).unwrap_or(ProjectRole::Member)
    }

    pub(crate) fn dto(&self) -> Member {
        Member {
            project_id: ProjectId::from_uuid(self.project_id),
            user_id: UserId::from_uuid(self.user_id),
            role: self.role(),
            added_by: self.added_by.map(UserId::from_uuid),
            added_at: self.added_at,
        }
    }
}

#[derive(Debug, Clone, FromRow)]
pub(crate) struct ModuleRow {
    pub project_id: Uuid,
    pub module: String,
    pub enabled: bool,
    pub changed_by: Option<Uuid>,
    pub changed_at: Timestamp,
}

impl ModuleRow {
    pub(crate) fn dto(&self) -> ModuleState {
        ModuleState {
            project_id: ProjectId::from_uuid(self.project_id),
            module: self.module.clone(),
            enabled: self.enabled,
            changed_by: self.changed_by.map(UserId::from_uuid),
            changed_at: self.changed_at,
            setup: None,
        }
    }
}

#[derive(Debug, Clone, FromRow)]
pub(crate) struct ModuleSetupRow {
    pub project_id: Uuid,
    pub module: String,
    pub outcome: String,
}

impl ModuleSetupRow {
    /// The outcome; `None` for a value this release does not know.
    pub(crate) fn outcome(&self) -> Option<ModuleSetup> {
        ModuleSetup::parse(&self.outcome)
    }
}

#[derive(Debug, Clone, FromRow)]
pub(crate) struct ResourceRow {
    pub id: Uuid,
    pub project_id: Uuid,
    pub connection_id: Option<Uuid>,
    pub kind: String,
    pub external_id: String,
    pub label: Option<String>,
    pub config: serde_json::Value,
    pub created_by: Option<Uuid>,
    pub created_at: Timestamp,
    pub version: i64,
}

impl ResourceRow {
    pub(crate) fn dto(&self) -> ResourceBinding {
        ResourceBinding {
            id: ResourceId::from_uuid(self.id),
            project_id: ProjectId::from_uuid(self.project_id),
            connection_id: self.connection_id,
            kind: self.kind.clone(),
            external_id: self.external_id.clone(),
            label: self.label.clone(),
            config: self.config.clone(),
            created_by: self.created_by.map(UserId::from_uuid),
            created_at: self.created_at,
            version: Version::try_from(self.version).unwrap_or(Version::INITIAL),
        }
    }
}

// ---- projects ----

pub(crate) async fn project_by_id(
    tx: &mut Tx,
    id: Uuid,
    lock: bool,
) -> Result<Option<ProjectRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {PROJECT_COLUMNS} FROM projects.project WHERE id = $1{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
}

pub(crate) async fn projects_by_ids(
    tx: &mut Tx,
    ids: &[Uuid],
) -> Result<Vec<ProjectRow>, sqlx::Error> {
    let sql = format!("SELECT {PROJECT_COLUMNS} FROM projects.project WHERE id = ANY($1)");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(&mut **tx)
        .await
}

pub(crate) async fn project_by_slug(
    tx: &mut Tx,
    slug: &str,
) -> Result<Option<ProjectRow>, sqlx::Error> {
    let sql = format!("SELECT {PROJECT_COLUMNS} FROM projects.project WHERE slug = $1");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(slug)
        .fetch_optional(&mut **tx)
        .await
}

/// The project that held `slug` before a rename.
pub(crate) async fn project_by_old_slug(
    tx: &mut Tx,
    slug: &str,
) -> Result<Option<ProjectRow>, sqlx::Error> {
    let sql = format!(
        "SELECT {} FROM projects.project p JOIN projects.project_slug_history h \
         ON h.project_id = p.id WHERE h.slug = $1",
        PROJECT_COLUMNS
            .split(", ")
            .map(|c| format!("p.{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(slug)
        .fetch_optional(&mut **tx)
        .await
}

pub(crate) async fn list_projects(tx: &mut Tx) -> Result<Vec<ProjectRow>, sqlx::Error> {
    let sql = format!("SELECT {PROJECT_COLUMNS} FROM projects.project ORDER BY created_at, id");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(&mut **tx)
        .await
}

pub(crate) async fn count_projects(tx: &mut Tx) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT count(*) FROM projects.project")
        .fetch_one(&mut **tx)
        .await
}

/// Takes the transaction-scoped lock of each slug, in sorted order, so that checking a slug
/// against the history and then claiming it, or releasing it into the history, is atomic across
/// transactions: a slug being renamed away cannot be claimed by another project until the rename
/// commits, and then the claim sees it in the history.
pub(crate) async fn lock_slugs(tx: &mut Tx, slugs: &[&str]) -> Result<(), sqlx::Error> {
    let mut sorted: Vec<&str> = slugs.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    for slug in sorted {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("projects.slug:{slug}"))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

pub(crate) async fn slug_in_history(tx: &mut Tx, slug: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT project_id FROM projects.project_slug_history WHERE slug = $1")
        .bind(slug)
        .fetch_optional(&mut **tx)
        .await
}

pub(crate) async fn insert_project(
    tx: &mut Tx,
    id: Uuid,
    slug: &str,
    name: &str,
    description: &str,
    currency: &str,
    now: Timestamp,
) -> Result<ProjectRow, sqlx::Error> {
    let sql = format!(
        "INSERT INTO projects.project (id, slug, name, description, currency, created_at, \
         updated_at) VALUES ($1, $2, $3, $4, $5, $6, $6) RETURNING {PROJECT_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(slug)
        .bind(name)
        .bind(description)
        .bind(currency)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
}

/// Writes the edited fields and bumps the version; the caller holds the row lock.
pub(crate) async fn update_project(
    tx: &mut Tx,
    id: Uuid,
    slug: &str,
    name: &str,
    description: &str,
    now: Timestamp,
) -> Result<ProjectRow, sqlx::Error> {
    let sql = format!(
        "UPDATE projects.project SET slug = $2, name = $3, description = $4, \
         version = version + 1, updated_at = $5 WHERE id = $1 RETURNING {PROJECT_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(slug)
        .bind(name)
        .bind(description)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
}

pub(crate) async fn insert_slug_history(
    tx: &mut Tx,
    slug: &str,
    project: Uuid,
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO projects.project_slug_history (slug, project_id, replaced_at) \
         VALUES ($1, $2, $3) ON CONFLICT (slug) DO NOTHING",
    )
    .bind(slug)
    .bind(project)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn delete_slug_history(
    tx: &mut Tx,
    slug: &str,
    project: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM projects.project_slug_history WHERE slug = $1 AND project_id = $2")
        .bind(slug)
        .bind(project)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn set_status(
    tx: &mut Tx,
    id: Uuid,
    archived: bool,
    now: Timestamp,
) -> Result<ProjectRow, sqlx::Error> {
    let sql = format!(
        "UPDATE projects.project SET status = $2, archived_at = $3, version = version + 1, \
         updated_at = $4 WHERE id = $1 RETURNING {PROJECT_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(if archived { "archived" } else { "active" })
        .bind(archived.then_some(now))
        .bind(now)
        .fetch_one(&mut **tx)
        .await
}

pub(crate) async fn set_currency(
    tx: &mut Tx,
    id: Uuid,
    currency: &str,
    now: Timestamp,
) -> Result<ProjectRow, sqlx::Error> {
    let sql = format!(
        "UPDATE projects.project SET currency = $2, currency_initialized = true, \
         version = version + 1, updated_at = $3 WHERE id = $1 RETURNING {PROJECT_COLUMNS}"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(currency)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
}

pub(crate) async fn mark_members_initialized(
    tx: &mut Tx,
    id: Uuid,
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE projects.project SET members_initialized = true, updated_at = $2 WHERE id = $1",
    )
    .bind(id)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// ---- members ----

pub(crate) async fn members(tx: &mut Tx, project: Uuid) -> Result<Vec<MemberRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT project_id, user_id, role, added_by, added_at FROM projects.member \
         WHERE project_id = $1 ORDER BY added_at, user_id",
    )
    .bind(project)
    .fetch_all(&mut **tx)
    .await
}

pub(crate) async fn member(
    tx: &mut Tx,
    project: Uuid,
    user: Uuid,
) -> Result<Option<MemberRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT project_id, user_id, role, added_by, added_at FROM projects.member \
         WHERE project_id = $1 AND user_id = $2",
    )
    .bind(project)
    .bind(user)
    .fetch_optional(&mut **tx)
    .await
}

pub(crate) async fn memberships_of(tx: &mut Tx, user: Uuid) -> Result<Vec<MemberRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT project_id, user_id, role, added_by, added_at FROM projects.member \
         WHERE user_id = $1 ORDER BY added_at, project_id",
    )
    .bind(user)
    .fetch_all(&mut **tx)
    .await
}

pub(crate) async fn insert_member(
    tx: &mut Tx,
    project: Uuid,
    user: Uuid,
    role: ProjectRole,
    added_by: Option<Uuid>,
    now: Timestamp,
) -> Result<MemberRow, sqlx::Error> {
    sqlx::query_as(
        "INSERT INTO projects.member (project_id, user_id, role, added_by, added_at) \
         VALUES ($1, $2, $3, $4, $5) \
         RETURNING project_id, user_id, role, added_by, added_at",
    )
    .bind(project)
    .bind(user)
    .bind(role.as_str())
    .bind(added_by)
    .bind(now)
    .fetch_one(&mut **tx)
    .await
}

pub(crate) async fn update_member_role(
    tx: &mut Tx,
    project: Uuid,
    user: Uuid,
    role: ProjectRole,
) -> Result<MemberRow, sqlx::Error> {
    sqlx::query_as(
        "UPDATE projects.member SET role = $3 WHERE project_id = $1 AND user_id = $2 \
         RETURNING project_id, user_id, role, added_by, added_at",
    )
    .bind(project)
    .bind(user)
    .bind(role.as_str())
    .fetch_one(&mut **tx)
    .await
}

pub(crate) async fn delete_member(
    tx: &mut Tx,
    project: Uuid,
    user: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM projects.member WHERE project_id = $1 AND user_id = $2")
        .bind(project)
        .bind(user)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

pub(crate) async fn count_admins(tx: &mut Tx, project: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT count(*) FROM projects.member WHERE project_id = $1 AND role = 'admin'",
    )
    .bind(project)
    .fetch_one(&mut **tx)
    .await
}

/// Writes the members of Default in one statement; returns how many were new.
pub(crate) async fn insert_members_bulk(
    tx: &mut Tx,
    project: Uuid,
    users: &[Uuid],
    roles: &[String],
    now: Timestamp,
) -> Result<u64, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO projects.member (project_id, user_id, role, added_by, added_at) \
         SELECT $1, u.id, u.role, NULL, $4 FROM unnest($2::uuid[], $3::text[]) AS u(id, role) \
         ON CONFLICT (project_id, user_id) DO UPDATE SET role = 'admin' \
         WHERE excluded.role = 'admin' AND projects.member.role <> 'admin'",
    )
    .bind(project)
    .bind(users)
    .bind(roles)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected())
}

/// The primitive identity calls in the transaction that creates a user. Runs as identity's role.
pub(crate) async fn add_member_in_tx(
    tx: &mut Tx,
    project: Uuid,
    user: Uuid,
    role: ProjectRole,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO projects.member (project_id, user_id, role, added_by, added_at) \
         VALUES ($1, $2, $3, NULL, now()) ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .bind(user)
    .bind(role.as_str())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

// ---- modules ----

pub(crate) async fn module_rows(tx: &mut Tx, project: Uuid) -> Result<Vec<ModuleRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT project_id, module, enabled, changed_by, changed_at FROM projects.module_state \
         WHERE project_id = $1 ORDER BY module",
    )
    .bind(project)
    .fetch_all(&mut **tx)
    .await
}

pub(crate) async fn upsert_module(
    tx: &mut Tx,
    project: Uuid,
    module: &str,
    enabled: bool,
    by: Option<Uuid>,
    now: Timestamp,
) -> Result<ModuleRow, sqlx::Error> {
    sqlx::query_as(
        "INSERT INTO projects.module_state (project_id, module, enabled, changed_by, changed_at) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (project_id, module) DO UPDATE SET enabled = EXCLUDED.enabled, \
         changed_by = EXCLUDED.changed_by, changed_at = EXCLUDED.changed_at \
         RETURNING project_id, module, enabled, changed_by, changed_at",
    )
    .bind(project)
    .bind(module)
    .bind(enabled)
    .bind(by)
    .bind(now)
    .fetch_one(&mut **tx)
    .await
}

/// The setups finished or skipped in the given projects.
pub(crate) async fn module_setups(
    tx: &mut Tx,
    projects: &[Uuid],
) -> Result<Vec<ModuleSetupRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT project_id, module, outcome FROM projects.module_setup \
         WHERE project_id = ANY($1) ORDER BY project_id, module",
    )
    .bind(projects)
    .fetch_all(&mut **tx)
    .await
}

/// Records how a setup ended; `false` when nothing changed (the same outcome again, or a skip
/// after it was finished).
pub(crate) async fn upsert_module_setup(
    tx: &mut Tx,
    project: Uuid,
    module: &str,
    outcome: ModuleSetup,
    by: Option<Uuid>,
    now: Timestamp,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "INSERT INTO projects.module_setup AS s (project_id, module, outcome, changed_by, changed_at) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (project_id, module) DO UPDATE SET outcome = EXCLUDED.outcome, \
         changed_by = EXCLUDED.changed_by, changed_at = EXCLUDED.changed_at \
         WHERE s.outcome <> 'done' AND s.outcome <> EXCLUDED.outcome",
    )
    .bind(project)
    .bind(module)
    .bind(outcome.as_str())
    .bind(by)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(done.rows_affected() > 0)
}

/// Every `(module, project)` that is switched off.
pub(crate) async fn all_off(tx: &mut Tx) -> Result<Vec<(String, Uuid)>, sqlx::Error> {
    sqlx::query_as("SELECT module, project_id FROM projects.module_state WHERE NOT enabled")
        .fetch_all(&mut **tx)
        .await
}

/// `(user, project)` for the given users.
pub(crate) async fn memberships_many(
    tx: &mut Tx,
    users: &[Uuid],
) -> Result<Vec<(Uuid, Uuid)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT user_id, project_id FROM projects.member WHERE user_id = ANY($1) \
         ORDER BY user_id, project_id",
    )
    .bind(users)
    .fetch_all(&mut **tx)
    .await
}

// ---- resources ----

pub(crate) async fn resources(tx: &mut Tx, project: Uuid) -> Result<Vec<ResourceRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, project_id, connection_id, kind, external_id, label, config, created_by, \
         created_at, version FROM projects.resource_binding WHERE project_id = $1 \
         ORDER BY created_at, id",
    )
    .bind(project)
    .fetch_all(&mut **tx)
    .await
}

/// The active projects that bind `(kind, external_id)`, by id.
pub(crate) async fn projects_bound(
    tx: &mut Tx,
    kind: &str,
    external_id: &str,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT DISTINCT b.project_id FROM projects.resource_binding b \
         JOIN projects.project p ON p.id = b.project_id \
         WHERE b.kind = $1 AND b.external_id = $2 AND p.status = 'active' \
         ORDER BY b.project_id",
    )
    .bind(kind)
    .bind(external_id)
    .fetch_all(&mut **tx)
    .await
}

pub(crate) async fn resource_for_update(
    tx: &mut Tx,
    project: Uuid,
    id: Uuid,
) -> Result<Option<ResourceRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, project_id, connection_id, kind, external_id, label, config, created_by, \
         created_at, version FROM projects.resource_binding WHERE project_id = $1 AND id = $2 \
         FOR UPDATE",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
}

pub(crate) async fn update_resource_config(
    tx: &mut Tx,
    id: Uuid,
    config: &serde_json::Value,
) -> Result<ResourceRow, sqlx::Error> {
    sqlx::query_as(
        "UPDATE projects.resource_binding SET config = $2, version = version + 1 WHERE id = $1 \
         RETURNING id, project_id, connection_id, kind, external_id, label, config, created_by, \
         created_at, version",
    )
    .bind(id)
    .bind(config)
    .fetch_one(&mut **tx)
    .await
}

pub(crate) async fn bound_elsewhere(
    tx: &mut Tx,
    project: Uuid,
    kind: &str,
    external_id: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM projects.resource_binding \
         WHERE kind = $1 AND external_id = $2 AND project_id <> $3)",
    )
    .bind(kind)
    .bind(external_id)
    .bind(project)
    .fetch_one(&mut **tx)
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_resource(
    tx: &mut Tx,
    id: Uuid,
    project: Uuid,
    kind: &str,
    external_id: &str,
    connection_id: Option<Uuid>,
    label: Option<&str>,
    config: &serde_json::Value,
    by: Option<Uuid>,
    now: Timestamp,
) -> Result<ResourceRow, sqlx::Error> {
    sqlx::query_as(
        "INSERT INTO projects.resource_binding (id, project_id, connection_id, kind, \
         external_id, label, config, created_by, created_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
         RETURNING id, project_id, connection_id, kind, external_id, label, config, created_by, \
         created_at, version",
    )
    .bind(id)
    .bind(project)
    .bind(connection_id)
    .bind(kind)
    .bind(external_id)
    .bind(label)
    .bind(config)
    .bind(by)
    .bind(now)
    .fetch_one(&mut **tx)
    .await
}

pub(crate) async fn delete_resource(
    tx: &mut Tx,
    project: Uuid,
    id: Uuid,
) -> Result<Option<ResourceRow>, sqlx::Error> {
    sqlx::query_as(
        "DELETE FROM projects.resource_binding WHERE project_id = $1 AND id = $2 \
         RETURNING id, project_id, connection_id, kind, external_id, label, config, created_by, \
         created_at, version",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
}
