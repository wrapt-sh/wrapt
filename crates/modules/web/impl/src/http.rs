//! Thin REST handlers for `/api/v1/web` (ADR-0004, plan DT5 D8). The service authorizes and
//! mutates; these handlers extract, call it and shape the response.

use axum::extract::{Path, Query, RawQuery, State, rejection::QueryRejection};
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use wrapt_core::{ErrorCode, FieldError, Problem, VersionConflict};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, Versioned, precondition};
use wrapt_web_api::{
    ChannelRuleVersions, ChannelRules, CompanyDetail, CompanyVisits, CreateGoal,
    CreateVirtualEvent, EventsTab, Goal, GoalList, Live, Overview, RequestSessionRebuild,
    SaveChannelRules, SessionRebuild, SessionRebuildList, UpdateGoal, UpdateVirtualEvent,
    VirtualEvent, VirtualEventList, VisitorView, WebError, WebProperty, WebPropertyList,
};

use crate::channels::rules_version;
use crate::companies::CompaniesQuery;
use crate::service::Service;

/// A service error as a problem.
pub(crate) fn problem(error: WebError, expected: Option<wrapt_core::Version>) -> ApiError {
    match error {
        WebError::Validation(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        WebError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The web analytics module is turned off."),
        WebError::AnalyticsUnavailable => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The analytics module is not enabled.")
            .with_extension("module_code", "analytics_unavailable"),
        WebError::NotFound => ApiError::from_code(ErrorCode::NotFound),
        WebError::Forbidden => ApiError::from_code(ErrorCode::Forbidden),
        WebError::PiiRequired => ApiError::from_code(ErrorCode::Forbidden)
            .with_detail("This needs the analytics.pii data class.")
            .with_extension("reason", "pii_required"),
        WebError::AgentWriteUnavailable => ApiError::from_code(ErrorCode::Forbidden)
            .with_detail("Agents cannot write web analytics configuration yet.")
            .with_extension("reason", "agent_write_unavailable"),
        WebError::Conflict(reason) => ApiError::from_code(ErrorCode::Conflict)
            .with_detail(match reason.as_str() {
                "in_use" => "A non-archived goal still uses this virtual event.",
                "archived" => "The resource is archived.",
                "slug_in_use" => "The slug is already used in this property.",
                "rebuild_in_progress" => "A session rebuild is already queued or running.",
                other => other,
            })
            .with_extension("reason", reason),
        WebError::PreconditionFailed { current } => ApiError::from(VersionConflict {
            expected: expected.unwrap_or(current),
            actual: current,
        }),
        WebError::UnsupportedFilter(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} filter(s) are not supported.", errors.len()))
                .errors(errors),
        )
        .with_extension("reason", "unsupported_filter"),
        WebError::Query(error) => query_problem(error),
        WebError::ProjectArchived => ApiError::from_code(ErrorCode::ProjectArchived),
        WebError::Internal => ApiError::from_code(ErrorCode::Internal),
    }
}

/// A failure of the query layer (C3), with its own reason and `Retry-After` when busy.
fn query_problem(error: wrapt_analytics_api::AnalyticsError) -> ApiError {
    use wrapt_analytics_api::AnalyticsError;
    let reason = error.reason();
    let retry_after = match &error {
        AnalyticsError::Busy { retry_after_secs } => Some(*retry_after_secs),
        _ => None,
    };
    let api = match error {
        AnalyticsError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        other => ApiError::from(other),
    }
    .with_extension("reason", reason);
    match retry_after.and_then(|s| axum::http::HeaderValue::from_str(&s.to_string()).ok()) {
        Some(value) => api.with_header(axum::http::header::RETRY_AFTER, value),
        None => api,
    }
}

fn plain(error: WebError) -> ApiError {
    problem(error, None)
}

/// The query string of the list routes.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ArchivedQuery {
    /// `true` lists archived items, `false` (the default) the others.
    #[serde(default)]
    archived: bool,
}

fn query(q: Result<Query<ArchivedQuery>, QueryRejection>) -> Result<bool, ApiError> {
    q.map(|Query(q)| q.archived).map_err(|e| {
        ApiError::new(
            Problem::new(ErrorCode::InvalidQuery)
                .detail(format!("Invalid query: {}", e.body_text()))
                .field_error(FieldError::new(
                    "/archived",
                    "invalid_parameter",
                    "`archived` is true or false",
                )),
        )
    })
}

