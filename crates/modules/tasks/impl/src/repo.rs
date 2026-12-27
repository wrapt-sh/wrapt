//! The complete Tasks storage row. Registry reads select and decode the same column set that
//! the subsequent service group uses; no database or repository item is exported publicly.

use sqlx::{Row, postgres::PgRow};
use uuid::Uuid;
use wrapt_core::{Date, Timestamp, Version};

/// Every task column with the table alias `t`.
pub(crate) const COLUMNS: &str = "t.id, t.number, t.version, t.visibility, t.acl_principals, t.data_class, t.custom, \
    t.created_at, t.updated_at, t.created_by, t.updated_by, t.created_via, t.updated_via, \
    t.archived_at, t.deleted_at, t.type_key, t.title, t.description_md, t.description_rev, \
    t.status, t.priority, t.assignee_id, t.parent_id, t.rank, t.due_date, t.platform_project_id, t.source_ref, \
    t.source_anchor, t.source_meta, t.source_excerpt, t.origin_channel, t.ai_provenance, \
    t.idempotency_key, t.suggestion, t.started_at, t.completed_at, t.canceled_at, \
    t.cancel_reason, t.due_soon_notified_for, t.overdue_notified_for";

/// A row of `tasks.task`, shared by the service and registry source.
#[derive(Debug, Clone)]
pub(crate) struct TaskRow {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) version: Version,
    pub(crate) visibility: String,
    pub(crate) acl_principals: Vec<Uuid>,
    pub(crate) data_class: Option<String>,
    pub(crate) custom: serde_json::Value,
    pub(crate) created_at: Timestamp,
    pub(crate) updated_at: Timestamp,
    pub(crate) created_by: Uuid,
    pub(crate) updated_by: Uuid,
    pub(crate) created_via: serde_json::Value,
    pub(crate) updated_via: serde_json::Value,
    pub(crate) archived_at: Option<Timestamp>,
    pub(crate) deleted_at: Option<Timestamp>,
    pub(crate) type_key: String,
    pub(crate) title: String,
    pub(crate) description_md: String,
    pub(crate) description_rev: i64,
    pub(crate) status: String,
    pub(crate) priority: i64,
    pub(crate) assignee_id: Option<Uuid>,
    pub(crate) parent_id: Option<Uuid>,
    pub(crate) rank: String,
    pub(crate) due_date: Option<Date>,
    /// The workspace project (ADR-0112); `None` only on a row no backfill has reached.
    pub(crate) platform_project_id: Option<Uuid>,
    pub(crate) source_ref: Option<String>,
    pub(crate) source_anchor: Option<String>,
    pub(crate) source_meta: Option<serde_json::Value>,
    pub(crate) source_excerpt: Option<String>,
    pub(crate) origin_channel: String,
    pub(crate) ai_provenance: Option<serde_json::Value>,
    pub(crate) idempotency_key: Option<String>,
    pub(crate) suggestion: Option<serde_json::Value>,
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) completed_at: Option<Timestamp>,
    pub(crate) canceled_at: Option<Timestamp>,
    pub(crate) cancel_reason: Option<String>,
    pub(crate) due_soon_notified_for: Option<Date>,
    pub(crate) overdue_notified_for: Option<Date>,
}

