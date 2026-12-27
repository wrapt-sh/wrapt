//! The Inbox handlers (plan D8).

use axum::extract::{Path, RawQuery, State};
use axum::response::{IntoResponse, Response};
use uuid::Uuid;
use wrapt_core::page::{Cursor, Page};
use wrapt_core::{ErrorCode, FieldError, Problem, Version};
use wrapt_http::{ApiError, Ctx, IfMatch, Json, ResponseResources, Versioned, precondition};
use wrapt_shell_api::ShellError;

use super::ShellHttp;
use super::dto::{
    BatchAction, BatchBody, BatchResult, InboxCounts, InboxItem, InboxProject, InboxTab,
    NotificationTitle, SnoozeBody,
};
use crate::inbox::{self, Change, ChangeError, ListRow, Tab};

const DEFAULT_LIMIT: u16 = 50;
const MAX_LIMIT: u16 = 200;

fn invalid_query(name: &str, message: &str) -> ApiError {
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

struct ListParams {
    tab: Tab,
    cursor: Option<String>,
    limit: u16,
}

/// `tab` (default `all`), `cursor` and `limit` (1 to 200, default 50); anything else, or a
/// repeated parameter, is `invalid_query`.
fn parse_list(raw: Option<&str>) -> Result<ListParams, ApiError> {
    let mut out = ListParams {
        tab: Tab::All,
        cursor: None,
        limit: DEFAULT_LIMIT,
    };
    let mut seen: Vec<String> = Vec::new();
    for (name, value) in form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
        let name = name.into_owned();
        if seen.contains(&name) {
            return Err(invalid_query(&name, "given more than once"));
        }
        match name.as_str() {
            "tab" => {
                out.tab = Tab::parse(&value).ok_or_else(|| {
                    invalid_query(
                        "tab",
                        "expected all, needs_action, mentions, review, done or snoozed",
                    )
                })?;
            }
            "cursor" => {
                if value.is_empty() {
                    return Err(invalid_query("cursor", "must not be empty"));
                }
                out.cursor = Some(value.into_owned());
            }
            "limit" => {
                let n: u16 = value
                    .parse()
                    .ok()
                    .filter(|n| (1..=MAX_LIMIT).contains(n))
                    .ok_or_else(|| invalid_query("limit", "expected a number from 1 to 200"))?;
                out.limit = n;
            }
            _ => return Err(invalid_query(&name, "unknown parameter")),
        }
        seen.push(name);
    }
    Ok(out)
}

fn corrupt(error: impl std::fmt::Display) -> ApiError {
    inbox::internal(error).into()
}

fn item(st: &ShellHttp, row: ListRow) -> Result<InboxItem, ApiError> {
    let ListRow {
        item: row,
        group_count,
        folded_count,
        project_id,
    } = row;
    let actor_kind = row
        .actor
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("system")
        .to_owned();
    let actor_user_id = row
        .actor
        .get("user_id")
        .and_then(serde_json::Value::as_str)
        .and_then(|s| s.parse().ok());
    let done_allowed = row.overflow
        || st
            .deps
            .registry
            .spec(&row.type_id)
            .is_none_or(|spec| spec.done_allowed);
    Ok(InboxItem {
        id: row.id,
        version: row.version,
        class: row.class().map_err(corrupt)?,
        severity: row.severity().map_err(corrupt)?,
        lifecycle: row.lifecycle().map_err(corrupt)?,
        state: row.state().map_err(corrupt)?,
        primary_action: row.primary_action().map_err(corrupt)?,
        type_id: row.type_id,
        title: row.title,
        body_md: row.body_md,
        subject_ref: row.subject_ref,
        source_ref: row.source_ref,
        group_key: row.group_key,
        group_count,
        folded_count,
        due_at: row.due_at,
        snoozed_until: row.snoozed_until,
        seen_at: row.seen_at,
        resolved_reason: row.resolved_reason,
        overflow: row.overflow,
        done_allowed,
        actor_kind,
        actor_user_id,
        project: None,
        project_id,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn items(st: &ShellHttp, rows: Vec<ListRow>) -> Result<Vec<InboxItem>, ApiError> {
    rows.into_iter().map(|r| item(st, r)).collect()
}

/// Fills the `project` ref of `items` (ADR-0112): the item's project as a name chip, only when
/// the caller is a member of it (`principal.projects`); a null project, an unknown one or one the
/// caller cannot reach is left out, never invented.
async fn attach_projects(
    st: &ShellHttp,
    ctx: &Ctx,
    items: &mut [InboxItem],
) -> Result<(), ApiError> {
    let mut known: std::collections::HashMap<Uuid, Option<InboxProject>> =
        std::collections::HashMap::new();
    for item in items.iter_mut() {
        let Some(project) = item.project_id else {
            continue;
        };
        if !ctx.principal().projects.contains(project) {
            continue;
        }
        if let Some(found) = known.get(&project) {
            item.project.clone_from(found);
            continue;
        }
        let found = st
            .deps
            .projects
            .find(&project.to_string())
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "the projects directory failed");
                ApiError::from(ShellError::Unavailable("projects".to_owned()))
            })?
            .map(|r| InboxProject {
                id: r.project.id.as_uuid(),
                slug: r.project.slug,
                name: r.project.name,
            });
        item.project.clone_from(&found);
        known.insert(project, found);
    }
    Ok(())
}

