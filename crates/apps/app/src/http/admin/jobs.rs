//! System page: metadata-only jobs, queues and durable workflows.
use axum::extract::{Path, RawQuery, State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::page::Page;
use wrapt_core::{ErrorCode, Problem, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_http::{ApiError, Ctx, Json};
use wrapt_jobs::{
    JobFilter, JobId, JobRow, JobState, Jobs, JobsError, LateJobs, RunFilter, RunId, RunRow,
    RunState, SCHEMA, WorkflowCancel,
};
#[derive(Clone)]
struct Deps {
    db: Db,
    jobs: LateJobs,
}
impl Deps {
    fn jobs(&self) -> Result<Jobs, ApiError> {
        self.jobs
            .get()
            .ok_or_else(|| ApiError::from_code(ErrorCode::ServiceUnavailable))
    }
}
pub(super) fn routes(db: Db, jobs: LateJobs) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Deps>::new()
        .routes(routes!(admin_jobs_list))
        .routes(routes!(admin_jobs_get))
        .routes(routes!(admin_jobs_retry))
        .routes(routes!(admin_jobs_cancel))
        .routes(routes!(admin_queues_list))
        .routes(routes!(admin_queues_pause))
        .routes(routes!(admin_queues_resume))
        .routes(routes!(admin_workflows_list))
        .routes(routes!(admin_workflows_get))
        .routes(routes!(admin_workflows_cancel));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(Deps { db, jobs })
}
#[derive(Serialize, ToSchema)]
struct OperationActor {
    #[serde(rename = "type")]
    actor_type: String,
    #[schema(required = true)]
    user_id: Option<Uuid>,
    #[schema(required = true)]
    agent_ref: Option<String>,
}
impl From<Value> for OperationActor {
    fn from(v: Value) -> Self {
        Self {
            actor_type: v["type"].as_str().unwrap_or("system").into(),
            user_id: v["user_id"].as_str().and_then(|s| s.parse().ok()),
            agent_ref: v
                .pointer("/agent/ref")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
    }
}
#[derive(Serialize, ToSchema)]
struct JobAttempt {
    attempt: i64,
    #[schema(required = true)]
    at: Option<Timestamp>,
    #[schema(required = true)]
    code: Option<String>,
}
#[derive(Serialize, ToSchema)]
struct Job {
    id: Uuid,
    kind: String,
    queue: String,
    state: String,
    priority: i16,
    attempt: i64,
    max_attempts: i64,
    scheduled_at: Timestamp,
    /// This queue does not persist an attempt start time.
    #[schema(required = true)]
    attempted_at: Option<Timestamp>,
    #[schema(required = true)]
    finished_at: Option<Timestamp>,
    created_at: Timestamp,
    actor: OperationActor,
    correlation_id: Uuid,
    #[schema(required = true)]
    ordering_key: Option<String>,
    #[schema(required = true)]
    progress_pct: Option<f64>,
    args_keys: Vec<String>,
    errors: Vec<JobAttempt>,
}
impl From<JobRow> for Job {
    fn from(r: JobRow) -> Self {
        Self {
            id: r.id.as_uuid(),
            kind: r.kind,
            queue: r.queue,
            state: r.state.as_str().into(),
            priority: r.priority,
            attempt: r.attempt,
            max_attempts: r.max_attempts,
            scheduled_at: r.run_at,
            attempted_at: None,
            finished_at: r.finished_at,
            created_at: r.created_at,
            actor: r.actor.into(),
            correlation_id: r.correlation_id.as_uuid(),
            ordering_key: r.ordering_key,
            progress_pct: r.progress.as_ref().and_then(|v| v["pct"].as_f64()),
            args_keys: r
                .args
                .as_object()
                .map(|o| o.keys().cloned().collect())
                .unwrap_or_default(),
            errors: r
                .errors
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    Some(JobAttempt {
                        attempt: e["attempt"].as_i64()?,
                        at: e["at"].as_str().and_then(|s| s.parse().ok()),
                        code: e["code"].as_str().map(str::to_owned),
                    })
                })
                .collect(),
        }
    }
}
#[derive(Serialize, ToSchema)]
struct QueueStatus {
    name: String,
    max_concurrency: u32,
    paused: bool,
    available: i64,
    running: i64,
    retryable: i64,
    #[schema(required = true)]
    oldest_available_at: Option<Timestamp>,
}
#[derive(Serialize, ToSchema)]
struct Queues {
    items: Vec<QueueStatus>,
}
#[derive(Serialize, ToSchema)]
struct WorkflowRun {
    id: Uuid,
    kind: String,
    state: String,
    #[schema(required = true)]
    subject_ref: Option<String>,
    #[schema(required = true)]
    current_step: Option<String>,
    started_at: Timestamp,
    updated_at: Timestamp,
    #[schema(required = true)]
    finished_at: Option<Timestamp>,
    actor: OperationActor,
    correlation_id: Uuid,
}
impl From<RunRow> for WorkflowRun {
    fn from(r: RunRow) -> Self {
        Self {
            id: r.id.as_uuid(),
            kind: r.kind,
            state: r.state.as_str().into(),
            subject_ref: (!r.subject_ref.is_empty()).then_some(r.subject_ref),
            current_step: (!r.step.is_empty()).then_some(r.step),
            started_at: r.started_at,
            updated_at: r.updated_at,
            finished_at: r.finished_at,
            actor: r.actor.into(),
            correlation_id: r.correlation_id.as_uuid(),
        }
    }
}
#[derive(Serialize, ToSchema)]
struct Workflows {
    items: Vec<WorkflowRun>,
}
#[derive(Serialize, ToSchema)]
struct WorkflowStep {
    name: String,
    state: String,
    attempt: i64,
    started_at: Timestamp,
    finished_at: Timestamp,
}
#[derive(Serialize, ToSchema)]
struct WorkflowSignal {
    name: String,
    received_at: Timestamp,
}
#[derive(Serialize, ToSchema)]
struct WorkflowDetail {
    run: WorkflowRun,
    steps: Vec<WorkflowStep>,
    signals: Vec<WorkflowSignal>,
    jobs: Vec<Job>,
}
impl From<wrapt_jobs::RunView> for WorkflowDetail {
    fn from(r: wrapt_jobs::RunView) -> Self {
        Self {
            run: r.run.into(),
            steps: r
                .steps
                .into_iter()
                .map(|s| WorkflowStep {
                    name: s.step,
                    state: s.state,
                    attempt: s.attempt,
                    started_at: s.started_at,
                    finished_at: s.finished_at,
                })
                .collect(),
            signals: r
                .signals
                .into_iter()
                .map(|s| WorkflowSignal {
                    name: s.name,
                    received_at: s.received_at,
                })
                .collect(),
            jobs: r.jobs.into_iter().map(Into::into).collect(),
        }
    }
}
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct CancelWorkflow {
    #[garde(skip)]
    reason: String,
}

