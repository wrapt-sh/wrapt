//! Authorized Tasks writes. Content, locks, graph changes and events share a transaction.

mod batch;
mod description;
mod jobs;
mod jobs_due;
mod jobs_housekeeping;
mod jobs_suggestions;
mod move_project;
mod ordering;
mod privacy;
pub(crate) mod producer;
mod project;
pub(crate) use project::CatalogScope;
mod query;
mod relations;
mod source_ops;
mod suggestion_patch;
mod suggestions;
pub use suggestions::DUPLICATE_SCAN_SQL;
pub(crate) mod tool_links;
pub(crate) mod tool_write;
mod triage;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::Row;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};
use uuid::Uuid;
use wrapt_authz::{
    Action, AuthzError, ProjectDecision, ProjectFacts, ProjectScope, Resource, Visibility,
    WriteDecision, agent_write_policy, decide_in_project, require,
};
use wrapt_core::{
    Ctx, FieldError, Version,
    actor::ActorKind,
    fields::FieldDef,
    principal::{DataClass, Principal, PrincipalKind, Role},
    refs::Ref,
};
use wrapt_db::{Db, DbError, Transient, Tx};
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_graph::{Acl, EntityMetaPatch, NewEntity};
use wrapt_tasks_api::*;

use crate::{
    ENABLED, TasksDeps,
    repo::{self, Record, TaskRow, Which},
    workflow,
};

/// Dependency errors never log their supplied text, which can contain row content.
/// A live-status rank collision: the per-project index (PJ8a, after the global one is dropped)
/// or the old global name (a database not yet contracted).
pub(crate) fn is_rank_conflict(name: &str) -> bool {
    matches!(name, "task_project_status_rank" | "task_live_status_rank")
}

pub(crate) fn unavailable<T>(_error: T) -> TasksError {
    tracing::error!("tasks dependency failed");
    TasksError::Unavailable
}

pub(crate) fn invalid(pointer: &str, message: &str) -> TasksError {
    TasksError::Invalid(vec![FieldError::new(pointer, "invalid_value", message)])
}
fn denied(e: AuthzError) -> TasksError {
    match e {
        AuthzError::NotFound => TasksError::NotFound,
        AuthzError::Forbidden(_) | AuthzError::StepUpRequired => TasksError::Forbidden,
        AuthzError::InvalidIdentifier => unavailable(e),
    }
}

/// Preserve database failures until retry_tx has classified them, and stale content until HTTP.
#[derive(Debug)]
pub(crate) enum Failure {
    Error(TasksError),
    Description {
        conflict: Box<DescriptionConflict>,
        resources: Vec<Uuid>,
    },
    Batch {
        results: Vec<BatchUpdateResult>,
        resources: Vec<Uuid>,
    },
    Stale {
        expected: Version,
        current: Box<Task>,
        resources: Vec<Uuid>,
    },
    Db(DbError),
    Restart,
    Limited(u64),
    Tool(wrapt_mcp_api::ToolError),
    /// The purge fence is set: the work writes nothing and ends (PL7).
    Fenced,
}
impl From<TasksError> for Failure {
    fn from(e: TasksError) -> Self {
        Self::Error(e)
    }
}
impl From<DbError> for Failure {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}
impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        Self::Db(e.into())
    }
}
impl From<wrapt_events::EventsError> for Failure {
    fn from(e: wrapt_events::EventsError) -> Self {
        match e {
            wrapt_events::EventsError::Db(e) => Self::Db(e),
            other => Self::Error(unavailable(other)),
        }
    }
}
impl From<wrapt_graph::GraphError> for Failure {
    fn from(e: wrapt_graph::GraphError) -> Self {
        match e {
            wrapt_graph::GraphError::Db(e) => Self::Db(e),
            wrapt_graph::GraphError::Events(e) => e.into(),
            other => Self::Error(unavailable(other)),
        }
    }
}

impl Transient for Failure {
    fn transient_sqlstate(&self) -> Option<&str> {
        match self {
            Self::Db(e) => e.transient_sqlstate(),
            Self::Restart => Some("40001"),
            _ => None,
        }
    }
}
impl From<Failure> for TasksError {
    fn from(e: Failure) -> Self {
        match e {
            Failure::Error(e) => e,
            Failure::Limited(seconds) => Self::RateLimited {
                retry_after_secs: seconds,
            },
            Failure::Tool(error) => Self::Conflict(error.message),
            Failure::Stale { current, .. } => Self::VersionConflict {
                current: current.version,
            },
            Failure::Description { conflict, .. } => Self::VersionConflict {
                current: conflict.current.version,
            },
            Failure::Batch { .. } => Self::Conflict("The atomic batch was rolled back.".into()),
            Failure::Db(DbError::Conflict { .. }) | Failure::Restart => {
                Self::Conflict("The task changed concurrently; retry the operation.".into())
            }
            Failure::Db(e) => unavailable(e),
            Failure::Fenced => Self::Unavailable,
        }
    }
}

/// Rank uniqueness is a backstop: retry its first collision, then return 409. Deadlocks,
/// serialization failures and a changed pre-read column keep the normal retry policy.
pub(crate) async fn retry_rank_tx<T, F>(db: &Db, cx: &Ctx, mut work: F) -> Result<T, Failure>
where
    T: Send + 'static,
    F: for<'t> FnMut(&'t mut Tx) -> futures_core::future::BoxFuture<'t, Result<T, Failure>> + Send,
{
    let collided = Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::fence::retry_tx(db, cx, move |tx| {
        let outcome = work(tx);
        let collided = collided.clone();
        Box::pin(async move {
            match outcome.await {
                Err(Failure::Db(DbError::Conflict {
                    constraint: Some(ref name),
                    ..
                })) if is_rank_conflict(name)
                    && !collided.swap(true, std::sync::atomic::Ordering::Relaxed) =>
                {
                    Err(Failure::Restart)
                }
                other => other,
            }
        })
    })
    .await
}

#[derive(Clone)]
pub(crate) struct Service {
    pub(crate) deps: TasksDeps,
    author: Option<wrapt_core::Actor>,
    relation_restore: Option<Relation>,
    patch_undo: Option<tool_write::PatchUndo>,
    /// Why automation moves a task (GitHub rules); set only by `with_automation`.
    status_cause: Option<wrapt_tasks_api::StatusCause>,
    /// The event that caused what this service writes (ADR-0006 consumers).
    causation_id: Option<Uuid>,
    /// A new `source_ref` that the CRM merge consumer sets with the update (CC6 D13).
    crm_source: Option<String>,
    /// People resolved before the transaction opened (performance plan PF-15, PF-22): what the
    /// writers read about assignees and hints while holding a column lock.
    people: Option<Arc<HashMap<Uuid, Option<Principal>>>>,
    /// The tasks whose hierarchy locks the current transaction holds. `parent` refuses (restarts)
    /// a parent outside this set: it was invisible when the set was computed, so nothing guards it.
    locked_parents: Option<Arc<Vec<Uuid>>>,
}

pub(crate) fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent
        || cx.principal().plugin_id.is_some()
        || cx.principal().agent.is_some()
        || cx.actor().kind() == ActorKind::Agent
}

pub(crate) fn acl(row: &TaskRow) -> Result<Acl, TasksError> {
    Ok(Acl {
        visibility: Visibility::parse(&row.visibility).ok_or_else(|| unavailable("visibility"))?,
        principals: row.acl_principals.clone(),
        data_class: row
            .data_class
            .as_deref()
            .map(str::parse::<DataClass>)
            .transpose()
            .map_err(unavailable)?,
    })
}
pub(crate) fn acl_snapshot(row: &TaskRow) -> Result<AclSnapshot, TasksError> {
    let acl = acl(row)?;
    Ok(AclSnapshot {
        project_id: row.platform_project_id,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: match acl.visibility {
            Visibility::Org => wrapt_events::Visibility::Org,
            Visibility::Restricted => wrapt_events::Visibility::Restricted,
        },
        principals: acl.principals,
        data_class: row.data_class.clone(),
    })
}
fn event_acl(acl: &AclSnapshot) -> EventAcl {
    EventAcl {
        visibility: match acl.visibility {
            wrapt_events::Visibility::Org => TaskVisibility::Org,
            wrapt_events::Visibility::Restricted => TaskVisibility::Restricted,
        },
        principals: acl.principals.clone(),
        data_class: acl.data_class.clone(),
    }
}
pub(crate) fn require_row(cx: &Ctx, action: Action, r: &TaskRow) -> Result<(), TasksError> {
    let acl = acl(r)?;
    let resource = Resource {
        id: r.id,
        module: MODULE,
        visibility: acl.visibility,
        acl_principals: &acl.principals,
        data_class: acl.data_class,
    };
    // Membership of the row's project and the module switch come first (ADR-0112); while
    // isolation is off this is exactly `require`. An archived project is checked by
    // `Service::project_writable`, which needs the registry.
    let facts = ProjectFacts {
        project: r.platform_project_id,
        scope: ProjectScope::PerProject,
        archived: false,
        project_admin: false,
        started_run: false,
    };
    match decide_in_project(cx.principal(), action, &resource, &facts) {
        ProjectDecision::Allow => Ok(()),
        ProjectDecision::NotFound => Err(TasksError::NotFound),
        ProjectDecision::Forbidden(_) => Err(TasksError::Forbidden),
        ProjectDecision::Conflict => Err(TasksError::ProjectArchived),
    }
}
fn agent_write(cx: &Ctx, expected: Option<Version>) -> Result<(), TasksError> {
    if is_agent(cx) {
        if expected.is_none() {
            return Err(TasksError::PreconditionRequired);
        }
        if agent_write_policy(cx.principal(), "tasks:write".parse().map_err(unavailable)?)
            != WriteDecision::Apply
        {
            return Err(TasksError::Forbidden);
        }
    }
    Ok(())
}
pub(crate) fn title(value: &str) -> Result<&str, TasksError> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 255 {
        return Err(invalid(
            "/title",
            "The title must contain 1 to 255 characters after trimming.",
        ));
    }
    Ok(value)
}
pub(crate) fn stamp(r: &mut TaskRow, cx: &Ctx) -> Result<(), TasksError> {
    r.version = r
        .version
        .next()
        .ok_or_else(|| unavailable("version exhausted"))?;
    r.updated_at = cx.now();
    r.updated_by = cx.actor().user_id().as_uuid();
    r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
    Ok(())
}
pub(crate) fn diff<T: Serialize>(
    changes: &mut BTreeMap<String, FieldChange>,
    key: &str,
    from: &T,
    to: &T,
) -> Result<(), TasksError> {
    let from = serde_json::to_value(from).map_err(unavailable)?;
    let to = serde_json::to_value(to).map_err(unavailable)?;
    if from != to {
        changes.insert(key.to_owned(), FieldChange { from, to });
    }
    Ok(())
}

