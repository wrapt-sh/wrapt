//! Thin command handlers; authorization and mutation stay in the service.
use super::*;
use wrapt_http::ResponseResources;

macro_rules! body {
    ($name:ident,$command:ty) => {
        #[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
        #[serde(transparent)]
        pub(crate) struct $name(#[garde(skip)] pub(crate) $command);
    };
}
body!(MoveBody, MoveTask);
body!(RelationBody, NewRelation);
body!(DescriptionBody, EditDescription);
body!(VisibilityBody, SetVisibility);
body!(TasksBatchBody, BatchUpdate);
body!(AcceptBody, AcceptSuggestion);
body!(DismissBody, DismissSuggestion);

/// Links a pull request to a task by its GitHub address.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = LinkCode)]
pub(crate) struct CodeLinkBody {
    /// `https://github.com/<owner>/<repo>/pull/<n>`, with an optional sub-page, query or fragment.
    #[garde(skip)]
    pub(crate) url: String,
    /// Whether merging completes the task; defaults to true.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) closing: Option<bool>,
}

/// Accepts a suggestion into todo or backlog, optionally assigning and parenting it.
#[utoipa::path(post,path="/tasks/{key}:accept",operation_id="tasks_accept",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),request_body=AcceptBody,
    responses((status=200,description="Accepted task",body=Task,headers(("ETag"=String)))))]
pub(crate) async fn accept(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<AcceptBody>,
) -> Result<Response, ApiError> {
    let task = s
        .suggestion_accept(
            &cx,
            &key,
            body.0,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&s, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}

/// Dismisses or withdraws a suggestion; a merge records a relation under both tasks' ACLs.
#[utoipa::path(post,path="/tasks/{key}:dismiss",operation_id="tasks_dismiss",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),request_body=DismissBody,
    responses((status=200,description="Dismissed suggestion",body=Task,headers(("ETag"=String)))))]
pub(crate) async fn dismiss(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<DismissBody>,
) -> Result<Response, ApiError> {
    let task = s
        .suggestion_dismiss(
            &cx,
            &key,
            body.0,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&s, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}

/// Updates up to 200 tasks (20 for agents), with one ordered result per item.
/// Atomic failures report the failing item's problem and 409 for every rolled-back item.
#[utoipa::path(post,path="/tasks:batchUpdate",operation_id="tasks_batch_update",tag="tasks",
    params(("Idempotency-Key"=Option<String>,Header)),request_body=TasksBatchBody,
    responses((status=200,description="Ordered item results",body=Vec<BatchUpdateResult>)))]
pub(crate) async fn batch_update(
    State(s): State<Service>,
    cx: Ctx,
    idempotency: IdempotencyKey,
    Json(body): Json<TasksBatchBody>,
) -> Result<Response, ApiError> {
    let done = s
        .batch_command(&cx, body.0, idempotency.0.as_deref())
        .await
        .map_err(failure)?;
    Ok((
        axum::Extension(ResponseResources(done.resources)),
        Json(done.results),
    )
        .into_response())
}

/// Subscribes the readable caller, idempotently.
#[utoipa::path(post,path="/tasks/{key}:subscribe",operation_id="tasks_subscribe",tag="tasks",params(("key"=String,Path),("Idempotency-Key"=Option<String>,Header)),
    responses((status=204,description="Subscribed")))]
pub(crate) async fn subscribe(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<StatusCode, ApiError> {
    s.subscription(&cx, &key, true).await.map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Unsubscribes the readable caller, idempotently.
#[utoipa::path(post,path="/tasks/{key}:unsubscribe",operation_id="tasks_unsubscribe",tag="tasks",params(("key"=String,Path),("Idempotency-Key"=Option<String>,Header)),
    responses((status=204,description="Unsubscribed")))]
pub(crate) async fn unsubscribe(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<StatusCode, ApiError> {
    s.subscription(&cx, &key, false).await.map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Marks a readable task as the caller's favourite, idempotently.
#[utoipa::path(post,path="/tasks/{key}:favourite",operation_id="tasks_favourite",tag="tasks",params(("key"=String,Path),("Idempotency-Key"=Option<String>,Header)),
    responses((status=204,description="Favourited")))]
pub(crate) async fn favourite(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<StatusCode, ApiError> {
    s.favourite(&cx, &key, true).await.map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Removes the caller's favourite mark, idempotently.
#[utoipa::path(post,path="/tasks/{key}:unfavourite",operation_id="tasks_unfavourite",tag="tasks",params(("key"=String,Path),("Idempotency-Key"=Option<String>,Header)),
    responses((status=204,description="Unfavourited")))]
