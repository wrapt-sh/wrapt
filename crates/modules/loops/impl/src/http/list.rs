//! The loop list: `GET /loops` and `POST /loops:query` over the platform query compiler, with
//! the per-row data the grouped list shows (trigger summary, next fire, pending reviews). The
//! extras are computed per returned page with two batched statements, each carrying the Content
//! predicate again.

use axum::extract::State;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::query::QueryRequest;
use wrapt_core::{Timestamp, time::Timestamp as Ts};
use wrapt_db::Tx;
use wrapt_http::query::{QueryResult, RunInputs};
use wrapt_http::query::{RunOptions, RunProject, run_in_project};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ListQuery, ProjectParam, QueryBody};
use wrapt_loops_api::Loop;

use super::problem;
use crate::SCHEMA;
use crate::fields::fields;
use crate::repo::{LOOP_COLS, loop_row_of};
use crate::service::Service;

/// A loop in the list: the loop plus what the list shows without a second request.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct LoopListItem {
    /// The loop.
    #[serde(flatten)]
    pub(crate) loop_: Loop,
    /// The triggers of the current version (the draft's for a loop never published), for example
    /// `0 9 * * 1 (Europe/Berlin)`, or `Manual`.
    pub(crate) trigger_summary: String,
    /// The next fire of the first cron trigger while the loop is active.
    pub(crate) next_fire: Option<Timestamp>,
    /// Outputs waiting for review across the loop's runs.
    pub(crate) pending_reviews: u32,
    /// Normal runs (not skipped, not test) started in the last 7 days.
    pub(crate) runs_7d: u32,
    /// The newest run in progress (queued or running), as its ref `L-3/run-42`; null when none.
    pub(crate) running_run: Option<String>,
}

fn items_mut(result: &mut QueryResult<LoopListItem>) -> Vec<&mut LoopListItem> {
    match result {
        QueryResult::Page(page) => page.items.iter_mut().collect(),
        QueryResult::Grouped(grouped) => grouped
            .groups
            .iter_mut()
            .flat_map(|g| g.items.iter_mut())
            .collect(),
    }
}

/// The list's query: the platform's `q`, `sort`, `limit`, `cursor` and `include_total`, plus the
/// project (ADR-0112). The platform list parser refuses a parameter it does not know, so `project`
/// is read first and taken out of the text it parses.
pub(crate) struct LoopsQuery {
    project: ProjectParam,
    list: ListQuery,
}

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for LoopsQuery {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let project = ProjectParam::from_request_parts(parts, state).await?;
        let rest: Vec<&str> = parts
            .uri
            .query()
            .unwrap_or_default()
            .split('&')
            .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some("project"))
            .collect();
        let list = ListQuery::parse(&rest.join("&"))?;
        Ok(Self { project, list })
    }
}

/// Runs a collection query for the caller: visibility, lifecycle and filter apply together.
async fn run(
    s: &Service,
    cx: &Ctx,
    project: &ProjectParam,
    request: QueryRequest,
) -> Result<QueryResult<LoopListItem>, ApiError> {
    s.enabled(cx).map_err(problem)?;
    // The project (ADR-0112): `project=all` is every project the caller can see, absent is the
    // caller's only project (no filter while isolation is off), a named one is one project.
    let only = s
        .project_filter(cx.principal(), project.as_deref())
        .await
        .map_err(problem)?;
    let mut tx = Tx::begin(&s.deps.db, SCHEMA, cx).await?;
    let inputs = RunInputs {
        principal: cx.principal(),
        me: cx.actor().user_id(),
        now: cx.now(),
    };
    let mut result = run_in_project(
        &mut tx,
        &s.deps.graph,
        fields(),
        &request,
        &inputs,
        RunOptions::default(),
        RunProject {
            term: crate::repo::PROJECT_TERM,
            only,
        },
        LOOP_COLS,
        |row| {
            let loop_ = loop_row_of(row)?
                .into_loop()
                .map_err(|e| sqlx::Error::Decode(e.to_string().into()))?;
            Ok(LoopListItem {
                loop_,
                trigger_summary: String::new(),
                next_fire: None,
                pending_reviews: 0,
                runs_7d: 0,
                running_run: None,
            })
        },
    )
    .await?;
    let mut items = items_mut(&mut result);
    if items.is_empty() {
        return Ok(result);
    }
    let ids: Vec<Uuid> = items.iter().map(|i| i.loop_.id.as_uuid()).collect();
    let now: Ts = cx.now();
    let extras = s.list_extras(cx, &mut tx, &ids).await.map_err(problem)?;
    let (lines, pending, runs) = (extras.triggers, extras.pending, extras.runs_7d);
    let mut running = extras.running;
    for item in &mut items {
        let id = item.loop_.id.as_uuid();
        let triggers = lines.get(&id).map_or(&[][..], Vec::as_slice);
        item.trigger_summary = if triggers.is_empty() {
            "Manual".to_owned()
        } else {
            triggers
                .iter()
                .map(|(cron, zone)| format!("{cron} ({})", zone.as_deref().unwrap_or("UTC")))
                .collect::<Vec<_>>()
                .join("; ")
        };
        if item.loop_.status == wrapt_loops_api::LoopStatus::Active {
            item.next_fire = triggers.iter().find_map(|(cron, zone)| {
                wrapt_jobs::next_fires(cron, zone.as_deref().unwrap_or("UTC"), now, 1)
                    .ok()
                    .and_then(|fires| fires.into_iter().next())
            });
        }
        item.pending_reviews = pending.get(&id).copied().unwrap_or(0);
        item.runs_7d = runs.get(&id).copied().unwrap_or(0);
        item.running_run = running.remove(&id);
    }
    Ok(result)
}

/// Lists the loops the caller can read, filtered by the `q` text expression.
#[utoipa::path(get,path="/loops",operation_id="loops_list",tag="loops",
    params(("q"=Option<String>,Query,description="Text expression, for example `status:active owner:@me digest`; `running:true` finds the loops with a run in progress."),
        ("sort"=Option<String>,Query,description="Comma-separated fields; `-` means descending."),
        ("limit"=Option<u16>,Query,description="1 to 200; default 50."),
        ("cursor"=Option<String>,Query,description="The `next_cursor` of the previous page."),
        ("include_total"=Option<bool>,Query,description="Add the total, capped at 10,000."),
        ("project"=Option<String>,Query,description="The platform project, by slug or id, or `all` for every project you can see. Absent: your only project (every loop while project isolation is off).")),
    responses((status=200,description="A page of loops",body=QueryResult<LoopListItem>)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    LoopsQuery { project, list }: LoopsQuery,
) -> Result<Json<QueryResult<LoopListItem>>, ApiError> {
    let request = list.into_request(fields())?;
    run(&s, &cx, &project, request).await.map(Json)
}

/// Runs a structured collection query, flat or grouped. A read: it bypasses idempotency.
#[utoipa::path(post,path="/loops:query",operation_id="loops_query",tag="loops",
    params(("project"=Option<String>,Query,description="The platform project, by slug or id, or `all`. Absent: your only project (every loop while project isolation is off).")),
    request_body=QueryRequest,
    responses((status=200,description="A page of loops, or groups of them when `group_by` is set",body=QueryResult<LoopListItem>)))]
async fn query(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    QueryBody(request): QueryBody,
) -> Result<Json<QueryResult<LoopListItem>>, ApiError> {
    run(&s, &cx, &project, request).await.map(Json)
}

pub(super) fn routes() -> ApiRouter<Service> {
    ApiRouter::new()
        .routes(routes!(list))
        .routes(routes!(query))
}