/// Spends one call of the shared analytics-query bucket (ADR-0004's `expensive` class, the one
/// `/api/v1/analytics` and `/api/v1/search` use). The report routes run C3 queries but live under
/// `/api/v1/web`, which also has cheap settings routes and so is no expensive prefix; each report
/// handler takes this extractor instead, and the MCP gateway charges the same bucket for the
/// tools flagged `expensive`.
pub(crate) struct ChargeExpensive;

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for ChargeExpensive {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let wrapt_http::Auth(who) = wrapt_http::Auth::from_request_parts(parts, state).await?;
        let http = parts
            .extensions
            .get::<std::sync::Arc<wrapt_http::HttpContext>>()
            .cloned()
            .ok_or_else(|| ApiError::from_code(ErrorCode::Internal))?;
        http.charge_expensive(&who, http.clock().now())
            .map_err(|refusal| {
                ApiError::from_code(ErrorCode::RateLimited)
                    .with_detail("Too many requests; retry after the time in Retry-After.")
                    .with_header(
                        axum::http::header::RETRY_AFTER,
                        axum::http::HeaderValue::from(refusal.retry_after_secs),
                    )
            })?;
        Ok(Self)
    }
}

const PROPERTY: &str = "The property's slug.";

/// Lists the web properties (members read; guests get 404).
#[utoipa::path(get,path="/web/properties",operation_id="web_properties_list",tag="web",
    responses((status=200,description="The properties",body=WebPropertyList)))]
pub(crate) async fn properties(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<axum::Json<WebPropertyList>, ApiError> {
    s.web_properties(&cx).await.map(axum::Json).map_err(plain)
}

/// Reads one property summary: never write keys or internal networks.
#[utoipa::path(get,path="/web/properties/{property}",operation_id="web_properties_get",tag="web",
    params(("property"=String,Path,description=PROPERTY)),
    responses((status=200,description="The property",body=WebProperty)))]
pub(crate) async fn property(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
) -> Result<axum::Json<WebProperty>, ApiError> {
    s.web_property(&cx, &property)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// Lists a property's goals.
#[utoipa::path(get,path="/web/properties/{property}/goals",operation_id="web_goals_list",tag="web",
    params(("property"=String,Path,description=PROPERTY),ArchivedQuery),
    responses((status=200,description="The goals",body=GoalList)))]
pub(crate) async fn list_goals(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
    q: Result<Query<ArchivedQuery>, QueryRejection>,
) -> Result<axum::Json<GoalList>, ApiError> {
    let archived = query(q)?;
    s.list_goals(&cx, &property, archived)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// Creates a goal.
#[utoipa::path(post,path="/web/properties/{property}/goals",operation_id="web_goals_create",tag="web",
    params(("property"=String,Path,description=PROPERTY),("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key.")),
    request_body=CreateGoal,
    responses((status=201,description="The goal",body=Goal,headers(("Location"=String),("ETag"=String)))))]
pub(crate) async fn create_goal(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
    Json(body): Json<CreateGoal>,
) -> Result<Response, ApiError> {
    let goal = s.create_goal(&cx, &property, body).await.map_err(plain)?;
    let location = format!("/api/v1/web/properties/{property}/goals/{}", goal.slug);
    Ok(Versioned::new(goal.version, goal).created(location))
}

/// Reads a goal. The `ETag` is its version.
#[utoipa::path(get,path="/web/properties/{property}/goals/{slug}",operation_id="web_goals_get",tag="web",
    params(("property"=String,Path,description=PROPERTY),("slug"=String,Path,description="The goal's slug."),("If-None-Match"=Option<String>,Header,description="A version tag; the answer is 304 when it is current.")),
    responses((status=200,description="The goal",body=Goal,headers(("ETag"=String))),
        (status=304,description="Not modified",headers(("ETag"=String)))))]
pub(crate) async fn get_goal(
    State(s): State<Service>,
    cx: Ctx,
    Path((property, slug)): Path<(String, String)>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let goal = s.get_goal(&cx, &property, &slug).await.map_err(plain)?;
    Ok(Versioned::new(goal.version, goal).respond(&if_none))
}

