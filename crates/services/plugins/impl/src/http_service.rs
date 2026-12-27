//! The service tier's REST API (ADR-0115 section 2, PL8 T9, D7, D10, A10): thin handlers over
//! [`PluginServiceTier`] and [`PluginData`], which authorize every call themselves.
//!
//! * `GET /plugins/{id}/service`, `POST /plugins/{id}:refreshTools`,
//!   `GET /plugins/{id}/deliveries`, `POST /plugins/{id}/deliveries/{delivery}:retry`: admin only.
//! * `POST /plugins/{id}/events` and `/plugins/{id}/data/...`: the plugin's own token (its plugin
//!   id comes from the credential and must be the path's) or an admin; agents are refused.
//! * `/plugins/{id}/panel-data/...` (A10): a member who may see the plugin in the project, through
//!   the host; the plugin's token and agents are refused.
//!
//! Documents carry their version as the `ETag`; a patch sends `If-Match` to update exactly that
//! version (`412 version_conflict` otherwise). The project is `?project=` (a slug or an id).

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use garde::Validate;
use serde::Deserialize;
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::{FieldError, Version};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, ProjectParam, Versioned, precondition,
};
use wrapt_plugins_api::{
    DataAccess, DataAddress, DataDoc, DataPage, DataWrite, DataWritten, DeliveryPage, DeliveryView,
    PluginData, PluginServiceTier, PluginsError, PublishEventRequest, PublishedEvent,
    ServiceHealthView, ServiceToolsView,
};

use crate::http::problem;

#[derive(Clone)]
struct State2 {
    tier: Arc<dyn PluginServiceTier>,
    data: Arc<dyn PluginData>,
}

type St = State<State2>;

const IDEMPOTENCY_KEY_DOC: &str = "A client-chosen key (1 to 64 visible ASCII characters); a retry with the same key returns the first outcome.";
const PROJECT_DOC: &str = "The project (slug or id); the caller's only project, or the first while isolation is off, when absent.";

/// `POST /plugins/{id}/events`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublishEventBody {
    /// The plugin's event type, `<plugin id with - as _>.<entity>.<verb>`, one of its approved
    /// `events_publish`.
    #[serde(rename = "type")]
    #[garde(skip)]
    event_type: String,
    /// What it is about, as the plugin names it (free text up to 200 characters).
    #[serde(default)]
    #[garde(skip)]
    subject: Option<String>,
    /// The project it belongs to; one of the projects the token holds.
    #[serde(default)]
    #[garde(skip)]
    project: Option<Uuid>,
    /// The payload: a JSON object of at most 64 KiB.
    #[garde(skip)]
    data: serde_json::Value,
}

/// The body of a document patch (RFC 7396 merge-patch against the document's representation).
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DataPatchBody {
    /// A merge patch for the stored document: members merge, a `null` member removes one, any
    /// non-object value replaces the document. When the document is absent it is created from
    /// the patch. Absent keeps the document; at most 256 KiB once merged.
    #[serde(default)]
    #[garde(skip)]
    doc: Option<serde_json::Value>,
    /// The person the document is about: absent keeps what is stored, `null` clears it. Only the
    /// plugin's own token may set it; a write through the host keeps what is stored.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[schema(value_type = Option<Uuid>)]
    #[garde(skip)]
    subject_user_id: Option<Option<Uuid>>,
}

/// RFC 7396 merge: object members merge recursively, `null` removes a member, anything else
/// replaces the target.
fn merge(target: &serde_json::Value, patch: &serde_json::Value) -> serde_json::Value {
    let serde_json::Value::Object(patch) = patch else {
        return patch.clone();
    };
    let mut out = target.as_object().cloned().unwrap_or_default();
    for (k, v) in patch {
        if v.is_null() {
            out.remove(k);
        } else {
            let merged = merge(out.get(k).unwrap_or(&serde_json::Value::Null), v);
            out.insert(k.clone(), merged);
        }
    }
    serde_json::Value::Object(out)
}

/// The query string of `GET /plugins/{id}/deliveries`.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct DeliveriesQuery {
    /// Only deliveries of this status: `pending`, `retrying`, `delivered`, `dead`, `cancelled`
    /// or `cancelled_unauthorized`.
    status: Option<String>,
    /// The `next_cursor` of the previous page.
    cursor: Option<String>,
    /// The page size (default 50, at most 200).
    limit: Option<u32>,
}

