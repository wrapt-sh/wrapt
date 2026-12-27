//! Thin Threads REST handlers (ADR-0004, plan D20). Operation ids are `threads_*`; updates take
//! `If-Match`; creates and custom methods take `Idempotency-Key`; every failure is problem+json
//! with the Threads `reason` extension where the plan names one.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, RawQuery, State, rejection::QueryRejection},
    http::StatusCode,
    response::Response,
};
use garde::Validate;
use serde::Deserialize;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Problem, id::UserId};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IdempotencyKey, IfMatch, IfNoneMatch, Json, Versioned, precondition,
};
use wrapt_threads_api::{
    AddContext, AddMember, ContextRefView, ContinueOnRunner, ContinueOnRunnerResult, CountThreads,
    CreateThread, FinishThread, LinkPr, ListThreads, MemberView, PrLinkView, REASON_EXTENSION,
    RequestHandover, RunnerChoices, Thread, ThreadAgent, ThreadBranches, ThreadCounts, ThreadGroup,
    ThreadOptions, ThreadPage, ThreadPatch, ThreadsError, ThreadsService,
};

use crate::service::{Service, cursor_is_valid};

/// A request body whose content the service validates (the garde context is unit).
#[derive(Debug, Clone, Deserialize, Validate)]
#[serde(transparent)]
pub(crate) struct Valid<T>(#[garde(skip)] pub(crate) T);

pub(crate) fn problem(error: ThreadsError) -> ApiError {
    let reason = error.reason();
    let api = match error {
        ThreadsError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        ThreadsError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The threads module is turned off."),
        ThreadsError::VersionConflict { current } => {
            ApiError::from_code(ErrorCode::VersionConflict)
                .with_extension("current_version", current.get())
        }
        ThreadsError::RateLimited { retry_after_secs } => {
            let api = ApiError::from_code(ErrorCode::RateLimited)
                .with_detail(ThreadsError::RateLimited { retry_after_secs }.to_string());
            match axum::http::HeaderValue::from_str(&retry_after_secs.to_string()) {
                Ok(value) => api.with_header(axum::http::header::RETRY_AFTER, value),
                Err(_) => api,
            }
        }
        ThreadsError::CloudUnreachable => {
            // 502, like an unreachable machine: the provider is the one that is down.
            let mut problem = Problem::new(ErrorCode::ServiceUnavailable)
                .detail(ThreadsError::CloudUnreachable.to_string());
            problem.status = 502;
            ApiError::new(problem)
        }
        ThreadsError::ServerInUse(check) => {
            // The check rides along, so the dialog names what remains without a second request.
            let detail = ThreadsError::ServerInUse(check.clone()).to_string();
            let body = serde_json::to_value(&*check).unwrap_or_default();
            ApiError::from_code(ErrorCode::Conflict)
                .with_detail(detail)
                .with_extension("check", body)
        }
        ThreadsError::MachineUnreachable => {
            // 502: Wrapt is fine, the machine it was asked to reach is not. The problem `code`
            // stays one of ADR-0004's; the stable string is the `reason` member.
            let mut problem = Problem::new(ErrorCode::ServiceUnavailable)
                .detail(ThreadsError::MachineUnreachable.to_string());
            problem.status = 502;
            ApiError::new(problem)
        }
        other => {
            let detail = other.to_string();
            ApiError::from_code(other.error_code()).with_detail(detail)
        }
    };
    match reason {
        Some(reason) => api.with_extension(REASON_EXTENSION, reason),
        None => api,
    }
}

fn versioned(thread: &Thread) -> Versioned<Thread> {
    Versioned::new(thread.summary.version, thread.clone())
        .resource(thread.summary.id.as_uuid())
        .varies_with_access()
}

fn ok(thread: &Thread) -> Response {
    versioned(thread).respond(&IfNoneMatch::default())
}

fn service(state: &Service) -> Arc<dyn ThreadsService> {
    Arc::new(state.clone())
}

/// The query of `GET /api/v1/threads/options`.
#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct OptionsQuery {
    /// Ask this agent again which models it has on this computer (`opencode` only). The answer does
    /// not wait for it: `agents[].host.check` says how the check stands.
    check: Option<ThreadAgent>,
}

/// What the start dialog needs.
#[utoipa::path(get, path = "/threads/options", operation_id = "threads_options", tag = "threads",
    params(OptionsQuery),
    responses((status = 200, description = "The dialog's options", body = ThreadOptions)))]