/// Decodes a row selected with `COLUMNS`.
pub(crate) fn row_of(row: &PgRow) -> Result<TaskRow, sqlx::Error> {
    Ok(TaskRow {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        version: row.try_get("version")?,
        visibility: row.try_get("visibility")?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        custom: row.try_get("custom")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        created_by: row.try_get("created_by")?,
        updated_by: row.try_get("updated_by")?,
        created_via: row.try_get("created_via")?,
        updated_via: row.try_get("updated_via")?,
        archived_at: row.try_get("archived_at")?,
        deleted_at: row.try_get("deleted_at")?,
        type_key: row.try_get("type_key")?,
        title: row.try_get("title")?,
        description_md: row.try_get("description_md")?,
        description_rev: row.try_get("description_rev")?,
        status: row.try_get("status")?,
        priority: row.try_get("priority")?,
        assignee_id: row.try_get("assignee_id")?,
        parent_id: row.try_get("parent_id")?,
        rank: row.try_get("rank")?,
        due_date: row.try_get("due_date")?,
        platform_project_id: row.try_get("platform_project_id")?,
        source_ref: row.try_get("source_ref")?,
        source_anchor: row.try_get("source_anchor")?,
        source_meta: row.try_get("source_meta")?,
        source_excerpt: row.try_get("source_excerpt")?,
        origin_channel: row.try_get("origin_channel")?,
        ai_provenance: row.try_get("ai_provenance")?,
        idempotency_key: row.try_get("idempotency_key")?,
        suggestion: row.try_get("suggestion")?,
        started_at: row.try_get("started_at")?,
        completed_at: row.try_get("completed_at")?,
        canceled_at: row.try_get("canceled_at")?,
        cancel_reason: row.try_get("cancel_reason")?,
        due_soon_notified_for: row.try_get("due_soon_notified_for")?,
        overdue_notified_for: row.try_get("overdue_notified_for")?,
    })
}

use crate::service::{Failure, unavailable};
use sqlx::{Postgres, QueryBuilder};
use wrapt_authz::{
    ModuleTerm, ProjectScope, ProjectTerm, Visible, visibility_predicate_in_project,
};
use wrapt_core::{Actor, id::UserId, principal::Principal, refs::HumanKey};
use wrapt_db::{Tx, fragment};
use wrapt_tasks_api::{
    Attribution, CancelReason, ChildCounts, LabelRef, MODULE, OriginChannel, PREFIX, Priority,
    Source, SuggestionInfo, Task, TaskId, TaskStatus, TaskVisibility, TasksError,
};

/// A task identified by canonical key or UUID.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Which {
    Number(i64),
    Id(Uuid),
}

pub(crate) fn parse_key(key: &str) -> Option<Which> {
    if key.len() == 36 {
        return Uuid::parse_str(key).ok().map(Which::Id);
    }
    let parsed: HumanKey = key.parse().ok()?;
    if parsed.prefix() != PREFIX || parsed.to_string() != key {
        return None;
    }
    i64::try_from(parsed.number()).ok().map(Which::Number)
}

fn push_which(q: &mut QueryBuilder<Postgres>, which: Which) {
    match which {
        Which::Number(n) => {
            q.push("t.number = ").push_bind(n);
        }
        Which::Id(id) => {
            q.push("t.id = ").push_bind(id);
        }
    }
}

/// Where Tasks keeps a row's project, for the predicate and the query compiler (ADR-0112). The
/// column is `platform_project_id`; tasks are per project (the old `project_id` is unused).
pub(crate) const PROJECT_TERM: ProjectTerm<'static> =
    ProjectTerm::own("platform_project_id", ProjectScope::PerProject);

/// The Content visibility predicate over the task row aliased `alias`, with the project and
/// module-off terms (nothing is added while isolation is off).
pub(crate) fn visible(
    q: &mut QueryBuilder<Postgres>,
    p: &Principal,
    alias: &str,
) -> Result<(), TasksError> {
    fragment::push(
        q,
        &visibility_predicate_in_project(
            p,
            alias,
            Visible::Content,
            ModuleTerm::Fixed(MODULE),
            PROJECT_TERM,
        )
        .map_err(unavailable)?,
    );
    Ok(())
}

/// Internal HTTP result: the reader DTO plus every related task whose content it reflects.
#[derive(Debug, Clone)]
pub(crate) struct Done {
    pub(crate) task: Task,
    /// The task's workspace project, to be named into `task.project` by the service.
    pub(crate) project: Option<Uuid>,
    pub(crate) resources: Vec<Uuid>,
    pub(crate) replayed: bool,
}

/// The storage row plus derived fields, all selected under one statement snapshot.
#[derive(Debug, Clone)]
pub(crate) struct Record {
    pub(crate) row: TaskRow,
    labels: Vec<LabelRef>,
    children: ChildCounts,
    blocked: bool,
    subscribed: bool,
    parent: Option<String>,
    duplicates: serde_json::Value,
    related_ids: Vec<Uuid>,
}

