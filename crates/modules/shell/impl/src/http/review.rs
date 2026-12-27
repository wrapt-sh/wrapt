//! Thin REST surface for proposal submission, reads and human decisions (D15).
use super::ShellHttp;
use super::review_dto::*;
use crate::review::{self, decide, read};
use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use wrapt_core::page::{Cursor, Page};
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::{
    ApiError, Ctx, IdempotencyKey, IfMatch, IfNoneMatch, Json, ProjectParam, ResponseResources,
    Versioned, precondition,
};
use wrapt_shell_api::{Proposal, ProposalService, ShellError};

fn problem(e: ShellError) -> ApiError {
    match e {
        ShellError::Stale { current } => {
            ApiError::from_code(ErrorCode::ProposalStale).with_extension("current", current)
        }
        ShellError::RevertConflict { current } => {
            ApiError::from_code(ErrorCode::RevertConflict).with_extension("current", current)
        }
        e => e.into(),
    }
}
async fn submit_problem(
    deps: &crate::ShellDeps,
    cx: &wrapt_core::Ctx,
    target: Option<&wrapt_core::refs::Ref>,
    error: ShellError,
) -> ApiError {
    let ShellError::Stale { current } = error else {
        return problem(error);
    };
    let Some(target) = target else {
        return problem(ShellError::Stale { current });
    };
    let result = async {
        let mut tx = wrapt_db::Tx::begin(&deps.db, crate::SCHEMA, cx)
            .await
            .map_err(crate::inbox::internal)?;
        let resolved = deps
            .graph
            .resolve_one(&mut tx, cx.principal(), target)
            .await
            .map_err(crate::inbox::internal)?;
        let id = resolved.id.ok_or(ShellError::NotFound)?;
        if !deps
            .graph
            .entity_acl(&mut tx, cx.principal(), &[id])
            .await
            .map_err(crate::inbox::internal)?
            .contains_key(&id)
        {
            return Err(ShellError::NotFound);
        }
        tx.rollback().await.map_err(crate::inbox::internal)?;
        Ok(id)
    }
    .await;
    match result {
        Ok(id) => ApiError::from_code(ErrorCode::ProposalStale).with_current(id, current),
        Err(error) => problem(error),
    }
}

fn invalid(message: &str) -> ApiError {
    ApiError::new(Problem::new(ErrorCode::InvalidQuery).detail(message))
}
fn params(raw: Option<&str>) -> Result<(read::Filters, Option<String>, u16), ApiError> {
    let mut f = read::Filters::default();
    let mut cursor = None;
    let mut limit = 50;
    let mut seen = std::collections::BTreeSet::new();
    for (name, value) in form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
        if !seen.insert(name.to_string()) {
            return Err(invalid("a query parameter was repeated"));
        }
        match name.as_ref() {
            "state" => {
                f.state = Some(
                    value
                        .parse()
                        .map_err(|_| invalid("unknown proposal state"))?,
                );
            }
            "source" => f.source = Some(value.into_owned()),
            "kind" => f.kind = Some(value.into_owned()),
            "target" => {
                let reference: wrapt_core::refs::Ref = value
                    .parse()
                    .map_err(|_| invalid("invalid target reference"))?;
                f.target = Some(reference.to_string());
            }
            "reviewer" if value == "me" => f.reviewer_me = true,
            "test" => {
                f.test = value
                    .parse()
                    .map_err(|_| invalid("test must be true or false"))?;
            }
            "cursor" => cursor = Some(value.into_owned()),
            "limit" => {
                limit = value
                    .parse::<u16>()
                    .ok()
                    .filter(|n| (1..=200).contains(n))
                    .ok_or_else(|| invalid("limit must be from 1 to 200"))?;
            }
            _ => return Err(invalid("unknown query parameter")),
        }
    }
    Ok((f, cursor, limit))
}
fn versioned(p: Proposal, target: Option<uuid::Uuid>) -> Result<Versioned<ProposalDto>, ApiError> {
    let v = p.version;
    let response = Versioned::new(v, ProposalDto::try_from(p)?).varies_with_access();
    Ok(match target {
        Some(id) => response.resource(id),
        None => response,
    })
}

