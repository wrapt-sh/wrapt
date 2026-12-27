//! The SQL of the Loops module. Reads that return content select it together with the Content
//! visibility predicate in one statement; writes lock the row with the predicate first (module
//! author guide §2).

use std::collections::HashMap;
use std::str::FromStr;

use serde_json::{Value, json};
use sqlx::postgres::PgRow;
use sqlx::{Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::{
    ModuleTerm, ProjectScope, ProjectTerm, Visible, visibility_predicate_in_project,
};
use wrapt_core::Version;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::Principal;
use wrapt_core::refs::HumanKey;
use wrapt_core::time::Timestamp;
use wrapt_db::{Tx, fragment};
use wrapt_loops_api::{
    Attribution, CatchUp, ConcurrencyDecl, LastRun, LimitsDecl, Loop, LoopAgent, LoopClass,
    LoopDefinition, LoopId, LoopStats, LoopStatus, LoopVersion, LoopVersionId, LoopsError, MODULE,
    OutputDecl, PREFIX, PauseCause, PauseInfo, RunStatus, StoredReads, TaskMode, TriggerDef,
    TriggerKind, VersionState, VersionSummary,
};

use crate::definition::Resolved;
use crate::service::unavailable;

/// The columns of [`LoopRow`], with the table alias `l`. The last three are computed in the
/// same statement.
pub(crate) const LOOP_COLS: &str = "l.id, l.number, l.version, l.visibility, l.acl_principals, \
    l.data_class, l.created_at, l.updated_at, l.created_by, l.updated_by, l.created_via, \
    l.updated_via, l.archived_at, l.deleted_at, l.name, l.owner_id, l.task_ref, l.status, \
    l.paused_reason, l.paused_cause, l.paused_at, l.pause_cancel_running, l.current_version_id, \
    l.draft_version_id, l.consecutive_failures, l.last_run_id, l.last_run_status, l.last_run_at, \
    l.schedule_generation, l.schedule_synced_generation, l.project_id, \
    (SELECT v.version FROM loops.loop_version v WHERE v.id = l.current_version_id) AS current_version_no, \
    (SELECT v.version FROM loops.loop_version v WHERE v.id = l.draft_version_id) AS draft_version_no, \
    (SELECT v.class FROM loops.loop_version v \
       WHERE v.id = COALESCE(l.draft_version_id, l.current_version_id)) AS newest_class";

/// A row of `loops.loop`.
#[derive(Debug, Clone)]
pub(crate) struct LoopRow {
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
    pub(crate) created_via: Value,
    pub(crate) updated_via: Value,
    pub(crate) archived_at: Option<Timestamp>,
    pub(crate) deleted_at: Option<Timestamp>,
    pub(crate) name: String,
    pub(crate) owner_id: Uuid,
    pub(crate) task_ref: Option<String>,
    pub(crate) status: String,
    pub(crate) paused_reason: Option<String>,
    pub(crate) paused_cause: Option<String>,
    pub(crate) paused_at: Option<Timestamp>,
    pub(crate) pause_cancel_running: bool,
    pub(crate) current_version_id: Option<Uuid>,
    pub(crate) draft_version_id: Option<Uuid>,
    pub(crate) consecutive_failures: i32,
    #[allow(dead_code)] // read by the run engine
    pub(crate) last_run_id: Option<Uuid>,
    pub(crate) last_run_status: Option<String>,
    pub(crate) last_run_at: Option<Timestamp>,
    pub(crate) schedule_generation: i64,
    #[allow(dead_code)] // read by the reconciler
    pub(crate) schedule_synced_generation: i64,
    /// The platform project (ADR-0112); null only before the backfill, read as the first project.
    pub(crate) project_id: Option<Uuid>,
    pub(crate) current_version_no: Option<i32>,
    pub(crate) draft_version_no: Option<i32>,
    pub(crate) newest_class: Option<String>,
}

/// Reads a [`LoopRow`] selected with [`LOOP_COLS`].
pub(crate) fn loop_row_of(row: &PgRow) -> Result<LoopRow, sqlx::Error> {
    Ok(LoopRow {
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
        created_via: row.try_get("created_via")?,
        updated_via: row.try_get("updated_via")?,
        archived_at: row.try_get("archived_at")?,
        deleted_at: row.try_get("deleted_at")?,
        name: row.try_get("name")?,
        owner_id: row.try_get("owner_id")?,
        task_ref: row.try_get("task_ref")?,
        status: row.try_get("status")?,
        paused_reason: row.try_get("paused_reason")?,
        paused_cause: row.try_get("paused_cause")?,
        paused_at: row.try_get("paused_at")?,
        pause_cancel_running: row.try_get("pause_cancel_running")?,
        current_version_id: row.try_get("current_version_id")?,
        draft_version_id: row.try_get("draft_version_id")?,
        consecutive_failures: row.try_get("consecutive_failures")?,
        last_run_id: row.try_get("last_run_id")?,
        last_run_status: row.try_get("last_run_status")?,
        last_run_at: row.try_get("last_run_at")?,
        schedule_generation: row.try_get("schedule_generation")?,
        schedule_synced_generation: row.try_get("schedule_synced_generation")?,
        project_id: row.try_get("project_id")?,
        current_version_no: row.try_get("current_version_no")?,
        draft_version_no: row.try_get("draft_version_no")?,
        newest_class: row.try_get("newest_class")?,
    })
}

fn bad(what: &str) -> LoopsError {
    unavailable(format!("a loop row has {what}"))
}

impl LoopRow {
    /// The key, `L-<number>`.
    pub(crate) fn key(&self) -> String {
        format!("{PREFIX}-{}", self.number)
    }

    pub(crate) fn status(&self) -> Result<LoopStatus, LoopsError> {
        LoopStatus::parse(&self.status).ok_or_else(|| bad("a bad status"))
    }

    pub(crate) fn pause_cause(&self) -> Result<Option<PauseCause>, LoopsError> {
        self.paused_cause
            .as_deref()
            .map(|c| PauseCause::parse(c).ok_or_else(|| bad("a bad pause cause")))
            .transpose()
    }

    /// The API representation of the row.
    pub(crate) fn into_loop(self) -> Result<Loop, LoopsError> {
        let key = self.key();
        let attribution = |user: Uuid, via: Value| -> Result<Attribution, LoopsError> {
            let via: Actor = serde_json::from_value(via).map_err(unavailable)?;
            Ok(Attribution {
                user_id: UserId::from_uuid(user),
                via,
            })
        };
        let status = self.status()?;
        let paused = match (status, self.pause_cause()?) {
            (LoopStatus::Paused, Some(cause)) => Some(PauseInfo {
                reason: self.paused_reason.clone(),
                cause,
                paused_at: self.paused_at,
                cancel_running: self.pause_cancel_running,
            }),
            _ => None,
        };
        let last_run = match (self.last_run_status.as_deref(), self.last_run_at) {
            (Some(s), Some(at)) => Some(LastRun {
                status: RunStatus::parse(s).ok_or_else(|| bad("a bad run status"))?,
                at,
            }),
            _ => None,
        };
        let class = self
            .newest_class
            .as_deref()
            .map(|c| LoopClass::parse(c).ok_or_else(|| bad("a bad class")))
            .transpose()?;
        let to_u32 = |n: Option<i32>| n.and_then(|n| u32::try_from(n).ok());
        Ok(Loop {
            id: LoopId::from_uuid(self.id),
            url: format!("/loops/{key}"),
            reference: key.clone(),
            created_by: attribution(self.created_by, self.created_via)?,
            updated_by: attribution(self.updated_by, self.updated_via)?,
            key,
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
            archived_at: self.archived_at,
            number: self.number,
            name: self.name,
            owner_id: UserId::from_uuid(self.owner_id),
            task_ref: self.task_ref,
            status,
            data_class: self.data_class,
            paused,
            current_version: to_u32(self.current_version_no),
            draft_version: to_u32(self.draft_version_no),
            class,
            consecutive_failures: u32::try_from(self.consecutive_failures).unwrap_or(0),
            last_run,
            project_id: Some(
                self.project_id
                    .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID),
            ),
        })
    }
}