impl Record {
    pub(crate) fn resources(&self) -> Vec<Uuid> {
        let mut ids = self.related_ids.clone();
        ids.push(self.row.id);
        if self.parent.is_some()
            && let Some(id) = self.row.parent_id
        {
            ids.push(id);
        }
        if let Some(duplicates) = self.duplicates.as_array() {
            ids.extend(duplicates.iter().filter_map(|d| {
                d.get("id")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|id| Uuid::parse_str(id).ok())
            }));
        }
        ids.sort_unstable();
        ids.dedup();
        ids
    }
    pub(crate) fn done(&self) -> Result<Done, TasksError> {
        Ok(Done {
            task: self.task()?,
            project: self.row.platform_project_id,
            resources: self.resources(),
            replayed: false,
        })
    }
    pub(crate) fn task(&self) -> Result<Task, TasksError> {
        let r = &self.row;
        let status = r.status()?;
        let suggestion: Option<SuggestionInfo> = r
            .suggestion
            .clone()
            .map(|mut s| {
                s["duplicates"] = self.duplicates.clone();
                serde_json::from_value(s)
            })
            .transpose()
            .map_err(unavailable)?;
        let attribution = |id, via: &serde_json::Value| -> Result<Attribution, TasksError> {
            Ok(Attribution {
                user_id: UserId::from_uuid(id),
                via: serde_json::from_value::<Actor>(via.clone()).map_err(unavailable)?,
            })
        };
        Ok(Task {
            id: TaskId::from_uuid(r.id),
            key: r.key(),
            reference: r.key(),
            number: r.number,
            version: r.version,
            created_at: r.created_at,
            updated_at: r.updated_at,
            created_by: attribution(r.created_by, &r.created_via)?,
            updated_by: attribution(r.updated_by, &r.updated_via)?,
            archived_at: r.archived_at,
            deleted_at: r.deleted_at,
            url: format!("/tasks/{}", r.key()),
            type_key: r.type_key.clone(),
            title: r.title.clone(),
            description_md: r.description_md.clone(),
            description_rev: r.description_rev,
            status,
            status_category: status.category(),
            priority: Priority::from_i64(r.priority).ok_or_else(|| unavailable("priority"))?,
            assignee_id: r.assignee_id.map(UserId::from_uuid),
            rank: r.rank.clone(),
            due_date: r.due_date,
            // Named (slug and name) by the service at its boundary, which looks the id up once;
            // `Done::project` carries the id until then.
            project: None,
            started_at: r.started_at,
            completed_at: r.completed_at,
            canceled_at: r.canceled_at,
            cancel_reason: r
                .cancel_reason
                .as_deref()
                .map(str::parse::<CancelReason>)
                .transpose()
                .map_err(unavailable)?,
            custom: r
                .custom
                .as_object()
                .cloned()
                .ok_or_else(|| unavailable("custom"))?,
            visibility: r
                .visibility
                .parse::<TaskVisibility>()
                .map_err(unavailable)?,
            principals: r.acl_principals.clone(),
            data_class: r.data_class.clone(),
            origin_channel: r
                .origin_channel
                .parse::<OriginChannel>()
                .map_err(unavailable)?,
            ai_provenance: r.ai_provenance.clone(),
            idempotency_key: r.idempotency_key.clone(),
            labels: self.labels.clone(),
            attachments: None,
            children: self.children,
            blocked: self.blocked,
            subscribed: self.subscribed,
            parent: self.parent.clone(),
            source: r.source_ref.as_ref().map(|reference| Source {
                reference: reference.clone(),
                anchor: r.source_anchor.clone(),
                meta: r.source_meta.clone(),
                excerpt: r.source_excerpt.clone(),
            }),
            suggestion,
        })
    }
}
impl TaskRow {
    pub(crate) fn key(&self) -> String {
        format!("{PREFIX}-{}", self.number)
    }
    pub(crate) fn status(&self) -> Result<TaskStatus, TasksError> {
        self.status.parse().map_err(unavailable)
    }
    /// A dismissed suggestion keeps the suggestion-only cancel reasons. Dismissal archives the
    /// task and acceptance clears that, so this holds whatever the editable reason is. An
    /// accepted suggestion is ordinary work and cancels with the ordinary reasons.
    pub(crate) fn suggestion_triage(&self) -> bool {
        self.suggestion.is_some() && self.status == "canceled" && self.archived_at.is_some()
    }
    pub(crate) fn workflow(&self) -> Result<crate::workflow::State, TasksError> {
        Ok(crate::workflow::State {
            status: self.status()?,
            started_at: self.started_at,
            completed_at: self.completed_at,
            canceled_at: self.canceled_at,
            cancel_reason: self
                .cancel_reason
                .as_deref()
                .map(str::parse)
                .transpose()
                .map_err(unavailable)?,
        })
    }
    pub(crate) fn apply_workflow(&mut self, state: crate::workflow::State) {
        self.status = state.status.to_string();
        self.started_at = state.started_at;
        self.completed_at = state.completed_at;
        self.canceled_at = state.canceled_at;
        self.cancel_reason = state.cancel_reason.map(|r| r.to_string());
    }
}

