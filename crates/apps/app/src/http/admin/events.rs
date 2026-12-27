//! System page: consumers and parked deliveries.
use axum::extract::{Path, RawQuery, State};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::page::Page;
use wrapt_core::{ErrorCode, Problem, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_events::admin::{self, DeadLetterFilter, DeadLetterState};
use wrapt_events::{Events, SCHEMA};
use wrapt_http::{ApiError, Ctx, Json};
#[derive(Clone)]
struct Deps {
    db: Db,
    events: Events,
}
pub(super) fn routes(db: Db, events: Events) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Deps>::new()
        .routes(routes!(admin_consumers_list))
        .routes(routes!(admin_consumers_unblock))
        .routes(routes!(admin_consumers_reset))
        .routes(routes!(admin_consumers_replay))
        .routes(routes!(admin_dead_letters_list))
        .routes(routes!(admin_dead_letters_retry))
        .routes(routes!(admin_dead_letters_skip));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(Deps { db, events })
}
#[derive(Serialize, ToSchema)]
struct ConsumerStatus {
    name: String,
    registered: bool,
    state: String,
    #[schema(required = true)]
    blocked_reason: Option<String>,
    #[schema(required = true)]
    last_error: Option<String>,
    error_hidden: bool,
    #[schema(required = true)]
    last_feed_seq: Option<i64>,
    head_feed_seq: i64,
    lag: i64,
    open_dead_letters: i64,
    #[schema(required = true)]
    updated_at: Option<Timestamp>,
}
impl ConsumerStatus {
    fn visible(cx: &Ctx, r: admin::ConsumerStatus) -> Self {
        let visible = super::error_visible(cx, r.error_event.as_ref());
        let error_hidden = r.last_error.is_some() && !visible;
        Self {
            name: r.name,
            registered: r.registered,
            state: r.state,
            blocked_reason: r.blocked_reason,
            last_error: r.last_error.filter(|_| visible),
            error_hidden,
            last_feed_seq: r.last_feed_seq,
            head_feed_seq: r.head_feed_seq,
            lag: r.lag,
            open_dead_letters: r.open_dead_letters,
            updated_at: r.updated_at,
        }
    }
}
#[derive(Serialize, ToSchema)]
struct Consumers {
    items: Vec<ConsumerStatus>,
}
#[derive(Serialize, ToSchema)]
struct DeadLetter {
    id: Uuid,
    consumer: String,
    event_id: Uuid,
    #[schema(required = true)]
    event_type: Option<String>,
    #[schema(required = true)]
    subject_ref: Option<String>,
    feed_seq: i64,
    reason: String,
    #[schema(required = true)]
    error: Option<String>,
    error_hidden: bool,
    attempts: i64,
    parked_at: Timestamp,
    #[schema(required = true)]
    resolved_at: Option<Timestamp>,
}
impl DeadLetter {
    fn visible(cx: &Ctx, r: admin::DeadLetter) -> Self {
        let visible = super::error_visible(cx, r.error_event.as_ref());
        Self {
            id: r.id,
            consumer: r.consumer,
            event_id: r.event_id,
            event_type: r.event_type,
            subject_ref: r.subject_ref,
            feed_seq: r.feed_seq,
            reason: r.reason,
            error: visible.then_some(r.error),
            error_hidden: !visible,
            attempts: r.attempts,
            parked_at: r.parked_at,
            resolved_at: r.resolved_at,
        }
    }
}
#[derive(Serialize, ToSchema)]
struct ReplayOutcome {
    replayed: u32,
    resolved: u32,
    still_parked: u32,
}
#[derive(Serialize, ToSchema)]
struct DeadLetterOutcome {
    resolved: bool,
    dead_letter: DeadLetter,
}
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct ResetBody {
    #[garde(skip)]
    to_feed_seq: i64,
}
fn registered(state: &Deps, name: &str) -> Result<(), ApiError> {
    if state.events.consumer_names().contains(&name) {
        Ok(())
    } else {
        Err(ApiError::from_code(ErrorCode::NotFound))
    }
}
async fn status(state: &Deps, cx: &Ctx, name: &str) -> Result<ConsumerStatus, ApiError> {
    admin::consumer_statuses(&state.events, &state.db, cx)
        .await?
        .into_iter()
        .find(|r| r.name == name)
        .map(|r| ConsumerStatus::visible(cx, r))
        .ok_or_else(|| ApiError::from_code(ErrorCode::NotFound))
}

