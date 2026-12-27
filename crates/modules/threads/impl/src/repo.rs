//! The storage row of a thread and its reads and writes. Reads put the content-visibility
//! predicate in the same statement; writes lock the row first (`FOR UPDATE`).

use std::str::FromStr;

use sqlx::{Postgres, QueryBuilder, Row, postgres::PgRow};
use uuid::Uuid;
use wrapt_authz::{
    ModuleTerm, ProjectScope, ProjectTerm, Visible, visibility_predicate_in_project,
};
use wrapt_core::{
    Ctx, Timestamp, Version,
    principal::{DataClass, DataClassSet, Principal},
    refs::HumanKey,
};
use wrapt_db::{Tx, fragment};
use wrapt_threads_api::{
    Autonomy, DriverMode, Effort, FailureClass, ImageChannel, MODULE, PREFIX, SandboxSize,
    ThreadAgent, ThreadKind, ThreadStatus, ThreadsError, WaitingReason,
};

use crate::acl::{AclInput, ThreadAcl, compute, parse_class};
use crate::service::unavailable;

/// Every thread column with the table alias `t`.
pub(crate) const COLUMNS: &str = "t.id, t.number, t.version, t.visibility, t.acl_principals, t.data_class, \
    t.created_at, t.updated_at, t.created_by, t.updated_by, t.archived_at, t.deleted_at, t.kind, t.title, \
    t.goal, t.owner_id, t.status, t.waiting_reason, t.failure_class, t.failure_detail, t.agent, t.model, \
    t.autonomy, t.effort, t.fast, t.driver, t.agent_session_id, t.agent_session_key, t.size, t.image_channel, t.keep_awake_until, \
    t.private, t.classes, t.source_principals, t.loop_run_ref, t.result, t.queue_entered_at, \
    t.last_seq, t.idle_since, t.last_activity_at, t.finished_at, t.platform_project_id, t.session_started, \
    (SELECT count(*) FROM threads.approval pa \
       JOIN threads.sandbox ps ON ps.thread_id = pa.thread_id AND ps.generation = pa.generation \
      WHERE pa.thread_id = t.id AND pa.status = 'pending')::bigint AS pending_approvals";

/// The list's columns: `COLUMNS` with the wide `goal` replaced by an empty placeholder. The row
/// type is shared with the detail, but the list summary never returns the goal.
pub(crate) const LIST_COLUMNS: &str = "t.id, t.number, t.version, t.visibility, t.acl_principals, t.data_class, \
    t.created_at, t.updated_at, t.created_by, t.updated_by, t.archived_at, t.deleted_at, t.kind, t.title, \
    ''::text AS goal, t.owner_id, t.status, t.waiting_reason, t.failure_class, t.failure_detail, t.agent, t.model, \
    t.autonomy, t.effort, t.fast, t.driver, t.agent_session_id, t.agent_session_key, t.size, t.image_channel, t.keep_awake_until, \
    t.private, t.classes, t.source_principals, t.loop_run_ref, t.result, t.queue_entered_at, \
    t.last_seq, t.idle_since, t.last_activity_at, t.finished_at, t.platform_project_id, t.session_started, \
    (SELECT count(*) FROM threads.approval pa \
       JOIN threads.sandbox ps ON ps.thread_id = pa.thread_id AND ps.generation = pa.generation \
      WHERE pa.thread_id = t.id AND pa.status = 'pending')::bigint AS pending_approvals";

fn decode<T: FromStr>(row: &PgRow, column: &str) -> Result<T, sqlx::Error> {
    let value: String = row.try_get(column)?;
    value.parse().map_err(|_| sqlx::Error::ColumnDecode {
        index: column.into(),
        source: "unknown enum value".into(),
    })
}

fn decode_opt<T: FromStr>(row: &PgRow, column: &str) -> Result<Option<T>, sqlx::Error> {
    let value: Option<String> = row.try_get(column)?;
    value
        .map(|v| v.parse())
        .transpose()
        .map_err(|_| sqlx::Error::ColumnDecode {
            index: column.into(),
            source: "unknown enum value".into(),
        })
}