fn id_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse()
        .map_err(|_| ApiError::from_code(ErrorCode::NotFound))
}

/// Lists the caller's own Inbox items of one tab.
#[utoipa::path(
    get,
    path = "/inbox/items",
    operation_id = "inbox_items_list",
    tag = "inbox",
    params(
        ("tab" = inline(Option<InboxTab>), Query, description = "The tab (default `all`)."),
        ("limit" = Option<u16>, Query, description = "Page size, 1 to 200 (default 50)."),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page of the same tab."),
    ),
    responses((status = 200, description = "A page of the caller's items", body = Page<InboxItem>))
)]
pub(super) async fn list(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    RawQuery(raw): RawQuery,
) -> Result<Json<Page<InboxItem>>, ApiError> {
    let params = parse_list(raw.as_deref())?;
    let (rows, next) = inbox::list_items(
        &st.deps,
        &ctx,
        params.tab,
        params.cursor.as_deref(),
        params.limit,
    )
    .await?;
    let mut items = items(&st, rows)?;
    attach_projects(&st, &ctx, &mut items).await?;
    Ok(Json(Page::new(items, next.map(Cursor::new))))
}

/// The number of rows in each tab and of unread ones.
#[utoipa::path(
    get,
    path = "/inbox/counts",
    operation_id = "inbox_counts_get",
    tag = "inbox",
    responses((status = 200, description = "The counts", body = InboxCounts))
)]
pub(super) async fn counts(
    State(st): State<ShellHttp>,
    ctx: Ctx,
) -> Result<Json<InboxCounts>, ApiError> {
    let c = inbox::count_items(&st.deps, &ctx).await?;
    Ok(Json(InboxCounts {
        all: c.all,
        needs_action: c.needs_action,
        mentions: c.mentions,
        review: c.review,
        done: c.done,
        snoozed: c.snoozed,
        unread: c.unread,
    }))
}

/// The title to show for the notification of one of the caller's own items: the caller's push
/// title setting applied (`Wrapt`, or the item's title) and the title replaced by
/// `An item in {Module}` for a subject with a restricted data class. A read with no side effect;
/// the item is not marked seen. Another person's item, a missing one and one the caller cannot
/// read are `404`.
#[utoipa::path(
    get,
    path = "/inbox/items/{id}/notification",
    operation_id = "inbox_item_notification_get",
    tag = "inbox",
    params(("id" = Uuid, Path, description = "The item's id.")),
    responses(
        (status = 200, description = "The notification title", body = NotificationTitle),
        (status = 404, description = "Not one of the caller's readable items", body = Problem,
            content_type = "application/problem+json"),
    )
)]
pub(super) async fn notification(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<NotificationTitle>, ApiError> {
    let id = id_of(&id)?;
    let title = crate::push::notification_title_for(&st.deps, &ctx, id)
        .await?
        .ok_or_else(|| ApiError::from_code(ErrorCode::NotFound))?;
    Ok(Json(NotificationTitle { title }))
}

/// The graph entities the rows' content comes from, so that a replay of the stored response is
/// authorized for each again (ADR-0004 "Replays never outlive access"). An item without a
/// subject declares none: its content is the recipient's own, but the idempotency layer cannot
/// replay a body that declares no resource, so a retry of a request that returned only such
/// items is refused with `409` (`completed_status` 200) and the client reads the items instead.
fn subjects(rows: &[ListRow]) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = rows.iter().filter_map(|r| r.item.subject_id).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn declared<T: serde::Serialize>(body: T, subjects: Vec<Uuid>) -> Response {
    let mut response = Json(body).into_response();
    if !subjects.is_empty() {
        response
            .extensions_mut()
            .insert(ResponseResources(subjects));
    }
    response
}

async fn act_one(
    st: &ShellHttp,
    ctx: &Ctx,
    id: &str,
    change: Change<'_>,
) -> Result<Response, ApiError> {
    let id = id_of(id)?;
    let mut rows = inbox::change_items(&st.deps, ctx, &[id], &[], change)
        .await
        .map_err(|e| action_problem(st, e, false))?
        .items;
    let row = rows
        .pop()
        .ok_or_else(|| ApiError::from_code(ErrorCode::NotFound))?;
    let subjects = subjects(std::slice::from_ref(&row));
    let mut body = item(st, row)?;
    attach_projects(st, ctx, std::slice::from_mut(&mut body)).await?;
    let version = Version::try_from(body.version).map_err(corrupt)?;
    let mut response = Versioned::new(version, body);
    for subject in subjects {
        response = response.resource(subject);
    }
    Ok(response.into_response())
}

fn action_problem(st: &ShellHttp, error: ChangeError, batch: bool) -> ApiError {
    match error {
        ChangeError::Shell(error) => error.into(),
        ChangeError::VersionConflict { stale, mut current } => {
            let error = ApiError::from(ShellError::VersionConflict);
            if batch {
                return error.with_errors(
                    stale
                        .into_iter()
                        .map(|i| {
                            FieldError::new(
                                format!("/items/{i}/expected_version"),
                                "version_conflict",
                                "the item's lifecycle version has changed",
                            )
                        })
                        .collect(),
                );
            }
            let Some(row) = current.pop() else {
                return ApiError::from_code(ErrorCode::NotFound);
            };
            let subject = row.item.subject_id;
            let body =
                match item(st, row).and_then(|body| serde_json::to_value(body).map_err(corrupt)) {
                    Ok(body) => body,
                    Err(error) => return error,
                };
            let error = error.with_extension("current_version", body["version"].clone());
            match subject {
                Some(id) => error.with_current(id, body),
                None => error.with_extension("current", body),
            }
        }
    }
}

/// Marks an item done.
#[utoipa::path(
    post,
    path = "/inbox/items/{id}:done",
    operation_id = "inbox_items_done",
    tag = "inbox",
    params(("id" = Uuid, Path, description = "The item's id.")),
    responses((status = 200, description = "The item", body = InboxItem, headers(("ETag" = String, description = "The lifecycle version as a strong tag."))))
)]
pub(super) async fn done(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    act_one(&st, &ctx, &id, Change::Done).await
}