#[utoipa::path(get,path="/admin/events/consumers",operation_id="admin_consumers_list",tag="admin",responses((status=200,description="Current operational state",body=Consumers),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid cursor position",body=Problem,content_type="application/problem+json"),
(status=503,description="Read-only maintenance",body=Problem,content_type="application/problem+json")))]
async fn admin_consumers_list(State(s): State<Deps>, cx: Ctx) -> Result<Json<Consumers>, ApiError> {
    require_admin(cx.principal())?;
    Ok(Json(Consumers {
        items: admin::consumer_statuses(&s.events, &s.db, &cx)
            .await?
            .into_iter()
            .map(|r| ConsumerStatus::visible(&cx, r))
            .collect(),
    }))
}

#[utoipa::path(post,path="/admin/events/consumers/{name}:unblock",operation_id="admin_consumers_unblock",tag="admin",params(("name"=String,Path)), responses((status=200,description="Current operational state",body=ConsumerStatus),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid cursor position",body=Problem,content_type="application/problem+json"),
(status=503,description="Read-only maintenance",body=Problem,content_type="application/problem+json")))]
async fn admin_consumers_unblock(
    State(s): State<Deps>,
    cx: Ctx,
    Path(name): Path<String>,
) -> Result<Json<ConsumerStatus>, ApiError> {
    require_admin(cx.principal())?;
    registered(&s, &name)?;
    let mut tx = Tx::begin(&s.db, SCHEMA, &cx).await?;
    if admin::unblock_in(&mut tx, &name).await? {
        super::audit_change(
            &mut tx,
            &cx,
            "events.consumer.unblocked",
            json!({"consumer":name}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(status(&s, &cx, &name).await?))
}

#[utoipa::path(post,path="/admin/events/consumers/{name}:reset",operation_id="admin_consumers_reset",tag="admin",params(("name"=String,Path)), request_body=ResetBody, responses((status=200,description="Current operational state",body=ConsumerStatus),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid cursor position",body=Problem,content_type="application/problem+json"),
(status=503,description="Read-only maintenance",body=Problem,content_type="application/problem+json")))]
async fn admin_consumers_reset(
    State(s): State<Deps>,
    cx: Ctx,
    Path(name): Path<String>,
    Json(body): Json<ResetBody>,
) -> Result<Json<ConsumerStatus>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    registered(&s, &name)?;
    let mut tx = Tx::begin(&s.db, SCHEMA, &cx).await?;
    if let Some(from) = admin::reset_cursor_in(&mut tx, &name, body.to_feed_seq).await? {
        super::audit_change(
            &mut tx,
            &cx,
            "events.consumer.reset",
            json!({"consumer":name,"from_feed_seq":from,"to_feed_seq":body.to_feed_seq}),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(status(&s, &cx, &name).await?))
}

#[utoipa::path(post,path="/admin/events/consumers/{name}:replay",operation_id="admin_consumers_replay",tag="admin",params(("name"=String,Path)), responses((status=200,description="Current operational state",body=ReplayOutcome),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid cursor position",body=Problem,content_type="application/problem+json"),
(status=503,description="Read-only maintenance",body=Problem,content_type="application/problem+json")))]
async fn admin_consumers_replay(
    State(s): State<Deps>,
    cx: Ctx,
    Path(name): Path<String>,
) -> Result<Json<ReplayOutcome>, ApiError> {
    require_admin(cx.principal())?;
    registered(&s, &name)?;
    let r = admin::replay_parked(&s.events, &s.db, &cx, &name).await?;
    Ok(Json(ReplayOutcome {
        replayed: r.replayed,
        resolved: r.resolved,
        still_parked: r.still_parked,
    }))
}

