//! Thin Tasks REST handlers and validated request bodies (ADR-0004, plan D10).
mod commands;
mod query;
use crate::{
    repo::Done,
    service::{Failure, Lifecycle, Service},
};

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use garde::Validate;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Date, ErrorCode, FieldError, HasErrorCode, Problem, Version, VersionConflict};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IdempotencyKey, IfMatch, IfNoneMatch, Json, Versioned, precondition,
};
use wrapt_tasks_api::*;

fn default_task_type() -> String {
    "dev".into()
}
fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}
fn valid_title(value: &str, _: &()) -> garde::Result {
    crate::service::title(value).map(|_| ()).map_err(|_| {
        garde::Error::new("The title must contain 1 to 255 characters after trimming.")
    })
}
fn valid_opt_title(value: &Option<String>, cx: &()) -> garde::Result {
    value.as_deref().map_or(Ok(()), |v| valid_title(v, cx))
}

/// Creates regular work or a keyed C1 suggestion with authorized provenance.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = CreateTask)]
pub(crate) struct CreateBody {
    /// Defaults to `suggest` for agents and `create` for people and trusted producers.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) mode: Option<Mode>,
    /// Title, 1 to 255 characters after trimming.
    #[schema(min_length = 1, max_length = 255)]
    #[garde(custom(valid_title))]
    pub(crate) title: String,
    /// One of the seeded type keys.
    #[serde(rename = "type", default = "default_task_type")]
    #[schema(rename = "type", default = "dev")]
    #[garde(skip)]
    pub(crate) type_key: String,
    /// Initial status, constrained by mode.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) status: Option<TaskStatus>,
    /// Required when creating a canceled task; regular task reasons only.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) cancel_reason: Option<CancelReason>,
    /// No priority when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) priority: Option<Priority>,
    /// Assignee, who must be able to read the resulting task.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) assignee_id: Option<UserId>,
    /// Label names; unknown names are created. At most 50.
    #[serde(default)]
    #[schema(max_items = 50)]
    #[garde(skip)]
    pub(crate) labels: Vec<String>,
    /// Due date.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) due_date: Option<Date>,
    /// A readable top-level parent's key.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) parent: Option<String>,
    /// Absent (or null) uses the type template; an explicit empty string stays blank. At most
    /// 100 KiB in bytes.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) description_md: Option<String>,
    /// Removed in PJ8d and not in OpenAPI: `null` or absent is ignored (old clients send null),
    /// any other value is a 422 with the pointer `/project_id`.
    #[serde(default)]
    #[schema(ignore)]
    #[garde(skip)]
    pub(crate) project_id: Option<Value>,
    /// The workspace project, by slug or id (ADR-0112); `?project=` is the same and wins. Absent:
    /// the parent's project, else the caller's only project, else `422 project.required`.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) project: Option<String>,
    /// Custom field values, at most 16 KiB as stored JSON.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) custom: Map<String, Value>,
    /// Defaults to org, subject to source inheritance.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) visibility: Option<TaskVisibility>,
    /// ACL principal ids; at most 100 before adding required guest/caller principals.
    #[serde(default)]
    #[schema(max_items = 100)]
    #[garde(skip)]
    pub(crate) principals: Vec<Uuid>,
    /// Source authorized and linked in the creating transaction.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) source: Option<SourceInput>,
    /// Suggestion recipient, without assigning the task.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) assignee_hint: Option<UserId>,
    /// Producer confidence.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) confidence: Option<f64>,
    /// AI provenance.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) ai_provenance: Option<Value>,
    /// Producer-namespace deduplication key (separate from HTTP `Idempotency-Key`).
    #[serde(default)]
    #[garde(skip)]
    pub(crate) idempotency_key: Option<String>,
}
impl From<CreateBody> for CreateTask {
    fn from(b: CreateBody) -> Self {
        Self {
            mode: b.mode,
            title: b.title,
            type_key: b.type_key,
            status: b.status,
            cancel_reason: b.cancel_reason,
            priority: b.priority,
            assignee_id: b.assignee_id,
            labels: b.labels,
            due_date: b.due_date,
            parent: b.parent,
            description_md: b.description_md,
            project: b.project,
            custom: b.custom,
            visibility: b.visibility,
            principals: b.principals,
            source: b.source,
            assignee_hint: b.assignee_hint,
            confidence: b.confidence,
            ai_provenance: b.ai_provenance,
            idempotency_key: b.idempotency_key,
        }
    }
}