pub(crate) async fn options(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<OptionsQuery>,
) -> Result<Json<ThreadOptions>, ApiError> {
    if let Some(agent) = q.check {
        service(&s).check_agent(&cx, agent).await.map_err(problem)?;
    }
    service(&s).options(&cx).await.map(Json).map_err(problem)
}

/// The query of `GET /api/v1/threads/runners`.
#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct RunnersQuery {
    /// The project (slug or id) whose default is wanted.
    project: Option<String>,
}

/// The runners the caller may name and the defaults that apply (humans only).
#[utoipa::path(get, path = "/threads/runners", operation_id = "threads_runners", tag = "threads",
    params(RunnersQuery),
    responses((status = 200, description = "The runner choices", body = RunnerChoices)))]
pub(crate) async fn runners(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<RunnersQuery>,
) -> Result<Json<RunnerChoices>, ApiError> {
    service(&s)
        .runner_choices(&cx, q.project.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// The query of `GET /api/v1/threads/branches`.
#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct BranchesQuery {
    /// The project (slug or id); absent: the caller's default project.
    project: Option<String>,
    /// A case-insensitive substring filter on the names.
    q: Option<String>,
}

/// Branch names for the composer's *Branch from* picker: each repo's base branch and the branches
/// of the project's threads the caller can read, newest first, at most 50 together.
#[utoipa::path(get, path = "/threads/branches", operation_id = "threads_branches", tag = "threads",
    params(BranchesQuery),
    responses((status = 200, description = "The branch names", body = ThreadBranches)))]
pub(crate) async fn branches(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<BranchesQuery>,
) -> Result<Json<ThreadBranches>, ApiError> {
    service(&s)
        .branches(&cx, q.project.as_deref(), q.q.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// Starts a thread, or queues it when there is no capacity.
#[utoipa::path(post, path = "/threads", operation_id = "threads_create", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = CreateThread,
    responses((status = 201, description = "The new thread", body = Thread,
        headers(("Location" = String), ("ETag" = String)))))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<CreateThread>>,
) -> Result<Response, ApiError> {
    let thread = service(&s).create(&cx, body).await.map_err(problem)?;
    let location = format!("/api/v1/threads/{}", thread.summary.key);
    Ok(versioned(&thread).created(location))
}

/// The query of `GET /api/v1/threads`.
#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListParams {
    /// `open` or `finished`.
    group: Option<String>,
    /// Only threads owned by this person.
    owner: Option<Uuid>,
    /// Only threads working on this task key.
    task: Option<String>,
    /// A title search.
    q: Option<String>,
    /// Page size, 1 to 200 (default 50).
    limit: Option<u16>,
    /// The `next_cursor` of the previous page.
    cursor: Option<String>,
    /// The platform project, by slug or id, or `all` for every project you can see. Absent: your
    /// only project (every thread while project isolation is off).
    project: Option<String>,
}

/// The repeatable `agent` parameter of the list and the counts (documentation only: serde's
/// query form does not repeat keys, so [`agents_of`] reads it from the raw query).
#[derive(utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)]
pub(crate) struct AgentParams {
    /// Only threads of these agents, repeated (`agent=claude&agent=codex`); absent lists every
    /// agent. An agent id the instance does not know is a `422` on `/agent`.
    #[param(style = Form, explode)]
    agent: Option<Vec<String>>,
}

/// The `agent` values of a raw query string, URL-decoded, in order and without repeats. An
/// unknown id is a `422` on `/agent`; the message never echoes it.
pub(crate) fn agents_of(raw: Option<&str>) -> Result<Vec<ThreadAgent>, ApiError> {
    let mut agents = Vec::new();
    for (key, value) in form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        if key != "agent" {
            continue;
        }
        let agent = ThreadAgent::parse(&value).ok_or_else(|| {
            problem(ThreadsError::Invalid(vec![FieldError::new(
                "/agent",
                "invalid_value",
                "That is not an agent of this instance.",
            )]))
        })?;
        if !agents.contains(&agent) {
            agents.push(agent);
        }
    }
    Ok(agents)
}

pub(crate) fn invalid_query(name: &str, message: &str) -> ApiError {
    ApiError::new(
        Problem::new(ErrorCode::InvalidQuery)
            .detail(format!("Invalid query parameter `{name}`: {message}"))
            .field_error(FieldError::new(
                format!("/{name}"),
                "invalid_parameter",
                message,
            )),
    )
}

/// Lists the threads the caller can see, newest first.
#[utoipa::path(get, path = "/threads", operation_id = "threads_list", tag = "threads",
    params(ListParams, AgentParams),
    responses((status = 200, description = "A page of threads", body = ThreadPage)))]
