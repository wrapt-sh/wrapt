//! The refs endpoints (plan D15, ADR-0008 "Reading", contract C17):
//!
//! * `GET /api/v1/refs:resolve?refs=A,B` resolves one to a hundred references in request order;
//! * `GET /api/v1/refs/{ref}` resolves one (a child ref arrives percent-encoded, `L-3%2Frun-42`;
//!   an anchor is accepted and ignored for identity);
//! * `GET /api/v1/refs/{ref}/links` lists the links of an entity, grouped by kind and entity
//!   type, with a cursor that carries a hash of the query.
//!
//! Each handler reads in one transaction on the graph's schema. Nothing here is a 404 for an
//! unknown or invisible ref except the links of such a ref: existence never leaks (ADR-0008).
//!
//! `/refs:resolve` is a literal path: `ApiRouter`'s action routes are `/{param}:<action>`, and
//! the pre-routing rewrite leaves a path alone unless an action with that name is registered
//! under the same head, so the colon is just a character here.

use axum::extract::{Path, RawQuery, State};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::refs::{Prefix, Ref};
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_db::{Db, Tx};
use wrapt_graph::{
    EntityState, Graph, LinkCursor, LinkDirection as GraphDirection, LinkItem as GraphLink,
    LinksQuery, Resolution, ResolveState,
};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};
use wrapt_projects_api::ProjectDirectory;

/// The most references one batch resolves.
const BATCH_MAX: usize = 100;

#[derive(Clone)]
struct RefsHttp {
    db: Db,
    graph: Graph,
    projects: std::sync::Arc<dyn ProjectDirectory>,
    hidden: HiddenModules,
}

/// The module namespaces of the plugins that are not enabled: their entities resolve as
/// `unavailable` and are not listed as the other end of a link.
pub(crate) type HiddenModules = std::sync::Arc<dyn Fn() -> Vec<String> + Send + Sync>;

/// The refs routes, over the pool, the graph handle and the projects directory (a resolved
/// reference names its project, ADR-0112).
pub(crate) fn routes(
    db: Db,
    graph: Graph,
    projects: std::sync::Arc<dyn ProjectDirectory>,
    hidden: HiddenModules,
) -> ApiRouter {
    let api = ApiRouter::<RefsHttp>::new()
        .routes(routes!(resolve_batch))
        .routes(routes!(resolve_one))
        .routes(routes!(links));
    ApiRouter::new().nest("/api/v1", api).with_state(RefsHttp {
        db,
        graph,
        projects,
        hidden,
    })
}

/// `resolution` as the viewer sees it while its module's plugin is not enabled: unavailable, the
/// same answer as for a ref nobody can see.
fn hide(resolution: Resolution, hidden: &[String]) -> Resolution {
    if !resolution
        .module
        .as_ref()
        .is_some_and(|m| hidden.contains(m))
    {
        return resolution;
    }
    Resolution {
        reference: resolution.reference,
        canonical_ref: None,
        id: None,
        module: None,
        entity_type: None,
        title: None,
        chip_state: None,
        state: ResolveState::Unavailable,
        url: None,
        redirected_from: None,
        project_id: None,
        shared_project_ids: Vec::new(),
    }
}

// ------------------------------------------------------------------------------ DTOs

/// What a viewer may know about a reference (ADR-0008 "Reading").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RefState {
    /// Live; a full chip.
    Active,
    /// Put away; a full chip with an archived marker.
    Archived,
    /// A merged loser whose survivor is fully visible; `canonical_ref` is the survivor.
    Merged,
    /// In the trash, purged or erased; a bare key.
    Deleted,
    /// Visible to exist, but its content is gated by a data class the caller lacks.
    Restricted,
    /// Unknown or not visible; identical in every case.
    Unavailable,
}

impl From<ResolveState> for RefState {
    fn from(state: ResolveState) -> Self {
        match state {
            ResolveState::Active => Self::Active,
            ResolveState::Archived => Self::Archived,
            ResolveState::Merged => Self::Merged,
            ResolveState::Deleted => Self::Deleted,
            ResolveState::Restricted => Self::Restricted,
            ResolveState::Unavailable => Self::Unavailable,
        }
    }
}