/// A person's merge patch with an optional version precondition.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = UpdateTask)]
pub(crate) struct PatchBody {
    /// A new title.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[garde(custom(valid_opt_title))]
    pub(crate) title: Option<String>,
    /// A new type; fields no longer mapped are removed.
    #[serde(
        default,
        rename = "type",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(rename = "type")]
    #[garde(skip)]
    pub(crate) type_key: Option<String>,
    /// A regular workflow status; cannot enter or leave `suggested`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[garde(skip)]
    pub(crate) status: Option<TaskStatus>,
    /// Cancellation reason, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "wrapt_http::merge_patch::double_option"
    )]
    #[garde(skip)]
    pub(crate) cancel_reason: Option<Option<CancelReason>>,
    /// Priority, using `none` to clear it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[garde(skip)]
    pub(crate) priority: Option<Priority>,
    /// Assignee, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "wrapt_http::merge_patch::double_option"
    )]
    #[garde(skip)]
    pub(crate) assignee_id: Option<Option<UserId>>,
    /// Complete replacement label names; an empty array removes all labels.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(max_items = 50)]
    #[garde(skip)]
    pub(crate) labels: Option<Vec<String>>,
    /// Due date, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "wrapt_http::merge_patch::double_option"
    )]
    #[garde(skip)]
    pub(crate) due_date: Option<Option<Date>>,
    /// Parent key, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "wrapt_http::merge_patch::double_option"
    )]
    #[garde(skip)]
    pub(crate) parent: Option<Option<String>>,
    /// Removed in PJ8d and not in OpenAPI: `null` or absent is ignored, any other value is a 422
    /// with the pointer `/project_id`.
    #[serde(default)]
    #[schema(ignore)]
    #[garde(skip)]
    pub(crate) project_id: Option<Value>,
    /// Per-key custom merge patch.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[garde(skip)]
    pub(crate) custom: Option<Map<String, Value>>,
    /// Producer-only whole replacement of an untouched suggestion's description.
    #[serde(default, deserialize_with = "present")]
    #[garde(skip)]
    pub(crate) description_md: Option<String>,
    /// Producer-only recipient hint; null clears it without assigning the task.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[garde(skip)]
    pub(crate) assignee_hint: Option<Option<UserId>>,
    /// Producer-only fallback recipient hint.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[garde(skip)]
    pub(crate) owner_hint: Option<Option<UserId>>,
    /// Producer-only source members; the source reference is immutable.
    #[serde(default, deserialize_with = "present")]
    #[garde(skip)]
    pub(crate) source: Option<SourcePatch>,
    /// Alternative to the If-Match header.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) expected_version: Option<Version>,
}
impl From<PatchBody> for TaskPatch {
    fn from(b: PatchBody) -> Self {
        Self {
            title: b.title,
            type_key: b.type_key,
            status: b.status,
            cancel_reason: b.cancel_reason,
            priority: b.priority,
            assignee_id: b.assignee_id,
            labels: b.labels,
            due_date: b.due_date,
            parent: b.parent,
            custom: b.custom,
        }
    }
}

/// The removed `project_id` of a create or patch body (PJ8d): null or absent is ignored, any other
/// value is a field error, so no client believes it filed work under a project (ADR-0004).
pub(crate) fn removed_project(value: &Option<Value>) -> Result<(), ApiError> {
    match value {
        None | Some(Value::Null) => Ok(()),
        Some(_) => Err(problem(TasksError::Invalid(vec![FieldError::new(
            "/project_id",
            "field.removed",
            "Project was removed from tasks; use the project switcher.",
        )]))),
    }
}