/// A loop named by key or id; `None` from [`parse_key`] is a `404` before any query.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Which {
    Number(i64),
    Id(Uuid),
}

/// `L-12` written exactly as it prints, or a hyphenated UUID.
pub(crate) fn parse_key(key: &str) -> Option<Which> {
    if key.len() == 36 {
        return Uuid::parse_str(key).ok().map(Which::Id);
    }
    let parsed = HumanKey::from_str(key)
        .ok()
        .filter(|k| k.to_string() == key)?;
    if parsed.prefix().as_str() != PREFIX.as_str() {
        return None;
    }
    i64::try_from(parsed.number()).ok().map(Which::Number)
}

fn push_which(qb: &mut QueryBuilder<Postgres>, which: Which) {
    match which {
        Which::Number(n) => {
            qb.push("l.number = ").push_bind(n);
        }
        Which::Id(id) => {
            qb.push("l.id = ").push_bind(id);
        }
    }
}

/// Where the loop keeps its project (ADR-0112): one project per loop, no workspace-level rows.
pub(crate) const PROJECT_TERM: ProjectTerm<'static> =
    ProjectTerm::own("project_id", ProjectScope::PerProject);

pub(crate) fn push_visible(
    qb: &mut QueryBuilder<Postgres>,
    principal: &Principal,
) -> Result<(), LoopsError> {
    let predicate = visibility_predicate_in_project(
        principal,
        "l",
        Visible::Content,
        ModuleTerm::Fixed(MODULE),
        PROJECT_TERM,
    )
    .map_err(unavailable)?;
    fragment::push(qb, &predicate);
    Ok(())
}

async fn fetch_one(
    tx: &mut Tx,
    principal: &Principal,
    which: Which,
    lock: bool,
) -> Result<LoopRow, LoopsError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT {LOOP_COLS} FROM loops.loop l WHERE l.deleted_at IS NULL AND "
    ));
    push_which(&mut qb, which);
    qb.push(" AND ");
    push_visible(&mut qb, principal)?;
    if lock {
        qb.push(" FOR UPDATE OF l");
    }
    let row = qb
        .build()
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(LoopsError::NotFound)?;
    loop_row_of(&row).map_err(unavailable)
}