/// A resolved reference.
#[derive(Debug, Serialize, ToSchema)]
pub struct ResolvedRef {
    /// The reference as asked, in canonical form without its anchor.
    #[serde(rename = "ref")]
    #[schema(rename = "ref", example = "T-205")]
    pub reference: String,
    /// The survivor for `merged`, the target for an alias, else equal to `ref`.
    pub canonical_ref: String,
    /// The entity id; set only when the caller may read the entity.
    #[schema(required = true)]
    pub id: Option<Uuid>,
    /// The owning module; set for every state but `unavailable`.
    #[schema(required = true)]
    pub module: Option<String>,
    /// The entity type; set for every state but `unavailable`.
    #[schema(required = true)]
    pub entity_type: Option<String>,
    /// The title; set for `active`, `archived` and `merged` only.
    #[schema(required = true)]
    pub title: Option<String>,
    /// The owning module's chip state.
    #[schema(required = true)]
    pub chip_state: Option<String>,
    /// What the caller may know.
    pub state: RefState,
    /// Where the entity lives; set for `active`, `archived` and `merged` only.
    #[schema(required = true)]
    pub url: Option<String>,
    /// The reference as asked, when it was an alias or a merged loser.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirected_from: Option<String>,
    /// The project the entity belongs to; omitted for an entity with no project and when the
    /// caller is not a member of it (ADR-0112).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<RefProject>,
    /// The other projects the entity is shared with that the caller is a member of (PJ4S: a
    /// meeting shared with a project); omitted when there are none. The home project stays in
    /// `project` and in `url`; a screen opens the shared route when the person works in one of
    /// these projects.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub shared_projects: Vec<RefProject>,
}

/// The project of a resolved reference, as a name chip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct RefProject {
    /// The project's id.
    pub id: Uuid,
    /// The project's slug.
    pub slug: String,
    /// The project's name.
    pub name: String,
}

/// The answer of `GET /api/v1/refs:resolve`.
#[derive(Debug, Serialize, ToSchema)]
pub struct ResolvedRefs {
    /// One entry per reference asked, in request order.
    pub items: Vec<ResolvedRef>,
}

/// The lifecycle state of the other end of a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkedState {
    /// Live.
    Active,
    /// Put away.
    Archived,
    /// In the trash (admins asking for inactive links only).
    Deleted,
    /// Merged into another entity (admins asking for inactive links only).
    Merged,
    /// Erased (admins asking for inactive links only).
    Erased,
    /// Purged (admins asking for inactive links only).
    Purged,
}

impl From<EntityState> for LinkedState {
    fn from(state: EntityState) -> Self {
        match state {
            EntityState::Active => Self::Active,
            EntityState::Archived => Self::Archived,
            EntityState::Deleted => Self::Deleted,
            EntityState::Merged => Self::Merged,
            EntityState::Erased => Self::Erased,
            EntityState::Purged => Self::Purged,
        }
    }
}

/// The other end of a link: what a chip needs, for an entity the caller can read.
#[derive(Debug, Serialize, ToSchema)]
pub struct LinkedRef {
    /// The other end's key.
    #[serde(rename = "ref")]
    #[schema(rename = "ref", example = "WG-12")]
    pub reference: String,
    /// The entity id.
    pub id: Uuid,
    /// The owning module.
    pub module: String,
    /// The entity type.
    pub entity_type: String,
    /// The title.
    pub title: String,
    /// The owning module's chip state.
    #[schema(required = true)]
    pub chip_state: Option<String>,
    /// The lifecycle state.
    pub state: LinkedState,
}

/// Which way a link points, seen from the entity asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LinkDirection {
    /// The other end links to the entity.
    In,
    /// The entity links to the other end.
    Out,
    /// A symmetric kind.
    Both,
}