pub(crate) async fn list(
    State(s): State<Service>,
    cx: Ctx,
    RawQuery(raw): RawQuery,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<ThreadPage>, ApiError> {
    let Query(p) = params.map_err(|e| invalid_query("query", &e.body_text()))?;
    let agent = agents_of(raw.as_deref())?;
    let group = match p.group.as_deref() {
        None => None,
        Some("open") => Some(ThreadGroup::Open),
        Some("finished") => Some(ThreadGroup::Finished),
        Some(_) => return Err(invalid_query("group", "Use `open` or `finished`.")),
    };
    if p.limit.is_some_and(|l| !(1..=200).contains(&l)) {
        return Err(invalid_query("limit", "The limit is between 1 and 200."));
    }
    if p.cursor.as_deref().is_some_and(|c| !cursor_is_valid(c)) {
        return Err(invalid_query("cursor", "The cursor is not valid."));
    }
    let query = ListThreads {
        group,
        owner: p.owner.map(UserId::from_uuid),
        task: p.task,
        q: p.q,
        limit: p.limit,
        cursor: p.cursor,
        project: p.project,
        agent,
    };
    service(&s)
        .list(&cx, query)
        .await
        .map(Json)
        .map_err(problem)
}

/// The query of `GET /api/v1/threads/counts`.
#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct CountParams {
    /// Only threads owned by this person.
    owner: Option<Uuid>,
    /// Only threads working on this task key.
    task: Option<String>,
    /// The platform project, by slug or id, or `all`.
    project: Option<String>,
}

/// Counts the visible threads by group, by agent and the caller's own, for the tabs of the
/// Threads screen and the list filter.
#[utoipa::path(get, path = "/threads/counts", operation_id = "threads_counts", tag = "threads",
    params(CountParams, AgentParams),
    responses((status = 200, description = "Open, finished, own and per-agent counts", body = ThreadCounts)))]
pub(crate) async fn counts(
    State(s): State<Service>,
    cx: Ctx,
    RawQuery(raw): RawQuery,
    params: Result<Query<CountParams>, QueryRejection>,
) -> Result<Json<ThreadCounts>, ApiError> {
    let Query(p) = params.map_err(|e| invalid_query("query", &e.body_text()))?;
    let query = CountThreads {
        owner: p.owner.map(UserId::from_uuid),
        task: p.task,
        project: p.project,
        agent: agents_of(raw.as_deref())?,
    };
    service(&s)
        .counts(&cx, query)
        .await
        .map(Json)
        .map_err(problem)
}

/// Reads a thread with everything the detail screens show.
#[utoipa::path(get, path = "/threads/{key}", operation_id = "threads_get", tag = "threads",
    params(("key" = String, Path, description = "The thread key, `TH-12`."),
        ("If-None-Match" = Option<String>, Header, description = "Answers 304 only to the exact ETag of this viewer's representation; the bare version never matches.")),
    responses((status = 200, description = "The thread", body = Thread, headers(("ETag" = String), ("Cache-Control" = String, description = "private, no-cache"))),
        (status = 304, description = "The viewer's representation is unchanged")))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let thread = service(&s).get(&cx, &key).await.map_err(problem)?;
    Ok(versioned(&thread).revalidatable().respond(&if_none))
}

/// Changes title, autonomy, keep-awake, open web, privacy and source toggles.
#[utoipa::path(patch, path = "/threads/{key}", operation_id = "threads_update", tag = "threads",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header),
        ("Idempotency-Key" = Option<String>, Header)),
    request_body(content((ThreadPatch = "application/merge-patch+json"), (ThreadPatch = "application/json"))),
    responses((status = 200, description = "The updated thread", body = Thread, headers(("ETag" = String)))))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<ThreadPatch>>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, body.expected_version)?;
    pre.require_for(&cx)?;
    service(&s)
        .update(&cx, &key, body, pre.expected())
        .await
        .map(|t| ok(&t))
        .map_err(problem)
}

macro_rules! command {
    ($name:ident, $verb:literal, $op:literal, $method:ident, $doc:literal) => {
        #[doc = $doc]
        #[utoipa::path(post, path = concat!("/threads/{key}:", $verb), operation_id = $op, tag = "threads",
            params(("key" = String, Path), ("If-Match" = Option<String>, Header),
                ("Idempotency-Key" = Option<String>, Header)),
            responses((status = 200, description = "The thread", body = Thread, headers(("ETag" = String)))))]
        pub(crate) async fn $name(
            State(s): State<Service>,
            cx: Ctx,
            Path(key): Path<String>,
            if_match: IfMatch,
            _key: IdempotencyKey,
        ) -> Result<Response, ApiError> {
            let pre = precondition(&if_match, None)?;
            service(&s)
                .$method(&cx, &key, pre.expected())
                .await
                .map(|t| ok(&t))
                .map_err(problem)
        }
    };
}