/// A row of `threads.thread`.
#[derive(Debug, Clone)]
#[allow(dead_code)] // the ingest and sweep groups read the remaining columns
pub(crate) struct ThreadRow {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) version: Version,
    pub(crate) visibility: String,
    pub(crate) acl_principals: Vec<Uuid>,
    pub(crate) data_class: Option<String>,
    pub(crate) created_at: Timestamp,
    pub(crate) updated_at: Timestamp,
    pub(crate) created_by: Uuid,
    pub(crate) updated_by: Uuid,
    pub(crate) archived_at: Option<Timestamp>,
    pub(crate) deleted_at: Option<Timestamp>,
    pub(crate) kind: ThreadKind,
    pub(crate) title: String,
    pub(crate) goal: String,
    pub(crate) owner_id: Uuid,
    pub(crate) status: ThreadStatus,
    pub(crate) waiting_reason: Option<WaitingReason>,
    pub(crate) failure_class: Option<FailureClass>,
    pub(crate) failure_detail: Option<String>,
    pub(crate) agent: ThreadAgent,
    pub(crate) model: String,
    pub(crate) autonomy: Autonomy,
    /// The reasoning effort the thread chose; `None` is the model's default.
    pub(crate) effort: Option<Effort>,
    /// Fast mode.
    pub(crate) fast: bool,
    pub(crate) driver: DriverMode,
    pub(crate) agent_session_id: Option<Uuid>,
    /// An agent session id that is not a UUID (OpenCode's `ses_…`, ADR-0118 OS5c-1).
    pub(crate) agent_session_key: Option<String>,
    pub(crate) size: SandboxSize,
    pub(crate) image_channel: ImageChannel,
    pub(crate) keep_awake_until: Option<Timestamp>,
    pub(crate) private: bool,
    /// Every restricted class the thread's grants have carried, in [`DataClass::ALL`] order;
    /// never lowered (plan D5).
    pub(crate) classes: Vec<String>,
    pub(crate) source_principals: Option<Vec<Uuid>>,
    pub(crate) loop_run_ref: Option<String>,
    pub(crate) result: Option<String>,
    pub(crate) queue_entered_at: Option<Timestamp>,
    pub(crate) last_seq: i64,
    pub(crate) idle_since: Option<Timestamp>,
    pub(crate) last_activity_at: Option<Timestamp>,
    pub(crate) finished_at: Option<Timestamp>,
    /// The platform project the thread belongs to (ADR-0112); null only before the backfill,
    /// read as the first project.
    pub(crate) platform_project_id: Option<Uuid>,
    /// Pending approvals of the current generation, read in the same statement (TC2). Not a
    /// stored column: `update` never writes it.
    pub(crate) pending_approvals: u32,
    /// Whether the agent took the thread's first input (read-only: never written by [`save`];
    /// `service::mark_session_started` sets it). The ingest gate skips its statement once true.
    pub(crate) session_started: bool,
}

pub(crate) fn row_of(row: &PgRow) -> Result<ThreadRow, sqlx::Error> {
    Ok(ThreadRow {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        version: row.try_get("version")?,
        visibility: row.try_get("visibility")?,
        acl_principals: row.try_get("acl_principals")?,
        data_class: row.try_get("data_class")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
        created_by: row.try_get("created_by")?,
        updated_by: row.try_get("updated_by")?,
        archived_at: row.try_get("archived_at")?,
        deleted_at: row.try_get("deleted_at")?,
        kind: decode(row, "kind")?,
        title: row.try_get("title")?,
        goal: row.try_get("goal")?,
        owner_id: row.try_get("owner_id")?,
        status: decode(row, "status")?,
        waiting_reason: decode_opt(row, "waiting_reason")?,
        failure_class: decode_opt(row, "failure_class")?,
        failure_detail: row.try_get("failure_detail")?,
        agent: decode(row, "agent")?,
        model: row.try_get("model")?,
        autonomy: decode(row, "autonomy")?,
        effort: decode_opt(row, "effort")?,
        fast: row.try_get("fast")?,
        driver: decode(row, "driver")?,
        agent_session_id: row.try_get("agent_session_id")?,
        agent_session_key: row.try_get("agent_session_key")?,
        size: decode(row, "size")?,
        image_channel: decode(row, "image_channel")?,
        keep_awake_until: row.try_get("keep_awake_until")?,
        private: row.try_get("private")?,
        classes: row.try_get("classes")?,
        source_principals: row.try_get("source_principals")?,
        loop_run_ref: row.try_get("loop_run_ref")?,
        result: row.try_get("result")?,
        queue_entered_at: row.try_get("queue_entered_at")?,
        last_seq: row.try_get("last_seq")?,
        idle_since: row.try_get("idle_since")?,
        last_activity_at: row.try_get("last_activity_at")?,
        finished_at: row.try_get("finished_at")?,
        platform_project_id: row.try_get("platform_project_id")?,
        pending_approvals: u32::try_from(row.try_get::<i64, _>("pending_approvals")?)
            .unwrap_or(u32::MAX),
        session_started: row.try_get("session_started")?,
    })
}