/// The query string of a collection listing (the project is read apart, as `?project=`).
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct DataListQuery {
    /// The `next_cursor` of the previous page.
    cursor: Option<String>,
    /// The page size (default 50, at most 200).
    limit: Option<u32>,
}

/// The last health check of a service plugin, its warnings and its endpoint. Admin only.
#[utoipa::path(
    get,
    path = "/plugins/{id}/service",
    operation_id = "plugins_service_get",
    tag = "plugins",
    params(("id" = String, Path, description = "The plugin id.")),
    responses((status = 200, description = "Health, warnings and endpoint", body = ServiceHealthView))
)]
async fn service_get(
    State(s): St,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<ServiceHealthView>, ApiError> {
    s.tier
        .service_health(&ctx, &id)
        .await
        .map(Json)
        .map_err(problem)
}

/// Asks the service for its tools again and keeps the approved ones. Admin only.
#[utoipa::path(
    post,
    path = "/plugins/{id}:refreshTools",
    operation_id = "plugins_refresh_tools",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    responses((status = 200, description = "The tools now offered and what was ignored", body = ServiceToolsView))
)]
async fn refresh_tools(
    State(s): St,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<ServiceToolsView>, ApiError> {
    s.tier
        .refresh_tools(&ctx, &id)
        .await
        .map(Json)
        .map_err(problem)
}

/// The plugin's webhook deliveries, newest first. Admin only.
#[utoipa::path(
    get,
    path = "/plugins/{id}/deliveries",
    operation_id = "plugins_deliveries_list",
    tag = "plugins",
    params(("id" = String, Path, description = "The plugin id."), DeliveriesQuery),
    responses((status = 200, description = "A page of deliveries", body = DeliveryPage))
)]
async fn deliveries(
    State(s): St,
    ctx: Ctx,
    Path(id): Path<String>,
    Query(q): Query<DeliveriesQuery>,
) -> Result<Json<DeliveryPage>, ApiError> {
    s.tier
        .deliveries(
            &ctx,
            &id,
            q.status.as_deref(),
            q.cursor.as_deref(),
            q.limit.unwrap_or(0),
        )
        .await
        .map(Json)
        .map_err(problem)
}

/// Puts a dead delivery back in the queue, due now. Admin only.
#[utoipa::path(
    post,
    path = "/plugins/{id}/deliveries/{delivery}:retry",
    operation_id = "plugins_delivery_retry",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("delivery" = Uuid, Path, description = "The delivery id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    responses((status = 200, description = "The queued delivery", body = DeliveryView))
)]
async fn retry_delivery(
    State(s): St,
    ctx: Ctx,
    Path((id, delivery)): Path<(String, String)>,
) -> Result<Json<DeliveryView>, ApiError> {
    let delivery = delivery
        .parse::<Uuid>()
        .map_err(|_| problem(PluginsError::NotFound))?;
    s.tier
        .retry_delivery(&ctx, &id, delivery)
        .await
        .map(Json)
        .map_err(problem)
}

/// Publishes an event in the plugin's own namespace. The plugin's token (its id must be the
/// path's) or an admin; agents are refused.
#[utoipa::path(
    post,
    path = "/plugins/{id}/events",
    operation_id = "plugins_events_publish",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = PublishEventBody,
    responses((status = 201, description = "The published event", body = PublishedEvent))
)]
async fn publish_event(
    State(s): St,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<PublishEventBody>,
) -> Result<(StatusCode, Json<PublishedEvent>), ApiError> {
    s.tier
        .publish_event(
            &ctx,
            &id,
            PublishEventRequest {
                event_type: body.event_type,
                subject: body.subject,
                project: body.project,
                data: body.data,
            },
        )
        .await
        .map(|e| (StatusCode::CREATED, Json(e)))
        .map_err(problem)
}

// plugin_data -----------------------------------------------------------------------------------

fn at<'a>(
    access: DataAccess,
    plugin: &'a str,
    project: &'a ProjectParam,
    collection: &'a str,
) -> DataAddress<'a> {
    DataAddress {
        access,
        plugin,
        project: project.as_deref(),
        collection,
    }
}