impl Service {
    pub(crate) fn new(deps: TasksDeps) -> Self {
        Self {
            deps,
            author: None,
            relation_restore: None,
            patch_undo: None,
            status_cause: None,
            causation_id: None,
            crm_source: None,
            people: None,
            locked_parents: None,
        }
    }
    pub(crate) fn enabled(&self, cx: &Ctx) -> Result<(), TasksError> {
        if self.deps.settings.is_on(&ENABLED, cx.principal()) {
            Ok(())
        } else {
            Err(TasksError::Disabled)
        }
    }
    pub(crate) fn module_access(&self, cx: &Ctx, action: Action) -> Result<(), TasksError> {
        self.enabled(cx)?;
        // A guest creating work becomes a principal; the synthetic module resource reflects it.
        let principals = [cx.principal().user_id.as_uuid()];
        require(
            cx.principal(),
            action,
            &Resource {
                id: Uuid::nil(),
                module: MODULE,
                visibility: Visibility::Org,
                acl_principals: &principals,
                data_class: None,
            },
        )
        .map_err(|e| {
            if e == AuthzError::NotFound {
                TasksError::Forbidden
            } else {
                denied(e)
            }
        })
    }
    pub(crate) async fn begin(&self, cx: &Ctx) -> Result<Tx, Failure> {
        crate::fence::begin(&self.deps.db, cx).await
    }
    pub(crate) async fn check_version(
        &self,
        record: &Record,
        expected: Option<Version>,
    ) -> Result<(), Failure> {
        if let Some(expected) = expected.filter(|e| *e != record.row.version) {
            let mut current = record.task()?;
            self.name_task(&mut current, record.row.platform_project_id)
                .await?;
            return Err(Failure::Stale {
                expected,
                current: Box::new(current),
                resources: record.resources(),
            });
        }
        Ok(())
    }
    /// The type row of `key` for a task of `project` (the first project when none): the project's
    /// own row. A project with no type at all is seeded first (ensure on miss, ADR-0112 PJ8c
    /// types seed): it takes the default catalog and the lookup runs again. A project that has
    /// types and lacks the key has no such type.
    pub(crate) async fn type_row(
        &self,
        tx: &mut Tx,
        key: &str,
        project: Option<Uuid>,
    ) -> Result<Option<sqlx::postgres::PgRow>, Failure> {
        let project = project.unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID);
        let find = "SELECT * FROM tasks.task_type WHERE key=$1 AND project_id=$2";
        if let Some(row) = sqlx::query(find)
            .bind(key)
            .bind(project)
            .fetch_optional(&mut **tx)
            .await?
        {
            return Ok(Some(row));
        }
        // Look again whatever the answer: a seed that committed while this call waited for the
        // project's catalog lock reports "nothing to do", and the type is there now.
        crate::catalog_seed::seed_project(tx, project).await?;
        Ok(sqlx::query(find)
            .bind(key)
            .bind(project)
            .fetch_optional(&mut **tx)
            .await?)
    }
    /// The field sets, read per call (no process cache: a catalog seeded while an instance runs is
    /// visible at once), keyed by `(project, type key)`. A type's fields are joined within its own
    /// project, so a definition of one project never attaches to another project's type. With
    /// `only`, the one `(project, type key)`.
    async fn read_field_sets(
        tx: &mut Tx,
        only: Option<(Uuid, &str)>,
    ) -> Result<BTreeMap<(Uuid, String), Vec<FieldDefDto>>, Failure> {
        let rows=sqlx::query("SELECT tf.project_id,tf.type_key,f.id,f.entity_type,f.key,f.label,f.type,f.options,f.required,tf.position,tf.rule,f.archived_at FROM tasks.type_field tf JOIN tasks.custom_field_def f ON f.project_id=tf.project_id AND f.key=tf.field_key AND f.entity_type='task' WHERE ($1::uuid IS NULL OR tf.project_id=$1) AND ($2::text IS NULL OR tf.type_key=$2) ORDER BY tf.project_id,tf.type_key,tf.position")
            .bind(only.map(|(p,_)|p)).bind(only.map(|(_,k)|k)).fetch_all(&mut **tx).await?;
        let mut sets = BTreeMap::<(Uuid, String), Vec<FieldDefDto>>::new();
        for r in rows {
            sets.entry((r.try_get("project_id")?, r.try_get("type_key")?))
                .or_default()
                .push(FieldDefDto {
                    id: r.try_get("id")?,
                    entity_type: r.try_get("entity_type")?,
                    key: r.try_get("key")?,
                    label: r.try_get("label")?,
                    field_type: r.try_get("type")?,
                    options: r.try_get("options")?,
                    required: r.try_get("required")?,
                    position: r.try_get("position")?,
                    rule: r.try_get("rule")?,
                    archived_at: r.try_get("archived_at")?,
                });
        }
        Ok(sets)
    }
    /// Every type's field set, keyed by `(home project, type key)`.
    pub(crate) async fn field_sets(
        &self,
        tx: &mut Tx,
    ) -> Result<BTreeMap<(Uuid, String), Vec<FieldDefDto>>, Failure> {
        Self::read_field_sets(tx, None).await
    }
    /// The field set of `type_key` for a task of `project` (the first project when none): the
    /// fields of the type row that project resolves, empty for an unknown type.
    pub(crate) async fn field_set(
        &self,
        tx: &mut Tx,
        project: Option<Uuid>,
        type_key: &str,
    ) -> Result<Vec<FieldDefDto>, Failure> {
        let Some(row) = self.type_row(tx, type_key, project).await? else {
            return Ok(Vec::new());
        };
        let home: Uuid = row.try_get("project_id")?;
        Ok(Self::read_field_sets(tx, Some((home, type_key)))
            .await?
            .remove(&(home, type_key.to_owned()))
            .unwrap_or_default())
    }
    /// The project whose catalog a type or field definition resolves in: the task's project (the
    /// first project when the task has none), for every caller. The system principal (the CRM merge
    /// consumer) must validate a task against that task's own definitions.
    pub(crate) fn type_scope(&self, _cx: &Ctx, project: Option<Uuid>) -> Option<Uuid> {
        Some(project.unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID))
    }
    /// The field definitions of `type_key` for `scope` (a task's project; the first project with
    /// no scope): the mapped fields of the type row that project resolves.
    pub(crate) async fn field_defs(
        &self,
        tx: &mut Tx,
        type_key: &str,
        scope: Option<Uuid>,
    ) -> Result<Vec<FieldDefDto>, Failure> {
        self.field_set(tx, scope, type_key).await
    }
    async fn validate_custom(
        &self,
        tx: &mut Tx,
        type_key: &str,
        scope: Option<Uuid>,
        custom: &Value,
    ) -> Result<(), Failure> {
        let values = custom
            .as_object()
            .ok_or_else(|| invalid("/custom", "Custom values must be an object."))?;
        let defs = self.field_defs(tx, type_key, scope).await?;
        let defs: Vec<FieldDef> = defs
            .iter()
            .map(|f| {
                FieldDef::parse(
                    &f.key,
                    &f.label,
                    &f.field_type,
                    f.options.clone(),
                    f.required,
                )
            })
            .collect::<Result<_, _>>()
            .map_err(unavailable)?;
        wrapt_core::fields::validate(&defs, values).map_err(TasksError::Invalid)?;
        // jsonb's stored text includes spaces after ':' and ','; ask Postgres for the exact size.
        let bytes: i32 = sqlx::query_scalar("SELECT octet_length($1::jsonb::text)")
            .bind(custom)
            .fetch_one(&mut **tx)
            .await?;
        if bytes > 16384 {
            return Err(invalid(
                "/custom",
                "Custom values must be at most 16 KiB as stored JSON.",
            )
            .into());
        }
        Ok(())
    }
    async fn template(
        &self,
        tx: &mut Tx,
        key: &str,
        active: bool,
        scope: Option<Uuid>,
    ) -> Result<String, Failure> {
        let row = self
            .type_row(tx, key, scope)
            .await?
            .ok_or_else(|| invalid("/type", "The type must exist and be active."))?;
        if active
            && row
                .try_get::<Option<wrapt_core::Timestamp>, _>("archived_at")?
                .is_some()
        {
            return Err(invalid("/type", "The type must exist and be active.").into());
        }
        Ok(row.try_get("template_md")?)
    }
    /// The people's principals, resolved with one identity call and kept for the writers that run
    /// next: an unknown, inactive or system user maps to `None`. Called before a transaction
    /// opens, so identity is never waited on while a column lock is held.
    pub(crate) async fn with_people(&self, ids: &[Uuid]) -> Result<Self, TasksError> {
        let mut ids: Vec<Uuid> = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        let mut people: HashMap<Uuid, Option<Principal>> = self
            .people
            .as_deref()
            .map(|known| known.iter().map(|(k, v)| (*k, v.clone())).collect())
            .unwrap_or_default();
        ids.retain(|id| !people.contains_key(id));
        if !ids.is_empty() {
            people.extend(self.resolve_people(&ids).await?);
        }
        let mut next = self.clone();
        next.people = Some(Arc::new(people));
        Ok(next)
    }
    /// Principals for the ids: the prefetched ones, and one batch call for the rest.
    pub(crate) async fn principals_of(
        &self,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, Option<Principal>>, TasksError> {
        let mut out = HashMap::with_capacity(ids.len());
        let mut missing = Vec::new();
        for id in ids {
            match self.people.as_deref().and_then(|known| known.get(id)) {
                Some(found) => {
                    out.insert(*id, found.clone());
                }
                None => missing.push(*id),
            }
        }
        if !missing.is_empty() {
            out.extend(self.resolve_people(&missing).await?);
        }
        Ok(out)
    }
    async fn resolve_people(
        &self,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, Option<Principal>>, TasksError> {
        let users: Vec<wrapt_core::id::UserId> = ids
            .iter()
            .copied()
            .map(wrapt_core::id::UserId::from_uuid)
            .collect();
        Ok(self
            .deps
            .people
            .principals_for(&users, PrincipalKind::Session)
            .await
            .map_err(unavailable)?
            .into_iter()
            .map(|(id, principal)| (id.as_uuid(), principal))
            .collect())
    }
    fn principal_reads(principal: &Principal, row: &TaskRow) -> Result<bool, TasksError> {
        let acl = acl(row)?;
        Ok(wrapt_authz::can_see(
            principal,
            &Resource {
                id: row.id,
                module: MODULE,
                visibility: acl.visibility,
                acl_principals: &acl.principals,
                data_class: acl.data_class,
            },
            wrapt_authz::Visible::Content,
        ))
    }
    /// Resolve recipients through identity so groups, membership sets and data classes apply.
    async fn user_can_read(&self, row: &TaskRow, id: Uuid) -> Result<bool, TasksError> {
        let Some(principal) = self.principals_of(&[id]).await?.remove(&id).flatten() else {
            return Ok(false);
        };
        Self::principal_reads(&principal, row)
    }

    async fn assignee(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        r: &mut TaskRow,
        is_create: bool,
    ) -> Result<(), Failure> {
        if let Some(id) = r.assignee_id {
            // An active, non-system user has a principal, with the user's role.
            let principal = self
                .principals_of(&[id])
                .await?
                .remove(&id)
                .flatten()
                .ok_or_else(|| {
                    invalid(
                        "/assignee_id",
                        "The assignee must be an active, non-system user.",
                    )
                })?;
            let can_read = Self::principal_reads(&principal, r)?;
            if r.visibility == "restricted" && !can_read {
                return Err(invalid(
                    "/assignee_id",
                    "A restricted task's assignee must be a principal.",
                )
                .into());
            }
            if principal.role == Role::Guest {
                // A guest creator retains its own access, but cannot share with another guest,
                // including one explicitly named in the new task's requested principals.
                if (is_create && id != cx.principal().user_id.as_uuid()) || !can_read {
                    require_row(cx, Action::Share, r)?;
                }
                if !can_read {
                    let mut principals = r.acl_principals.clone();
                    principals.push(id);
                    self.source_allows_widening(tx, r, TaskVisibility::Org, &principals)
                        .await?;
                    r.acl_principals = principals;
                }
            }
            if r.data_class.is_some() {
                self.valid_hint(r, Some(id), "/assignee_id").await.map_err(
                    |error| match error {
                        TasksError::Invalid(_) => invalid(
                            "/assignee_id",
                            "The assignee must be able to read the task's content.",
                        ),
                        other => other,
                    },
                )?;
            }
        }
        r.acl_principals.sort_unstable();
        r.acl_principals.dedup();
        if r.acl_principals.len() > MAX_PRINCIPALS {
            return Err(invalid("/principals", "A task may have at most 100 principals.").into());
        }
        Ok(())
    }
    pub(crate) async fn emit(
        &self,
        tx: &mut Tx,
        kind: &str,
        r: &TaskRow,
        payload: &impl Serialize,
        client_key: Option<&str>,
        conjunction: Option<AclSnapshot>,
    ) -> Result<(), Failure> {
        let subject = Subject {
            reference: r.key().parse::<Ref>().map_err(unavailable)?,
            id: r.id,
            version: Some(r.version),
        };
        let mut facets = Map::new();
        for (key, value) in [
            ("type", json!(r.type_key)),
            ("status", json!(r.status)),
            ("assignee_id", json!(r.assignee_id)),
            ("due_date", json!(r.due_date)),
            ("source_ref", json!(r.source_ref)),
            ("source_anchor", json!(r.source_anchor)),
            (
                "source_meta.next_action",
                r.source_meta
                    .as_ref()
                    .and_then(|m| m.get("next_action"))
                    .filter(|value| !value.is_object() && !value.is_array())
                    .cloned()
                    .unwrap_or(Value::Null),
            ),
        ] {
            facets.insert(key.into(), value);
        }
        // Provider metadata is kept intact on the task. Its action hint is optional in
        // the bounded, scalar-only facets, whose entire object may be at most 1 KiB.
        if serde_json::to_vec(&facets).map_err(unavailable)?.len() > wrapt_events::MAX_FACETS_BYTES
        {
            facets.insert("source_meta.next_action".into(), Value::Null);
        }
        // Facets are scalar-only and inherit the envelope ACL, including conjunctions.
        let mut draft = EventDraft::new(
            kind,
            subject,
            payload,
            conjunction.unwrap_or(acl_snapshot(r)?),
        )
        .map_err(unavailable)?
        .facets(facets);
        if let Some(key) = client_key {
            draft = draft.client_key(key);
        }
        if let Some(id) = self.causation_id {
            draft = draft.causation_id(id);
        }
        self.deps.events.emit(tx, draft).await?;
        Ok(())
    }
    async fn graph_update(&self, tx: &mut Tx, r: &TaskRow) -> Result<(), Failure> {
        self.deps
            .graph
            .update_entity(
                tx,
                r.id,
                EntityMetaPatch {
                    title: Some(r.title.clone()),
                    chip_state: Some(Some(r.status.clone())),
                    acl: Some(acl(r)?),
                },
            )
            .await?;
        Ok(())
    }
    async fn labels(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        names: &[String],
        project: Uuid,
    ) -> Result<Vec<Uuid>, Failure> {
        if names.len() > MAX_LABELS {
            return Err(invalid("/labels", "A task may have at most 50 labels.").into());
        }
        let mut ordered: BTreeMap<String, String> = BTreeMap::new();
        for name in names {
            let name = name.trim();
            if name.is_empty() || name.chars().count() > 64 {
                return Err(
                    invalid("/labels", "Label names must contain 1 to 64 characters.").into(),
                );
            }
            ordered
                .entry(name.to_lowercase())
                .or_insert_with(|| name.to_owned());
        }
        let mut ids = Vec::new();
        // A stable order prevents deadlocks when two creates introduce overlapping labels.
        for name in ordered.values() {
            let made: Option<(Uuid, Option<wrapt_core::Timestamp>)> = sqlx::query_as("INSERT INTO tasks.label (id,name,color,created_at,created_by,project_id) VALUES ($1,$2,'#6B7280',$3,$4,$5) ON CONFLICT DO NOTHING RETURNING id, archived_at")
                .bind(Uuid::now_v7()).bind(name).bind(cx.now()).bind(cx.actor().user_id().as_uuid()).bind(project).fetch_optional(&mut **tx).await?;
            // An existing label of this project is the match; a name another project holds is
            // refused until the per-project unique index replaces the global one (PJ3).
            let (id, archived_at) = match made {
                Some(found) => found,
                None => sqlx::query_as::<_, (Uuid, Option<wrapt_core::Timestamp>)>(
                    // FOR SHARE holds the label until this transaction ends, so a merge (which
                    // locks both labels first) cannot archive it between this read and the
                    // assignment; a merge that committed first is re-read as archived.
                    "SELECT id, archived_at FROM tasks.label WHERE lower(name)=lower($1) AND project_id=$2 FOR SHARE",
                )
                .bind(name)
                .bind(project)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or_else(crate::catalog::label_name_other_project)?,
            };
            if archived_at.is_some() {
                return Err(
                    invalid("/labels", "Archived labels cannot be assigned to tasks.").into(),
                );
            }
            ids.push(id);
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }
    async fn replace_labels(&self, tx: &mut Tx, id: Uuid, labels: &[Uuid]) -> Result<(), Failure> {
        sqlx::query("DELETE FROM tasks.task_label WHERE task_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        if !labels.is_empty() {
            sqlx::query(
                "INSERT INTO tasks.task_label (task_id,label_id) SELECT $1, unnest($2::uuid[])",
            )
            .bind(id)
            .bind(labels)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }
    pub(crate) fn with_locked_parents(&self, ids: Vec<Uuid>) -> Self {
        let mut next = self.clone();
        next.locked_parents = Some(Arc::new(ids));
        next
    }
    async fn parent(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        child: Uuid,
        key: &str,
    ) -> Result<TaskRow, Failure> {
        let which = repo::parse_key(key)
            .ok_or_else(|| invalid("/parent", "The parent must be a readable top-level task."))?;
        let parent = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false)
            .await
            .map_err(|e| match e {
                Failure::Error(TasksError::NotFound) => Failure::Error(invalid(
                    "/parent",
                    "The parent must be a readable top-level task.",
                )),
                other => other,
            })?
            .row;
        if self
            .locked_parents
            .as_deref()
            .is_some_and(|locked| !locked.contains(&parent.id))
        {
            return Err(Failure::Restart);
        }
        if parent.id == child || parent.parent_id.is_some() {
            return Err(invalid(
                "/parent",
                "Tasks may have one level of sub-tasks and cannot parent themselves.",
            )
            .into());
        }
        let has_children: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks.task WHERE parent_id=$1)")
                .bind(child)
                .fetch_one(&mut **tx)
                .await?;
        if has_children {
            return Err(invalid("/parent", "A task with children cannot have a parent.").into());
        }
        Ok(parent)
    }
    /// Serializes hierarchy changes that share a task, before any task row locks, so a concurrent
    /// reparent cannot turn a checked parent into a child. Rank column locks always precede this.
    ///
    /// The old global key `tasks.parents` is taken in shared mode first: binaries from before the
    /// per-task locks still take it exclusively, so old and new writers exclude each other during a
    /// rolling deploy, while new writers in disjoint trees do not exclude each other. Then one
    /// advisory lock per task id, in ascending id order, so overlapping sets cannot deadlock.
    async fn hierarchy_locks(tx: &mut Tx, ids: &[Uuid]) -> Result<(), Failure> {
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended('tasks.parents',0))")
            .execute(&mut **tx)
            .await?;
        let mut ids = ids.to_vec();
        ids.sort_unstable();
        ids.dedup();
        for id in ids {
            sqlx::query(
                "SELECT pg_advisory_xact_lock(hashtextextended('tasks.parents:' || $1::text, 0))",
            )
            .bind(id)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }
    /// Reads a task's id and parent without authorization or a row lock, only to compute lock keys.
    async fn task_links(
        tx: &mut Tx,
        which: repo::Which,
    ) -> Result<Option<(Uuid, Option<Uuid>)>, Failure> {
        let row = match which {
            repo::Which::Id(id) => {
                sqlx::query_as("SELECT id,parent_id FROM tasks.task WHERE id=$1")
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await?
            }
            repo::Which::Number(n) => {
                sqlx::query_as("SELECT id,parent_id FROM tasks.task WHERE number=$1")
                    .bind(n)
                    .fetch_optional(&mut **tx)
                    .await?
            }
        };
        Ok(row)
    }
    /// Locks the hierarchy of one operation: the task itself, its observed parent and the new
    /// parent. A key that does not resolve adds no lock; validation reports it afterwards.
    /// Returns the observed `(id, parent_id)` so the caller can detect drift after locking, and the
    /// locked ids so the parent lookup can refuse a parent that was not in the set.
    async fn lock_hierarchy_of(
        tx: &mut Tx,
        task: Option<repo::Which>,
        new_parent: Option<&str>,
    ) -> Result<(Option<(Uuid, Option<Uuid>)>, Vec<Uuid>), Failure> {
        let observed = match task {
            Some(which) => Self::task_links(tx, which).await?,
            None => None,
        };
        let mut ids = Vec::new();
        if let Some((id, parent)) = observed {
            ids.push(id);
            ids.extend(parent);
        }
        if let Some(key) = new_parent.and_then(repo::parse_key) {
            ids.extend(Self::task_links(tx, key).await?.map(|(id, _)| id));
        }
        Self::hierarchy_locks(tx, &ids).await?;
        Ok((observed, ids))
    }
    /// The row read after the locks must still have the parent the lock set was computed from.
    fn hierarchy_drifted(observed: Option<(Uuid, Option<Uuid>)>, row: &TaskRow) -> bool {
        observed.is_some_and(|(_, parent)| parent != row.parent_id)
    }
    async fn parent_changed(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        r: &TaskRow,
        previous: Option<Uuid>,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        let mut conjunction = acl_snapshot(r)?;
        let mut old = None;
        let mut new = None;
        // The old parent may now be unreadable. Its key is used only under its conjunction ACL.
        let system = Principal::system();
        for (id, dest) in [(previous, &mut old), (r.parent_id, &mut new)] {
            if let Some(id) = id {
                let parent = repo::read(tx, &self.deps.graph, &system, Which::Id(id), true, false)
                    .await?
                    .row;
                conjunction = AclSnapshot::conjunction(&conjunction, &acl_snapshot(&parent)?);
                *dest = Some(parent.key());
            }
        }
        let payload = ParentChangedV1 {
            previous: old,
            current: new,
            previous_id: previous,
            current_id: r.parent_id,
            acl: event_acl(&conjunction),
        };
        let _ = cx;
        self.emit(
            tx,
            "tasks.task.parent_changed",
            r,
            &payload,
            client_key,
            Some(conjunction),
        )
        .await
    }
    async fn clear_due(
        &self,
        tx: &mut Tx,
        old: &TaskRow,
        r: &mut TaskRow,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        if old.due_soon_notified_for.is_none() && old.overdue_notified_for.is_none() {
            return Ok(());
        }
        let later = match (old.due_date, r.due_date) {
            (Some(a), Some(b)) => b > a,
            (Some(_), None) => true,
            _ => false,
        };
        if matches!(r.status.as_str(), "done" | "canceled")
            || r.deleted_at.is_some()
            || r.archived_at.is_some()
            || later
            || r.assignee_id != old.assignee_id
        {
            r.due_soon_notified_for = None;
            r.overdue_notified_for = None;
            self.emit(
                tx,
                "tasks.task.due_cleared",
                r,
                &DueClearedV1 {
                    assignee_id: old.assignee_id,
                    due_date: old.due_date,
                },
                client_key,
                None,
            )
            .await?;
        }
        Ok(())
    }

    /// Live (not archived, deleted or suggested) tasks the caller may read, newest change first.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn changes_since(
        &self,
        cx: &Ctx,
        q: ChangedSince,
    ) -> Result<Vec<TaskChange>, TasksError> {
        self.module_access(cx, Action::Read)?;
        if q.limit == 0 || q.limit > CHANGED_SINCE_MAX {
            return Err(invalid("/limit", "limit must be between 1 and 200"));
        }
        let mut tx = self.begin(cx).await.map_err(TasksError::from)?;
        let mut sql = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "SELECT t.number, t.title, t.status, t.visibility, t.data_class, t.assignee_id, \
             t.created_at, t.updated_at, t.completed_at FROM tasks.task t \
             WHERE t.deleted_at IS NULL AND t.archived_at IS NULL AND t.status <> 'suggested' \
             AND t.updated_at >= ",
        );
        sql.push_bind(q.since).push(" AND ");
        repo::visible(&mut sql, cx.principal(), "t")?;
        sql.push(" ORDER BY t.updated_at DESC, t.id DESC LIMIT ")
            .push_bind(i64::from(q.limit));
        let rows = sql.build().fetch_all(&mut *tx).await.map_err(unavailable)?;
        rows.iter()
            .map(|row| {
                let status: TaskStatus = row
                    .try_get::<String, _>("status")?
                    .parse()
                    .map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
                Ok(TaskChange {
                    key: format!("T-{}", row.try_get::<i64, _>("number")?),
                    title: row.try_get("title")?,
                    status,
                    status_category: status.category(),
                    visibility: row
                        .try_get::<String, _>("visibility")?
                        .parse()
                        .map_err(|e| sqlx::Error::Decode(Box::new(e)))?,
                    data_class: row.try_get("data_class")?,
                    assignee_id: row
                        .try_get::<Option<Uuid>, _>("assignee_id")?
                        .map(wrapt_core::id::UserId::from_uuid),
                    created_at: row.try_get("created_at")?,
                    updated_at: row.try_get("updated_at")?,
                    completed_at: row.try_get("completed_at")?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .map_err(unavailable)
    }
    #[tracing::instrument(skip_all)]
    pub(crate) async fn get_task(&self, cx: &Ctx, key: &str) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let record = repo::read(
            &mut tx,
            &self.deps.graph,
            cx.principal(),
            which,
            false,
            false,
        )
        .await?;
        require_row(cx, Action::Read, &record.row)?;
        let done = record.done()?;
        tx.rollback().await?;
        Ok(done)
    }
    #[tracing::instrument(skip_all)]
    pub(crate) async fn create_task(
        &self,
        cx: &Ctx,
        input: CreateTask,
        channel: Option<OriginChannel>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        self.module_access(cx, Action::Write)?;
        if is_agent(cx) {
            if input.mode == Some(Mode::Create) {
                return Err(TasksError::Forbidden.into());
            }
            match agent_write_policy(cx.principal(), "tasks:write".parse().map_err(unavailable)?) {
                WriteDecision::Deny
                | WriteDecision::Gate(wrapt_core::principal::PolicyMode::RecordOnly) => {
                    return Err(TasksError::Forbidden.into());
                }
                _ => {}
            }
        }
        title(&input.title)?;
        let caller = cx.clone();
        // People first: identity is not called while the column lock is held.
        let people: Vec<Uuid> = [
            input.assignee_id,
            input.assignee_hint,
            input.source.as_ref().and_then(|s| s.owner),
        ]
        .into_iter()
        .flatten()
        .map(|u| u.as_uuid())
        .collect();
        let service = self.with_people(&people).await?;
        let client_key = client_key.map(str::to_owned);
        let idempotency_key = input.idempotency_key.clone();
        let outcome = retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (service, cx, input, client_key) = (
                service.clone(),
                caller.clone(),
                input.clone(),
                client_key.clone(),
            );
            Box::pin(async move {
                service
                    .create_in(tx, &cx, input, channel, client_key.as_deref())
                    .await
            })
        })
        .await;
        match outcome {
            Err(Failure::Db(DbError::Conflict {
                constraint: Some(ref name),
                ..
            })) if name == "task_idempotency_key_key" && idempotency_key.is_some() => {
                let mut tx = self.begin(cx).await?;
                self.idempotent_task(&mut tx, cx, idempotency_key.as_deref())
                    .await?
                    .ok_or_else(|| {
                        TasksError::Conflict("The idempotency key is already in use.".into()).into()
                    })
            }
            other => other,
        }
    }
    pub(crate) async fn create_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: CreateTask,
        channel: Option<OriginChannel>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        if let Some(done) = self
            .idempotent_task(tx, cx, input.idempotency_key.as_deref())
            .await?
        {
            return Ok(done);
        }
        self.create_limit(tx, cx).await?;
        self.validate_provenance(tx, &input).await?;
        let suggested = input.mode.unwrap_or(if is_agent(cx) {
            Mode::Suggest
        } else {
            Mode::Create
        }) == Mode::Suggest;
        let status = input.status.unwrap_or(if suggested {
            TaskStatus::Suggested
        } else {
            TaskStatus::Todo
        });
        if suggested && input.assignee_id.is_some() {
            return Err(invalid(
                "/assignee_id",
                "A suggestion uses routing hints instead of an assignee.",
            )
            .into());
        }
        let state = workflow::State::create(status, input.cancel_reason, suggested, cx.now())
            .map_err(|e| TasksError::Invalid(vec![e]))?;
        repo::column_lock(tx, status).await?;
        let locked = if input.parent.is_some() {
            Some(
                Self::lock_hierarchy_of(tx, None, input.parent.as_deref())
                    .await?
                    .1,
            )
        } else {
            None
        };
        // The type's template, the description and the custom values are checked once the task's
        // project is known (below): a type is looked up in that project's catalog.
        let description_in = input.description_md;
        let custom = Value::Object(input.custom);
        let id = Uuid::now_v7();
        let via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let mut r = TaskRow {
            id,
            number: 0,
            version: Version::INITIAL,
            visibility: input.visibility.unwrap_or(TaskVisibility::Org).to_string(),
            acl_principals: input.principals,
            data_class: None,
            custom,
            created_at: cx.now(),
            updated_at: cx.now(),
            created_by: cx.actor().user_id().as_uuid(),
            updated_by: cx.actor().user_id().as_uuid(),
            created_via: via.clone(),
            updated_via: via,
            archived_at: None,
            deleted_at: None,
            type_key: input.type_key,
            title: title(&input.title)?.into(),
            description_md: String::new(),
            description_rev: 0,
            status: status.to_string(),
            priority: input.priority.unwrap_or(Priority::None).as_i64(),
            assignee_id: input.assignee_id.map(|u| u.as_uuid()),
            parent_id: None,
            rank: repo::top_rank(tx, status, id).await?,
            due_date: input.due_date,
            // Set below, once the parent (if any) is known.
            platform_project_id: None,
            source_ref: input.source.as_ref().map(|s| s.reference.clone()),
            source_anchor: input.source.as_ref().and_then(|s| s.anchor.clone()),
            source_meta: input.source.as_ref().and_then(|s| s.meta.clone()),
            source_excerpt: input.source.as_ref().and_then(|s| s.excerpt.clone()),
            origin_channel: channel
                .unwrap_or(match cx.actor().kind() {
                    ActorKind::Integration | ActorKind::System => OriginChannel::Integration,
                    ActorKind::Agent => OriginChannel::Mcp,
                    ActorKind::User => OriginChannel::Api,
                })
                .to_string(),
            ai_provenance: input.ai_provenance,
            idempotency_key: input.idempotency_key,
            suggestion: suggested.then(|| {
                json!({
                    "v":1, "suggested_by":cx.actor(), "assignee_hint":input.assignee_hint,
                    "owner_hint":input.source.as_ref().and_then(|s| s.owner),
                    "confidence":input.confidence, "duplicates":[], "edited_by_person":false,
                    "reminded_at":null, "escalated_at":null
                })
            }),
            started_at: None,
            completed_at: None,
            canceled_at: None,
            cancel_reason: None,
            due_soon_notified_for: None,
            overdue_notified_for: None,
        };
        if r.acl_principals.len() > MAX_PRINCIPALS {
            return Err(invalid("/principals", "A task may have at most 100 principals.").into());
        }
        if (r.visibility == "restricted" || cx.principal().role == Role::Guest)
            && !r.acl_principals.contains(&r.created_by)
        {
            r.acl_principals.push(r.created_by);
        }
        let requested_acl = acl(&r)?;
        let requested_excerpt = r.source_excerpt.clone();
        let mut source_restricted = false;
        let source = match &r.source_ref {
            Some(reference) => {
                let source = self.source_acl(tx, cx, reference).await?;
                Self::inherit_source(&mut r, &source.acl);
                source_restricted = source.acl.visibility == Visibility::Restricted;
                Some(source)
            }
            None => None,
        };
        r.apply_workflow(state);
        // The project: the parameter wins, else the parent's, else the caller's default
        // (ADR-0112); a sub-task never leaves its parent's project.
        let explicit = match input
            .project
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            Some(named) => Some(self.create_project(cx, Some(named)).await?),
            None => None,
        };
        let parent_project = match input.parent {
            Some(key) => {
                let parent = match locked {
                    Some(ids) => {
                        self.with_locked_parents(ids)
                            .parent(tx, cx, id, &key)
                            .await?
                    }
                    None => self.parent(tx, cx, id, &key).await?,
                };
                r.parent_id = Some(parent.id);
                Some(parent.platform_project_id)
            }
            None => None,
        };
        let project = match (explicit, parent_project) {
            (Some(named), Some(inherited)) => {
                if !project::same_project(Some(named), inherited) {
                    return Err(project::parent_other_project().into());
                }
                named
            }
            (Some(named), None) => named,
            (None, Some(inherited)) => {
                let inherited = inherited.unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID);
                self.project_writable(cx, Some(inherited)).await?;
                inherited
            }
            (None, None) => self.create_project(cx, None).await?,
        };
        r.platform_project_id = Some(project);
        let scope = self.type_scope(cx, Some(project));
        let template = self.template(tx, &r.type_key, true, scope).await?;
        // Absent uses the type's template; an explicit empty string stays blank.
        r.description_md = description_in.unwrap_or(template);
        if r.description_md.len() > 102400 {
            return Err(invalid(
                "/description_md",
                "The description must be at most 100 KiB in UTF-8 bytes.",
            )
            .into());
        }
        self.validate_custom(tx, &r.type_key, scope, &r.custom)
            .await?;
        let sourced = source.is_some();
        // Ordinary creates retain their validation-before-key-allocation behavior.
        // A sourced create must validate against the ACL re-read under the link lock.
        if !sourced {
            self.assignee(tx, cx, &mut r, true).await?;
        }
        let key = self
            .deps
            .graph
            .register_entity_in_project(
                tx,
                NewEntity {
                    id,
                    prefix: PREFIX,
                    title: r.title.clone(),
                    chip_state: Some(r.status.clone()),
                    acl: acl(&r)?,
                },
                r.platform_project_id,
            )
            .await?;
        r.number = i64::try_from(key.number()).map_err(unavailable)?;
        if let Some(source) = source {
            self.source_link(tx, cx, &r, source.id).await?;
            // link holds both endpoints FOR SHARE. A new READ COMMITTED snapshot sees
            // every ACL change committed before that lock, and later writers must wait.
            let current = self
                .source_acl(
                    tx,
                    cx,
                    r.source_ref
                        .as_deref()
                        .ok_or_else(|| unavailable("source"))?,
                )
                .await?;
            if current.id != source.id {
                return Err(Self::source_unavailable().into());
            }
            if current.acl != source.acl {
                r.visibility = requested_acl.visibility.as_str().into();
                r.acl_principals = requested_acl.principals;
                r.source_excerpt = requested_excerpt;
                Self::inherit_source(&mut r, &current.acl);
                source_restricted = current.acl.visibility == Visibility::Restricted;
                self.graph_update(tx, &r).await?;
            }
        }
        if source_restricted
            && let Some(id) = r.assignee_id
            && !self.user_can_read(&r, id).await?
        {
            return Err(invalid(
                "/assignee_id",
                "A restricted source's task cannot add an outside assignee.",
            )
            .into());
        }
        if sourced {
            self.assignee(tx, cx, &mut r, true).await?;
            // Guest assignment may add a principal; mirror the final ACL as well.
            self.graph_update(tx, &r).await?;
        }
        self.creation_hints(&mut r).await?;
        if suggested {
            self.duplicate_hints(tx, &mut r).await?;
        }
        repo::insert(tx, &r).await?;
        let labels = self.labels(tx, cx, &input.labels, project).await?;
        self.replace_labels(tx, id, &labels).await?;
        self.description_mentions(tx, cx, &r).await?;
        repo::subscribe(tx, id, r.created_by, "creator", cx.now()).await?;
        if let Some(user) = r.assignee_id {
            repo::subscribe(tx, id, user, "assignee", cx.now()).await?;
        }
        if r.parent_id.is_some() {
            self.deps
                .graph
                .set_fk_link(tx, id, r.parent_id, "subtask_of", "parent_id")
                .await?;
        }
        let snapshot = TaskSnapshotV1 {
            number: r.number,
            title: r.title.clone(),
            type_key: r.type_key.clone(),
            status,
            priority: input.priority.unwrap_or(Priority::None),
            assignee_id: r.assignee_id,
            labels,
            due_date: r.due_date,
            // Deprecated (PJ8d): the old Threads project is gone from tasks; always null.
            project_id: None,
            rank: r.rank.clone(),
            description_rev: 0,
            description_bytes: u32::try_from(r.description_md.len()).map_err(unavailable)?,
            custom: r
                .custom
                .as_object()
                .ok_or_else(|| unavailable("custom"))?
                .clone()
                .into_iter()
                .collect(),
            origin_channel: r.origin_channel.parse().map_err(unavailable)?,
            source_excerpt: r.source_excerpt.clone(),
        };
        if suggested {
            let s = r
                .suggestion
                .as_ref()
                .ok_or_else(|| unavailable("suggestion"))?;
            self.emit(
                tx,
                "tasks.task.suggested",
                &r,
                &TaskSuggestedV1 {
                    snapshot,
                    suggested_by: cx.actor().clone(),
                    assignee_hint: serde_json::from_value(s["assignee_hint"].clone())
                        .map_err(unavailable)?,
                    owner_hint: serde_json::from_value(s["owner_hint"].clone())
                        .map_err(unavailable)?,
                    confidence: input.confidence,
                },
                client_key,
                None,
            )
            .await?;
        } else {
            self.emit(
                tx,
                "tasks.task.created",
                &r,
                &TaskCreatedV1 { snapshot },
                client_key,
                None,
            )
            .await?;
        }
        if r.assignee_id.is_some() {
            self.emit(
                tx,
                "tasks.task.assigned",
                &r,
                &TaskAssignedV1 {
                    from: None,
                    to: r.assignee_id,
                },
                client_key,
                None,
            )
            .await?;
        }
        Ok(repo::reload(tx, &self.deps.graph, cx.principal(), id)
            .await?
            .done()?)
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn update_task(
        &self,
        cx: &Ctx,
        key: &str,
        patch: TaskPatch,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let people: Vec<Uuid> = patch
            .assignee_id
            .flatten()
            .into_iter()
            .map(|u| u.as_uuid())
            .collect();
        let (service, caller, key_client) = (
            self.with_people(&people).await?,
            cx.clone(),
            client_key.map(str::to_owned),
        );
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (service, cx, patch, client_key) = (
                service.clone(),
                caller.clone(),
                patch.clone(),
                key_client.clone(),
            );
            Box::pin(async move {
                service
                    .update_in(tx, &cx, which, patch, expected, client_key.as_deref())
                    .await
            })
        })
        .await
    }
    pub(crate) async fn update_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        patch: TaskPatch,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        let observed = if let Some(target) = patch.status {
            let row = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false)
                .await?
                .row;
            if row.status()? != target {
                repo::column_lock(tx, target).await?;
            }
            Some(row.status)
        } else {
            None
        };
        let (links, locked) = if let Some(parent) = &patch.parent {
            let (links, ids) = Self::lock_hierarchy_of(tx, Some(which), parent.as_deref()).await?;
            (links, Some(ids))
        } else {
            (None, None)
        };
        let record = repo::read(tx, &self.deps.graph, cx.principal(), which, false, true).await?;
        if observed.as_ref().is_some_and(|s| *s != record.row.status)
            || Self::hierarchy_drifted(links, &record.row)
        {
            return Err(Failure::Restart);
        }
        match locked {
            Some(ids) => {
                self.with_locked_parents(ids)
                    .update_locked(tx, cx, record, patch, expected, client_key)
                    .await
            }
            None => {
                self.update_locked(tx, cx, record, patch, expected, client_key)
                    .await
            }
        }
    }

    /// Applies a people's patch after all required column and row locks have been acquired.
    async fn update_locked(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        record: Record,
        patch: TaskPatch,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        let old = &record.row;
        require_row(cx, Action::Write, old)?;
        self.project_writable(cx, old.platform_project_id).await?;
        self.agent_write(cx, expected)?;
        if old.status == "suggested" && producer::is_actual_producer(cx, old)? {
            let patch = suggestion_patch::from_people(patch)?;
            return self
                .suggestion_update_locked(tx, cx, record, patch, expected, client_key)
                .await;
        }
        self.check_version(&record, expected).await?;
        let mut r = old.clone();
        if let Some(value) = patch.title {
            r.title = title(&value)?.into();
        }
        if let Some(status) = patch.status {
            let reason = patch.cancel_reason.unwrap_or_else(|| {
                if status == TaskStatus::Canceled {
                    old.cancel_reason.as_deref().and_then(CancelReason::parse)
                } else {
                    None
                }
            });
            r.apply_workflow(
                old.workflow()?
                    .change(status, reason, old.suggestion_triage(), cx.now())
                    .map_err(|e| TasksError::Invalid(vec![e]))?,
            );
            if status.as_str() != old.status {
                r.rank = repo::top_rank(tx, status, r.id).await?;
            }
        } else if let Some(reason) = patch.cancel_reason {
            r.apply_workflow(
                old.workflow()?
                    .change(old.status()?, reason, old.suggestion_triage(), cx.now())
                    .map_err(|e| TasksError::Invalid(vec![e]))?,
            );
        }
        if let Some(undo) = &self.patch_undo {
            if r.status()? != undo.workflow.status {
                return Err(invalid(
                    "/inverse",
                    "the workflow inverse does not match the status being restored",
                )
                .into());
            }
            let mut state = undo.workflow;
            // ADR-0030 keeps the first start as permanent history, including an undone start.
            state.started_at = r.started_at.or(state.started_at);
            r.apply_workflow(state);
            // Another task may have taken the restored rank while the change was applied; the
            // task then goes to the top of its column instead of breaking the live-rank index.
            let taken: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM tasks.task WHERE platform_project_id IS NOT DISTINCT FROM $1 \
                 AND status = $2 AND rank = $3 AND id <> $4 \
                 AND deleted_at IS NULL AND archived_at IS NULL)",
            )
            .bind(r.platform_project_id)
            .bind(&r.status)
            .bind(&undo.rank)
            .bind(r.id)
            .fetch_one(&mut **tx)
            .await?;
            r.rank = if taken {
                repo::top_rank(tx, r.status()?, r.id).await?
            } else {
                undo.rank.clone()
            };
        }
        let mut changes = BTreeMap::new();
        if let Some(key) = patch.type_key.filter(|key| *key != old.type_key) {
            let scope = self.type_scope(cx, old.platform_project_id);
            let old_template = self.template(tx, &old.type_key, false, scope).await?;
            let new_template = self.template(tx, &key, true, scope).await?;
            let defs = self.field_defs(tx, &key, scope).await?;
            if let Some(values) = r.custom.as_object_mut() {
                values.retain(|key, _| defs.iter().any(|f| f.key == *key));
            }
            if r.description_md.is_empty() || r.description_md == old_template {
                r.description_md = new_template;
                if r.description_md != old.description_md {
                    r.description_rev += 1;
                    diff(
                        &mut changes,
                        "description",
                        &old.description_rev,
                        &r.description_rev,
                    )?;
                    sqlx::query("INSERT INTO tasks.description_history (task_id,rev,markdown,created_at) VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING").bind(r.id).bind(old.description_rev).bind(&old.description_md).bind(cx.now()).execute(&mut **tx).await?;
                }
            }
            r.type_key = key;
        }
        if let Some(custom) = patch.custom {
            let values = r
                .custom
                .as_object_mut()
                .ok_or_else(|| unavailable("custom"))?;
            // Null still must name a mapped field; otherwise unknown null keys would bypass D4.
            let scope = self.type_scope(cx, r.platform_project_id);
            let defs = self.field_defs(tx, &r.type_key, scope).await?;
            for (key, value) in custom {
                if !defs.iter().any(|f| f.key == key) {
                    return Err(invalid(
                        &format!("/custom/{}", key.replace('~', "~0").replace('/', "~1")),
                        "The field is not defined for this type.",
                    )
                    .into());
                }
                if value.is_null() {
                    values.remove(&key);
                } else {
                    values.insert(key, value);
                }
            }
        }
        let scope = self.type_scope(cx, r.platform_project_id);
        self.validate_custom(tx, &r.type_key, scope, &r.custom)
            .await?;
        if let Some(next) = &self.crm_source {
            r.source_ref = Some(next.clone());
            diff(&mut changes, "source", &old.source_ref, &r.source_ref)?;
        }
        if let Some(value) = patch.priority {
            r.priority = value.as_i64();
        }
        if let Some(value) = patch.assignee_id {
            r.assignee_id = value.map(|u| u.as_uuid());
        }
        if let Some(value) = patch.due_date {
            r.due_date = value;
        }
        if let Some(value) = patch.parent {
            r.parent_id = match value {
                None => None,
                Some(key) => {
                    let parent = self.parent(tx, cx, r.id, &key).await?;
                    if !project::same_project(parent.platform_project_id, r.platform_project_id) {
                        return Err(project::parent_other_project().into());
                    }
                    Some(parent.id)
                }
            };
        }
        self.assignee(tx, cx, &mut r, false).await?;
        let old_labels: Vec<Uuid> = record
            .task()?
            .labels
            .iter()
            .map(|l| l.id.as_uuid())
            .collect();
        let mut old_labels = old_labels;
        old_labels.sort_unstable();
        let labels = match patch.labels {
            Some(names) => {
                self.labels(
                    tx,
                    cx,
                    &names,
                    r.platform_project_id
                        .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID),
                )
                .await?
            }
            None => old_labels.clone(),
        };
        diff(&mut changes, "labels", &old_labels, &labels)?;
        for key in [
            "title",
            "type_key",
            "status",
            "priority",
            "assignee_id",
            "due_date",
            "rank",
            "started_at",
            "completed_at",
            "canceled_at",
            "cancel_reason",
            "acl_principals",
        ] {
            let (from, to) = match key {
                "title" => (json!(old.title), json!(r.title)),
                "type_key" => (json!(old.type_key), json!(r.type_key)),
                "status" => (json!(old.status), json!(r.status)),
                "priority" => (
                    json!(Priority::from_i64(old.priority)),
                    json!(Priority::from_i64(r.priority)),
                ),
                "assignee_id" => (json!(old.assignee_id), json!(r.assignee_id)),
                "due_date" => (json!(old.due_date), json!(r.due_date)),
                "rank" => (json!(old.rank), json!(r.rank)),
                "started_at" => (json!(old.started_at), json!(r.started_at)),
                "completed_at" => (json!(old.completed_at), json!(r.completed_at)),
                "canceled_at" => (json!(old.canceled_at), json!(r.canceled_at)),
                "cancel_reason" => (json!(old.cancel_reason), json!(r.cancel_reason)),
                _ => (json!(old.acl_principals), json!(r.acl_principals)),
            };
            diff(
                &mut changes,
                if key == "type_key" {
                    "type"
                } else if key == "acl_principals" {
                    "principals"
                } else {
                    key
                },
                &from,
                &to,
            )?;
        }
        let old_custom = old
            .custom
            .as_object()
            .ok_or_else(|| unavailable("custom"))?;
        let new_custom = r.custom.as_object().ok_or_else(|| unavailable("custom"))?;
        let keys: std::collections::BTreeSet<_> =
            old_custom.keys().chain(new_custom.keys()).collect();
        for key in keys {
            diff(
                &mut changes,
                &format!("custom.{key}"),
                &old_custom.get(key),
                &new_custom.get(key),
            )?;
        }
        let parent_changed = r.parent_id != old.parent_id;
        if changes.is_empty() && !parent_changed {
            return Ok(record.done()?);
        }
        self.person_edited(cx, &mut r)?;
        self.stamp(&mut r, cx)?;
        self.clear_due(tx, old, &mut r, client_key).await?;
        repo::save(tx, &r).await?;
        if labels != old_labels {
            self.replace_labels(tx, r.id, &labels).await?;
        }
        if r.assignee_id != old.assignee_id
            && let Some(user) = r.assignee_id
        {
            repo::subscribe(tx, r.id, user, "assignee", cx.now()).await?;
        }
        self.graph_update(tx, &r).await?;
        if r.description_rev != old.description_rev {
            self.description_mentions(tx, cx, &r).await?;
        }
        self.emit(
            tx,
            "tasks.task.updated",
            &r,
            &TaskUpdatedV1 {
                changes,
                cause: self.status_cause.clone().filter(|_| r.status != old.status),
            },
            client_key,
            None,
        )
        .await?;
        if r.status != old.status {
            self.emit(
                tx,
                "tasks.task.status_changed",
                &r,
                &TaskStatusChangedV1 {
                    from: old.status()?,
                    to: r.status()?,
                    cause: self.status_cause.clone(),
                },
                client_key,
                None,
            )
            .await?;
        }
        if r.assignee_id != old.assignee_id {
            self.emit(
                tx,
                "tasks.task.assigned",
                &r,
                &TaskAssignedV1 {
                    from: old.assignee_id,
                    to: r.assignee_id,
                },
                client_key,
                None,
            )
            .await?;
        }
        if parent_changed {
            self.deps
                .graph
                .set_fk_link(tx, r.id, r.parent_id, "subtask_of", "parent_id")
                .await?;
            self.parent_changed(tx, cx, &r, old.parent_id, client_key)
                .await?;
        }
        Ok(repo::reload(tx, &self.deps.graph, cx.principal(), r.id)
            .await?
            .done()?)
    }
}