/// Changes a goal's name, description or definition as a JSON merge patch.
#[utoipa::path(patch,path="/web/properties/{property}/goals/{slug}",operation_id="web_goals_update",tag="web",
    params(("property"=String,Path,description=PROPERTY),("slug"=String,Path,description="The goal's slug."),("If-Match"=Option<String>,Header,description="The version read, such as `\"3\"`."),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((UpdateGoal="application/merge-patch+json"),(UpdateGoal="application/json"))),
    responses((status=200,description="The updated goal",body=Goal,headers(("ETag"=String)))))]
pub(crate) async fn update_goal(
    State(s): State<Service>,
    cx: Ctx,
    Path((property, slug)): Path<(String, String)>,
    if_match: IfMatch,
    Json(body): Json<UpdateGoal>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let goal = s
        .update_goal(&cx, &property, &slug, body, expected)
        .await
        .map_err(|e| problem(e, expected))?;
    Ok(Versioned::new(goal.version, goal).into_response())
}

/// Archives a goal; it leaves new sessions and keeps its slug.
#[utoipa::path(post,path="/web/properties/{property}/goals/{slug}:archive",operation_id="web_goals_archive",tag="web",
    params(("property"=String,Path,description=PROPERTY),("slug"=String,Path,description="The goal's slug."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The archived goal",body=Goal,headers(("ETag"=String)))))]
pub(crate) async fn archive_goal(
    State(s): State<Service>,
    cx: Ctx,
    Path((property, slug)): Path<(String, String)>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let goal = s
        .archive_goal(&cx, &property, &slug, expected)
        .await
        .map_err(|e| problem(e, expected))?;
    Ok(Versioned::new(goal.version, goal).into_response())
}

/// Lists a property's virtual events.
#[utoipa::path(get,path="/web/properties/{property}/virtual-events",operation_id="web_virtual_events_list",tag="web",
    params(("property"=String,Path,description=PROPERTY),ArchivedQuery),
    responses((status=200,description="The virtual events",body=VirtualEventList)))]
pub(crate) async fn list_virtual_events(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
    q: Result<Query<ArchivedQuery>, QueryRejection>,
) -> Result<axum::Json<VirtualEventList>, ApiError> {
    let archived = query(q)?;
    s.list_virtual_events(&cx, &property, archived)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// Creates a virtual event.
#[utoipa::path(post,path="/web/properties/{property}/virtual-events",operation_id="web_virtual_events_create",tag="web",
    params(("property"=String,Path,description=PROPERTY),("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key.")),
    request_body=CreateVirtualEvent,
    responses((status=201,description="The virtual event",body=VirtualEvent,headers(("Location"=String),("ETag"=String)))))]
pub(crate) async fn create_virtual_event(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
    Json(body): Json<CreateVirtualEvent>,
) -> Result<Response, ApiError> {
    let made = s
        .create_virtual_event(&cx, &property, body)
        .await
        .map_err(plain)?;
    let location = format!(
        "/api/v1/web/properties/{property}/virtual-events/{}",
        made.slug
    );
    Ok(Versioned::new(made.version, made).created(location))
}

/// Reads a virtual event. The `ETag` is its version.
#[utoipa::path(get,path="/web/properties/{property}/virtual-events/{slug}",operation_id="web_virtual_events_get",tag="web",
    params(("property"=String,Path,description=PROPERTY),("slug"=String,Path,description="The virtual event's slug."),("If-None-Match"=Option<String>,Header,description="A version tag; the answer is 304 when it is current.")),
    responses((status=200,description="The virtual event",body=VirtualEvent,headers(("ETag"=String))),
        (status=304,description="Not modified",headers(("ETag"=String)))))]
pub(crate) async fn get_virtual_event(
    State(s): State<Service>,
    cx: Ctx,
    Path((property, slug)): Path<(String, String)>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let made = s
        .get_virtual_event(&cx, &property, &slug)
        .await
        .map_err(plain)?;
    Ok(Versioned::new(made.version, made).respond(&if_none))
}

/// Changes a virtual event's name, description, base event or rules as a JSON merge patch.
#[utoipa::path(patch,path="/web/properties/{property}/virtual-events/{slug}",operation_id="web_virtual_events_update",tag="web",
    params(("property"=String,Path,description=PROPERTY),("slug"=String,Path,description="The virtual event's slug."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((UpdateVirtualEvent="application/merge-patch+json"),(UpdateVirtualEvent="application/json"))),
    responses((status=200,description="The updated virtual event",body=VirtualEvent,headers(("ETag"=String)))))]