pub(crate) fn problem(e: TasksError) -> ApiError {
    match e {
        TasksError::Invalid(errors) => {
            let detail = match errors.as_slice() {
                [field] if field.pointer == "/source/ref" => "the source is unavailable".to_owned(),
                _ => format!("{} field(s) are invalid.", errors.len()),
            };
            ApiError::new(
                Problem::new(ErrorCode::ValidationFailed)
                    .detail(detail)
                    .errors(errors),
            )
        }
        TasksError::CodedConflict(errors) => {
            let detail = errors
                .first()
                .map_or_else(|| "conflict".to_owned(), |e| e.message.clone());
            ApiError::new(
                Problem::new(ErrorCode::Conflict)
                    .detail(detail)
                    .errors(errors),
            )
        }
        TasksError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The tasks module is turned off."),
        TasksError::PullRequestNotFound | TasksError::InvalidUrl => {
            let (code, message) = match e {
                TasksError::InvalidUrl => ("invalid_url", e.to_string()),
                _ => ("pull_request_not_found", e.to_string()),
            };
            ApiError::new(
                Problem::new(ErrorCode::ValidationFailed)
                    .detail(message.clone())
                    .errors(vec![wrapt_core::FieldError::new("/url", code, message)]),
            )
        }
        TasksError::ProviderUnavailable => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail(e.to_string()),
        TasksError::Forbidden => ApiError::from_code(ErrorCode::Forbidden).with_detail(
            "This operation is not allowed. Agents suggest tasks; a person accepts them. Review-held task updates use MCP proposals.",
        ),
        TasksError::RateLimited { retry_after_secs } => {
            failure(Failure::Limited(retry_after_secs))
        }
        other => ApiError::from(other),
    }
}
fn failure(e: Failure) -> ApiError {
    match e {
        Failure::Limited(seconds) => ApiError::from_code(ErrorCode::RateLimited)
            .with_detail(format!(
                "at most 20 creates per minute; retry in {seconds} seconds"
            ))
            .with_extension("retry_after", seconds),
        Failure::Tool(error) => ApiError::from_code(error.code).with_detail(error.message),
        Failure::Description {
            conflict,
            resources,
        } => {
            let error = ApiError::from_code(ErrorCode::VersionConflict)
                .with_extension("current_version", conflict.current.version.get())
                .with_extension("theirs", conflict.theirs)
                .with_extension("mine", conflict.mine);
            let error = if let Some(merged) = conflict.merged_with_markers {
                error.with_extension("merged_with_markers", merged)
            } else {
                error
            };
            match serde_json::to_value(&conflict.current) {
                Ok(value) => resources.into_iter().fold(
                    error.with_current(conflict.current.id.as_uuid(), value),
                    ApiError::with_resource,
                ),
                Err(_) => error,
            }
        }
        Failure::Stale {
            expected,
            current,
            resources,
        } => {
            let error = ApiError::from(VersionConflict {
                expected,
                actual: current.version,
            });
            match serde_json::to_value(&*current) {
                Ok(json) => resources
                    .into_iter()
                    .filter(|id| *id != current.id.as_uuid())
                    .fold(
                        error.with_current(current.id.as_uuid(), json),
                        ApiError::with_resource,
                    ),
                Err(_) => error,
            }
        }
        other => problem(other.into()),
    }
}
async fn versioned(service: &Service, cx: &Ctx, mut done: Done) -> Versioned<Task> {
    // The project's slug and name come from the registry; a failed lookup leaves them out.
    let project = done.project;
    if service.name_task(&mut done.task, project).await.is_err() {
        tracing::warn!("tasks project names unavailable");
    }
    // Every service operation has finished its transaction before reaching this HTTP funnel.
    let files = match done.task.reference.parse() {
        Ok(owner) => service.deps.files.list_for_owner(cx, &owner).await,
        Err(_) => Err(wrapt_files_api::FilesError::Internal),
    };
    done.task.attachments = match files {
        Ok(files) => {
            // One directory lookup names every creator (performance plan PF-22); a removed creator
            // stays unnamed, as before.
            let creators: Vec<UserId> = files
                .iter()
                .map(|file| UserId::from_uuid(file.created_by))
                .collect();
            let names = match creators.is_empty() {
                true => std::collections::HashMap::new(),
                false => service
                    .deps
                    .identity
                    .display_names(
                        &wrapt_core::Ctx::system("tasks.attachments", service.deps.clock.clone()),
                        &creators,
                    )
                    .await
                    .unwrap_or_default(),
            };
            Some(
                files
                    .into_iter()
                    .map(|file| TaskAttachment {
                        id: file.id,
                        filename: file.filename,
                        content_type: file.content_type,
                        size_bytes: file.size_bytes,
                        created_at: file.created_at,
                        created_by: file.created_by,
                        created_by_name: names
                            .get(&UserId::from_uuid(file.created_by))
                            .map(|person| person.display_name.clone()),
                        agent_ref: file.agent_ref,
                        content_url: file.content_url,
                    })
                    .collect(),
            )
        }
        Err(error) => {
            tracing::warn!(code = %error.error_code(), "tasks attachment listing failed");
            None
        }
    };
    let (version, id) = (done.task.version, done.task.id.as_uuid());
    done.resources
        .into_iter()
        .filter(|related| *related != id)
        .fold(
            Versioned::new(version, done.task)
                .resource(id)
                .varies_with_access(),
            Versioned::resource,
        )
}