pub(crate) async fn unfavourite(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<StatusCode, ApiError> {
    s.favourite(&cx, &key, false).await.map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Lists the caller's favourite task keys that the caller can still read.
#[utoipa::path(get,path="/tasks:favourites",operation_id="tasks_favourites",tag="tasks",
    responses((status=200,description="The caller's favourite task keys",body=TaskFavourites)))]
pub(crate) async fn favourites(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<TaskFavourites>, ApiError> {
    Ok(Json(s.favourites(&cx).await.map_err(failure)?))
}

/// Shares work or applies a producer's privacy narrowing, atomically removing outside recipients.
#[utoipa::path(post,path="/tasks/{key}:setVisibility",operation_id="tasks_set_visibility",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),request_body=VisibilityBody,
    responses((status=200,description="Task with its new ACL",body=Task,headers(("ETag"=String)))))]
pub(crate) async fn set_visibility(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<VisibilityBody>,
) -> Result<Response, ApiError> {
    let task = s
        .visibility_set(
            &cx,
            &key,
            body.0,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&s, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}

/// Removes the source excerpt for a producer or administrator in any status.
#[utoipa::path(post,path="/tasks/{key}:clearSourceExcerpt",operation_id="tasks_clear_source_excerpt",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="Task without a source excerpt",body=Task,headers(("ETag"=String)))))]
pub(crate) async fn clear_source_excerpt(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    let task = s
        .excerpt_clear(
            &cx,
            &key,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&s, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}

/// Saves or merges a Markdown description against its base revision.
#[utoipa::path(post,path="/tasks/{key}:editDescription",operation_id="tasks_edit_description",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),request_body=DescriptionBody,
    responses((status=200,description="Updated task",body=Task,headers(("ETag"=String))),
        (status=412,description="RFC 9457 problem. A failed version precondition carries current and current_version. A description merge conflict adds the flattened [DescriptionConflict](#/components/schemas/DescriptionConflict) extension members, plus current_version; merged_with_markers is absent when the base is unknown or expired.",body=Problem,content_type="application/problem+json")))]
pub(crate) async fn edit_description(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<DescriptionBody>,
) -> Result<Response, ApiError> {
    let task = s
        .description_edit(
            &cx,
            &key,
            body.0,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&s, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}

/// Reorders work relative to the anchors' current neighbours.
#[utoipa::path(post,path="/tasks/{key}:move",operation_id="tasks_move",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),request_body=MoveBody,
    responses((status=200,description="Moved task",body=Task,headers(("ETag"=String)))))]
pub(crate) async fn move_task(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<MoveBody>,
) -> Result<Response, ApiError> {
    let task = s
        .move_command(
            &cx,
            &key,
            body.0,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&s, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}

/// Where to move a task (ADR-0112).
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MoveToProjectBody {
    /// The target project, a slug or an id. The caller needs write access in it.
    #[garde(length(min = 1))]
    pub(crate) project: String,
    /// Remove the task's labels that the target project does not have instead of refusing the move
    /// with `409 tasks.move_catalog_mismatch`. Types and custom fields are never dropped.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) drop_labels: bool,
}

/// Moves a top-level task and its sub-tasks to another project.
#[utoipa::path(post,path="/tasks/{key}:moveToProject",operation_id="tasks_move_to_project",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),request_body=MoveToProjectBody,
    responses((status=200,description="The task in its project",body=Task,headers(("ETag"=String)))))]
pub(crate) async fn move_to_project(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<MoveToProjectBody>,
) -> Result<Response, ApiError> {
    let task = s
        .move_to_project(
            &cx,
            &key,
            &body.project,
            body.drop_labels,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&s, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}

/// Lists only relations whose two endpoints the caller can read.
#[utoipa::path(get,path="/tasks/{key}/relations",operation_id="tasks_relations_list",tag="tasks",params(("key"=String,Path)),
    responses((status=200,description="Visible relations",body=Vec<Relation>)))]
pub(crate) async fn relations_list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let (relations, resources) = s.relations_list(&cx, &key).await.map_err(failure)?;
    Ok((
        axum::Extension(ResponseResources(resources)),
        Json(relations),
    )
        .into_response())
}