pub(crate) async fn update_virtual_event(
    State(s): State<Service>,
    cx: Ctx,
    Path((property, slug)): Path<(String, String)>,
    if_match: IfMatch,
    Json(body): Json<UpdateVirtualEvent>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let made = s
        .update_virtual_event(&cx, &property, &slug, body, expected)
        .await
        .map_err(|e| problem(e, expected))?;
    Ok(Versioned::new(made.version, made).into_response())
}

/// Archives a virtual event; refused with `409 in_use` while a non-archived goal uses it.
#[utoipa::path(post,path="/web/properties/{property}/virtual-events/{slug}:archive",operation_id="web_virtual_events_archive",tag="web",
    params(("property"=String,Path,description=PROPERTY),("slug"=String,Path,description="The virtual event's slug."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The archived virtual event",body=VirtualEvent,headers(("ETag"=String)))))]
pub(crate) async fn archive_virtual_event(
    State(s): State<Service>,
    cx: Ctx,
    Path((property, slug)): Path<(String, String)>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let made = s
        .archive_virtual_event(&cx, &property, &slug, expected)
        .await
        .map_err(|e| problem(e, expected))?;
    Ok(Versioned::new(made.version, made).into_response())
}

/// The active channel rule set (the built-in default, version 1, until one is saved).
#[utoipa::path(get,path="/web/properties/{property}/channel-rules",operation_id="web_channel_rules_get",tag="web",
    params(("property"=String,Path,description=PROPERTY),("If-None-Match"=Option<String>,Header,description="A version tag; the answer is 304 when it is current.")),
    responses((status=200,description="The active rule set",body=ChannelRules,headers(("ETag"=String))),
        (status=304,description="Not modified",headers(("ETag"=String)))))]
pub(crate) async fn get_channel_rules(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let rules = s.channel_rules(&cx, &property).await.map_err(plain)?;
    let version = rules_version(&rules).map_err(plain)?;
    Ok(Versioned::new(version, rules).respond(&if_none))
}

/// The saved rule set versions, newest first (at most 50), ending with the built-in default.
#[utoipa::path(get,path="/web/properties/{property}/channel-rules/versions",operation_id="web_channel_rules_versions",tag="web",
    params(("property"=String,Path,description=PROPERTY)),
    responses((status=200,description="The versions",body=ChannelRuleVersions)))]
pub(crate) async fn channel_rule_versions(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
) -> Result<axum::Json<ChannelRuleVersions>, ApiError> {
    s.channel_rule_versions(&cx, &property)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// Saves the rules as the next version and activates it. `If-Match` is the active version.
#[utoipa::path(post,path="/web/properties/{property}/channel-rules/versions",operation_id="web_channel_rules_save",tag="web",
    params(("property"=String,Path,description=PROPERTY),("If-Match"=Option<String>,Header,description="The active version read."),("Idempotency-Key"=Option<String>,Header)),
    request_body=SaveChannelRules,
    responses((status=201,description="The new active version",body=ChannelRules,headers(("ETag"=String)))))]
pub(crate) async fn save_channel_rules(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
    if_match: IfMatch,
    Json(body): Json<SaveChannelRules>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let saved = s
        .save_channel_rules(&cx, &property, body, expected)
        .await
        .map_err(|e| problem(e, expected))?;
    let version = rules_version(&saved).map_err(plain)?;
    let location = format!("/api/v1/web/properties/{property}/channel-rules");
    Ok(Versioned::new(version, saved).created(location))
}

/// Lists a property's newest session rebuilds (at most 20).
#[utoipa::path(get,path="/web/properties/{property}/session-rebuilds",operation_id="web_session_rebuilds_list",tag="web",
    params(("property"=String,Path,description=PROPERTY)),
    responses((status=200,description="The rebuilds",body=SessionRebuildList)))]