fn versioned(doc: DataDoc) -> Versioned<DataDoc> {
    let version = Version::try_from(doc.version).unwrap_or(Version::INITIAL);
    Versioned::new(version, doc)
}

fn expected(if_match: &IfMatch) -> Result<Option<i64>, ApiError> {
    Ok(precondition(if_match, None)?.expected().map(Version::get))
}

async fn get_doc(
    s: &State2,
    ctx: &Ctx,
    access: DataAccess,
    (id, collection, key): (String, String, String),
    project: &ProjectParam,
    if_none_match: &IfNoneMatch,
) -> Result<Response, ApiError> {
    let doc = s
        .data
        .data_get(ctx, at(access, &id, project, &collection), &key)
        .await
        .map_err(problem)?;
    Ok(versioned(doc).respond(if_none_match))
}

/// Merges the patch onto the stored document and writes the result. With `If-Match` the write
/// replaces exactly that version (`412`; `404` when the document is absent). Without it the
/// merge applies to what is stored, retried when another write lands in between; an absent
/// document is created from the patch.
async fn patch_doc(
    s: &State2,
    ctx: &Ctx,
    access: DataAccess,
    (id, collection, key): (String, String, String),
    project: &ProjectParam,
    if_match: &IfMatch,
    body: DataPatchBody,
) -> Result<Response, ApiError> {
    let expected = expected(if_match)?;
    if body.doc.is_none() && body.subject_user_id.is_none() {
        return Err(problem(PluginsError::Invalid(vec![FieldError::new(
            "/doc",
            "patch_empty",
            "A patch carries `doc`, `subject_user_id` or both.",
        )])));
    }
    let mut attempts = 0;
    let DataWritten { doc, created } = loop {
        attempts += 1;
        let current = match s
            .data
            .data_get(ctx, at(access, &id, project, &collection), &key)
            .await
        {
            Ok(d) => Some(d),
            Err(PluginsError::NotFound) => None,
            Err(e) => return Err(problem(e)),
        };
        let merged = merge(
            current
                .as_ref()
                .map_or(&serde_json::Value::Null, |d| &d.doc),
            body.doc.as_ref().unwrap_or(&serde_json::Value::Null),
        );
        let doc = match (&current, &body.doc) {
            (Some(d), None) => d.doc.clone(),
            _ => merged,
        };
        // A write through the host keeps the stored subject, whatever this says, and refuses
        // an attempt to set one; the service tells those cases apart.
        let subject = match (access, body.subject_user_id) {
            (DataAccess::Viewer, Some(Some(p))) => Some(p),
            (DataAccess::Viewer, Some(None)) => {
                return Err(problem(PluginsError::Invalid(vec![FieldError::new(
                    "/subject_user_id",
                    "not_allowed",
                    "Only the plugin's own token attaches a document to a person.",
                )])));
            }
            (DataAccess::Viewer, None) => None,
            (_, Some(v)) => v,
            (_, None) => current.as_ref().and_then(|d| d.subject_user_id),
        };
        let write = DataWrite {
            doc,
            subject_user_id: subject,
        };
        // An absent document is created create-only (`0`), so a concurrent first writer is a
        // version conflict that the retry merges, never an overwrite.
        let version = expected.or_else(|| Some(current.as_ref().map_or(0, |d| d.version)));
        match s
            .data
            .data_put(
                ctx,
                at(access, &id, project, &collection),
                &key,
                write,
                version,
            )
            .await
        {
            Err(PluginsError::VersionConflict { .. } | PluginsError::NotFound)
                if expected.is_none() && attempts < 3 =>
            {
                continue;
            }
            other => break other.map_err(problem)?,
        }
    };
    let location = format!("/api/v1/plugins/{id}/data/{collection}/{key}");
    let body = versioned(doc);
    Ok(if created {
        body.created(location)
    } else {
        body.into_response()
    })
}