#[utoipa::path(get,path="/admin/jobs",operation_id="admin_jobs_list",tag="admin",params(("queue"=Option<String>,Query),("state"=Option<String>,Query),("kind"=Option<String>,Query),("cursor"=Option<String>,Query),("limit"=Option<u32>,Query)), responses((status=200,description="Operational metadata",body=Page<Job>),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid request",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_jobs_list(
    State(s): State<Deps>,
    cx: Ctx,
    RawQuery(raw): RawQuery,
) -> Result<Json<Page<Job>>, ApiError> {
    require_admin(cx.principal())?;
    let jobs = s.jobs()?;
    let args = super::query(
        raw.as_deref(),
        &["queue", "state", "kind", "cursor", "limit"],
    )?;
    let limit = super::limit(&args, 100)?;
    let key = super::filter_key(&args);
    let after: Option<Uuid> = super::after(args.get("cursor"), &key)?;
    let filter = JobFilter {
        queue: args.get("queue").cloned(),
        kind: args.get("kind").cloned(),
        state: args
            .get("state")
            .map(|s| JobState::parse(s).ok_or_else(|| super::invalid("state")))
            .transpose()?,
    };
    let mut rows = jobs
        .list(
            &s.db,
            &cx,
            filter.clone(),
            after.map(JobId::from_uuid),
            limit,
        )
        .await?;
    // The library caps every fetch at 100, so probe only the next key when this page is full.
    let next = if rows.len() == limit as usize {
        if let Some(last) = rows.last() {
            if jobs
                .list(&s.db, &cx, filter, Some(last.id), 1)
                .await?
                .is_empty()
            {
                None
            } else {
                Some(super::cursor(last.id.as_uuid(), key)?)
            }
        } else {
            None
        }
    } else {
        None
    };
    Ok(Json(Page::new(
        rows.drain(..).map(Into::into).collect(),
        next,
    )))
}

