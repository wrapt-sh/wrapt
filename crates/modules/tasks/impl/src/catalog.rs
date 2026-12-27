//! Label and type catalog operations. Administrators merge memberships transactionally;
//! per-task events retain each affected task's ACL, including unreadable restricted tasks.
use crate::{
    http::{LabelCreate, LabelPatch, TypePatch},
    repo::{self, Which},
    service::{CatalogScope, Failure, Service, diff, invalid, is_agent, stamp},
};
use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;
use wrapt_authz::{Action, require_admin};
use wrapt_core::FieldError;
use wrapt_core::{
    Ctx,
    id::UserId,
    principal::{Principal, Role},
};
use wrapt_db::Tx;
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_tasks_api::{Label, LabelId, TaskType, TaskUpdatedV1, TasksError};

fn label(row: &PgRow) -> Result<Label, Failure> {
    Ok(Label {
        id: LabelId::from_uuid(row.try_get("id")?),
        name: row.try_get("name")?,
        color: row.try_get("color")?,
        created_at: row.try_get("created_at")?,
        created_by: UserId::from_uuid(row.try_get("created_by")?),
        archived_at: row.try_get("archived_at")?,
    })
}
/// The project a label was made in (null counts as the first project).
async fn label_project(tx: &mut Tx, id: Uuid) -> Result<Option<Uuid>, Failure> {
    Ok(
        sqlx::query_scalar::<_, Option<Uuid>>("SELECT project_id FROM tasks.label WHERE id=$1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(TasksError::NotFound)?,
    )
}
/// A label of this project the name resolves to vanished between the insert and the read.
pub(crate) fn label_name_other_project() -> TasksError {
    TasksError::CodedConflict(vec![FieldError::new(
        "/name",
        "tasks.label_name_other_project",
        "Another project already uses this label name.",
    )])
}
async fn load_label(tx: &mut Tx, id: Uuid, lock: bool) -> Result<Label, Failure> {
    let sql = if lock {
        "SELECT * FROM tasks.label WHERE id=$1 FOR UPDATE"
    } else {
        "SELECT * FROM tasks.label WHERE id=$1"
    };
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(TasksError::NotFound)?;
    label(&row)
}

impl Service {
    fn catalog_admin(&self, cx: &Ctx) -> Result<(), TasksError> {
        self.module_access(cx, Action::Read)?;
        require_admin(cx.principal()).map_err(|_| TasksError::Forbidden)
    }
    #[tracing::instrument(skip_all)]
    pub(crate) async fn labels_list(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<Label>, Failure> {
        self.module_access(cx, Action::Read)?;
        let scope = self.catalog_scope(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        let rows = match scope {
            CatalogScope::Any => {
                sqlx::query(
                    "SELECT * FROM tasks.label WHERE archived_at IS NULL ORDER BY lower(name),id",
                )
                .fetch_all(&mut *tx)
                .await?
            }
            CatalogScope::In(ids) => {
                sqlx::query("SELECT * FROM tasks.label WHERE archived_at IS NULL AND project_id=ANY($1) ORDER BY lower(name),id")
                    .bind(ids)
                    .fetch_all(&mut *tx)
                    .await?
            }
            CatalogScope::Except(ids) => {
                sqlx::query("SELECT * FROM tasks.label WHERE archived_at IS NULL AND NOT (project_id=ANY($1)) ORDER BY lower(name),id")
                    .bind(ids)
                    .fetch_all(&mut *tx)
                    .await?
            }
        };
        rows.iter().map(label).collect()
    }
    #[tracing::instrument(skip_all)]
    pub(crate) async fn label_create(
        &self,
        cx: &Ctx,
        project: Option<&str>,
        body: LabelCreate,
    ) -> Result<Label, Failure> {
        self.module_access(cx, Action::Write)?;
        if is_agent(cx) || cx.principal().role == Role::Guest {
            return Err(TasksError::Forbidden.into());
        }
        // The project: the parameter, else the caller's only project (the first while isolation
        // is off); a member of several must name one. An archived project takes no writes.
        let project = self.create_project(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO tasks.label (id,name,color,created_at,created_by,project_id) VALUES ($1,$2,$3,$4,$5,$6)",
        )
        .bind(id)
        .bind(body.name.trim())
        .bind(body.color)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(project)
        .execute(&mut *tx)
        .await?;
        let label = load_label(&mut tx, id, false).await?;
        tx.commit().await?;
        Ok(label)
    }
    #[tracing::instrument(skip_all)]
    pub(crate) async fn label_update(
        &self,
        cx: &Ctx,
        id: Uuid,
        body: LabelPatch,
    ) -> Result<Label, Failure> {
        self.catalog_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        let old = load_label(&mut tx, id, true).await?;
        let project = label_project(&mut tx, id).await?;
        self.catalog_reach(cx, project)?;
        self.project_writable(cx, Some(project.unwrap_or(DEFAULT_PROJECT_ID)))
            .await?;
        let archived = match body.archived {
            Some(true) => old.archived_at.or(Some(cx.now())),
            Some(false) => None,
            None => old.archived_at,
        };
        sqlx::query("UPDATE tasks.label SET name=$2,color=$3,archived_at=$4 WHERE id=$1")
            .bind(id)
            .bind(body.name.as_deref().map(str::trim).unwrap_or(&old.name))
            .bind(body.color.unwrap_or(old.color))
            .bind(archived)
            .execute(&mut *tx)
            .await?;
        let label = load_label(&mut tx, id, false).await?;
        tx.commit().await?;
        Ok(label)
    }
    #[tracing::instrument(skip_all)]
    pub(crate) async fn label_merge(
        &self,
        cx: &Ctx,
        source: Uuid,
        target: Uuid,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        self.catalog_admin(cx)?;
        if source == target {
            return Err(invalid("/target_id", "Choose a different target label.").into());
        }
        let (service, caller, client_key) =
            (self.clone(), cx.clone(), client_key.map(str::to_owned));
        crate::fence::retry_tx(&self.deps.db, cx, move |tx| {
            let (service,cx,client_key)=(service.clone(),caller.clone(),client_key.clone());
            Box::pin(async move {
                // Inline label resolution also locks the label row. Taking both catalog rows
                // before finding tasks prevents new memberships from escaping this merge.
                let mut ids=[source,target]; ids.sort_unstable();
                let mut homes=Vec::new();
                for id in ids { let row=load_label(tx,id,true).await?; if row.archived_at.is_some() { return Err(TasksError::NotFound.into()); } let home=label_project(tx,id).await?; service.catalog_reach(&cx,home)?; homes.push(home.unwrap_or(DEFAULT_PROJECT_ID)); }
                if homes[0]!=homes[1] { return Err(TasksError::Invalid(vec![FieldError::new("/target_id","tasks.label_merge_other_project","Labels merge inside one project.")]).into()); }
                service.project_writable(&cx,Some(homes[0])).await?;
                let tasks:Vec<Uuid>=sqlx::query_scalar("SELECT t.id FROM tasks.task t JOIN tasks.task_label tl ON tl.task_id=t.id WHERE tl.label_id=$1 ORDER BY t.id").bind(source).fetch_all(&mut **tx).await?;
                for id in tasks {
                    // Catalog administration applies globally. Only the admin's catalog reply
                    // is returned; task content and events remain protected by their own ACL.
                    let record=repo::read(tx, &service.deps.graph,&Principal::system(),Which::Id(id),true,true).await?;
                    let task=record.task()?; let mut old:Vec<_>=task.labels.iter().map(|l|l.id.as_uuid()).collect(); old.sort_unstable();
                    let mut new:Vec<_>=old.iter().copied().filter(|id|*id!=source).collect(); if !new.contains(&target) { new.push(target); } new.sort_unstable();
                    sqlx::query("INSERT INTO tasks.task_label (task_id,label_id) VALUES ($1,$2) ON CONFLICT DO NOTHING").bind(id).bind(target).execute(&mut **tx).await?;
                    sqlx::query("DELETE FROM tasks.task_label WHERE task_id=$1 AND label_id=$2").bind(id).bind(source).execute(&mut **tx).await?;
                    let mut row=record.row; crate::service::producer::person_edited(&cx,&mut row)?; stamp(&mut row,&cx)?; repo::save(tx,&row).await?;
                    let mut changes=std::collections::BTreeMap::new(); diff(&mut changes,"labels",&old,&new)?;
                    service.emit(tx,"tasks.task.updated",&row,&TaskUpdatedV1{changes,cause:None},client_key.as_deref(),None).await?;
                }
                sqlx::query("UPDATE tasks.label SET archived_at=$2 WHERE id=$1").bind(source).bind(cx.now()).execute(&mut **tx).await?;
                Ok(())
            })
        }).await
    }
    async fn types_in(&self, tx: &mut Tx, scope: &CatalogScope) -> Result<Vec<TaskType>, Failure> {
        let rows: Vec<PgRow> = sqlx::query("SELECT * FROM tasks.task_type ORDER BY position,key")
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .filter(|r| scope.covers(r.try_get::<Option<Uuid>, _>("project_id").ok().flatten()))
            .collect();
        let sets = self.field_sets(tx).await?;
        let homes: Vec<Uuid> = rows
            .iter()
            .filter_map(|r| r.try_get::<Uuid, _>("project_id").ok())
            .collect();
        let names = self.project_names(&homes).await?;
        rows.into_iter()
            .map(|r| {
                let key: String = r.try_get("key")?;
                let home: Uuid = r.try_get("project_id")?;
                Ok(TaskType {
                    project: names.get(&home).cloned(),
                    fields: sets.get(&(home, key.clone())).cloned().unwrap_or_default(),
                    key,
                    label: r.try_get("label")?,
                    color: r.try_get("color")?,
                    icon: r.try_get("icon")?,
                    template_md: r.try_get("template_md")?,
                    position: r.try_get("position")?,
                    archived_at: r.try_get("archived_at")?,
                })
            })
            .collect()
    }
    #[tracing::instrument(skip_all)]
    pub(crate) async fn types_list(
        &self,
        cx: &Ctx,
        project: Option<&str>,
    ) -> Result<Vec<TaskType>, Failure> {
        self.module_access(cx, Action::Read)?;
        let scope = self.catalog_scope(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        // A named project with no types yet is seeded on first read (ensure on miss).
        if let CatalogScope::In(ids) = &scope {
            for id in ids {
                crate::catalog_seed::seed_project(&mut tx, *id).await?;
            }
        }
        let types = self.types_in(&mut tx, &scope).await?;
        tx.commit().await?;
        Ok(types)
    }
    /// The project a type update targets: `?project=` as `types_list` resolves it. Without the
    /// parameter, a caller of several projects (or an administrator over all) who cannot be
    /// narrowed that way still reaches the one project that has the key, so an older client keeps
    /// working; a key that exists in several projects asks for the project.
    async fn type_home(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        project: Option<&str>,
    ) -> Result<Uuid, Failure> {
        let scope = match self.catalog_scope(cx, project).await {
            Ok(scope) => scope,
            Err(TasksError::ProjectRequired) if project.is_none() => CatalogScope::Any,
            Err(error) => return Err(error.into()),
        };
        // A named project with no types yet is seeded first (ensure on miss), so the first edit
        // of a project's catalog finds its own rows.
        if let CatalogScope::In(ids) = &scope {
            for id in ids {
                if self.catalog_reach(cx, Some(*id)).is_ok() {
                    crate::catalog_seed::seed_project(tx, *id).await?;
                }
            }
        }
        let homes: Vec<Uuid> = sqlx::query_scalar(
            "SELECT project_id FROM tasks.task_type WHERE key=$1 ORDER BY project_id",
        )
        .bind(key)
        .fetch_all(&mut **tx)
        .await?;
        let found: Vec<Uuid> = homes
            .into_iter()
            .filter(|home| scope.covers(Some(*home)) && self.catalog_reach(cx, Some(*home)).is_ok())
            .collect();
        match found.as_slice() {
            [] => Err(TasksError::NotFound.into()),
            [one] => Ok(*one),
            _ => Err(TasksError::ProjectRequired.into()),
        }
    }
    #[tracing::instrument(skip_all)]
    pub(crate) async fn type_update(
        &self,
        cx: &Ctx,
        key: &str,
        project: Option<&str>,
        body: TypePatch,
    ) -> Result<TaskType, Failure> {
        self.catalog_admin(cx)?;
        let mut tx = self.begin(cx).await?;
        // A key that exists only in another project is a 404.
        let home = self.type_home(&mut tx, cx, key, project).await?;
        let row =
            sqlx::query("SELECT * FROM tasks.task_type WHERE project_id=$1 AND key=$2 FOR UPDATE")
                .bind(home)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or(TasksError::NotFound)?;
        self.catalog_reach(cx, Some(home))?;
        self.project_writable(cx, Some(home)).await?;
        let old_archive: Option<wrapt_core::Timestamp> = row.try_get("archived_at")?;
        let archived = match body.archived {
            Some(true) => old_archive.or(Some(cx.now())),
            Some(false) => None,
            None => old_archive,
        };
        sqlx::query("UPDATE tasks.task_type SET label=$3,color=$4,archived_at=$5 WHERE project_id=$1 AND key=$2")
            .bind(home)
            .bind(key)
            .bind(body.label.unwrap_or(row.try_get("label")?))
            .bind(body.color.unwrap_or(row.try_get("color")?))
            .bind(archived)
            .execute(&mut *tx)
            .await?;
        let result = self
            .types_in(&mut tx, &CatalogScope::In(vec![home]))
            .await?
            .into_iter()
            .find(|t| t.key == key)
            .ok_or(TasksError::NotFound)?;
        tx.commit().await?;
        Ok(result)
    }
}