async fn delete_doc(
    s: &State2,
    ctx: &Ctx,
    access: DataAccess,
    (id, collection, key): (String, String, String),
    project: &ProjectParam,
    if_match: &IfMatch,
) -> Result<StatusCode, ApiError> {
    let expected = expected(if_match)?;
    s.data
        .data_delete(ctx, at(access, &id, project, &collection), &key, expected)
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_docs(
    s: &State2,
    ctx: &Ctx,
    access: DataAccess,
    (id, collection): (String, String),
    project: &ProjectParam,
    q: DataListQuery,
) -> Result<Json<DataPage>, ApiError> {
    s.data
        .data_list(
            ctx,
            at(access, &id, project, &collection),
            q.cursor.as_deref(),
            q.limit.unwrap_or(0),
        )
        .await
        .map(Json)
        .map_err(problem)
}

/// One document of the plugin's own store. The plugin's token or an admin; the collection's data
/// class is needed.
#[utoipa::path(
    get,
    path = "/plugins/{id}/data/{collection}/{key}",
    operation_id = "plugins_data_get",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("collection" = String, Path, description = "A collection the plugin's manifest declares."),
        ("key" = String, Path, description = "The document key."),
        ("project" = Option<String>, Query, description = PROJECT_DOC),
    ),
    responses((status = 200, description = "The document", body = DataDoc,
        headers(("ETag" = String, description = "The document's version"))))
)]
async fn data_get(
    State(s): St,
    ctx: Ctx,
    Path(p): Path<(String, String, String)>,
    project: ProjectParam,
    if_none_match: IfNoneMatch,
) -> Result<Response, ApiError> {
    get_doc(&s, &ctx, DataAccess::Service, p, &project, &if_none_match).await
}

/// Merge-patches a document (RFC 7396), creating it when absent. With `If-Match` it updates
/// exactly that version (`412 version_conflict` otherwise, `404` when absent). At most 256 KiB, 10000 documents per project.
#[utoipa::path(
    patch,
    path = "/plugins/{id}/data/{collection}/{key}",
    operation_id = "plugins_data_patch",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("collection" = String, Path, description = "A collection the plugin's manifest declares."),
        ("key" = String, Path, description = "The document key."),
        ("project" = Option<String>, Query, description = PROJECT_DOC),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
    ),
    request_body(content(
        (DataPatchBody = "application/merge-patch+json"),
        (DataPatchBody = "application/json"),
    )),
    responses(
        (status = 200, description = "The updated document", body = DataDoc,
            headers(("ETag" = String, description = "The new version"))),
        (status = 201, description = "The created document", body = DataDoc,
            headers(("ETag" = String, description = "The new version"))),
    )
)]
async fn data_patch(
    State(s): St,
    ctx: Ctx,
    Path(p): Path<(String, String, String)>,
    project: ProjectParam,
    if_match: IfMatch,
    Json(body): Json<DataPatchBody>,
) -> Result<Response, ApiError> {
    patch_doc(&s, &ctx, DataAccess::Service, p, &project, &if_match, body).await
}

/// Deletes a document; with `If-Match` only that version.
#[utoipa::path(
    delete,
    path = "/plugins/{id}/data/{collection}/{key}",
    operation_id = "plugins_data_delete",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("collection" = String, Path, description = "A collection the plugin's manifest declares."),
        ("key" = String, Path, description = "The document key."),
        ("project" = Option<String>, Query, description = PROJECT_DOC),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
    ),
    responses((status = 204, description = "Deleted"))
)]
async fn data_delete(
    State(s): St,
    ctx: Ctx,
    Path(p): Path<(String, String, String)>,
    project: ProjectParam,
    if_match: IfMatch,
) -> Result<StatusCode, ApiError> {
    delete_doc(&s, &ctx, DataAccess::Service, p, &project, &if_match).await
}

/// A page of one collection of the plugin's own store, in key order.
#[utoipa::path(
    get,
    path = "/plugins/{id}/data/{collection}",
    operation_id = "plugins_data_list",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("collection" = String, Path, description = "A collection the plugin's manifest declares."),
        ("project" = Option<String>, Query, description = PROJECT_DOC),
        DataListQuery,
    ),
    responses((status = 200, description = "A page of documents", body = DataPage))
)]
async fn data_list(
    State(s): St,
    ctx: Ctx,
    Path(p): Path<(String, String)>,
    project: ProjectParam,
    Query(q): Query<DataListQuery>,
) -> Result<Json<DataPage>, ApiError> {
    list_docs(&s, &ctx, DataAccess::Service, p, &project, q).await
}