/// Adds a graph-mirrored relation; a duplicate cancels the source and copies subscribers.
#[utoipa::path(post,path="/tasks/{key}/relations",operation_id="tasks_relations_add",tag="tasks",params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),request_body=RelationBody,
    responses((status=201,description="Relation",body=Relation)))]
pub(crate) async fn relations_add(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<RelationBody>,
) -> Result<Response, ApiError> {
    let done = s
        .relation_add(
            &cx,
            &key,
            body.0,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok((
        StatusCode::CREATED,
        axum::Extension(ResponseResources(done.resources)),
        Json(done.relation),
    )
        .into_response())
}

/// Removes a relation from Tasks and the graph in the same transaction.
#[utoipa::path(delete,path="/tasks/{key}/relations/{id}",operation_id="tasks_relations_remove",tag="tasks",params(("key"=String,Path),("id"=Uuid,Path),("If-Match"=Option<String>,Header)),
    responses((status=204,description="Removed")))]
pub(crate) async fn relations_remove(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
) -> Result<StatusCode, ApiError> {
    s.relation_remove(
        &cx,
        &key,
        RelationId::from_uuid(id),
        precondition(&if_match, None)?.expected(),
        idempotency.0.as_deref(),
    )
    .await
    .map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Lists the live pull requests and branches linked to a task, pull requests first, newest first.
#[utoipa::path(get,path="/tasks/{key}/code-links",operation_id="tasks_list_code_links",tag="tasks",params(("key"=String,Path)),
    responses((status=200,description="Live code links",body=Vec<CodeLink>)))]
pub(crate) async fn code_links_list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    let (links, resources) = s.code_links_list(&cx, &key).await.map_err(failure)?;
    Ok((axum::Extension(ResponseResources(resources)), Json(links)).into_response())
}

/// Links a pull request by URL as the caller; the status rules apply (ADR-0035).
#[utoipa::path(post,path="/tasks/{key}/code-links",operation_id="tasks_link_code",tag="tasks",params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),request_body=CodeLinkBody,
    responses((status=201,description="Code link",body=CodeLink)))]
pub(crate) async fn code_links_add(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<CodeLinkBody>,
) -> Result<Response, ApiError> {
    let parsed = crate::github::url::parse(&body.url).map_err(problem)?;
    let (link, resources) = s
        .link_pull_request_cmd(
            &cx,
            &key,
            LinkPullRequest {
                repository: parsed.repository,
                number: parsed.number,
                closing: body.closing,
                source: LinkOrigin::Api,
            },
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok((
        StatusCode::CREATED,
        axum::Extension(ResponseResources(resources)),
        Json(link),
    )
        .into_response())
}

/// Unlinks a code link: the row stays as a tombstone that detection never revives.
#[utoipa::path(delete,path="/tasks/{key}/code-links/{id}",operation_id="tasks_unlink_code",tag="tasks",params(("key"=String,Path),("id"=Uuid,Path),("If-Match"=Option<String>,Header)),
    responses((status=204,description="Unlinked")))]
pub(crate) async fn code_links_remove(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, Uuid)>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
) -> Result<StatusCode, ApiError> {
    s.unlink_code_cmd(
        &cx,
        &key,
        id,
        precondition(&if_match, None)?.expected(),
        idempotency.0.as_deref(),
    )
    .await
    .map_err(failure)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) fn routes() -> ApiRouter<Service> {
    // The 412 is a Problem on the wire; its description links these flattened extensions.
    let (mut schemas, paths, router) = routes!(edit_description);
    schemas.push((
        DescriptionConflict::name().into_owned(),
        <DescriptionConflict as utoipa::PartialSchema>::schema(),
    ));
    DescriptionConflict::schemas(&mut schemas);
    ApiRouter::new()
        .routes(routes!(accept))
        .routes(routes!(dismiss))
        .routes(routes!(move_task))
        .routes(routes!(move_to_project))
        .routes(routes!(relations_list, relations_add))
        .routes(routes!(relations_remove))
        .routes(routes!(code_links_list, code_links_add))
        .routes(routes!(code_links_remove))
        .routes((schemas, paths, router))
        .routes(routes!(set_visibility))
        .routes(routes!(clear_source_excerpt))
        .routes(routes!(batch_update))
        .routes(routes!(subscribe))
        .routes(routes!(unsubscribe))
        .routes(routes!(favourite))
        .routes(routes!(unfavourite))
        .routes(routes!(favourites))
}