/// The one statement that reads a live loop's content together with the Content predicate.
pub(crate) async fn read(
    tx: &mut Tx,
    principal: &Principal,
    which: Which,
) -> Result<LoopRow, LoopsError> {
    fetch_one(tx, principal, which, false).await
}

/// Locks the live loop `which` names when `principal` can read it and returns its row.
pub(crate) async fn lock(
    tx: &mut Tx,
    principal: &Principal,
    which: Which,
) -> Result<LoopRow, LoopsError> {
    fetch_one(tx, principal, which, true).await
}

/// A row of the caller's own transaction by id, whatever its state.
pub(crate) async fn reload(tx: &mut Tx, id: Uuid) -> Result<LoopRow, LoopsError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {LOOP_COLS} FROM loops.loop l WHERE l.id = $1"
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    loop_row_of(&row).map_err(unavailable)
}

/// Who changed a row, when, and through which actor.
#[derive(Debug, Clone)]
pub(crate) struct Stamp {
    pub(crate) at: Timestamp,
    pub(crate) by: Uuid,
    pub(crate) via: Value,
}

/// A new loop row.
pub(crate) struct NewLoop<'a> {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) name: &'a str,
    pub(crate) owner_id: Uuid,
    pub(crate) task_ref: Option<&'a str>,
    pub(crate) data_class: Option<&'a str>,
    pub(crate) draft_version_id: Uuid,
    /// The loop's platform project.
    pub(crate) project_id: Uuid,
}