async fn decision_problem(
    deps: &crate::ShellDeps,
    cx: &wrapt_core::Ctx,
    key: &str,
    error: decide::DecideError,
) -> ApiError {
    let (code, current, version, target) = match error {
        decide::DecideError::Stale {
            current,
            version,
            target,
        } => (ErrorCode::ProposalStale, current, Some(version), target),
        decide::DecideError::RevertConflict { current, target } => {
            (ErrorCode::RevertConflict, current, None, target)
        }
        decide::DecideError::Reasoned {
            code,
            reason,
            message,
        } => {
            return ApiError::from_code(code)
                .with_detail(message)
                .with_extension("reason", reason);
        }
        other => return other.into(),
    };
    // The stale marker committed in A. Recheck visibility before exposing the handler's
    // current values or the proposal's new ETag, including on idempotent HTTP replays.
    let visible = async {
        let mut tx = wrapt_db::Tx::begin(&deps.db, crate::SCHEMA, cx)
            .await
            .map_err(crate::inbox::internal)?;
        read::row(&mut tx, cx.principal(), key, false).await?;
        tx.rollback().await.map_err(crate::inbox::internal)
    }
    .await;
    if let Err(error) = visible {
        return problem(error);
    }
    let error = ApiError::from_code(code);
    let error = match target {
        Some(id) => error.with_current(id, current),
        None => error.with_extension("current", current),
    };
    let Some(version) = version else {
        return error;
    };
    match axum::http::HeaderValue::from_str(&format!("\"{}\"", version.get())) {
        Ok(tag) => error.with_header(axum::http::header::ETAG, tag),
        Err(_) => ApiError::from_code(ErrorCode::Internal),
    }
}

#[utoipa::path(post,path="/review/proposals/{key}:revert",operation_id="review_proposals_revert",tag="review",params(("key"=String,Path),("If-Match"=Option<String>,Header,description="Required proposal version")),request_body=WithdrawBody,responses((status=200,description="Proposal after the revert attempt",body=ProposalDto,headers(("ETag"=String,description="Proposal version")))))]
pub(super) async fn revert(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<WithdrawBody>,
) -> Result<Response, ApiError> {
    review::require_write(ctx.principal())?;
    let expected = precondition(&if_match, None)?.expected();
    let row = match decide::revert(&st.deps, &ctx, &key, expected, body.note).await {
        Ok(row) => row,
        Err(error) => return Err(decision_problem(&st.deps, &ctx, &key, error).await),
    };
    // Reverting a creation can remove the target. Return the authorized operation's metadata;
    // a later GET uses the target's live read rule before rendering a diff.
    Ok(versioned(
        read::present(&st.deps, &ctx, &row, false)
            .await
            .map_err(problem)?,
        row.target_id,
    )?
    .into_response())
}
fn target_version(value: Option<i64>) -> Result<Option<wrapt_core::Version>, ApiError> {
    value
        .map(|v| {
            wrapt_core::Version::try_from(v).map_err(|_| {
                problem(ShellError::Invalid(
                    "target_version must be positive".into(),
                ))
            })
        })
        .transpose()
}

#[utoipa::path(post,path="/review/proposals/{key}:approve",operation_id="review_proposals_approve",tag="review",params(("key"=String,Path),("If-Match"=Option<String>,Header,description="Required proposal version")),request_body=ApproveBody,responses((status=200,description="Approved proposal after the apply attempt",body=ProposalDto,headers(("ETag"=String,description="Proposal version")))))]
pub(super) async fn approve(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<ApproveBody>,
) -> Result<Response, ApiError> {
    review::require_write(ctx.principal())?;
    let expected = precondition(&if_match, None)?.expected();
    let row = decide::approve(
        &st.deps,
        &ctx,
        &key,
        expected,
        body.edits,
        body.note,
        target_version(body.target_version)?,
    )
    .await;
    let row = match row {
        Ok(row) => row,
        Err(error) => return Err(decision_problem(&st.deps, &ctx, &key, error).await),
    };
    Ok(versioned(
        read::present(&st.deps, &ctx, &row, true)
            .await
            .map_err(problem)?,
        row.target_id,
    )?
    .into_response())
}

#[utoipa::path(post,path="/review/proposals/{key}:retry",operation_id="review_proposals_retry",tag="review",params(("key"=String,Path),("If-Match"=Option<String>,Header,description="Required proposal version")),request_body=RetryBody,responses((status=200,description="Proposal after the retry attempt",body=ProposalDto,headers(("ETag"=String,description="Proposal version")))))]
pub(super) async fn retry(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<RetryBody>,
) -> Result<Response, ApiError> {
    review::require_write(ctx.principal())?;
    let expected = precondition(&if_match, None)?.expected();
    let row = match decide::retry(
        &st.deps,
        &ctx,
        &key,
        expected,
        target_version(body.target_version)?,
    )
    .await
    {
        Ok(row) => row,
        Err(error) => return Err(decision_problem(&st.deps, &ctx, &key, error).await),
    };
    Ok(versioned(
        read::present(&st.deps, &ctx, &row, true)
            .await
            .map_err(problem)?,
        row.target_id,
    )?
    .into_response())
}