/// Creates a task, allocating its T key in the writing transaction.
#[utoipa::path(post,path="/tasks",operation_id="tasks_create",tag="tasks",
    params(("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key."),("Harness-Client"=Option<String>,Header,description="web/<release> identifies the web client."),("project"=Option<String>,Query,description="Workspace project, slug or id; wins over the body `project`.")),
    request_body=CreateBody,responses((status=200,description="Existing task for the command idempotency key",body=Task),(status=201,description="Created task",body=Task,headers(("Location"=String),("ETag"=String)))))]
pub(crate) async fn create(
    State(service): State<Service>,
    cx: Ctx,
    headers: HeaderMap,
    key: IdempotencyKey,
    project: wrapt_http::ProjectParam,
    Json(body): Json<CreateBody>,
) -> Result<Response, ApiError> {
    let channel = if headers
        .get("Harness-Client")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split('/').next())
        == Some("web")
    {
        OriginChannel::Ui
    } else {
        OriginChannel::Api
    };
    removed_project(&body.project_id)?;
    let mut input: CreateTask = body.into();
    input.project = project.or(input.project.as_deref()).map(str::to_owned);
    let task = service
        .create_task(&cx, input, Some(channel), key.0.as_deref())
        .await
        .map_err(failure)?;
    let location = format!("/api/v1/tasks/{}", task.task.key);
    if task.replayed {
        Ok(versioned(&service, &cx, task)
            .await
            .respond(&IfNoneMatch::default()))
    } else {
        Ok(versioned(&service, &cx, task).await.created(location))
    }
}
/// Reads a task with viewer-scoped related fields. The ETag is `"<version>-<body hash>"`, so it
/// revalidates this viewer's representation; `If-Match` reads the version from it.
#[utoipa::path(get,path="/tasks/{key}",operation_id="tasks_get",tag="tasks",
    params(("key"=String,Path),("If-None-Match"=Option<String>,Header,description="Answers 304 only to the exact ETag of this viewer's representation; the bare version never matches.")),
    responses((status=200,description="Task",body=Task,headers(("ETag"=String),("Cache-Control"=String,description="private, no-cache"))),
        (status=304,description="The viewer's representation is unchanged")))]
pub(crate) async fn get(
    State(service): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let task = service.get_task(&cx, &key).await.map_err(failure)?;
    Ok(versioned(&service, &cx, task)
        .await
        .revalidatable()
        .respond(&if_none))
}
/// Applies the supplied fields, preserving absent members and clearing nullable null members.
#[utoipa::path(patch,path="/tasks/{key}",operation_id="tasks_update",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((PatchBody="application/merge-patch+json"),(PatchBody="application/json"))),
    responses((status=200,description="Updated task",body=Task,headers(("ETag"=String)))))]
pub(crate) async fn update(
    State(service): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<PatchBody>,
) -> Result<Response, ApiError> {
    removed_project(&body.project_id)?;
    let expected = precondition(&if_match, body.expected_version)?.expected();
    let task = service
        .http_patch(&cx, &key, body, expected, idempotency.0.as_deref())
        .await
        .map_err(failure)?;
    Ok(versioned(&service, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}
/// Soft-deletes work for its creator or an administrator.
#[utoipa::path(delete,path="/tasks/{key}",operation_id="tasks_delete",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),
    responses((status=204,description="Deleted")))]