impl ThreadRow {
    /// The key, `TH-12`.
    pub(crate) fn key(&self) -> String {
        format!("{PREFIX}-{}", self.number)
    }

    /// The stored ACL columns as a [`ThreadAcl`].
    pub(crate) fn acl(&self) -> Result<ThreadAcl, ThreadsError> {
        Ok(ThreadAcl {
            visibility: wrapt_authz::Visibility::parse(&self.visibility)
                .ok_or_else(|| unavailable("visibility"))?,
            principals: self.acl_principals.clone(),
            data_class: parse_class(self.data_class.as_deref())?,
            classes: self.class_set()?,
            project_id: self.platform_project_id,
        })
    }

    /// The thread's project, the first project when it has none yet.
    pub(crate) fn project(&self) -> Uuid {
        self.platform_project_id
            .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID)
    }

    /// The classes of the thread as [`DataClass`]es.
    pub(crate) fn class_set(&self) -> Result<Vec<DataClass>, ThreadsError> {
        self.classes
            .iter()
            .map(|c| c.parse::<DataClass>().map_err(unavailable))
            .collect()
    }

    /// Adds `new` to the thread's classes (they are never lowered), keeping the fixed order.
    /// Returns whether the set grew.
    pub(crate) fn raise_classes(&mut self, new: &[DataClass]) -> Result<bool, ThreadsError> {
        let mut set: DataClassSet = self.class_set()?.into_iter().collect();
        let before = set;
        for class in new {
            set.insert(*class);
        }
        self.classes = set.iter().map(|c| c.as_str().to_owned()).collect();
        Ok(set != before)
    }

    /// Recomputes the ACL columns from the members and the thread's own inputs; returns whether
    /// anything changed.
    pub(crate) fn recompute_acl(
        &mut self,
        members: &[Uuid],
        guests: &[Uuid],
        holders: &[Uuid],
        reaching: &[Uuid],
    ) -> Result<bool, ThreadsError> {
        let classes = self.class_set()?;
        let computed = compute(&AclInput {
            private: self.private,
            classes: &classes,
            source_principals: self.source_principals.as_deref(),
            members,
            guests,
            holders,
            reaching,
        });
        let visibility = computed.visibility.as_str().to_owned();
        let data_class = computed.data_class.map(|c| c.to_string());
        let changed = visibility != self.visibility
            || computed.principals != self.acl_principals
            || data_class != self.data_class;
        self.visibility = visibility;
        self.acl_principals = computed.principals;
        self.data_class = data_class;
        Ok(changed)
    }
}

/// A thread identified by canonical key or id.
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

/// Pushes the content-visibility predicate for `p` on the alias.
pub(crate) fn push_visible(
    q: &mut QueryBuilder<Postgres>,
    p: &Principal,
    alias: &str,
) -> Result<(), ThreadsError> {
    fragment::push(
        q,
        &visibility_predicate_in_project(
            p,
            alias,
            Visible::Content,
            ModuleTerm::Fixed(MODULE),
            ProjectTerm::own("platform_project_id", ProjectScope::PerProject),
        )
        .map_err(unavailable)?,
    );
    // Every class of the thread, per request (plan D5): the stored principals are a projection of
    // people and cannot see a narrowed token or a class lost a moment ago.
    if !p.is_system() {
        let effective: Vec<String> = wrapt_authz::effective_classes(p)
            .iter()
            .map(|c| c.as_str().to_owned())
            .collect();
        q.push(" AND ").push(alias).push(".classes <@ ");
        q.push_bind(effective).push("::text[]");
    }
    Ok(())
}