#[utoipa::path(post,path="/review/proposals",operation_id="review_proposals_create",tag="review",params(("Idempotency-Key"=Option<String>,Header,description="Required for agents."),("project"=Option<String>,Query,description="The project a creation lands in, a slug or id; wins over the body's `project`.")),request_body=CreateProposalBody,responses((status=201,description="Proposal created",body=ProposalDto),(status=200,description="Identical domain submission replayed",body=ProposalDto)))]
pub(super) async fn create(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    idempotency: IdempotencyKey,
    project: ProjectParam,
    Json(body): Json<CreateProposalBody>,
) -> Result<Response, ApiError> {
    review::require_write(ctx.principal())?;
    if review::is_agent(&ctx) && idempotency.0.is_none() {
        return Err(ApiError::from_code(ErrorCode::PreconditionRequired));
    }
    let mut draft: wrapt_shell_api::ProposalDraft = body.try_into().map_err(problem)?;
    draft.project = project.or(draft.project.as_deref()).map(str::to_owned);
    let target_ref = draft.target_ref.clone();
    let submitted = match (review::Store {
        deps: st.deps.clone(),
    })
    .submit(&ctx, draft)
    .await
    {
        Ok(submitted) => submitted,
        Err(error) => return Err(submit_problem(&st.deps, &ctx, target_ref.as_ref(), error).await),
    };
    let key = submitted.proposal.key.to_string();
    let target = read::get(&st.deps, &ctx, &key).await.map_err(problem)?.1;
    let response = versioned(submitted.proposal, target)?;
    Ok(if submitted.replayed {
        response.into_response()
    } else {
        response.created(format!("/api/v1/review/proposals/{key}"))
    })
}
#[utoipa::path(get,path="/review/proposals",operation_id="review_proposals_list",tag="review",params(("state"=Option<String>,Query),("source"=Option<String>,Query),("kind"=Option<String>,Query),("target"=Option<String>,Query),("reviewer"=Option<String>,Query),("test"=Option<bool>,Query),("cursor"=Option<String>,Query),("limit"=Option<u16>,Query)),responses((status=200,description="Proposals visible on their current target ACL",body=Page<ProposalDto>)))]
pub(super) async fn list(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let (filters, cursor, limit) = params(raw.as_deref())?;
    let page = read::list(&st.deps, &ctx, &filters, cursor.as_deref(), limit).await?;
    let mut items = Vec::new();
    let mut resources = Vec::new();
    for row in &page.rows {
        items.push(ProposalDto::try_from(
            read::present(&st.deps, &ctx, row, false)
                .await
                .map_err(problem)?,
        )?);
        resources.extend(row.target_id);
    }
    let mut response = Json(Page::new(items, page.next.map(Cursor::new))).into_response();
    response
        .extensions_mut()
        .insert(ResponseResources(resources));
    Ok(response)
}
#[utoipa::path(get,path="/review/proposals/{key}",operation_id="review_proposals_get",tag="review",params(("key"=String,Path)),responses((status=200,description="Projected proposal and effective diff",body=ProposalDto,headers(("ETag"=String,description="Proposal version")))))]
pub(super) async fn get(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(key): Path<String>,
    none_match: IfNoneMatch,
) -> Result<Response, ApiError> {
    let (p, target) = read::get(&st.deps, &ctx, &key).await.map_err(problem)?;
    Ok(versioned(p, target)?.respond(&none_match))
}
#[utoipa::path(post,path="/review/proposals/{key}:reject",operation_id="review_proposals_reject",tag="review",params(("key"=String,Path),("If-Match"=Option<String>,Header,description="Required proposal version")),request_body=RejectBody,responses((status=200,description="Rejected proposal",body=ProposalDto)))]
pub(super) async fn reject(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<RejectBody>,
) -> Result<Response, ApiError> {
    review::require_write(ctx.principal())?;
    let expected = precondition(&if_match, None)?.expected();
    let reason = body
        .reason_code
        .parse()
        .map_err(|_| problem(ShellError::Invalid("unknown rejection reason".into())))?;
    let row = decide::reject(
        &st.deps,
        &ctx,
        &key,
        expected,
        reason,
        body.detail_code,
        body.note,
    )
    .await?;
    Ok(versioned(
        read::present(&st.deps, &ctx, &row, true)
            .await
            .map_err(problem)?,
        row.target_id,
    )?
    .into_response())
}
#[utoipa::path(post,path="/review/proposals/{key}:withdraw",operation_id="review_proposals_withdraw",tag="review",params(("key"=String,Path),("If-Match"=Option<String>,Header,description="Required for agents")),request_body=WithdrawBody,responses((status=200,description="Withdrawn proposal",body=ProposalDto)))]
pub(super) async fn withdraw(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<WithdrawBody>,
) -> Result<Response, ApiError> {
    review::require_write(ctx.principal())?;
    let expected = precondition(&if_match, None)?.expected();
    let row = decide::withdraw(&st.deps, &ctx, &key, expected, body.note).await?;
    Ok(versioned(
        read::present(&st.deps, &ctx, &row, true)
            .await
            .map_err(problem)?,
        row.target_id,
    )?
    .into_response())
}