#[utoipa::path(get,path="/admin/events/dead-letters",operation_id="admin_dead_letters_list",tag="admin",params(("consumer"=Option<String>,Query),("state"=Option<String>,Query),("cursor"=Option<String>,Query),("limit"=Option<u32>,Query)), responses((status=200,description="Current operational state",body=Page<DeadLetter>),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid cursor position",body=Problem,content_type="application/problem+json"),
(status=503,description="Read-only maintenance",body=Problem,content_type="application/problem+json")))]
async fn admin_dead_letters_list(
    State(s): State<Deps>,
    cx: Ctx,
    RawQuery(raw): RawQuery,
) -> Result<Json<Page<DeadLetter>>, ApiError> {
    require_admin(cx.principal())?;
    let args = super::query(raw.as_deref(), &["consumer", "state", "cursor", "limit"])?;
    let limit = super::limit(&args, 200)?;
    let key = super::filter_key(&args);
    let filter = DeadLetterFilter {
        consumer: args.get("consumer").cloned(),
        state: match args.get("state").map(String::as_str).unwrap_or("open") {
            "open" => DeadLetterState::Open,
            "resolved" => DeadLetterState::Resolved,
            "all" => DeadLetterState::All,
            _ => return Err(super::invalid("state")),
        },
    };
    let after = super::after(args.get("cursor"), &key)?;
    let mut rows = admin::dead_letters(&s.db, &cx, &filter, after, limit + 1).await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next = if more {
        rows.last()
            .map(|r| super::cursor(r.cursor(), key))
            .transpose()?
    } else {
        None
    };
    Ok(Json(Page::new(
        rows.into_iter()
            .map(|r| DeadLetter::visible(&cx, r))
            .collect(),
        next,
    )))
}

#[utoipa::path(post,path="/admin/events/dead-letters/{id}:retry",operation_id="admin_dead_letters_retry",tag="admin",params(("id"=Uuid,Path)), responses((status=200,description="Current operational state",body=DeadLetterOutcome),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid cursor position",body=Problem,content_type="application/problem+json"),
(status=503,description="Read-only maintenance",body=Problem,content_type="application/problem+json")))]
async fn admin_dead_letters_retry(
    State(s): State<Deps>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<DeadLetterOutcome>, ApiError> {
    require_admin(cx.principal())?;
    let id: Uuid = id.parse().map_err(|_| super::invalid("id"))?;
    let r = admin::retry_dead_letter(&s.events, &s.db, &cx, id).await?;
    Ok(Json(DeadLetterOutcome {
        resolved: r.resolved,
        dead_letter: DeadLetter::visible(&cx, r.dead_letter),
    }))
}

#[utoipa::path(post,path="/admin/events/dead-letters/{id}:skip",operation_id="admin_dead_letters_skip",tag="admin",params(("id"=Uuid,Path)), responses((status=200,description="Current operational state",body=DeadLetter),
(status=400,description="Invalid query or body",body=Problem,content_type="application/problem+json"),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=404,description="Not found",body=Problem,content_type="application/problem+json"),
(status=409,description="Operation does not apply",body=Problem,content_type="application/problem+json"),
(status=422,description="Invalid cursor position",body=Problem,content_type="application/problem+json"),
(status=503,description="Read-only maintenance",body=Problem,content_type="application/problem+json")))]
async fn admin_dead_letters_skip(
    State(s): State<Deps>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<DeadLetter>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let id: Uuid = id.parse().map_err(|_| super::invalid("id"))?;
    let mut tx = Tx::begin(&s.db, SCHEMA, &cx).await?;
    let row = admin::skip_dead_letter_in(&mut tx, id).await?;
    super::audit_change(
        &mut tx,
        &cx,
        "events.dead_letter.skipped",
        json!({"consumer":row.consumer,"dead_letter_id":id,"event_id":row.event_id}),
    )
    .await?;
    tx.commit().await?;
    Ok(Json(DeadLetter::visible(&cx, row)))
}