/// Snoozes an item until a time within 90 days.
#[utoipa::path(
    post,
    path = "/inbox/items/{id}:snooze",
    operation_id = "inbox_items_snooze",
    tag = "inbox",
    params(("id" = Uuid, Path, description = "The item's id.")),
    request_body = SnoozeBody,
    responses((status = 200, description = "The item", body = InboxItem, headers(("ETag" = String, description = "The lifecycle version as a strong tag."))))
)]
pub(super) async fn snooze(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<SnoozeBody>,
) -> Result<Response, ApiError> {
    act_one(&st, &ctx, &id, Change::Snooze { until: body.until }).await
}

/// Marks an item unread.
#[utoipa::path(
    post,
    path = "/inbox/items/{id}:unread",
    operation_id = "inbox_items_unread",
    tag = "inbox",
    params(("id" = Uuid, Path, description = "The item's id.")),
    responses((status = 200, description = "The item", body = InboxItem, headers(("ETag" = String, description = "The lifecycle version as a strong tag."))))
)]
pub(super) async fn unread(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    act_one(&st, &ctx, &id, Change::Unread).await
}

fn expected_version(if_match: &IfMatch) -> Result<i64, ApiError> {
    precondition(if_match, None)?
        .expected()
        .map(Version::get)
        .ok_or_else(|| ApiError::from_code(ErrorCode::PreconditionRequired))
}