pub(crate) async fn delete(
    State(service): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    service
        .lifecycle(
            &cx,
            &key,
            Lifecycle::Delete,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Restores a task within its thirty-day trash window.
#[utoipa::path(post,path="/tasks/{key}:restore",operation_id="tasks_restore",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="Task",body=Task,headers(("ETag"=String)))))]
pub(crate) async fn restore(
    State(service): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    let task = service
        .lifecycle(
            &cx,
            &key,
            Lifecycle::Restore,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&service, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}

/// Archives work while retaining its readable history.
#[utoipa::path(post,path="/tasks/{key}:archive",operation_id="tasks_archive",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="Task",body=Task,headers(("ETag"=String)))))]
pub(crate) async fn archive(
    State(service): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    let task = service
        .lifecycle(
            &cx,
            &key,
            Lifecycle::Archive,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&service, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}

/// Returns work to the top of its status column.
#[utoipa::path(post,path="/tasks/{key}:unarchive",operation_id="tasks_unarchive",tag="tasks",
    params(("key"=String,Path),("If-Match"=Option<String>,Header),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="Task",body=Task,headers(("ETag"=String)))))]
pub(crate) async fn unarchive(
    State(service): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    let task = service
        .lifecycle(
            &cx,
            &key,
            Lifecycle::Unarchive,
            precondition(&if_match, None)?.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&service, &cx, task)
        .await
        .respond(&IfNoneMatch::default()))
}