/// Lifecycle commands share the same authorization, version and due-notice rules.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lifecycle {
    Delete,
    Restore,
    Archive,
    Unarchive,
}
impl Service {
    /// The task of a finished operation, with its project named (one directory lookup).
    pub(crate) async fn task_of(
        &self,
        outcome: Result<repo::Done, Failure>,
    ) -> Result<Task, TasksError> {
        let done = outcome.map_err(TasksError::from)?;
        Ok(self.named(done).await?.task)
    }
    #[tracing::instrument(skip_all)]
    pub(crate) async fn lifecycle(
        &self,
        cx: &Ctx,
        key: &str,
        op: Lifecycle,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let (service, caller, client_key) =
            (self.clone(), cx.clone(), client_key.map(str::to_owned));
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (service, cx, client_key) = (service.clone(), caller.clone(), client_key.clone());
            Box::pin(async move {
                service
                    .lifecycle_in(tx, &cx, which, op, expected, client_key.as_deref())
                    .await
            })
        })
        .await
    }
    pub(crate) async fn lifecycle_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        op: Lifecycle,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        let rank = matches!(op, Lifecycle::Restore | Lifecycle::Unarchive);
        let observed = if rank {
            let r = repo::read(
                tx,
                &self.deps.graph,
                cx.principal(),
                which,
                op == Lifecycle::Restore,
                false,
            )
            .await?
            .row;
            let status = if op == Lifecycle::Restore
                && r.deleted_at.is_none()
                && r.suggestion.is_some()
                && r.status == "canceled"
            {
                TaskStatus::Suggested
            } else {
                r.status()?
            };
            repo::column_lock(tx, status).await?;
            Some((r.status, status))
        } else {
            None
        };
        let record = repo::read(
            tx,
            &self.deps.graph,
            cx.principal(),
            which,
            op == Lifecycle::Restore,
            true,
        )
        .await?;
        let old = &record.row;
        if observed
            .as_ref()
            .is_some_and(|(status, _)| *status != old.status)
        {
            return Err(Failure::Restart);
        }
        let dismissed =
            old.deleted_at.is_none() && old.suggestion.is_some() && old.status == "canceled";
        if op == Lifecycle::Restore {
            let since = if dismissed {
                old.archived_at
            } else {
                old.deleted_at
            }
            .ok_or(TasksError::NotFound)?;
            let age = cx
                .now()
                .as_microsecond()
                .saturating_sub(since.as_microsecond());
            if !(0..=30 * 86400 * 1_000_000).contains(&age) {
                return Err(TasksError::NotFound.into());
            }
        }
        require_row(
            cx,
            if op == Lifecycle::Delete {
                Action::Delete
            } else {
                Action::Write
            },
            old,
        )?;
        self.project_writable(cx, old.platform_project_id).await?;
        if op == Lifecycle::Delete {
            if is_agent(cx)
                || (cx.actor().user_id().as_uuid() != old.created_by
                    && cx.principal().role != Role::Admin
                    && !wrapt_authz::is_system(cx.principal()))
            {
                return Err(TasksError::Forbidden.into());
            }
        } else {
            self.agent_write(cx, expected)?;
        }
        self.check_version(&record, expected).await?;
        let mut r = old.clone();
        match op {
            Lifecycle::Delete => r.deleted_at = Some(cx.now()),
            Lifecycle::Archive => {
                if r.archived_at.is_some() {
                    return Ok(record.done()?);
                }
                r.archived_at = Some(cx.now());
            }
            Lifecycle::Unarchive => {
                if r.archived_at.is_none() {
                    return Ok(record.done()?);
                }
                r.archived_at = None;
            }
            Lifecycle::Restore => {
                r.deleted_at = None;
                if dismissed {
                    r.apply_workflow(
                        r.workflow()?
                            .restore_suggestion(true, cx.now())
                            .map_err(|e| TasksError::Invalid(vec![e]))?,
                    );
                    r.archived_at = None;
                }
            }
        }
        if let Some((_, status)) = observed {
            if r.status()? != status {
                return Err(Failure::Restart);
            }
            r.rank = repo::top_rank(tx, status, r.id).await?;
        }
        self.person_edited(cx, &mut r)?;
        self.stamp(&mut r, cx)?;
        self.clear_due(tx, old, &mut r, client_key).await?;
        repo::save(tx, &r).await?;
        self.graph_update(tx, &r).await?;
        match op {
            Lifecycle::Delete => self.deps.graph.delete(tx, r.id).await?,
            Lifecycle::Archive => self.deps.graph.archive(tx, r.id).await?,
            Lifecycle::Restore | Lifecycle::Unarchive => {
                self.deps.graph.restore(tx, r.id).await?;
                if r.archived_at.is_some() {
                    self.deps.graph.archive(tx, r.id).await?;
                }
            }
        }
        match op {
            Lifecycle::Delete => {
                self.emit(
                    tx,
                    "tasks.task.deleted",
                    &r,
                    &TaskDeletedV1 {},
                    client_key,
                    None,
                )
                .await?;
            }
            Lifecycle::Archive => {
                self.emit(
                    tx,
                    "tasks.task.archived",
                    &r,
                    &TaskArchivedV1 {},
                    client_key,
                    None,
                )
                .await?;
            }
            Lifecycle::Unarchive => {
                self.emit(
                    tx,
                    "tasks.task.unarchived",
                    &r,
                    &TaskUnarchivedV1 {},
                    client_key,
                    None,
                )
                .await?;
            }
            Lifecycle::Restore => {
                let suggestion = record.task()?.suggestion;
                self.emit(
                    tx,
                    "tasks.task.restored",
                    &r,
                    &TaskRestoredV1 {
                        status: r.status()?,
                        assignee_hint: suggestion
                            .as_ref()
                            .and_then(|s| s.assignee_hint)
                            .map(|u| u.as_uuid()),
                        owner_hint: suggestion.and_then(|s| s.owner_hint).map(|u| u.as_uuid()),
                    },
                    client_key,
                    None,
                )
                .await?;
            }
        }
        Ok(repo::reload(tx, &self.deps.graph, cx.principal(), r.id)
            .await?
            .done()?)
    }
}