/// Reads a live thread the principal can see (content), optionally locking it. A missing,
/// deleted or invisible thread is `NotFound`, the same in every case.
pub(crate) async fn read(
    tx: &mut Tx,
    p: &Principal,
    which: Which,
    lock: bool,
) -> Result<ThreadRow, ThreadsError> {
    let mut q = QueryBuilder::<Postgres>::new(format!(
        "SELECT {COLUMNS} FROM threads.thread t WHERE t.deleted_at IS NULL AND "
    ));
    push_which(&mut q, which);
    q.push(" AND ");
    push_visible(&mut q, p, "t")?;
    if lock {
        q.push(" FOR UPDATE OF t");
    }
    let row = q
        .build()
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(ThreadsError::NotFound)?;
    row_of(&row).map_err(unavailable)
}

/// Reads a thread without a visibility check (jobs and internal callers acting as the system).
pub(crate) async fn read_system(
    tx: &mut Tx,
    which: Which,
    lock: bool,
) -> Result<ThreadRow, ThreadsError> {
    read(tx, &Principal::system(), which, lock).await
}

/// Bumps the version alone, for a change to what the thread's representation derives from
/// another of its tables: its pending approvals (`pending_approvals` and the pill). The event of
/// that change then carries a new version, so a client holding the thread re-reads it; realtime
/// skips a change at the version a client already has (ADR-0021). The row must be locked.
pub(crate) async fn advance_version(tx: &mut Tx, row: &mut ThreadRow) -> Result<(), ThreadsError> {
    row.version = row
        .version
        .next()
        .ok_or_else(|| unavailable("version exhausted"))?;
    sqlx::query("UPDATE threads.thread SET version = $2 WHERE id = $1")
        .bind(row.id)
        .bind(row.version)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok(())
}

/// Writes every mutable column of the row and bumps its version.
pub(crate) async fn save(tx: &mut Tx, cx: &Ctx, row: &mut ThreadRow) -> Result<(), ThreadsError> {
    row.version = row
        .version
        .next()
        .ok_or_else(|| unavailable("version exhausted"))?;
    row.updated_at = cx.now();
    row.updated_by = cx.actor().user_id().as_uuid();
    let via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
    sqlx::query(
        "UPDATE threads.thread SET version = $2, visibility = $3, acl_principals = $4,
            data_class = $5, updated_at = $6, updated_by = $7, updated_via = $8, title = $9,
            goal = $10, owner_id = $11, status = $12, waiting_reason = $13, failure_class = $14,
            failure_detail = $15, model = $16, autonomy = $17, driver = $18, keep_awake_until = $19,
            private = $20, classes = $21, source_principals = $22,
            result = $23, queue_entered_at = $24, idle_since = $25, last_activity_at = $26,
            finished_at = $27, effort = $28, fast = $29
         WHERE id = $1",
    )
    .bind(row.id)
    .bind(row.version)
    .bind(&row.visibility)
    .bind(&row.acl_principals)
    .bind(&row.data_class)
    .bind(row.updated_at)
    .bind(row.updated_by)
    .bind(via)
    .bind(&row.title)
    .bind(&row.goal)
    .bind(row.owner_id)
    .bind(row.status.as_str())
    .bind(
        row.waiting_reason
            .map(wrapt_threads_api::WaitingReason::as_str),
    )
    .bind(
        row.failure_class
            .map(wrapt_threads_api::FailureClass::as_str),
    )
    .bind(&row.failure_detail)
    .bind(&row.model)
    .bind(row.autonomy.as_str())
    .bind(row.driver.as_str())
    .bind(row.keep_awake_until)
    .bind(row.private)
    .bind(&row.classes)
    .bind(&row.source_principals)
    .bind(&row.result)
    .bind(row.queue_entered_at)
    .bind(row.idle_since)
    .bind(row.last_activity_at)
    .bind(row.finished_at)
    .bind(row.effort.map(Effort::as_str))
    .bind(row.fast)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{COLUMNS, LIST_COLUMNS};

    #[test]
    fn the_list_columns_leave_the_goal_out_and_keep_every_other_column() {
        assert!(COLUMNS.contains("t.goal"));
        assert!(!LIST_COLUMNS.contains("t.goal"), "{LIST_COLUMNS}");
        assert!(LIST_COLUMNS.contains("''::text AS goal"));
        let names = |s: &str| {
            s.split(',')
                .map(|c| {
                    c.trim()
                        .rsplit(' ')
                        .next()
                        .unwrap()
                        .trim_start_matches("t.")
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(names(COLUMNS), names(LIST_COLUMNS));
    }
}