#[utoipa::path(get,path="/admin/jobs/{id}",operation_id="admin_jobs_get",tag="admin",params(("id"=Uuid,Path)), responses((status=200,description="Operational metadata",body=Job),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid request",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_jobs_get(
    State(s): State<Deps>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<Job>, ApiError> {
    require_admin(cx.principal())?;
    let id: Uuid = id.parse().map_err(|_| super::invalid("id"))?;
    Ok(Json(
        s.jobs()?
            .get(&s.db, &cx, JobId::from_uuid(id))
            .await?
            .into(),
    ))
}

#[utoipa::path(post,path="/admin/jobs/{id}:retry",operation_id="admin_jobs_retry",tag="admin",params(("id"=Uuid,Path)), responses((status=200,description="Operational metadata",body=Job),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid request",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_jobs_retry(
    State(s): State<Deps>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<Job>, ApiError> {
    require_admin(cx.principal())?;
    let id: Uuid = id.parse().map_err(|_| super::invalid("id"))?;
    let jobs = s.jobs()?;
    let id = JobId::from_uuid(id);
    let mut tx = Tx::begin(&s.db, SCHEMA, &cx).await?;
    let row = jobs.get_in(&mut tx, id).await?;
    jobs.retry_in(&mut tx, id).await?;
    super::audit_change(
        &mut tx,
        &cx,
        "jobs.job.retried",
        json!({"job_id":id,"kind":row.kind,"queue":row.queue}),
    )
    .await?;
    let result = jobs.get_in(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(result.into()))
}

#[utoipa::path(post,path="/admin/jobs/{id}:cancel",operation_id="admin_jobs_cancel",tag="admin",params(("id"=Uuid,Path)), responses((status=200,description="Operational metadata",body=Job),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid request",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_jobs_cancel(
    State(s): State<Deps>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<Job>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let id: Uuid = id.parse().map_err(|_| super::invalid("id"))?;
    let jobs = s.jobs()?;
    let id = JobId::from_uuid(id);
    let mut tx = Tx::begin(&s.db, SCHEMA, &cx).await?;
    let row = jobs.get_in(&mut tx, id).await?;
    if !(row.state == JobState::Running && row.cancel_requested) {
        jobs.cancel_in(&mut tx, id).await?;
        super::audit_change(
            &mut tx,
            &cx,
            "jobs.job.cancelled",
            json!({"job_id":id,"kind":row.kind,"queue":row.queue}),
        )
        .await?;
    }
    let result = jobs.get_in(&mut tx, id).await?;
    tx.commit().await?;
    Ok(Json(result.into()))
}

#[utoipa::path(get,path="/admin/queues",operation_id="admin_queues_list",tag="admin",responses((status=200,description="Operational metadata",body=Queues),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid request",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_queues_list(State(s): State<Deps>, cx: Ctx) -> Result<Json<Queues>, ApiError> {
    require_admin(cx.principal())?;
    let rows = s.jobs()?.queue_statuses(&s.db, &cx).await?;
    Ok(Json(Queues {
        items: rows
            .into_iter()
            .map(|r| QueueStatus {
                name: r.name,
                max_concurrency: r.max_concurrency,
                paused: r.paused,
                available: r.available,
                running: r.running,
                retryable: r.retryable,
                oldest_available_at: r.oldest_available_at,
            })
            .collect(),
    }))
}

#[utoipa::path(post,path="/admin/queues/{name}:pause",operation_id="admin_queues_pause",tag="admin",params(("name"=String,Path)), responses((status=200,description="Operational metadata",body=QueueStatus),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid request",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_queues_pause(
    State(s): State<Deps>,
    cx: Ctx,
    Path(name): Path<String>,
) -> Result<Json<QueueStatus>, ApiError> {
    require_admin(cx.principal())?;
    let jobs = s.jobs()?;
    if !jobs.queues().iter().any(|q| q.name == name) {
        return Err(ApiError::from_code(ErrorCode::NotFound));
    }
    let mut tx = Tx::begin(&s.db, SCHEMA, &cx).await?;
    if jobs.pause_queue_in(&mut tx, &name).await? {
        super::audit_change(&mut tx, &cx, "jobs.queue.paused", json!({"queue":name})).await?;
    }
    tx.commit().await?;
    let row = jobs
        .queue_statuses(&s.db, &cx)
        .await?
        .into_iter()
        .find(|r| r.name == name)
        .ok_or_else(|| ApiError::from_code(ErrorCode::NotFound))?;
    Ok(Json(QueueStatus {
        name: row.name,
        max_concurrency: row.max_concurrency,
        paused: row.paused,
        available: row.available,
        running: row.running,
        retryable: row.retryable,
        oldest_available_at: row.oldest_available_at,
    }))
}