pub(crate) async fn insert_loop(
    tx: &mut Tx,
    n: &NewLoop<'_>,
    stamp: &Stamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO loops.loop
            (id, number, name, owner_id, task_ref, data_class, draft_version_id, created_at,
             updated_at, created_by, updated_by, created_via, updated_via, project_id)
         VALUES ($1, $2, $3, $4, $5, $6, $10, $7, $7, $8, $8, $9, $9, $11)",
    )
    .bind(n.id)
    .bind(n.number)
    .bind(n.name)
    .bind(n.owner_id)
    .bind(n.task_ref)
    .bind(n.data_class)
    .bind(stamp.at)
    .bind(stamp.by)
    .bind(&stamp.via)
    .bind(n.draft_version_id)
    .bind(n.project_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The loop a user's earlier request key made, with the hash of that request.
pub(crate) async fn loop_by_request_key(
    tx: &mut Tx,
    user: Uuid,
    request_key: &str,
) -> Result<Option<(Uuid, Option<Vec<u8>>)>, sqlx::Error> {
    sqlx::query_as::<_, (Uuid, Option<Vec<u8>>)>(
        "SELECT id, request_hash FROM loops.loop WHERE created_by = $1 AND request_key = $2",
    )
    .bind(user)
    .bind(request_key)
    .fetch_optional(&mut **tx)
    .await
}

/// Records the request key of a just-inserted loop. A concurrent request with the same key
/// loses on the unique index (`23505`).
pub(crate) async fn set_request_key(
    tx: &mut Tx,
    id: Uuid,
    request_key: &str,
    request_hash: &[u8],
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE loops.loop SET request_key = $2, request_hash = $3 WHERE id = $1")
        .bind(id)
        .bind(request_key)
        .bind(request_hash)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// What an update of a locked loop row changes. The version, `updated_*` columns are always set.
#[derive(Debug, Default)]
pub(crate) struct LoopSet {
    pub(crate) name: Option<String>,
    pub(crate) owner_id: Option<Uuid>,
    pub(crate) task_ref: Option<Option<String>>,
    pub(crate) status: Option<LoopStatus>,
    /// `Some(None)` clears the pause columns.
    pub(crate) pause: Option<Option<PauseSet>>,
    pub(crate) current_version_id: Option<Option<Uuid>>,
    pub(crate) draft_version_id: Option<Option<Uuid>>,
    pub(crate) data_class: Option<Option<String>>,
    pub(crate) archived_at: Option<Timestamp>,
    pub(crate) consecutive_failures: Option<i32>,
    /// Bump `schedule_generation` (the schedules must be re-synced).
    pub(crate) bump_generation: bool,
}

/// The pause columns.
#[derive(Debug)]
pub(crate) struct PauseSet {
    pub(crate) reason: Option<String>,
    pub(crate) cause: PauseCause,
    pub(crate) at: Timestamp,
    pub(crate) cancel_running: bool,
}

/// Applies `set` to the locked loop `id` and bumps its version.
pub(crate) async fn update_loop(
    tx: &mut Tx,
    id: Uuid,
    set: &LoopSet,
    stamp: &Stamp,
) -> Result<(), sqlx::Error> {
    let mut qb = QueryBuilder::<Postgres>::new("UPDATE loops.loop SET version = version + 1, ");
    qb.push("updated_at = ").push_bind(stamp.at);
    qb.push(", updated_by = ").push_bind(stamp.by);
    qb.push(", updated_via = ").push_bind(stamp.via.clone());
    if let Some(v) = &set.name {
        qb.push(", name = ").push_bind(v.clone());
    }
    if let Some(v) = set.owner_id {
        qb.push(", owner_id = ").push_bind(v);
    }
    if let Some(v) = &set.task_ref {
        qb.push(", task_ref = ").push_bind(v.clone());
    }
    if let Some(v) = set.status {
        qb.push(", status = ").push_bind(v.as_str());
    }
    match &set.pause {
        Some(Some(p)) => {
            qb.push(", paused_reason = ").push_bind(p.reason.clone());
            qb.push(", paused_cause = ").push_bind(p.cause.as_str());
            qb.push(", paused_at = ").push_bind(p.at);
            qb.push(", pause_cancel_running = ")
                .push_bind(p.cancel_running);
        }
        Some(None) => {
            qb.push(
                ", paused_reason = NULL, paused_cause = NULL, paused_at = NULL, \
                 pause_cancel_running = false",
            );
        }
        None => {}
    }
    if let Some(v) = set.current_version_id {
        qb.push(", current_version_id = ").push_bind(v);
    }
    if let Some(v) = set.draft_version_id {
        qb.push(", draft_version_id = ").push_bind(v);
    }
    if let Some(v) = &set.data_class {
        qb.push(", data_class = ").push_bind(v.clone());
    }
    if let Some(v) = set.archived_at {
        qb.push(", archived_at = ").push_bind(v);
    }
    if let Some(v) = set.consecutive_failures {
        qb.push(", consecutive_failures = ").push_bind(v);
    }
    if set.bump_generation {
        qb.push(", schedule_generation = schedule_generation + 1");
    }
    qb.push(" WHERE id = ").push_bind(id);
    qb.build().execute(&mut **tx).await?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Versions
// ---------------------------------------------------------------------------------------------

const VERSION_COLS: &str = "v.id, v.loop_id, v.version, v.state, v.instructions, v.class, \
    v.template, v.agent, v.model, v.effort, v.inputs, v.reads, v.writes, v.allowed_tools, \
    v.policies, v.task_mode, v.outbound, v.output, v.limits, v.concurrency, v.alert_recipients, \
    v.machine, v.skills, v.created_at, v.created_by, v.published_at, v.published_by";

/// The columns the version history reads: no definition text, inputs, policies or outbound.
const VERSION_SUMMARY_COLS: &str =
    "v.version, v.state, v.class, v.template, v.created_at, v.published_at";

/// The slim row of the version history.
#[derive(Debug, Clone)]
pub(crate) struct VersionSummaryRow {
    version: i32,
    state: String,
    class: String,
    template: Option<String>,
    created_at: Timestamp,
    published_at: Option<Timestamp>,
}

impl VersionSummaryRow {
    pub(crate) fn summary(&self) -> Result<VersionSummary, LoopsError> {
        Ok(VersionSummary {
            version: u32::try_from(self.version).unwrap_or(0),
            state: VersionState::parse(&self.state).ok_or_else(|| bad("a bad version state"))?,
            class: LoopClass::parse(&self.class).ok_or_else(|| bad("a bad class"))?,
            template: self.template.clone(),
            created_at: self.created_at,
            published_at: self.published_at,
        })
    }
}

/// A row of `loops.loop_version`.
#[derive(Debug, Clone)]
pub(crate) struct VersionRow {
    pub(crate) id: Uuid,
    #[allow(dead_code)] // read by the run engine
    pub(crate) loop_id: Uuid,
    pub(crate) version: i32,
    pub(crate) state: String,
    pub(crate) instructions: String,
    pub(crate) class: String,
    pub(crate) template: Option<String>,
    pub(crate) agent: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) effort: Option<String>,
    pub(crate) inputs: Value,
    pub(crate) reads: Value,
    pub(crate) writes: Vec<String>,
    pub(crate) allowed_tools: Vec<String>,
    pub(crate) policies: Value,
    pub(crate) task_mode: String,
    pub(crate) outbound: Value,
    pub(crate) output: Value,
    pub(crate) limits: Value,
    pub(crate) concurrency: Value,
    pub(crate) alert_recipients: Vec<Uuid>,
    pub(crate) machine: Value,
    pub(crate) skills: Vec<String>,
    pub(crate) created_at: Timestamp,
    pub(crate) created_by: Uuid,
    pub(crate) published_at: Option<Timestamp>,
    pub(crate) published_by: Option<Uuid>,
}

fn version_row_of(row: &PgRow) -> Result<VersionRow, sqlx::Error> {
    Ok(VersionRow {
        id: row.try_get("id")?,
        loop_id: row.try_get("loop_id")?,
        version: row.try_get("version")?,
        state: row.try_get("state")?,
        instructions: row.try_get("instructions")?,
        class: row.try_get("class")?,
        template: row.try_get("template")?,
        agent: row.try_get("agent")?,
        model: row.try_get("model")?,
        effort: row.try_get("effort")?,
        inputs: row.try_get("inputs")?,
        reads: row.try_get("reads")?,
        writes: row.try_get("writes")?,
        allowed_tools: row.try_get("allowed_tools")?,
        policies: row.try_get("policies")?,
        task_mode: row.try_get("task_mode")?,
        outbound: row.try_get("outbound")?,
        output: row.try_get("output")?,
        limits: row.try_get("limits")?,
        concurrency: row.try_get("concurrency")?,
        alert_recipients: row.try_get("alert_recipients")?,
        machine: row.try_get("machine")?,
        skills: row.try_get("skills")?,
        created_at: row.try_get("created_at")?,
        created_by: row.try_get("created_by")?,
        published_at: row.try_get("published_at")?,
        published_by: row.try_get("published_by")?,
    })
}

/// A trigger row.
#[derive(Debug, Clone)]
pub(crate) struct TriggerRow {
    #[allow(dead_code)] // read by the run engine
    pub(crate) id: Uuid,
    pub(crate) kind: String,
    pub(crate) cron: Option<String>,
    pub(crate) timezone: Option<String>,
    pub(crate) catch_up: String,
    pub(crate) precondition: Option<String>,
    pub(crate) event_types: Vec<String>,
    pub(crate) event_filter: Value,
}

impl TriggerRow {
    pub(crate) fn def(&self) -> Result<TriggerDef, LoopsError> {
        let kind = TriggerKind::parse(&self.kind).ok_or_else(|| bad("a bad trigger kind"))?;
        Ok(TriggerDef {
            kind,
            cron: self.cron.clone(),
            timezone: self.timezone.clone(),
            catch_up: (kind == TriggerKind::Cron)
                .then(|| CatchUp::parse(&self.catch_up).ok_or_else(|| bad("a bad catch-up")))
                .transpose()?,
            precondition: self.precondition.clone(),
            event_types: self.event_types.clone(),
            event_filter: serde_json::from_value(self.event_filter.clone())
                .map_err(|_| bad("a bad event filter"))?,
        })
    }
}

fn from_json<T: serde::de::DeserializeOwned>(v: &Value, what: &str) -> Result<T, LoopsError> {
    serde_json::from_value(v.clone()).map_err(|_| bad(what))
}

impl VersionRow {
    pub(crate) fn state(&self) -> Result<VersionState, LoopsError> {
        VersionState::parse(&self.state).ok_or_else(|| bad("a bad version state"))
    }

    pub(crate) fn class(&self) -> Result<LoopClass, LoopsError> {
        LoopClass::parse(&self.class).ok_or_else(|| bad("a bad class"))
    }

    pub(crate) fn number(&self) -> u32 {
        u32::try_from(self.version).unwrap_or(0)
    }

    /// The stored definition, rebuilt.
    pub(crate) fn definition(&self, triggers: &[TriggerRow]) -> Result<LoopDefinition, LoopsError> {
        let agent = self
            .agent
            .as_deref()
            .map(|a| LoopAgent::parse(a).ok_or_else(|| bad("a bad agent")))
            .transpose()?;
        let inputs = match &self.inputs {
            Value::Object(o) => o.clone(),
            _ => serde_json::Map::new(),
        };
        let outbound = match &self.outbound {
            Value::Array(a) => a.clone(),
            _ => Vec::new(),
        };
        let machine = (!self.machine.is_null()).then(|| self.machine.clone());
        Ok(LoopDefinition {
            instructions: self.instructions.clone(),
            class: Some(self.class()?),
            template: self.template.clone(),
            agent,
            model: self.model.clone(),
            effort: self.effort.clone(),
            inputs,
            triggers: triggers
                .iter()
                .map(TriggerRow::def)
                .collect::<Result<_, _>>()?,
            reads: from_json::<StoredReads>(&self.reads, "bad reads")?.into(),
            writes: self.writes.clone(),
            output: from_json::<OutputDecl>(&self.output, "bad output")?,
            task_mode: Some(
                TaskMode::parse(&self.task_mode).ok_or_else(|| bad("a bad task mode"))?,
            ),
            outbound,
            limits: from_json::<LimitsDecl>(&self.limits, "bad limits")?,
            concurrency: Some(from_json::<ConcurrencyDecl>(
                &self.concurrency,
                "bad concurrency",
            )?),
            alert_recipients: self
                .alert_recipients
                .iter()
                .copied()
                .map(UserId::from_uuid)
                .collect(),
            machine,
            skills: self.skills.clone(),
        })
    }

    /// The stored version as a [`Resolved`] (nothing is recomputed: the tool list and policies
    /// are frozen with the version).
    pub(crate) fn resolved(&self, triggers: &[TriggerRow]) -> Result<Resolved, LoopsError> {
        let definition = self.definition(triggers)?;
        Ok(Resolved {
            class: self.class()?,
            template: self.template.clone(),
            allowed_tools: self.allowed_tools.clone(),
            policies: self.policies.clone(),
            data_class: None,
            definition,
        })
    }

    pub(crate) fn into_dto(
        self,
        loop_key: &str,
        triggers: &[TriggerRow],
    ) -> Result<LoopVersion, LoopsError> {
        Ok(LoopVersion {
            id: LoopVersionId::from_uuid(self.id),
            loop_key: loop_key.to_owned(),
            version: self.number(),
            state: self.state()?,
            definition: self.definition(triggers)?,
            allowed_tools: self.allowed_tools,
            policies: self.policies,
            created_at: self.created_at,
            created_by: UserId::from_uuid(self.created_by),
            published_at: self.published_at,
            published_by: self.published_by.map(UserId::from_uuid),
        })
    }
}

pub(crate) async fn version_by_id(tx: &mut Tx, id: Uuid) -> Result<VersionRow, LoopsError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {VERSION_COLS} FROM loops.loop_version v WHERE v.id = $1"
    )))
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    version_row_of(&row).map_err(unavailable)
}