/// One document, read through the host by a member who may see the plugin in the project (A10).
#[utoipa::path(
    get,
    path = "/plugins/{id}/panel-data/{collection}/{key}",
    operation_id = "plugins_panel_data_get",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("collection" = String, Path, description = "A collection the plugin's manifest declares."),
        ("key" = String, Path, description = "The document key."),
        ("project" = Option<String>, Query, description = PROJECT_DOC),
    ),
    responses((status = 200, description = "The document", body = DataDoc,
        headers(("ETag" = String, description = "The document's version"))))
)]
async fn panel_data_get(
    State(s): St,
    ctx: Ctx,
    Path(p): Path<(String, String, String)>,
    project: ProjectParam,
    if_none_match: IfNoneMatch,
) -> Result<Response, ApiError> {
    get_doc(&s, &ctx, DataAccess::Viewer, p, &project, &if_none_match).await
}

/// Merge-patches (or creates) a document through the host as the viewer (A10). A document keeps the
/// person the plugin attached it to; a viewer cannot set one.
#[utoipa::path(
    patch,
    path = "/plugins/{id}/panel-data/{collection}/{key}",
    operation_id = "plugins_panel_data_patch",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("collection" = String, Path, description = "A collection the plugin's manifest declares."),
        ("key" = String, Path, description = "The document key."),
        ("project" = Option<String>, Query, description = PROJECT_DOC),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
    ),
    request_body(content(
        (DataPatchBody = "application/merge-patch+json"),
        (DataPatchBody = "application/json"),
    )),
    responses(
        (status = 200, description = "The updated document", body = DataDoc,
            headers(("ETag" = String, description = "The new version"))),
        (status = 201, description = "The created document", body = DataDoc,
            headers(("ETag" = String, description = "The new version"))),
    )
)]
async fn panel_data_patch(
    State(s): St,
    ctx: Ctx,
    Path(p): Path<(String, String, String)>,
    project: ProjectParam,
    if_match: IfMatch,
    Json(body): Json<DataPatchBody>,
) -> Result<Response, ApiError> {
    patch_doc(&s, &ctx, DataAccess::Viewer, p, &project, &if_match, body).await
}

/// Deletes a document through the host as the viewer (A10).
#[utoipa::path(
    delete,
    path = "/plugins/{id}/panel-data/{collection}/{key}",
    operation_id = "plugins_panel_data_delete",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("collection" = String, Path, description = "A collection the plugin's manifest declares."),
        ("key" = String, Path, description = "The document key."),
        ("project" = Option<String>, Query, description = PROJECT_DOC),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
    ),
    responses((status = 204, description = "Deleted"))
)]
async fn panel_data_delete(
    State(s): St,
    ctx: Ctx,
    Path(p): Path<(String, String, String)>,
    project: ProjectParam,
    if_match: IfMatch,
) -> Result<StatusCode, ApiError> {
    delete_doc(&s, &ctx, DataAccess::Viewer, p, &project, &if_match).await
}

/// A page of one collection, read through the host as the viewer (A10).
#[utoipa::path(
    get,
    path = "/plugins/{id}/panel-data/{collection}",
    operation_id = "plugins_panel_data_list",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("collection" = String, Path, description = "A collection the plugin's manifest declares."),
        ("project" = Option<String>, Query, description = PROJECT_DOC),
        DataListQuery,
    ),
    responses((status = 200, description = "A page of documents", body = DataPage))
)]
async fn panel_data_list(
    State(s): St,
    ctx: Ctx,
    Path(p): Path<(String, String)>,
    project: ProjectParam,
    Query(q): Query<DataListQuery>,
) -> Result<Json<DataPage>, ApiError> {
    list_docs(&s, &ctx, DataAccess::Viewer, p, &project, q).await
}

/// The service tier's routes, mounted at `/api/v1` next to [`crate::routes`].
#[must_use]
pub fn service_routes(tier: Arc<dyn PluginServiceTier>, data: Arc<dyn PluginData>) -> ApiRouter {
    let api = ApiRouter::<State2>::new()
        .routes(routes!(service_get))
        .routes(routes!(refresh_tools))
        .routes(routes!(deliveries))
        .routes(routes!(retry_delivery))
        .routes(routes!(publish_event))
        .routes(routes!(data_get, data_patch, data_delete))
        .routes(routes!(data_list))
        .routes(routes!(panel_data_get, panel_data_patch, panel_data_delete))
        .routes(routes!(panel_data_list));
    ApiRouter::<State2>::new()
        .nest("/api/v1", api)
        .with_state(State2 { tier, data })
}