pub(crate) async fn list_session_rebuilds(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
) -> Result<axum::Json<SessionRebuildList>, ApiError> {
    s.session_rebuilds(&cx, &property)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// Requests a rebuild of a day range under the rules active now. Administrators only; one
/// queued or running rebuild per property.
#[utoipa::path(post,path="/web/properties/{property}/session-rebuilds",operation_id="web_session_rebuilds_request",tag="web",
    params(("property"=String,Path,description=PROPERTY),("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key.")),
    request_body=RequestSessionRebuild,
    responses((status=202,description="The queued rebuild",body=SessionRebuild)))]
pub(crate) async fn request_session_rebuild(
    State(s): State<Service>,
    cx: Ctx,
    Path(property): Path<String>,
    Json(body): Json<RequestSessionRebuild>,
) -> Result<Response, ApiError> {
    let rebuild = s
        .request_session_rebuild(&cx, &property, body)
        .await
        .map_err(plain)?;
    Ok((axum::http::StatusCode::ACCEPTED, axum::Json(rebuild)).into_response())
}

/// The query string of the Overview (parsed by hand: `filter` repeats).
#[derive(utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)]
pub(crate) struct OverviewParams {
    /// `7d`, `30d` (default) or `90d`, ending today in the property's time zone.
    range: Option<String>,
    /// First day of a custom range (`YYYY-MM-DD`); needs `to`.
    from: Option<String>,
    /// Last day of a custom range; at most today, at most 25 months after `from`.
    to: Option<String>,
    /// `previous` (default) compares with the period just before; `none` skips it.
    compare: Option<String>,
    /// Repeated `{field}:{op}:{value}` items, at most 10. Fields: country, device_type, browser,
    /// os, referrer_domain, utm_source, utm_medium, utm_campaign. `channel`, `path` and
    /// `entry_path` answer 422 `unsupported_filter`. `in` and `not_in` values are comma-separated.
    #[param(style = Form, explode)]
    filter: Option<Vec<String>>,
}

/// The Overview: tiles, visitors per day, channels, top pages, countries, consent mix and bot
/// share, with the previous period for comparison.
#[utoipa::path(get,path="/web/properties/{property}/overview",operation_id="web_overview",tag="web",
    params(("property"=String,Path,description=PROPERTY),OverviewParams),
    responses((status=200,description="The Overview",body=Overview)))]
pub(crate) async fn overview(
    State(s): State<Service>,
    cx: Ctx,
    _charge: ChargeExpensive,
    Path(property): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<axum::Json<Overview>, ApiError> {
    let request =
        crate::reports::OverviewRequest::from_query(raw.as_deref().unwrap_or("")).map_err(plain)?;
    s.overview(&cx, &property, request)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// The query string of the live route.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct LiveParams {
    /// The `cursor` of the previous answer: only newer events are returned.
    after: Option<String>,
}

/// On the site now (distinct visitors with a pageview in the last 5 minutes), its top page and
/// the newest events. Poll it every 10 seconds.
#[utoipa::path(get,path="/web/properties/{property}/live",operation_id="web_live",tag="web",
    params(("property"=String,Path,description=PROPERTY),LiveParams),
    responses((status=200,description="The live view",body=Live)))]
pub(crate) async fn live(
    State(s): State<Service>,
    cx: Ctx,
    _charge: ChargeExpensive,
    Path(property): Path<String>,
    q: Result<Query<LiveParams>, QueryRejection>,
) -> Result<axum::Json<Live>, ApiError> {
    let after = q
        .map_err(|e| {
            ApiError::new(
                Problem::new(ErrorCode::InvalidQuery)
                    .detail(format!("Invalid query: {}", e.body_text())),
            )
        })?
        .0
        .after;
    s.live(&cx, &property, after)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// The Events tab: seen, virtual and goal events with 7-day counts, and the goals with their
/// metrics and what uses them.
#[utoipa::path(get,path="/web/properties/{property}/events",operation_id="web_events",tag="web",
    params(("property"=String,Path,description=PROPERTY)),
    responses((status=200,description="The Events tab",body=EventsTab)))]