#[async_trait]
impl TasksService for Service {
    async fn changed_since(
        &self,
        cx: &Ctx,
        q: ChangedSince,
    ) -> Result<Vec<TaskChange>, TasksError> {
        self.changes_since(cx, q).await
    }
    async fn set_source_acl(
        &self,
        cx: &Ctx,
        key: &str,
        source_ref: &str,
        acl: SourceAcl,
    ) -> Result<Task, TasksError> {
        self.source_acl_set(cx, key, source_ref, acl)
            .await
            .map_err(Into::into)
    }
    async fn source_task_keys(
        &self,
        cx: &Ctx,
        source_ref: &str,
    ) -> Result<Vec<String>, TasksError> {
        self.source_keys(cx, source_ref).await.map_err(Into::into)
    }
    async fn cancel_by_source(
        &self,
        cx: &Ctx,
        source_ref: &str,
        actor: wrapt_core::id::UserId,
    ) -> Result<CancelBySource, TasksError> {
        self.source_cancel(cx, source_ref, actor)
            .await
            .map_err(Into::into)
    }
    async fn get(&self, cx: &Ctx, key: &str) -> Result<Task, TasksError> {
        self.task_of(self.get_task(cx, key).await).await
    }
    async fn create(&self, cx: &Ctx, input: CreateTask) -> Result<Task, TasksError> {
        self.task_of(self.create_task(cx, input, None, None).await)
            .await
    }
    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: TaskPatch,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(self.update_task(cx, key, patch, expected, None).await)
            .await
    }
    async fn delete(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), TasksError> {
        self.lifecycle(cx, key, Lifecycle::Delete, expected, None)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }
    async fn restore(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(
            self.lifecycle(cx, key, Lifecycle::Restore, expected, None)
                .await,
        )
        .await
    }
    async fn archive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(
            self.lifecycle(cx, key, Lifecycle::Archive, expected, None)
                .await,
        )
        .await
    }
    async fn unarchive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(
            self.lifecycle(cx, key, Lifecycle::Unarchive, expected, None)
                .await,
        )
        .await
    }
    async fn update_suggestion(
        &self,
        cx: &Ctx,
        key: &str,
        patch: SuggestionPatch,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(self.suggestion_update(cx, key, patch, expected, None).await)
            .await
    }
    async fn move_task(
        &self,
        cx: &Ctx,
        key: &str,
        input: MoveTask,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(self.move_command(cx, key, input, expected, None).await)
            .await
    }
    async fn accept(
        &self,
        cx: &Ctx,
        key: &str,
        input: AcceptSuggestion,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(self.suggestion_accept(cx, key, input, expected, None).await)
            .await
    }
    async fn dismiss(
        &self,
        cx: &Ctx,
        key: &str,
        input: DismissSuggestion,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(
            self.suggestion_dismiss(cx, key, input, expected, None)
                .await,
        )
        .await
    }
    async fn set_visibility(
        &self,
        cx: &Ctx,
        key: &str,
        input: SetVisibility,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(self.visibility_set(cx, key, input, expected, None).await)
            .await
    }
    async fn clear_source_excerpt(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(self.excerpt_clear(cx, key, expected, None).await)
            .await
    }
    async fn edit_description(
        &self,
        cx: &Ctx,
        key: &str,
        input: EditDescription,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.task_of(self.description_edit(cx, key, input, expected, None).await)
            .await
    }
    async fn add_relation(
        &self,
        cx: &Ctx,
        key: &str,
        input: NewRelation,
        expected: Option<Version>,
    ) -> Result<Relation, TasksError> {
        self.relation_add(cx, key, input, expected, None)
            .await
            .map(|done| done.relation)
            .map_err(Into::into)
    }
    async fn remove_relation(
        &self,
        cx: &Ctx,
        key: &str,
        id: RelationId,
        expected: Option<Version>,
    ) -> Result<(), TasksError> {
        self.relation_remove(cx, key, id, expected, None)
            .await
            .map_err(Into::into)
    }
    async fn code_links(&self, cx: &Ctx, key: &str) -> Result<Vec<CodeLink>, TasksError> {
        self.code_links_list(cx, key)
            .await
            .map(|(links, _)| links)
            .map_err(Into::into)
    }
    async fn link_pull_request(
        &self,
        cx: &Ctx,
        key: &str,
        input: LinkPullRequest,
        expected: Option<Version>,
    ) -> Result<CodeLink, TasksError> {
        self.link_pull_request_cmd(cx, key, input, expected, None)
            .await
            .map(|(link, _)| link)
            .map_err(Into::into)
    }
    async fn unlink_code(
        &self,
        cx: &Ctx,
        key: &str,
        link_id: Uuid,
        expected: Option<Version>,
    ) -> Result<(), TasksError> {
        self.unlink_code_cmd(cx, key, link_id, expected, None)
            .await
            .map(|_| ())
            .map_err(Into::into)
    }
    async fn subscribe(&self, cx: &Ctx, key: &str) -> Result<(), TasksError> {
        self.subscription(cx, key, true).await.map_err(Into::into)
    }
    async fn unsubscribe(&self, cx: &Ctx, key: &str) -> Result<(), TasksError> {
        self.subscription(cx, key, false).await.map_err(Into::into)
    }
    async fn batch_update(
        &self,
        cx: &Ctx,
        input: BatchUpdate,
    ) -> Result<Vec<BatchUpdateResult>, TasksError> {
        self.batch_command(cx, input, None)
            .await
            .map(|done| done.results)
            .map_err(Into::into)
    }
    #[tracing::instrument(skip_all)]
    async fn validate_origin(&self, cx: &Ctx, key: &str) -> Result<OriginTask, TasksError> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let mut tx = self.begin(cx).await.map_err(TasksError::from)?;
        let record = repo::read(
            &mut tx,
            &self.deps.graph,
            cx.principal(),
            which,
            true,
            false,
        )
        .await
        .map_err(TasksError::from)?;
        require_row(cx, Action::Read, &record.row)?;
        let r = record.row;
        if r.deleted_at.is_some() || matches!(r.status.as_str(), "suggested" | "canceled") {
            return Err(invalid(
                "/origin_task",
                "The origin must be an accepted task that is not canceled or deleted.",
            ));
        }
        Ok(OriginTask {
            id: TaskId::from_uuid(r.id),
            key: r.key(),
            type_key: r.type_key,
            title: r.title,
            version: r.version,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
    use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, TracingSink};
    use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
    use wrapt_testkit::{TestDb, manual_clock};

    // This unit-test fixture has no seeded identities and uses UTC calendars.
    struct UtcZones;
    #[async_trait]
    impl wrapt_shell_api::TimeZones for UtcZones {
        async fn time_zone(
            &self,
            _user: wrapt_core::id::UserId,
        ) -> Result<String, wrapt_shell_api::ShellError> {
            Ok("UTC".into())
        }
    }

    struct NoGithub;
    #[async_trait]
    impl wrapt_integrations_api::domain::GithubApi for NoGithub {
        async fn pull_request(
            &self,
            _cx: &Ctx,
            _repository: &str,
            _number: u64,
        ) -> Result<
            Option<wrapt_integrations_api::events::GithubPullRequestSyncedV1>,
            wrapt_integrations_api::IntegrationsError,
        > {
            Ok(None)
        }

        async fn users_by_login(
            &self,
            _cx: &Ctx,
            _logins: &[String],
        ) -> Result<
            std::collections::BTreeMap<String, uuid::Uuid>,
            wrapt_integrations_api::IntegrationsError,
        > {
            Ok(std::collections::BTreeMap::new())
        }

        async fn logins_of(
            &self,
            _cx: &Ctx,
            _users: &[uuid::Uuid],
        ) -> Result<Vec<String>, wrapt_integrations_api::IntegrationsError> {
            Ok(Vec::new())
        }
    }

    pub(super) async fn fixture() -> (TestDb, Service, Ctx) {
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let cx = Ctx::system("tasks.tests", clock.clone());
        let events = wrapt_events::Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(crate::module_events())
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(crate::module_graph())
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            IdentityConfig::new("https://wrapt.example".parse().unwrap()),
            &RuntimeEnv {
                env_name: "development".into(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                crate::settings()
                    .into_iter()
                    .map(|s| ("tasks".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let service = Service::new(TasksDeps {
            db: test.db().clone(),
            clock,
            graph,
            events,
            people: Arc::new(identity),
            zones: Arc::new(UtcZones),
            files: Arc::new(crate::test_files::TestFiles::default()),
            settings,
            github: Arc::new(NoGithub),
            directory: Arc::new(crate::test_directory::TestDirectory::default()),
            directory_reads: None,
        });
        (test, service, cx)
    }

    #[tokio::test]
    async fn idempotency_unique_race_rereads_after_the_winner_commits() {
        let (test, service, cx) = fixture().await;
        let mut held = service.begin(&cx).await.unwrap();
        let winner = service
            .create_in(
                &mut held,
                &cx,
                serde_json::from_value(
                    json!({"title":"Winner","idempotency_key":"fictional:unique-race"}),
                )
                .unwrap(),
                None,
                None,
            )
            .await
            .unwrap()
            .task;
        let (other, caller) = (service.clone(), cx.clone());
        let waiting = tokio::spawn(async move {
            other.create(&caller, serde_json::from_value(json!({"title":"Contender","status":"backlog","idempotency_key":"fictional:unique-race"})).unwrap()).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND pid<>pg_backend_pid())").fetch_one(test.admin()).await.unwrap();
                if blocked {break} tokio::task::yield_now().await;
            }
        }).await.unwrap();
        held.commit().await.unwrap();
        let task = waiting.await.unwrap().unwrap();
        assert_eq!(task.id, winner.id);
        let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM tasks.task), (SELECT count(*) FROM graph.entity), (SELECT count(*) FROM events.outbox WHERE type='tasks.task.created')").fetch_one(test.admin()).await.unwrap();
        assert_eq!(counts, (1, 1, 1));
    }

    #[tokio::test]
    async fn created_event_is_asserted_inside_the_writing_transaction_and_rolls_back() {
        let (test, service, cx) = fixture().await;
        let mut tx = service.begin(&cx).await.unwrap();
        let task = service
            .create_in(
                &mut tx,
                &cx,
                serde_json::from_value(json!({"title":"Fictional transaction","mode":"create"}))
                    .unwrap(),
                None,
                None,
            )
            .await
            .unwrap()
            .task;
        wrapt_testkit::assert_emitted!(tx, "tasks.task.created", subject = task.key.as_str());
        sqlx::raw_sql("SET LOCAL ROLE harness_events")
            .execute(&mut *tx)
            .await
            .unwrap();
        let event = sqlx::query(
            "SELECT subject_version,acl,facets FROM events.outbox WHERE type='tasks.task.created'",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(event.get::<i64, _>("subject_version"), 1);
        assert_eq!(event.get::<Value, _>("acl")["visibility"], "org");
        assert_eq!(event.get::<Value, _>("facets")["type"], "dev");
        assert_eq!(task.origin_channel, OriginChannel::Integration);
        tx.rollback().await.unwrap();
        let tasks: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.task")
            .fetch_one(test.admin())
            .await
            .unwrap();
        let entities: i64 = sqlx::query_scalar("SELECT count(*) FROM graph.entity")
            .fetch_one(test.admin())
            .await
            .unwrap();
        assert_eq!((tasks, entities), (0, 0));
    }
}

#[cfg(test)]
mod ordering_tests;

#[cfg(test)]
mod hierarchy_lock_tests;