/// Undoes done, restoring the recorded lifecycle and read state.
#[utoipa::path(
    post,
    path = "/inbox/items/{id}:reopen",
    operation_id = "inbox_items_reopen",
    tag = "inbox",
    params(
        ("id" = Uuid, Path, description = "The item's id."),
        ("If-Match" = String, Header, description = "Required strong lifecycle version tag, such as \"2\"."),
        ("Idempotency-Key" = Option<String>, Header, description = "Replays the stored result; required for agents."),
    ),
    responses(
        (status = 200, description = "The restored item, or an unchanged open item", body = InboxItem, headers(("ETag" = String, description = "The lifecycle version as a strong tag."))),
        (status = 412, description = "Lifecycle version mismatch; current_version and current name the caller's visible item", body = Problem, content_type = "application/problem+json"),
        (status = 428, description = "A specific If-Match version is required", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(super) async fn reopen(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = [(id_of(&id)?, expected_version(&if_match)?)];
    act_one(
        &st,
        &ctx,
        &id,
        Change::Reopen {
            expected: &expected,
        },
    )
    .await
}

/// Undoes snooze, restoring the previous open state or an earlier future snooze.
#[utoipa::path(
    post,
    path = "/inbox/items/{id}:unsnooze",
    operation_id = "inbox_items_unsnooze",
    tag = "inbox",
    params(
        ("id" = Uuid, Path, description = "The item's id."),
        ("If-Match" = String, Header, description = "Required strong lifecycle version tag, such as \"2\"."),
        ("Idempotency-Key" = Option<String>, Header, description = "Replays the stored result; required for agents."),
    ),
    responses(
        (status = 200, description = "The restored item, or an unchanged open item", body = InboxItem, headers(("ETag" = String, description = "The lifecycle version as a strong tag."))),
        (status = 412, description = "Lifecycle version mismatch; current_version and current name the caller's visible item", body = Problem, content_type = "application/problem+json"),
        (status = 428, description = "A specific If-Match version is required", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(super) async fn unsnooze(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = [(id_of(&id)?, expected_version(&if_match)?)];
    act_one(
        &st,
        &ctx,
        &id,
        Change::Unsnooze {
            expected: &expected,
        },
    )
    .await
}

fn validate_batch(body: &BatchBody) -> Result<(), ApiError> {
    let inverse = matches!(body.action, BatchAction::Reopen | BatchAction::Unsnooze);
    let mut errors = Vec::new();
    if inverse {
        for (name, present) in [
            ("ids", body.ids.is_some()),
            ("group_keys", body.group_keys.is_some()),
            ("until", body.until.is_some()),
        ] {
            if present {
                errors.push(FieldError::new(
                    format!("/{name}"),
                    "forbidden",
                    "this field is forbidden for inverse actions",
                ));
            }
        }
        match &body.items {
            None => errors.push(FieldError::new(
                "/items",
                "required",
                "items is required for inverse actions",
            )),
            Some(items) => {
                if !(1..=200).contains(&items.len()) {
                    errors.push(FieldError::new(
                        "/items",
                        "length",
                        "items must contain 1 to 200 distinct items",
                    ));
                }
                let mut ids = std::collections::BTreeSet::new();
                for (i, item) in items.iter().enumerate() {
                    if !ids.insert(item.id) {
                        errors.push(FieldError::new(
                            format!("/items/{i}/id"),
                            "duplicate",
                            "item ids must be distinct",
                        ));
                    }
                }
            }
        }
    } else if body.items.is_some() {
        errors.push(FieldError::new(
            "/items",
            "forbidden",
            "items is only allowed for inverse actions",
        ));
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ))
    }
}

/// Changes many items at once. Forward actions name ids and/or groups; reopen and unsnooze
/// name only concrete items with expected_version. At most 200 items (agents 20); a larger set
/// is refused, never truncated. A failed precondition refuses the whole request. The response
/// includes all named items and the ids whose lifecycle this transaction actually changed.
#[utoipa::path(
    post,
    path = "/inbox/items:batchUpdate",
    operation_id = "inbox_items_batch_update",
    tag = "inbox",
    request_body = BatchBody,
    responses(
        (status = 200, description = "The requested items and lifecycle changes", body = BatchResult),
        (status = 412, description = "The whole batch was refused; one field error per stale expected_version", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid targets or forbidden fields for the action", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(super) async fn batch_update(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Json(body): Json<BatchBody>,
) -> Result<Response, ApiError> {
    validate_batch(&body)?;
    let expected: Vec<_> = body
        .items
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|item| (item.id, item.expected_version))
        .collect();
    let inverse_ids: Vec<_> = expected.iter().map(|(id, _)| *id).collect();
    let change = match (body.action, body.until.flatten()) {
        (BatchAction::Done, _) => Change::Done,
        (BatchAction::Unread, _) => Change::Unread,
        (BatchAction::Seen, _) => Change::Seen,
        (BatchAction::Reopen, _) => Change::Reopen {
            expected: &expected,
        },
        (BatchAction::Unsnooze, _) => Change::Unsnooze {
            expected: &expected,
        },
        (BatchAction::Snooze, Some(until)) => Change::Snooze { until },
        (BatchAction::Snooze, None) => {
            return Err(ApiError::new(
                Problem::new(ErrorCode::ValidationFailed)
                    .detail("1 field(s) are invalid.")
                    .field_error(FieldError::new(
                        "/until",
                        "required",
                        "`until` is required to snooze",
                    )),
            ));
        }
    };
    let ids = if body.items.is_some() {
        &inverse_ids
    } else {
        body.ids.as_deref().unwrap_or_default()
    };
    let result = inbox::change_items(
        &st.deps,
        &ctx,
        ids,
        body.group_keys.as_deref().unwrap_or_default(),
        change,
    )
    .await
    .map_err(|e| action_problem(&st, e, true))?;
    let rows = result.items;
    let subjects = subjects(&rows);
    let mut items = items(&st, rows)?;
    attach_projects(&st, &ctx, &mut items).await?;
    Ok(declared(
        BatchResult {
            items,
            changed: result.changed,
        },
        subjects,
    ))
}