command!(
    suspend,
    "suspend",
    "threads_suspend",
    suspend,
    "Suspends a thread: the sandbox is detached and its seat released."
);
command!(
    resume,
    "resume",
    "threads_resume",
    resume,
    "Resumes a suspended thread, or queues it when there is no capacity."
);
command!(
    retry,
    "retry",
    "threads_retry",
    retry,
    "Retries a failed thread: same key, new attempt."
);
command!(
    stop,
    "stop",
    "threads_stop",
    stop,
    "Stops a thread at once (owner or administrator)."
);

/// Finishes a thread; `409 uncommitted_changes` while the workspace is dirty unless `force`.
#[utoipa::path(post, path = "/threads/{key}:finish", operation_id = "threads_finish", tag = "threads",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header),
        ("Idempotency-Key" = Option<String>, Header)),
    request_body = FinishThread,
    responses((status = 200, description = "The finished thread", body = Thread, headers(("ETag" = String)))))]
pub(crate) async fn finish(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    _key: IdempotencyKey,
    Json(Valid(input)): Json<Valid<FinishThread>>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    service(&s)
        .finish(&cx, &key, input, pre.expected())
        .await
        .map(|t| ok(&t))
        .map_err(problem)
}

/// Continues a thread that waits for its runner on another runner: moves it when it has not
/// started, else starts a new thread from its work branch (owner only).
#[utoipa::path(post, path = "/threads/{key}:continueOnRunner", operation_id = "threads_continue_on_runner", tag = "threads",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header),
        ("Idempotency-Key" = Option<String>, Header)),
    request_body = ContinueOnRunner,
    responses((status = 200, description = "What was done and the thread that will run on the picked runner", body = ContinueOnRunnerResult)))]
pub(crate) async fn continue_on_runner(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<ContinueOnRunner>>,
) -> Result<Json<ContinueOnRunnerResult>, ApiError> {
    let pre = precondition(&if_match, body.expected_version)?;
    pre.require_for(&cx)?;
    service(&s)
        .continue_on_runner(&cx, &key, body, pre.expected())
        .await
        .map(Json)
        .map_err(problem)
}

/// Proposes a handover to another person.
#[utoipa::path(post, path = "/threads/{key}:handover", operation_id = "threads_handover", tag = "threads",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = RequestHandover,
    responses((status = 200, description = "The thread with its pending handover", body = Thread)))]
pub(crate) async fn handover(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<RequestHandover>>,
) -> Result<Response, ApiError> {
    service(&s)
        .request_handover(&cx, &key, body)
        .await
        .map(|t| ok(&t))
        .map_err(problem)
}

/// The proposed owner accepts the handover.
#[utoipa::path(post, path = "/threads/{key}:handoverAccept", operation_id = "threads_handover_accept", tag = "threads",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "The thread", body = Thread)))]
pub(crate) async fn handover_accept(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    _key: IdempotencyKey,
) -> Result<Response, ApiError> {
    service(&s)
        .accept_handover(&cx, &key)
        .await
        .map(|t| ok(&t))
        .map_err(problem)
}

/// The proposed owner declines, or the owner withdraws the request.
#[utoipa::path(post, path = "/threads/{key}:handoverDecline", operation_id = "threads_handover_decline", tag = "threads",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "The thread", body = Thread)))]
pub(crate) async fn handover_decline(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    _key: IdempotencyKey,
) -> Result<Response, ApiError> {
    service(&s)
        .decline_handover(&cx, &key)
        .await
        .map(|t| ok(&t))
        .map_err(problem)
}

/// The members of a thread.
#[utoipa::path(get, path = "/threads/{key}/members", operation_id = "threads_members_list", tag = "threads",
    params(("key" = String, Path)),
    responses((status = 200, description = "The members", body = Vec<MemberView>)))]
pub(crate) async fn members_list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<MemberView>>, ApiError> {
    service(&s)
        .members(&cx, &key)
        .await
        .map(Json)
        .map_err(problem)
}

/// Adds a collaborator or viewer.
#[utoipa::path(post, path = "/threads/{key}/members", operation_id = "threads_members_add", tag = "threads",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = AddMember,
    responses((status = 200, description = "The members", body = Vec<MemberView>)))]