/// Related tasks always carry their own Content predicate; no counts or parent key leak.
/// The ON condition joining a duplicate hint (`hint`, a jsonb string) to its task `d`. Exposed so
/// the plan test plans the exact text.
#[doc(hidden)]
pub const DUPLICATE_HINT_JOIN_ON: &str = "d.id = (CASE WHEN hint #>> '{}' ~* '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$' THEN (hint #>> '{}')::uuid END)";

fn projection(p: &Principal) -> Result<QueryBuilder<Postgres>, TasksError> {
    let mut q = QueryBuilder::new(format!("SELECT {COLUMNS}, "));
    q.push("COALESCE((SELECT jsonb_agg(jsonb_build_object('id',l.id,'name',l.name,'color',l.color) ORDER BY lower(l.name),l.id) FROM tasks.task_label tl JOIN tasks.label l ON l.id=tl.label_id WHERE tl.task_id=t.id),'[]'::jsonb) AS labels, ");
    q.push(
        "(SELECT count(*) FROM tasks.task c WHERE c.parent_id=t.id AND c.deleted_at IS NULL AND ",
    );
    visible(&mut q, p, "c")?;
    q.push(") AS child_total, ");
    q.push("(SELECT count(*) FROM tasks.task c WHERE c.parent_id=t.id AND c.deleted_at IS NULL AND c.status='done' AND ");
    visible(&mut q, p, "c")?;
    q.push(") AS child_done, ");
    q.push(crate::fields::blocked_sql());
    visible(&mut q, p, "b")?;
    q.push(") AS blocked, ");
    q.push("EXISTS(SELECT 1 FROM tasks.subscription s WHERE s.task_id=t.id AND s.user_id=")
        .push_bind(p.user_id.as_uuid())
        .push(") AS subscribed, ");
    q.push("(SELECT 'T-' || p.number FROM tasks.task p WHERE p.id=t.parent_id AND p.deleted_at IS NULL AND ");
    visible(&mut q, p, "p")?;
    q.push(") AS parent_key, ");
    q.push("COALESCE((SELECT jsonb_agg(jsonb_build_object('id',d.id,'key','T-' || d.number,'title',d.title,'similarity',public.similarity(d.title,t.title)) ORDER BY hints.position) FROM jsonb_array_elements(COALESCE(t.suggestion->'duplicates','[]'::jsonb)) WITH ORDINALITY AS hints(hint,position) JOIN tasks.task d ON ");
    q.push(DUPLICATE_HINT_JOIN_ON);
    q.push(" WHERE d.deleted_at IS NULL AND ");
    visible(&mut q, p, "d")?;
    q.push("),'[]'::jsonb) AS duplicates, ARRAY(SELECT c.id FROM tasks.task c WHERE c.parent_id=t.id AND c.deleted_at IS NULL AND ");
    visible(&mut q, p, "c")?;
    q.push(" UNION SELECT b.id FROM tasks.relation rel JOIN tasks.task b ON b.id=rel.from_id WHERE rel.to_id=t.id AND rel.kind='blocks' AND b.deleted_at IS NULL AND b.archived_at IS NULL AND b.status NOT IN ('done','canceled','suggested') AND ");
    visible(&mut q, p, "b")?;
    q.push(") AS related_ids FROM tasks.task t WHERE ");
    Ok(q)
}
fn record_of(row: &PgRow) -> Result<Record, Failure> {
    let labels: serde_json::Value = row.try_get("labels")?;
    Ok(Record {
        row: row_of(row)?,
        labels: serde_json::from_value(labels).map_err(unavailable)?,
        children: ChildCounts {
            total: u32::try_from(row.try_get::<i64, _>("child_total")?).map_err(unavailable)?,
            done: u32::try_from(row.try_get::<i64, _>("child_done")?).map_err(unavailable)?,
        },
        blocked: row.try_get("blocked")?,
        subscribed: row.try_get("subscribed")?,
        parent: row.try_get("parent_key")?,
        duplicates: row.try_get("duplicates")?,
        related_ids: row.try_get("related_ids")?,
    })
}