#[utoipa::path(post,path="/admin/queues/{name}:resume",operation_id="admin_queues_resume",tag="admin",params(("name"=String,Path)), responses((status=200,description="Operational metadata",body=QueueStatus),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid request",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_queues_resume(
    State(s): State<Deps>,
    cx: Ctx,
    Path(name): Path<String>,
) -> Result<Json<QueueStatus>, ApiError> {
    require_admin(cx.principal())?;
    let jobs = s.jobs()?;
    if !jobs.queues().iter().any(|q| q.name == name) {
        return Err(ApiError::from_code(ErrorCode::NotFound));
    }
    let mut tx = Tx::begin(&s.db, SCHEMA, &cx).await?;
    if jobs.resume_queue_in(&mut tx, &name).await? {
        super::audit_change(&mut tx, &cx, "jobs.queue.resumed", json!({"queue":name})).await?;
    }
    tx.commit().await?;
    let row = jobs
        .queue_statuses(&s.db, &cx)
        .await?
        .into_iter()
        .find(|r| r.name == name)
        .ok_or_else(|| ApiError::from_code(ErrorCode::NotFound))?;
    Ok(Json(QueueStatus {
        name: row.name,
        max_concurrency: row.max_concurrency,
        paused: row.paused,
        available: row.available,
        running: row.running,
        retryable: row.retryable,
        oldest_available_at: row.oldest_available_at,
    }))
}

#[utoipa::path(get,path="/admin/workflows",operation_id="admin_workflows_list",tag="admin",params(("kind"=Option<String>,Query),("state"=Option<String>,Query),("subject"=Option<String>,Query),("limit"=Option<u32>,Query)), responses((status=200,description="Operational metadata",body=Workflows),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid request",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_workflows_list(
    State(s): State<Deps>,
    cx: Ctx,
    RawQuery(raw): RawQuery,
) -> Result<Json<Workflows>, ApiError> {
    require_admin(cx.principal())?;
    let args = super::query(raw.as_deref(), &["kind", "state", "subject", "limit"])?;
    let filter = RunFilter {
        kind: args.get("kind").cloned(),
        state: args
            .get("state")
            .map(|s| RunState::parse(s).ok_or_else(|| super::invalid("state")))
            .transpose()?,
        subject_ref: args.get("subject").cloned(),
        limit: super::limit(&args, 100)?,
    };
    Ok(Json(Workflows {
        items: s
            .jobs()?
            .workflows()
            .list(&s.db, &cx, filter)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    }))
}

#[utoipa::path(get,path="/admin/workflows/{id}",operation_id="admin_workflows_get",tag="admin",params(("id"=Uuid,Path)), responses((status=200,description="Operational metadata",body=WorkflowDetail),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid request",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_workflows_get(
    State(s): State<Deps>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<WorkflowDetail>, ApiError> {
    require_admin(cx.principal())?;
    let id: Uuid = id.parse().map_err(|_| super::invalid("id"))?;
    Ok(Json(
        s.jobs()?
            .workflows()
            .get(&s.db, &cx, RunId::from_uuid(id))
            .await?
            .into(),
    ))
}

#[utoipa::path(post,path="/admin/workflows/{id}:cancel",operation_id="admin_workflows_cancel",tag="admin",params(("id"=Uuid,Path)), request_body=CancelWorkflow, responses((status=200,description="Operational metadata",body=WorkflowDetail),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid request",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_workflows_cancel(
    State(s): State<Deps>,
    cx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<CancelWorkflow>,
) -> Result<Json<WorkflowDetail>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let id: Uuid = id.parse().map_err(|_| super::invalid("id"))?;
    let jobs = s.jobs()?;
    let id = RunId::from_uuid(id);
    let view = jobs.workflows().get(&s.db, &cx, id).await?;
    let mut tx = Tx::begin(&s.db, SCHEMA, &cx).await?;
    if matches!(
        jobs.workflows()
            .cancel_in(&mut tx, id, &body.reason)
            .await?,
        WorkflowCancel::Finished
    ) {
        tx.commit().await?;
        return Err(JobsError::RunFinished.into());
    }
    super::audit_change(
        &mut tx,
        &cx,
        "jobs.workflow.cancelled",
        json!({"run_id":id,"kind":view.run.kind}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(jobs.workflows().get(&s.db, &cx, id).await?.into()))
}
