//! Search backfill metadata and transactional reindex requests.
use axum::extract::State;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_authz::require_admin;
use wrapt_core::{ErrorCode, FieldError, Problem, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_http::{ApiError, Ctx, Json};
use wrapt_jobs::LateJobs;
use wrapt_search::{BackfillMode, Providers};
#[derive(Clone)]
struct Deps {
    db: Db,
    jobs: LateJobs,
    providers: Providers,
}
pub(super) fn routes(db: Db, jobs: LateJobs, providers: Providers) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Deps>::new()
        .routes(routes!(admin_search_kinds_list))
        .routes(routes!(admin_search_reindex));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(Deps {
            db,
            jobs,
            providers,
        })
}
#[derive(Serialize, ToSchema)]
struct SearchKind {
    kind: String,
    running: bool,
    #[schema(required = true)]
    run_started_at: Option<Timestamp>,
    #[schema(required = true)]
    completed_at: Option<Timestamp>,
    cleanup_blocked: bool,
}
#[derive(Serialize, ToSchema)]
struct SearchKinds {
    items: Vec<SearchKind>,
}
#[derive(Clone, Copy, Default, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ReindexMode {
    #[default]
    Full,
    Missing,
}
#[derive(Deserialize, ToSchema, garde::Validate)]
#[serde(deny_unknown_fields)]
struct ReindexBody {
    #[garde(skip)]
    kinds: Option<Vec<String>>,
    #[serde(default)]
    #[garde(skip)]
    mode: ReindexMode,
}
#[derive(Serialize, ToSchema)]
struct ReindexAccepted {
    job_id: Uuid,
}
#[utoipa::path(get,path="/admin/search/kinds",operation_id="admin_search_kinds_list",tag="admin",
    responses((status=200,description="Registered kinds and backfill state",body=SearchKinds),
    (status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
    (status=403,description="Admin access required",body=Problem,content_type="application/problem+json")))]
async fn admin_search_kinds_list(
    State(s): State<Deps>,
    cx: Ctx,
) -> Result<Json<SearchKinds>, ApiError> {
    require_admin(cx.principal())?;
    let rows = s.providers.backfill_status(&s.db, &cx).await?;
    let items = s
        .providers
        .kinds()
        .into_iter()
        .map(|kind| {
            let row = rows.iter().find(|r| r.kind == kind);
            SearchKind {
                kind: kind.into(),
                running: row.is_some_and(|r| r.running),
                run_started_at: row.and_then(|r| r.run_started_at),
                completed_at: row.and_then(|r| r.completed_at),
                cleanup_blocked: row.is_some_and(|r| r.cleanup_blocked),
            }
        })
        .collect();
    Ok(Json(SearchKinds { items }))
}
#[utoipa::path(post,path="/admin/search:reindex",operation_id="admin_search_reindex",tag="admin",request_body=ReindexBody,
    responses((status=202,description="Reindex enqueued",body=ReindexAccepted),
    (status=400,description="Invalid request body",body=Problem,content_type="application/problem+json"),
    (status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
    (status=403,description="Admin access required",body=Problem,content_type="application/problem+json"),
    (status=422,description="Unknown kind",body=Problem,content_type="application/problem+json"),
    (status=503,description="Maintenance or unavailable jobs handle",body=Problem,content_type="application/problem+json")))]
async fn admin_search_reindex(
    State(s): State<Deps>,
    cx: Ctx,
    Json(mut body): Json<ReindexBody>,
) -> Result<(StatusCode, Json<ReindexAccepted>), ApiError> {
    require_admin(cx.principal())?;
    let registered = s.providers.kinds();
    if let Some(kinds) = &mut body.kinds {
        if kinds.iter().any(|k| !registered.contains(&k.as_str())) {
            return Err(
                ApiError::from_code(ErrorCode::ValidationFailed).with_errors(vec![
                    FieldError::new("/kinds", "unknown_kind", "kind is not registered"),
                ]),
            );
        }
        kinds.sort();
        kinds.dedup();
    }
    let jobs = s
        .jobs
        .get()
        .ok_or_else(|| ApiError::from_code(ErrorCode::ServiceUnavailable))?;
    let mut tx = Tx::begin(&s.db, wrapt_jobs::SCHEMA, &cx).await?;
    let mode = match body.mode {
        ReindexMode::Full => BackfillMode::Full,
        ReindexMode::Missing => BackfillMode::Missing,
    };
    let job_id = jobs
        .enqueue(&mut tx, mode.reindex_draft(body.kinds.clone()))
        .await?
        .id()
        .as_uuid();
    let kinds = body
        .kinds
        .unwrap_or_else(|| registered.into_iter().map(str::to_owned).collect());
    super::audit_change(
        &mut tx,
        &cx,
        "search.reindex.requested",
        json!({"job_id":job_id,"mode":body.mode,"kinds":kinds}),
    )
    .await?;
    tx.commit().await?;
    Ok((StatusCode::ACCEPTED, Json(ReindexAccepted { job_id })))
}