impl From<GraphDirection> for LinkDirection {
    fn from(direction: GraphDirection) -> Self {
        match direction {
            GraphDirection::In => Self::In,
            GraphDirection::Out => Self::Out,
            GraphDirection::Both => Self::Both,
        }
    }
}

/// One link seen from the entity asked about.
#[derive(Debug, Serialize, ToSchema)]
pub struct LinkItem {
    /// The link's id.
    pub link_id: Uuid,
    /// The link kind.
    pub kind: String,
    /// `user`, `agent`, `system`, `mention:<field>` or `fk:<field>`.
    pub source: String,
    /// The anchor inside the link's target (`@01:40`, `#b7f3`), if any.
    #[schema(required = true)]
    pub anchor: Option<String>,
    /// When the link was created.
    pub created_at: Timestamp,
    /// `in`, `out`, or `both` for a symmetric kind.
    pub direction: LinkDirection,
    /// The other end.
    pub other: LinkedRef,
}

/// Links of one kind to entities of one type.
#[derive(Debug, Serialize, ToSchema)]
pub struct LinkGroup {
    /// The link kind.
    pub kind: String,
    /// The other ends' entity type.
    pub entity_type: String,
    /// The group's links on this page, newest first.
    pub items: Vec<LinkItem>,
}

/// A page of links.
#[derive(Debug, Serialize, ToSchema)]
pub struct LinksPage {
    /// The page, grouped by kind and entity type in order of first appearance.
    pub groups: Vec<LinkGroup>,
    /// Opaque; pass it as `cursor` for the next page. Absent text means the last page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

// ------------------------------------------------------------------------------ handlers

/// Resolves a batch of references for the caller, in request order.
#[utoipa::path(
    get,
    path = "/refs:resolve",
    operation_id = "refs_resolve",
    tag = "refs",
    params(("refs" = String, Query,
        description = "One to 100 references, comma-separated.", example = "T-205,M-41@01:40")),
    responses(
        (status = 200, description = "One entry per reference, in request order", body = ResolvedRefs),
        (status = 400, description = "No refs, more than 100, or a malformed reference",
            body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn resolve_batch(
    State(st): State<RefsHttp>,
    ctx: Ctx,
    RawQuery(query): RawQuery,
) -> Result<Json<ResolvedRefs>, ApiError> {
    let refs = parse_refs_query(query.as_deref().unwrap_or_default())?;
    let mut tx = Tx::begin(&st.db, wrapt_graph::SCHEMA, &ctx).await?;
    let resolved = st.graph.resolve(&mut tx, ctx.principal(), &refs).await;
    tx.rollback().await?;
    let hidden = (st.hidden)();
    let resolved: Vec<Resolution> = resolved?.into_iter().map(|r| hide(r, &hidden)).collect();
    // one lookup for the distinct projects of the whole batch
    let mut wanted: Vec<Uuid> = resolved
        .iter()
        .filter_map(|r| r.project_id)
        .filter(|p| ctx.principal().projects.contains(*p))
        .collect();
    wanted.sort_unstable();
    wanted.dedup();
    for r in &resolved {
        wanted.extend(
            r.shared_project_ids
                .iter()
                .copied()
                .filter(|p| ctx.principal().projects.contains(*p)),
        );
    }
    wanted.sort_unstable();
    wanted.dedup();
    let projects = project_refs(&st, &wanted).await?;
    let items: Vec<ResolvedRef> = resolved
        .into_iter()
        .map(|resolution| {
            let project = resolution
                .project_id
                .filter(|p| ctx.principal().projects.contains(*p))
                .and_then(|p| projects.get(&p).cloned());
            let shared = shared_refs(&ctx, &resolution.shared_project_ids, &projects);
            let mut item = ResolvedRef::from(resolution);
            item.project = project;
            item.shared_projects = shared;
            item
        })
        .collect();
    Ok(Json(ResolvedRefs { items }))
}

/// Resolves one reference. An unknown or invisible reference is a 200 with `state:
/// unavailable`, never a 404.
#[utoipa::path(
    get,
    path = "/refs/{ref}",
    operation_id = "refs_get",
    tag = "refs",
    params(("ref" = String, Path,
        description = "The reference, percent-encoded (`L-3%2Frun-42`). An anchor is ignored.")),
    responses(
        (status = 200, description = "The resolution", body = ResolvedRef),
        (status = 400, description = "Not a reference", body = Problem,
            content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn resolve_one(
    State(st): State<RefsHttp>,
    ctx: Ctx,
    Path(raw): Path<String>,
) -> Result<Json<ResolvedRef>, ApiError> {
    let reference = parse_path_ref(&raw)?;
    let mut tx = Tx::begin(&st.db, wrapt_graph::SCHEMA, &ctx).await?;
    let resolved = st
        .graph
        .resolve_one(&mut tx, ctx.principal(), &reference)
        .await;
    tx.rollback().await?;
    let resolution = hide(resolved?, &(st.hidden)());
    let project = resolution.project_id;
    let shared_ids = resolution.shared_project_ids.clone();
    let mut item = ResolvedRef::from(resolution);
    item.project = project_ref(&st, &ctx, project).await?;
    let wanted: Vec<Uuid> = shared_ids
        .iter()
        .copied()
        .filter(|p| ctx.principal().projects.contains(*p))
        .collect();
    let projects = project_refs(&st, &wanted).await?;
    item.shared_projects = shared_refs(&ctx, &shared_ids, &projects);
    Ok(Json(item))
}

/// The shared projects the caller is a member of, by slug.
fn shared_refs(
    ctx: &Ctx,
    ids: &[Uuid],
    projects: &std::collections::HashMap<Uuid, RefProject>,
) -> Vec<RefProject> {
    let mut out: Vec<RefProject> = ids
        .iter()
        .filter(|p| ctx.principal().projects.contains(**p))
        .filter_map(|p| projects.get(p).cloned())
        .collect();
    out.sort_by(|a, b| a.slug.cmp(&b.slug));
    out
}

/// The `project` of a resolved reference: only when the entity has one and the caller reaches it
/// (`principal.projects`); never invented, never shown to a non-member.
async fn project_ref(
    st: &RefsHttp,
    ctx: &Ctx,
    project: Option<Uuid>,
) -> Result<Option<RefProject>, ApiError> {
    let Some(project) = project.filter(|p| ctx.principal().projects.contains(*p)) else {
        return Ok(None);
    };
    let found = st.projects.find(&project.to_string()).await.map_err(|e| {
        tracing::error!(error = %e, "the projects directory failed");
        ApiError::from_code(ErrorCode::ServiceUnavailable)
    })?;
    Ok(found.map(|r| RefProject {
        id: r.project.id.as_uuid(),
        slug: r.project.slug,
        name: r.project.name,
    }))
}

/// The `project` refs of `ids` (already restricted to the projects the caller reaches), from one
/// directory lookup.
async fn project_refs(
    st: &RefsHttp,
    ids: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, RefProject>, ApiError> {
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let found = st.projects.find_many(ids).await.map_err(|e| {
        tracing::error!(error = %e, "the projects directory failed");
        ApiError::from_code(ErrorCode::ServiceUnavailable)
    })?;
    Ok(found
        .into_iter()
        .map(|r| {
            let id = r.project.id.as_uuid();
            (
                id,
                RefProject {
                    id,
                    slug: r.project.slug,
                    name: r.project.name,
                },
            )
        })
        .collect())
}

/// The links of an entity, grouped by kind and entity type, newest first within a group.
///
/// Only `active` and `archived` entities have links, or any state for an admin passing
/// `include_inactive`. An unknown or invisible reference is a 404.
#[utoipa::path(
    get,
    path = "/refs/{ref}/links",
    operation_id = "refs_links",
    tag = "refs",
    params(
        ("ref" = String, Path, description = "The reference, percent-encoded."),
        ("direction" = Option<String>, Query,
            description = "`in`, `out` or `both` (default)."),
        ("kind" = Option<String>, Query, description = "Only this link kind."),
        ("prefix" = Option<String>, Query, description = "Only other ends with this key prefix."),
        ("cursor" = Option<String>, Query, description = "From `next_cursor` of the previous page."),
        ("limit" = Option<u32>, Query, description = "Page size, 1 to 200 (default 50)."),
        ("include_inactive" = Option<bool>, Query,
            description = "Include deleted, merged and other inactive entities (admins only)."),
    ),
    responses(
        (status = 200, description = "A page of links", body = LinksPage),
        (status = 400, description = "A bad parameter (`invalid_query`) or a cursor issued for \
            another query (`cursor_mismatch`)", body = Problem,
            content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "`include_inactive` by a caller who is not an admin",
            body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown, invisible or inactive reference", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn links(
    State(st): State<RefsHttp>,
    ctx: Ctx,
    Path(raw): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<LinksPage>, ApiError> {
    let reference = parse_path_ref(&raw)?;
    let params = parse_links_query(query.as_deref().unwrap_or_default(), &st.graph)?;
    let mut tx = Tx::begin(&st.db, wrapt_graph::SCHEMA, &ctx).await?;
    let outcome = links_in(&st.graph, &mut tx, &ctx, &reference, params, &(st.hidden)()).await;
    tx.rollback().await?;
    outcome.map(Json)
}

async fn links_in(
    graph: &Graph,
    tx: &mut Tx,
    ctx: &Ctx,
    reference: &Ref,
    params: LinksParams,
    hidden: &[String],
) -> Result<LinksPage, ApiError> {
    let viewer = ctx.principal();
    let resolved = hide(graph.resolve_one(tx, viewer, reference).await?, hidden);
    let live = matches!(
        resolved.state,
        ResolveState::Active | ResolveState::Archived
    );
    let target = match resolved.id {
        Some(id) if live || params.include_inactive => id,
        _ => return Err(ApiError::from_code(ErrorCode::NotFound)),
    };
    let hash = query_hash(target, reference, &params);
    let after = match &params.cursor {
        Some(cursor) => Some(decode_cursor(cursor, &hash)?),
        None => None,
    };
    let query = LinksQuery {
        direction: params.direction,
        kind: params.kind.clone(),
        prefix: params.prefix,
        include_inactive: params.include_inactive,
        after,
        limit: params.limit,
    };
    let mut page = graph.links(tx, viewer, target, &query).await?;
    page.items.retain(|i| !hidden.contains(&i.other.module));
    Ok(LinksPage {
        groups: group(page.items),
        next_cursor: page.next.map(|next| encode_cursor(next, &hash)),
    })
}

// ------------------------------------------------------------------------------ conversions

/// `ref` without its anchor.
fn without_anchor(reference: &Ref) -> Ref {
    match reference {
        Ref::Key(key) => Ref::Key(wrapt_core::refs::KeyRef {
            anchor: None,
            ..key.clone()
        }),
        external @ Ref::External(_) => external.clone(),
    }
}

impl From<Resolution> for ResolvedRef {
    fn from(res: Resolution) -> Self {
        let reference = without_anchor(&res.reference).to_string();
        Self {
            canonical_ref: res
                .canonical_ref
                .as_ref()
                .map_or_else(|| reference.clone(), ToString::to_string),
            reference,
            id: res.id,
            module: res.module,
            entity_type: res.entity_type,
            title: res.title,
            chip_state: res.chip_state,
            state: res.state.into(),
            url: res.url,
            redirected_from: res
                .redirected_from
                .as_ref()
                .map(|r| without_anchor(r).to_string()),
            project: None,
            shared_projects: Vec::new(),
        }
    }
}

impl From<GraphLink> for LinkItem {
    fn from(item: GraphLink) -> Self {
        Self {
            link_id: item.link_id,
            kind: item.kind,
            source: item.source,
            anchor: item.anchor.as_ref().map(ToString::to_string),
            created_at: item.created_at,
            direction: item.direction.into(),
            other: LinkedRef {
                reference: without_anchor(&item.other.canonical_ref).to_string(),
                id: item.other.id,
                module: item.other.module,
                entity_type: item.other.entity_type,
                title: item.other.title,
                chip_state: item.other.chip_state,
                state: item.other.state.into(),
            },
        }
    }
}

/// Groups a flat page by `(kind, entity type of the other end)` in order of first appearance.
fn group(items: Vec<GraphLink>) -> Vec<LinkGroup> {
    let mut groups: Vec<LinkGroup> = Vec::new();
    for item in items {
        let at = groups
            .iter()
            .position(|g| g.kind == item.kind && g.entity_type == item.other.entity_type);
        let at = at.unwrap_or_else(|| {
            groups.push(LinkGroup {
                kind: item.kind.clone(),
                entity_type: item.other.entity_type.clone(),
                items: Vec::new(),
            });
            groups.len() - 1
        });
        groups[at].items.push(item.into());
    }
    groups
}

// ------------------------------------------------------------------------------ parsing

fn invalid_query(pointer: impl Into<String>, code: &str, message: impl Into<String>) -> ApiError {
    let message = message.into();
    ApiError::new(
        Problem::new(ErrorCode::InvalidQuery)
            .detail(message.clone())
            .field_error(FieldError::new(pointer, code, message)),
    )
}

fn invalid_parameter(name: &str, message: &str) -> ApiError {
    invalid_query(
        format!("/{name}"),
        "invalid_parameter",
        format!("Invalid query parameter `{name}`: {message}"),
    )
}

/// The path segment as a reference.
fn parse_path_ref(raw: &str) -> Result<Ref, ApiError> {
    raw.parse::<Ref>().map_err(|e| {
        invalid_query(
            "/ref",
            "invalid_ref",
            format!("`{raw}` is not a reference: {e}"),
        )
    })
}

/// `refs=A,B`: one to [`BATCH_MAX`] references, each parsed; nothing else is accepted.
fn parse_refs_query(query: &str) -> Result<Vec<Ref>, ApiError> {
    let mut list: Option<String> = None;
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match name.as_ref() {
            "refs" if list.is_none() => list = Some(value.into_owned()),
            "refs" => return Err(invalid_parameter("refs", "given more than once")),
            other => return Err(invalid_parameter(other, "unknown parameter")),
        }
    }
    let list = list
        .filter(|l| !l.is_empty())
        .ok_or_else(|| invalid_parameter("refs", "give one to 100 references, comma-separated"))?;
    let parts: Vec<&str> = list.split(',').collect();
    if parts.len() > BATCH_MAX {
        return Err(invalid_parameter(
            "refs",
            &format!("at most {BATCH_MAX} references"),
        ));
    }
    parts
        .iter()
        .enumerate()
        .map(|(i, part)| {
            part.trim().parse::<Ref>().map_err(|e| {
                invalid_query(
                    format!("/refs/{i}"),
                    "invalid_ref",
                    format!("Reference {} (`{part}`) is not valid: {e}", i + 1),
                )
            })
        })
        .collect()
}

/// The links query as the request gave it.
#[derive(Debug)]
struct LinksParams {
    direction: GraphDirection,
    kind: Option<String>,
    prefix: Option<Prefix>,
    include_inactive: bool,
    cursor: Option<String>,
    limit: u32,
}

fn parse_links_query(query: &str, graph: &Graph) -> Result<LinksParams, ApiError> {
    let mut direction = None;
    let mut kind = None;
    let mut prefix = None;
    let mut include_inactive = None;
    let mut cursor = None;
    let mut limit = None;
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let seen = match name.as_ref() {
            "direction" => direction.replace(value.into_owned()).is_some(),
            "kind" => kind.replace(value.into_owned()).is_some(),
            "prefix" => prefix.replace(value.into_owned()).is_some(),
            "include_inactive" => include_inactive.replace(value.into_owned()).is_some(),
            "cursor" => cursor.replace(value.into_owned()).is_some(),
            "limit" => limit.replace(value.into_owned()).is_some(),
            other => return Err(invalid_parameter(other, "unknown parameter")),
        };
        if seen {
            return Err(invalid_parameter(&name, "given more than once"));
        }
    }
    let direction = match direction.as_deref() {
        None | Some("both") => GraphDirection::Both,
        Some("in") => GraphDirection::In,
        Some("out") => GraphDirection::Out,
        Some(_) => {
            return Err(invalid_parameter(
                "direction",
                "expected `in`, `out` or `both`",
            ));
        }
    };
    if let Some(kind) = &kind
        && graph.registry().link_kind(kind).is_none()
    {
        return Err(invalid_parameter("kind", "not a registered link kind"));
    }
    let prefix = prefix
        .map(|p| {
            Prefix::try_new(&p.to_ascii_uppercase())
                .map_err(|_| invalid_parameter("prefix", "not a key prefix"))
        })
        .transpose()?;
    let include_inactive = match include_inactive.as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => {
            return Err(invalid_parameter(
                "include_inactive",
                "expected `true` or `false`",
            ));
        }
    };
    let limit = match limit {
        None => LinksQuery::DEFAULT_LIMIT,
        Some(text) => text
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=LinksQuery::MAX_LIMIT).contains(n))
            .ok_or_else(|| invalid_parameter("limit", "expected a whole number from 1 to 200"))?,
    };
    Ok(LinksParams {
        direction,
        kind,
        prefix,
        include_inactive,
        cursor,
        limit,
    })
}

// ------------------------------------------------------------------------------ the cursor

/// What the query hash covers: the target, every filter and not the page size.
#[derive(Serialize)]
struct HashInput<'a> {
    target: Uuid,
    reference: String,
    direction: &'static str,
    kind: Option<&'a str>,
    prefix: Option<&'a str>,
    include_inactive: bool,
}

/// The first 32 hex characters of SHA-256 over the canonical JSON of the query.
fn query_hash(target: Uuid, reference: &Ref, params: &LinksParams) -> String {
    let input = HashInput {
        target,
        reference: reference.to_string(),
        direction: match params.direction {
            GraphDirection::In => "in",
            GraphDirection::Out => "out",
            GraphDirection::Both => "both",
        },
        kind: params.kind.as_deref(),
        prefix: params.prefix.as_ref().map(Prefix::as_str),
        include_inactive: params.include_inactive,
    };
    // Serialising plain data cannot fail; an empty input would only weaken the hash.
    let bytes = serde_json::to_vec(&input).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    digest[..16]
        .iter()
        .fold(String::with_capacity(32), |mut out, b| {
            out.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
            out.push(char::from_digit(u32::from(b & 0xf), 16).unwrap_or('0'));
            out
        })
}

/// The cursor's payload: the last item's position and the query hash.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CursorPayload {
    t: Timestamp,
    id: Uuid,
    h: String,
}

fn encode_cursor(next: LinkCursor, hash: &str) -> String {
    let json = serde_json::to_vec(&CursorPayload {
        t: next.created_at,
        id: next.id,
        h: hash.to_owned(),
    })
    .unwrap_or_default();
    URL_SAFE_NO_PAD.encode(json)
}

/// `400 invalid_query` for a cursor that does not decode, `400 cursor_mismatch` for one issued
/// for another target or filter.
fn decode_cursor(cursor: &str, hash: &str) -> Result<LinkCursor, ApiError> {
    let bad = |why: &str| {
        invalid_query(
            "/cursor",
            "invalid_value",
            format!("The cursor is not valid: {why}."),
        )
    };
    let bytes = URL_SAFE_NO_PAD
        .decode(cursor)
        .map_err(|_| bad("it is not base64url"))?;
    let payload: CursorPayload =
        serde_json::from_slice(&bytes).map_err(|_| bad("it is not one this server issued"))?;
    if payload.h != hash {
        return Err(ApiError::new(
            Problem::new(ErrorCode::CursorMismatch).detail(
                "The cursor was issued for another entity or filter; start again without it.",
            ),
        ));
    }
    Ok(LinkCursor {
        created_at: payload.t,
        id: payload.id,
    })
}