/// Reads/locks the content with its predicate. PostgreSQL rechecks visibility after waiting.
pub(crate) async fn read(
    tx: &mut Tx,
    graph: &wrapt_graph::Graph,
    p: &Principal,
    which: Which,
    trash: bool,
    lock: bool,
) -> Result<Record, Failure> {
    let mut q = projection(p)?;
    if !trash {
        q.push("t.deleted_at IS NULL AND ");
    }
    push_which(&mut q, which);
    q.push(" AND ");
    visible(&mut q, p, "t")?;
    if lock {
        q.push(" FOR UPDATE OF t");
    }
    let row = q
        .build()
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(TasksError::NotFound)?;
    let mut record = record_of(&row)?;
    let ids = duplicate_ids(&record);
    let visible = graph.filter_visible(tx, p, &ids).await?;
    retain_visible_duplicates(&mut record, &visible);
    Ok(record)
}

/// Reads the caller's just-written, already authorized task in its transaction.
pub(crate) async fn reload(
    tx: &mut Tx,
    graph: &wrapt_graph::Graph,
    p: &Principal,
    id: Uuid,
) -> Result<Record, Failure> {
    read(tx, graph, p, Which::Id(id), true, false).await
}

pub(crate) async fn column_lock(tx: &mut Tx, status: TaskStatus) -> Result<(), Failure> {
    column_locks(tx, &[status]).await
}