pub(crate) async fn version_by_number(
    tx: &mut Tx,
    loop_id: Uuid,
    number: i32,
) -> Result<VersionRow, LoopsError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {VERSION_COLS} FROM loops.loop_version v WHERE v.loop_id = $1 AND v.version = $2"
    )))
    .bind(loop_id)
    .bind(number)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    .ok_or(LoopsError::NotFound)?;
    version_row_of(&row).map_err(unavailable)
}

pub(crate) async fn versions_of(
    tx: &mut Tx,
    loop_id: Uuid,
) -> Result<Vec<VersionSummaryRow>, LoopsError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {VERSION_SUMMARY_COLS} FROM loops.loop_version v WHERE v.loop_id = $1 ORDER BY v.version DESC"
    )))
    .bind(loop_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok(VersionSummaryRow {
                version: r.try_get("version")?,
                state: r.try_get("state")?,
                class: r.try_get("class")?,
                template: r.try_get("template")?,
                created_at: r.try_get("created_at")?,
                published_at: r.try_get("published_at")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(unavailable)
}

pub(crate) async fn triggers_of(
    tx: &mut Tx,
    version_id: Uuid,
) -> Result<Vec<TriggerRow>, LoopsError> {
    let rows = sqlx::query(
        "SELECT id, kind, cron, timezone, catch_up, precondition, event_types, event_filter
         FROM loops.trigger WHERE loop_version_id = $1 ORDER BY id",
    )
    .bind(version_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok(TriggerRow {
                id: r.try_get("id")?,
                kind: r.try_get("kind")?,
                cron: r.try_get("cron")?,
                timezone: r.try_get("timezone")?,
                catch_up: r.try_get("catch_up")?,
                precondition: r.try_get("precondition")?,
                event_types: r.try_get("event_types")?,
                event_filter: r.try_get("event_filter")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(unavailable)
}

/// The next free version number of a loop.
pub(crate) async fn next_version_number(tx: &mut Tx, loop_id: Uuid) -> Result<i32, LoopsError> {
    let max: Option<i32> =
        sqlx::query_scalar("SELECT max(version) FROM loops.loop_version WHERE loop_id = $1")
            .bind(loop_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
    Ok(max.unwrap_or(0) + 1)
}

/// Inserts a version row and its trigger rows.
pub(crate) async fn insert_version(
    tx: &mut Tx,
    id: Uuid,
    loop_id: Uuid,
    number: i32,
    state: VersionState,
    r: &Resolved,
    stamp: &Stamp,
) -> Result<Vec<Uuid>, sqlx::Error> {
    let d = &r.definition;
    let reads = serde_json::to_value(&d.reads).unwrap_or(Value::Null);
    let output = serde_json::to_value(&d.output).unwrap_or(Value::Null);
    let limits = serde_json::to_value(d.limits).unwrap_or(Value::Null);
    let concurrency = serde_json::to_value(d.concurrency).unwrap_or(Value::Null);
    let retry = json!({"max_retries": 3, "backoff_minutes": [1, 4, 15]});
    let recipients: Vec<Uuid> = d.alert_recipients.iter().map(UserId::as_uuid).collect();
    sqlx::query(
        "INSERT INTO loops.loop_version
            (id, loop_id, version, state, instructions, class, template, agent, model, effort,
             inputs, reads, writes, allowed_tools, policies, task_mode, outbound, output, limits,
             concurrency, retry, alert_recipients, machine, skills, created_at, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18,
                 $19, $20, $21, $22, $23, $24, $25, $26)",
    )
    .bind(id)
    .bind(loop_id)
    .bind(number)
    .bind(state.as_str())
    .bind(&d.instructions)
    .bind(r.class.as_str())
    .bind(&r.template)
    .bind(d.agent.map(LoopAgent::as_str))
    .bind(&d.model)
    .bind(&d.effort)
    .bind(Value::Object(d.inputs.clone()))
    .bind(reads)
    .bind(&d.writes)
    .bind(&r.allowed_tools)
    .bind(&r.policies)
    .bind(d.task_mode.map_or("suggest", TaskMode::as_str))
    .bind(Value::Array(d.outbound.clone()))
    .bind(output)
    .bind(limits)
    .bind(concurrency)
    .bind(retry)
    .bind(recipients)
    .bind(d.machine.clone().unwrap_or(Value::Null))
    .bind(&d.skills)
    .bind(stamp.at)
    .bind(stamp.by)
    .execute(&mut **tx)
    .await?;
    let mut ids = Vec::new();
    for t in &d.triggers {
        let tid = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO loops.trigger (id, loop_version_id, kind, cron, timezone, catch_up, precondition,
                                        event_types, event_filter)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(tid)
        .bind(id)
        .bind(t.kind.as_str())
        .bind(&t.cron)
        .bind(&t.timezone)
        .bind(t.catch_up.unwrap_or(CatchUp::None).as_str())
        .bind(&t.precondition)
        .bind(&t.event_types)
        .bind(serde_json::to_value(&t.event_filter).unwrap_or(Value::Null))
        .execute(&mut **tx)
        .await?;
        ids.push(tid);
    }
    Ok(ids)
}

/// Deletes a (draft) version and its triggers.
pub(crate) async fn delete_version(tx: &mut Tx, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM loops.trigger WHERE loop_version_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM loops.loop_version WHERE id = $1 AND state = 'draft'")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Whether any run is pinned to the version.
pub(crate) async fn version_has_runs(tx: &mut Tx, id: Uuid) -> Result<bool, LoopsError> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM loops.run WHERE loop_version_id = $1)")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)
}

pub(crate) async fn mark_published(
    tx: &mut Tx,
    id: Uuid,
    stamp: &Stamp,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE loops.loop_version SET state = 'published', published_at = $2, published_by = $3
         WHERE id = $1",
    )
    .bind(id)
    .bind(stamp.at)
    .bind(stamp.by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn mark_superseded(tx: &mut Tx, id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE loops.loop_version SET state = 'superseded' WHERE id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The runs the 7-day figures count, with the table alias `r`: normal (not test) runs that were
/// not skipped and have started. The caller adds `r.started_at >= now - 7 days`.
pub(crate) const STATS_RUNS: &str =
    "r.mode = 'normal' AND r.status <> 'skipped' AND r.started_at IS NOT NULL";

/// A token count of a `usage` key: the number, or 0 when the key is missing or not a number.
const TOKENS: &str = "CASE WHEN jsonb_typeof(r.usage -> 'input_tokens') = 'number' \
        THEN floor((r.usage ->> 'input_tokens')::numeric) ELSE 0 END \
    + CASE WHEN jsonb_typeof(r.usage -> 'output_tokens') = 'number' \
        THEN floor((r.usage ->> 'output_tokens')::numeric) ELSE 0 END";

/// The 7-day run figures of one loop in one aggregate statement (AG7b D2).
pub(crate) async fn stats_of(
    tx: &mut Tx,
    loop_id: Uuid,
    now: Timestamp,
) -> Result<LoopStats, LoopsError> {
    let sql = format!(
        "SELECT count(*) AS runs, \
         count(*) FILTER (WHERE r.status IN ('succeeded','needs_review','failed','timed_out','cancelled')) AS finished, \
         count(*) FILTER (WHERE r.status IN ('succeeded','needs_review')) AS succeeded, \
         round((percentile_cont(0.5) WITHIN GROUP (ORDER BY extract(epoch FROM r.finished_at - r.started_at) * 1000) \
            FILTER (WHERE r.status IN ('succeeded','needs_review','failed','timed_out','cancelled') \
                    AND r.finished_at IS NOT NULL))::numeric, 0)::bigint AS median_ms, \
         COALESCE(sum({TOKENS}), 0)::bigint AS tokens \
         FROM loops.run r WHERE r.loop_id = $1 AND {STATS_RUNS} \
         AND r.started_at >= $2::timestamptz - interval '7 days'"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(loop_id)
        .bind(now)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
    let n = |c: &str| -> Result<u32, LoopsError> {
        let v: i64 = row.try_get(c).map_err(unavailable)?;
        Ok(u32::try_from(v).unwrap_or(u32::MAX))
    };
    let median: Option<i64> = row.try_get("median_ms").map_err(unavailable)?;
    let tokens: i64 = row.try_get("tokens").map_err(unavailable)?;
    Ok(LoopStats {
        runs: n("runs")?,
        finished: n("finished")?,
        succeeded: n("succeeded")?,
        median_duration_ms: median.map(|m| u64::try_from(m).unwrap_or(0)),
        tokens: u64::try_from(tokens).unwrap_or(0),
    })
}

/// The trigger lines of the loops in `ids`, in trigger order.
pub(crate) async fn trigger_lines(
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<(String, Option<String>)>>, LoopsError> {
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT l.id AS loop_id, t.cron, t.timezone FROM loops.loop l \
         JOIN loops.trigger t ON t.loop_version_id = COALESCE(l.current_version_id, l.draft_version_id) \
         WHERE t.kind = 'cron' AND l.deleted_at IS NULL AND l.id = ANY(",
    );
    qb.push_bind(ids.to_vec()).push(") AND ");
    push_visible(&mut qb, principal)?;
    qb.push(" ORDER BY t.id");
    let rows = qb.build().fetch_all(&mut **tx).await.map_err(unavailable)?;
    let mut out: HashMap<Uuid, Vec<(String, Option<String>)>> = HashMap::new();
    for row in rows {
        let (id, cron, zone): (Uuid, Option<String>, Option<String>) = (
            row.try_get("loop_id").map_err(unavailable)?,
            row.try_get("cron").map_err(unavailable)?,
            row.try_get("timezone").map_err(unavailable)?,
        );
        if let Some(cron) = cron {
            out.entry(id).or_default().push((cron, zone));
        }
    }
    Ok(out)
}

/// The count of `pending` outputs per loop in `ids`.
pub(crate) async fn pending_counts(
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, u32>, LoopsError> {
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT l.id AS loop_id, count(*) AS n FROM loops.loop l \
         JOIN loops.run r ON r.loop_id = l.id JOIN loops.output o ON o.run_id = r.id \
         WHERE o.state = 'pending' AND l.deleted_at IS NULL AND l.id = ANY(",
    );
    qb.push_bind(ids.to_vec()).push(") AND ");
    push_visible(&mut qb, principal)?;
    qb.push(" GROUP BY l.id");
    let rows = qb.build().fetch_all(&mut **tx).await.map_err(unavailable)?;
    let mut out = HashMap::new();
    for row in rows {
        let id: Uuid = row.try_get("loop_id").map_err(unavailable)?;
        let n: i64 = row.try_get("n").map_err(unavailable)?;
        out.insert(id, u32::try_from(n).unwrap_or(u32::MAX));
    }
    Ok(out)
}

/// The count of normal runs started in the 7 days before `now`, per loop in `ids`.
pub(crate) async fn runs_7d_counts(
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
    now: Timestamp,
) -> Result<HashMap<Uuid, u32>, LoopsError> {
    let mut qb = QueryBuilder::<Postgres>::new(format!(
        "SELECT l.id AS loop_id, count(*) AS n FROM loops.loop l \
         JOIN loops.run r ON r.loop_id = l.id \
         WHERE {STATS_RUNS} AND l.deleted_at IS NULL AND r.started_at >= "
    ));
    qb.push_bind(now)
        .push("::timestamptz - interval '7 days' AND l.id = ANY(")
        .push_bind(ids.to_vec())
        .push(") AND ");
    push_visible(&mut qb, principal)?;
    qb.push(" GROUP BY l.id");
    let rows = qb.build().fetch_all(&mut **tx).await.map_err(unavailable)?;
    let mut out = HashMap::new();
    for row in rows {
        let id: Uuid = row.try_get("loop_id").map_err(unavailable)?;
        let n: i64 = row.try_get("n").map_err(unavailable)?;
        out.insert(id, u32::try_from(n).unwrap_or(u32::MAX));
    }
    Ok(out)
}

/// The newest run in progress (queued or running) per loop in `ids`, as its ref `L-3/run-42`.
pub(crate) async fn running_runs(
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, String>, LoopsError> {
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT DISTINCT ON (l.id) l.id AS loop_id, 'L-' || l.number || '/run-' || r.number AS run_ref \
         FROM loops.loop l JOIN loops.run r ON r.loop_id = l.id \
         WHERE r.status IN ('queued', 'running') AND l.deleted_at IS NULL AND l.id = ANY(",
    );
    qb.push_bind(ids.to_vec()).push(") AND ");
    push_visible(&mut qb, principal)?;
    qb.push(" ORDER BY l.id, COALESCE(r.started_at, r.queued_at) DESC, r.number DESC");
    let rows = qb.build().fetch_all(&mut **tx).await.map_err(unavailable)?;
    let mut out = HashMap::new();
    for row in rows {
        let id: Uuid = row.try_get("loop_id").map_err(unavailable)?;
        let run_ref: String = row.try_get("run_ref").map_err(unavailable)?;
        out.insert(id, run_ref);
    }
    Ok(out)
}

/// The per-row data of the grouped list, for one page of loops.
pub(crate) struct ListExtras {
    /// Cron triggers per loop: `(cron, timezone)` in trigger order.
    pub(crate) triggers: HashMap<Uuid, Vec<(String, Option<String>)>>,
    /// Pending outputs per loop.
    pub(crate) pending: HashMap<Uuid, u32>,
    /// Normal runs in the last 7 days per loop.
    pub(crate) runs_7d: HashMap<Uuid, u32>,
    /// The newest run in progress per loop, as its ref.
    pub(crate) running: HashMap<Uuid, String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_history_selects_six_narrow_columns() {
        let cols = VERSION_SUMMARY_COLS;
        for wide in ["instructions", "inputs", "policies", "outbound"] {
            assert!(!cols.contains(wide), "{wide}: {cols}");
        }
        let names: Vec<_> = cols.split(',').map(str::trim).collect();
        assert_eq!(
            names,
            [
                "v.version",
                "v.state",
                "v.class",
                "v.template",
                "v.created_at",
                "v.published_at"
            ]
        );
    }

    #[test]
    fn keys_parse_exactly_as_they_print() {
        assert!(matches!(parse_key("L-12"), Some(Which::Number(12))));
        assert!(matches!(
            parse_key("019a0000-0000-7000-8000-000000000001"),
            Some(Which::Id(_))
        ));
        for bad in [
            "L-012",
            "l-12",
            "T-12",
            "L-",
            "L-1/run-2",
            " L-1",
            "L-12 ",
            "12",
            "",
        ] {
            assert!(parse_key(bad).is_none(), "{bad:?}");
        }
    }
}