fn valid_name(value: &str, _: &()) -> garde::Result {
    if value.trim().is_empty() || value.trim().chars().count() > 64 {
        Err(garde::Error::new("Use 1 to 64 characters."))
    } else {
        Ok(())
    }
}
fn valid_opt_name(value: &Option<String>, cx: &()) -> garde::Result {
    value.as_deref().map_or(Ok(()), |v| valid_name(v, cx))
}
fn default_color() -> String {
    "#6B7280".into()
}
/// A new catalog label.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LabelCreate {
    /// Case-insensitively unique name.
    #[garde(custom(valid_name))]
    pub(crate) name: String,
    /// Display color.
    #[serde(default = "default_color")]
    #[garde(length(chars, min = 1, max = 64))]
    pub(crate) color: String,
}
/// A label's editable display properties.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LabelPatch {
    /// New name.
    #[serde(default, deserialize_with = "present")]
    #[garde(custom(valid_opt_name))]
    pub(crate) name: Option<String>,
    /// New color.
    #[serde(default, deserialize_with = "present")]
    #[garde(length(chars, min = 1, max = 64))]
    pub(crate) color: Option<String>,
    /// Whether to archive the label.
    #[serde(default, deserialize_with = "present")]
    #[garde(skip)]
    pub(crate) archived: Option<bool>,
}
/// Moves all source memberships to an existing target label.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LabelMerge {
    /// Target label.
    #[garde(skip)]
    pub(crate) target_id: LabelId,
}
/// A type's admin-editable metadata; fields and templates change only by migration.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TypePatch {
    /// New display label.
    #[serde(default, deserialize_with = "present")]
    #[garde(custom(valid_opt_name))]
    pub(crate) label: Option<String>,
    /// New color.
    #[serde(default, deserialize_with = "present")]
    #[garde(length(chars, min = 1, max = 64))]
    pub(crate) color: Option<String>,
    /// Whether to archive the type.
    #[serde(default, deserialize_with = "present")]
    #[garde(skip)]
    pub(crate) archived: Option<bool>,
}
/// Lists the label catalog.
#[utoipa::path(get,path="/tasks/labels",operation_id="tasks_labels_list",tag="tasks",params(("project"=Option<String>,Query,description="Workspace project, slug or id; `all` lists every project the caller reaches. Absent: the first project while isolation is off, else the caller's only project (`422 project.required` for a caller of several).")),responses((status=200,description="Labels",body=Vec<Label>)))]
pub(crate) async fn labels_list(
    State(s): State<Service>,
    cx: Ctx,
    project: wrapt_http::ProjectParam,
) -> Result<Json<Vec<Label>>, ApiError> {
    s.labels_list(&cx, project.as_deref())
        .await
        .map(Json)
        .map_err(failure)
}
/// Creates a label for members.
#[utoipa::path(post,path="/tasks/labels",operation_id="tasks_labels_create",tag="tasks",params(("project"=Option<String>,Query,description="Workspace project, slug or id; absent: the caller's only project.")),request_body=LabelCreate,responses((status=201,description="Created label",body=Label)))]
pub(crate) async fn labels_create(
    State(s): State<Service>,
    cx: Ctx,
    project: wrapt_http::ProjectParam,
    Json(body): Json<LabelCreate>,
) -> Result<(StatusCode, Json<Label>), ApiError> {
    s.label_create(&cx, project.as_deref(), body)
        .await
        .map(|l| (StatusCode::CREATED, Json(l)))
        .map_err(failure)
}
/// Updates label metadata for administrators.
#[utoipa::path(patch,path="/tasks/labels/{id}",operation_id="tasks_labels_update",tag="tasks",params(("id"=Uuid,Path)),request_body=LabelPatch,responses((status=200,description="Label",body=Label)))]
pub(crate) async fn labels_update(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    Json(body): Json<LabelPatch>,
) -> Result<Json<Label>, ApiError> {
    s.label_update(&cx, id, body)
        .await
        .map(Json)
        .map_err(failure)
}
/// Merges label memberships and archives the source, for administrators.
#[utoipa::path(post,path="/tasks/labels/{id}:merge",operation_id="tasks_labels_merge",tag="tasks",params(("id"=Uuid,Path)),request_body=LabelMerge,responses((status=204,description="Merged")))]
pub(crate) async fn labels_merge(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    key: IdempotencyKey,
    Json(body): Json<LabelMerge>,
) -> Result<StatusCode, ApiError> {
    s.label_merge(&cx, id, body.target_id.as_uuid(), key.0.as_deref())
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(failure)
}
/// Lists types with their ordered field definitions and templates.
#[utoipa::path(get,path="/tasks/types",operation_id="tasks_types_list",tag="tasks",params(("project"=Option<String>,Query,description="Workspace project, slug or id; `all` lists every project the caller reaches. Absent: the first project while isolation is off, else the caller's only project (`422 project.required` for a caller of several).")),responses((status=200,description="Types",body=Vec<TaskType>)))]
pub(crate) async fn types_list(
    State(s): State<Service>,
    cx: Ctx,
    project: wrapt_http::ProjectParam,
) -> Result<Json<Vec<TaskType>>, ApiError> {
    s.types_list(&cx, project.as_deref())
        .await
        .map(Json)
        .map_err(failure)
}
/// Updates a type's label, color or archive state for administrators.
#[utoipa::path(patch,path="/tasks/types/{key}",operation_id="tasks_types_update",tag="tasks",params(("key"=String,Path),("project"=Option<String>,Query,description="Workspace project, slug or id, whose type to update. Absent: the first project while isolation is off, else the caller's only project; a caller of several projects names one when the key exists in more than one.")),request_body=TypePatch,responses((status=200,description="Type",body=TaskType)))]
pub(crate) async fn types_update(
    State(s): State<Service>,
    cx: Ctx,
    project: wrapt_http::ProjectParam,
    Path(key): Path<String>,
    Json(body): Json<TypePatch>,
) -> Result<Json<TaskType>, ApiError> {
    s.type_update(&cx, &key, project.as_deref(), body)
        .await
        .map(Json)
        .map_err(failure)
}

/// The module's routes, mounted once under the standard API prefix.
pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = ApiRouter::<Service>::new()
        .merge(commands::routes())
        .merge(query::routes())
        .routes(routes!(create))
        .routes(routes!(get, update, delete))
        .routes(routes!(restore))
        .routes(routes!(archive))
        .routes(routes!(unarchive))
        .routes(routes!(labels_list, labels_create))
        .routes(routes!(labels_update))
        .routes(routes!(labels_merge))
        .routes(routes!(types_list))
        .routes(routes!(types_update));
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