/// Every rank writer takes these locks before any row locks, ordered by the stable status key.
pub(crate) async fn column_locks(tx: &mut Tx, statuses: &[TaskStatus]) -> Result<(), Failure> {
    let mut statuses = statuses.to_vec();
    statuses.sort_unstable_by_key(|s| s.as_str());
    statuses.dedup();
    for status in statuses {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(format!("tasks.rank:{status}"))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Locks all requested rows with Content visibility, in ascending UUID order.
pub(crate) async fn lock_many(
    tx: &mut Tx,
    graph: &wrapt_graph::Graph,
    p: &Principal,
    ids: &[Uuid],
) -> Result<Vec<Record>, Failure> {
    let mut ids = ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    // One statement locks every row in ascending id order, which is the order the callers
    // already relied on; a missing or invisible row fails the whole call as before.
    let mut q = projection(p)?;
    q.push("t.deleted_at IS NULL AND t.id = ANY(")
        .push_bind(ids.clone())
        .push(") AND ");
    visible(&mut q, p, "t")?;
    q.push(" ORDER BY t.id FOR UPDATE OF t");
    let rows = q.build().fetch_all(&mut **tx).await?;
    if rows.len() != ids.len() {
        return Err(TasksError::NotFound.into());
    }
    let mut records = rows
        .iter()
        .map(record_of)
        .collect::<Result<Vec<_>, Failure>>()?;
    let hinted: Vec<Uuid> = records.iter().flat_map(duplicate_ids).collect();
    let seen = graph.filter_visible(tx, p, &hinted).await?;
    for record in &mut records {
        retain_visible_duplicates(record, &seen);
    }
    Ok(records)
}
fn duplicate_ids(record: &Record) -> Vec<Uuid> {
    record
        .duplicates
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["id"].as_str().and_then(|id| Uuid::parse_str(id).ok()))
        .collect()
}
fn retain_visible_duplicates(record: &mut Record, visible: &std::collections::HashSet<Uuid>) {
    if let Some(hints) = record.duplicates.as_array_mut() {
        hints.retain(|d| {
            d["id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .is_some_and(|id| visible.contains(&id))
        });
    }
}
pub(crate) async fn top_rank(
    tx: &mut Tx,
    status: TaskStatus,
    excluding: Uuid,
) -> Result<String, Failure> {
    let first: Option<String>=sqlx::query_scalar("SELECT rank FROM tasks.task WHERE status=$1 AND deleted_at IS NULL AND archived_at IS NULL AND id<>$2 ORDER BY rank LIMIT 1").bind(status.as_str()).bind(excluding).fetch_optional(&mut **tx).await?;
    wrapt_core::rank::between(None, first.as_deref())
        .map_err(|_| TasksError::Conflict("The task column needs rebalancing.".into()).into())
}

/// Inserts work and its C1 provenance after source linking and ACL inheritance.
pub(crate) async fn insert(tx: &mut Tx, r: &TaskRow) -> Result<(), Failure> {
    sqlx::query("INSERT INTO tasks.task (id,number,visibility,acl_principals,custom,created_at,updated_at,created_by,updated_by,created_via,updated_via,type_key,title,description_md,description_rev,status,priority,assignee_id,parent_id,rank,due_date,origin_channel,started_at,completed_at,canceled_at,cancel_reason,data_class,source_ref,source_anchor,source_meta,source_excerpt,ai_provenance,idempotency_key,suggestion,platform_project_id) VALUES ($1,$2,$3,$4,$5,$6,$6,$7,$7,$8,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,$25,$26,$27,$28,$29,$30,$31,$32)")
        .bind(r.id).bind(r.number).bind(&r.visibility).bind(&r.acl_principals).bind(&r.custom).bind(r.created_at).bind(r.created_by).bind(&r.created_via).bind(&r.type_key).bind(&r.title).bind(&r.description_md).bind(r.description_rev).bind(&r.status).bind(r.priority).bind(r.assignee_id).bind(r.parent_id).bind(&r.rank).bind(r.due_date).bind(&r.origin_channel).bind(r.started_at).bind(r.completed_at).bind(r.canceled_at).bind(&r.cancel_reason).bind(&r.data_class).bind(&r.source_ref).bind(&r.source_anchor).bind(&r.source_meta).bind(&r.source_excerpt).bind(&r.ai_provenance).bind(&r.idempotency_key).bind(&r.suggestion).bind(r.platform_project_id).execute(&mut **tx).await?;
    Ok(())
}

/// Writes the new projection of a locked row, including its single version increment.
pub(crate) async fn save(tx: &mut Tx, r: &TaskRow) -> Result<(), Failure> {
    sqlx::query("UPDATE tasks.task SET version=$2,title=$3,type_key=$4,status=$5,priority=$6,assignee_id=$7,parent_id=$8,rank=$9,due_date=$10,custom=$11,description_md=$12,description_rev=$13,started_at=$14,completed_at=$15,canceled_at=$16,cancel_reason=$17,acl_principals=$18,archived_at=$19,deleted_at=$20,due_soon_notified_for=$21,overdue_notified_for=$22,updated_at=$23,updated_by=$24,updated_via=$25,suggestion=$26,visibility=$27,source_excerpt=$28,source_anchor=$29,source_meta=$30,data_class=$31,source_ref=$32,platform_project_id=$33 WHERE id=$1")
        .bind(r.id).bind(r.version).bind(&r.title).bind(&r.type_key).bind(&r.status).bind(r.priority).bind(r.assignee_id).bind(r.parent_id).bind(&r.rank).bind(r.due_date).bind(&r.custom).bind(&r.description_md).bind(r.description_rev).bind(r.started_at).bind(r.completed_at).bind(r.canceled_at).bind(&r.cancel_reason).bind(&r.acl_principals).bind(r.archived_at).bind(r.deleted_at).bind(r.due_soon_notified_for).bind(r.overdue_notified_for).bind(r.updated_at).bind(r.updated_by).bind(&r.updated_via).bind(&r.suggestion).bind(&r.visibility).bind(&r.source_excerpt).bind(&r.source_anchor).bind(&r.source_meta).bind(&r.data_class).bind(&r.source_ref).bind(r.platform_project_id).execute(&mut **tx).await?;
    Ok(())
}

/// Adds or removes the user's favourite mark; both directions are idempotent.
pub(crate) async fn set_favourite(
    tx: &mut Tx,
    task: Uuid,
    user: Uuid,
    favourite: bool,
    now: Timestamp,
) -> Result<(), sqlx::Error> {
    if favourite {
        sqlx::query("INSERT INTO tasks.favourite (task_id,user_id,created_at) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING").bind(task).bind(user).bind(now).execute(&mut **tx).await?;
    } else {
        sqlx::query("DELETE FROM tasks.favourite WHERE task_id=$1 AND user_id=$2")
            .bind(task)
            .bind(user)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// The principal's favourite keys, newest first, under the reader's Content predicate.
pub(crate) async fn favourite_keys(tx: &mut Tx, p: &Principal) -> Result<Vec<String>, Failure> {
    let mut q = QueryBuilder::new(
        "SELECT 'T-' || t.number AS key FROM tasks.favourite f JOIN tasks.task t ON t.id=f.task_id WHERE t.deleted_at IS NULL AND f.user_id=",
    );
    q.push_bind(p.user_id.as_uuid()).push(" AND ");
    visible(&mut q, p, "t")?;
    q.push(" ORDER BY f.created_at DESC, t.number DESC");
    let rows = q.build().fetch_all(&mut **tx).await?;
    rows.iter()
        .map(|r| r.try_get("key").map_err(Failure::from))
        .collect()
}

pub(crate) async fn subscribe(
    tx: &mut Tx,
    task: Uuid,
    user: Uuid,
    reason: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query("INSERT INTO tasks.subscription (task_id,user_id,reason,created_at) VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING").bind(task).bind(user).bind(reason).bind(now).execute(&mut **tx).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_authz::visibility_predicate;
    use wrapt_core::principal::{PrincipalKind, ProjectSet, Role};

    fn sql(p: &Principal) -> String {
        let mut q = QueryBuilder::<Postgres>::new("");
        visible(&mut q, p, "t").unwrap();
        q.sql().as_str().to_owned()
    }

    fn member() -> Principal {
        Principal::new(UserId::new(), Role::Member, PrincipalKind::Session)
    }

    #[test]
    fn an_unscoped_principal_gets_exactly_the_legacy_predicate() {
        let p = member();
        let legacy =
            visibility_predicate(&p, "t", Visible::Content, ModuleTerm::Fixed(MODULE)).unwrap();
        let mut q = QueryBuilder::<Postgres>::new("");
        fragment::push(&mut q, &legacy);
        assert_eq!(sql(&p), q.sql().as_str());
        assert!(!sql(&p).contains("platform_project_id"));
    }

    #[test]
    fn a_scoped_principal_is_limited_to_its_projects_and_a_row_with_no_project_is_hidden() {
        let one = member().with_projects(ProjectSet::list([Uuid::from_u128(1)]));
        assert!(
            sql(&one).contains(" and t.platform_project_id = any("),
            "{}",
            sql(&one)
        );
        let all = member().with_projects(ProjectSet::All);
        assert!(
            sql(&all).contains(" and t.platform_project_id is not null"),
            "{}",
            sql(&all)
        );
        // the frozen Threads column is never the project
        assert!(!sql(&one).contains("t.project_id"));
    }
}