pub(crate) async fn events_tab(
    State(s): State<Service>,
    cx: Ctx,
    _charge: ChargeExpensive,
    Path(property): Path<String>,
) -> Result<axum::Json<EventsTab>, ApiError> {
    s.events_tab(&cx, &property)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// The query string of the companies reports (parsed by hand to reject unknown parameters).
#[derive(utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
#[allow(dead_code)]
pub(crate) struct CompaniesParams {
    /// `7d`, `30d` (default) or `90d`, ending today in the property's time zone.
    range: Option<String>,
    /// First day of a custom range (`YYYY-MM-DD`); needs `to`.
    from: Option<String>,
    /// Last day of a custom range; at most today, at most 25 months after `from`.
    to: Option<String>,
    /// `identified` (email domain) or `account`: only people found this way.
    identified_by: Option<String>,
    /// `in` lists companies that are in the CRM, `out` the unknown domains.
    crm: Option<String>,
    /// How many rows, 1 to 500 (default 100); the list is cut after sorting by people, then
    /// pageviews.
    limit: Option<String>,
}

/// The companies that visited, most people first. Every CRM company is filtered through the
/// CRM's own visibility as the caller; the rows of those the caller cannot read are only
/// counted in `hidden_count`.
#[utoipa::path(get,path="/web/properties/{property}/companies",operation_id="web_companies",tag="web",
    params(("property"=String,Path,description=PROPERTY),CompaniesParams),
    responses((status=200,description="The companies",body=CompanyVisits)))]
pub(crate) async fn companies(
    State(s): State<Service>,
    cx: Ctx,
    _charge: ChargeExpensive,
    Path(property): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<axum::Json<CompanyVisits>, ApiError> {
    let query = CompaniesQuery::from_query(raw.as_deref().unwrap_or("")).map_err(plain)?;
    s.companies(&cx, Some(&property), query)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// One company by CRM key (`C-n`) or domain: numbers, top pages, people and pageviews per day
/// and, with `dc:analytics.pii`, its people. `404` for a CRM company the caller cannot read.
#[utoipa::path(get,path="/web/properties/{property}/companies/{company}",operation_id="web_company",tag="web",
    params(("property"=String,Path,description=PROPERTY),("company"=String,Path,description="A CRM key such as `C-7`, or a domain."),CompaniesParams),
    responses((status=200,description="The company",body=CompanyDetail)))]
pub(crate) async fn company(
    State(s): State<Service>,
    cx: Ctx,
    _charge: ChargeExpensive,
    Path((property, company)): Path<(String, String)>,
    RawQuery(raw): RawQuery,
) -> Result<axum::Json<CompanyDetail>, ApiError> {
    let query = CompaniesQuery::from_query(raw.as_deref().unwrap_or("")).map_err(plain)?;
    s.company(&cx, &property, &company, query)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// A visitor and their journey (needs `dc:analytics.pii`; `403` with reason `pii_required`
/// otherwise). The range defaults to 90 days. A session's company the caller cannot read is shown
/// without id, key or name.
#[utoipa::path(get,path="/web/properties/{property}/visitors/{person_id}",operation_id="web_visitor",tag="web",
    params(("property"=String,Path,description=PROPERTY),("person_id"=uuid::Uuid,Path,description="The person id."),CompaniesParams),
    responses((status=200,description="The visitor",body=VisitorView)))]
pub(crate) async fn visitor(
    State(s): State<Service>,
    cx: Ctx,
    _charge: ChargeExpensive,
    Path((property, person_id)): Path<(String, uuid::Uuid)>,
    RawQuery(raw): RawQuery,
) -> Result<axum::Json<VisitorView>, ApiError> {
    let query = CompaniesQuery::from_query(raw.as_deref().unwrap_or("")).map_err(plain)?;
    s.visitor(&cx, &property, person_id, query)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// The module's routes, mounted once under the standard API prefix.
pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = ApiRouter::<Service>::new()
        .routes(routes!(properties))
        .routes(routes!(property))
        .routes(routes!(list_goals, create_goal))
        .routes(routes!(get_goal, update_goal))
        .routes(routes!(archive_goal))
        .routes(routes!(list_virtual_events, create_virtual_event))
        .routes(routes!(get_virtual_event, update_virtual_event))
        .routes(routes!(archive_virtual_event))
        .routes(routes!(get_channel_rules))
        .routes(routes!(channel_rule_versions, save_channel_rules))
        .routes(routes!(list_session_rebuilds, request_session_rebuild))
        .routes(routes!(overview))
        .routes(routes!(live))
        .routes(routes!(events_tab))
        .routes(routes!(companies))
        .routes(routes!(company))
        .routes(routes!(visitor));
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