pub(crate) async fn members_add(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<AddMember>>,
) -> Result<Json<Vec<MemberView>>, ApiError> {
    service(&s)
        .add_member(&cx, &key, body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Removes a collaborator or viewer.
#[utoipa::path(delete, path = "/threads/{key}/members/{user_id}", operation_id = "threads_members_remove", tag = "threads",
    params(("key" = String, Path), ("user_id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Removed")))]
pub(crate) async fn members_remove(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, user)): Path<(String, Uuid)>,
    _key: IdempotencyKey,
) -> Result<StatusCode, ApiError> {
    service(&s)
        .remove_member(&cx, &key, UserId::from_uuid(user))
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// The context refs of a thread.
#[utoipa::path(get, path = "/threads/{key}/context", operation_id = "threads_context_list", tag = "threads",
    params(("key" = String, Path)),
    responses((status = 200, description = "The context refs", body = Vec<ContextRefView>)))]
pub(crate) async fn context_list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<ContextRefView>>, ApiError> {
    service(&s)
        .context(&cx, &key)
        .await
        .map(Json)
        .map_err(problem)
}

/// Attaches an entity the caller can read to the thread's context.
#[utoipa::path(post, path = "/threads/{key}/context", operation_id = "threads_context_add", tag = "threads",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = AddContext,
    responses((status = 201, description = "The context ref", body = ContextRefView)))]
pub(crate) async fn context_add(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<AddContext>>,
) -> Result<(StatusCode, Json<ContextRefView>), ApiError> {
    service(&s)
        .add_context(&cx, &key, body)
        .await
        .map(|c| (StatusCode::CREATED, Json(c)))
        .map_err(problem)
}

/// Detaches an entity from the thread's context.
#[utoipa::path(delete, path = "/threads/{key}/context/{id}", operation_id = "threads_context_remove", tag = "threads",
    params(("key" = String, Path), ("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Detached")))]
pub(crate) async fn context_remove(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    _key: IdempotencyKey,
) -> Result<StatusCode, ApiError> {
    service(&s)
        .remove_context(&cx, &key, id)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// The pull requests linked to a thread.
#[utoipa::path(get, path = "/threads/{key}/prs", operation_id = "threads_prs_list", tag = "threads",
    params(("key" = String, Path)),
    responses((status = 200, description = "The linked pull requests", body = Vec<PrLinkView>)))]
pub(crate) async fn prs_list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<PrLinkView>>, ApiError> {
    service(&s).prs(&cx, &key).await.map(Json).map_err(problem)
}

/// Links a pull request to the thread; linking the same repository and number again returns the
/// stored link.
#[utoipa::path(post, path = "/threads/{key}/prs", operation_id = "threads_prs_link", tag = "threads",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = LinkPr,
    responses((status = 201, description = "The pull request link", body = PrLinkView)))]
pub(crate) async fn prs_link(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<LinkPr>>,
) -> Result<(StatusCode, Json<PrLinkView>), ApiError> {
    service(&s)
        .link_pr(&cx, &key, body)
        .await
        .map(|v| (StatusCode::CREATED, Json(v)))
        .map_err(problem)
}

/// The module's routes, mounted once under the standard API prefix.
pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = crate::http_skills::add(crate::http_projects::add(crate::http_lima_runner::add(
        crate::http_local_runner::add(crate::http_joins::add(crate::http_servers::add(
            crate::http_pairings::add(crate::http_runners::add(crate::http_admin::add(
                crate::http_chat::add(crate::http_pool::add(ApiRouter::<Service>::new())),
            ))),
        ))),
    )))
    .routes(routes!(options))
    .routes(routes!(runners))
    .routes(routes!(branches))
    .routes(routes!(list, create))
    .routes(routes!(counts))
    .routes(routes!(get, update))
    .routes(routes!(suspend))
    .routes(routes!(resume))
    .routes(routes!(finish))
    .routes(routes!(retry))
    .routes(routes!(continue_on_runner))
    .routes(routes!(stop))
    .routes(routes!(handover))
    .routes(routes!(handover_accept))
    .routes(routes!(handover_decline))
    .routes(routes!(members_list, members_add))
    .routes(routes!(members_remove))
    .routes(routes!(context_list, context_add))
    .routes(routes!(context_remove))
    .routes(routes!(prs_list, prs_link));
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        // The installer a pairing screen offers, public and outside the API prefix.
        .merge(crate::http_pairings::public())
        .with_state(service)
}
