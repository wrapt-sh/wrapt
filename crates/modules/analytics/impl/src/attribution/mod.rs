//! Change attribution (ADR-0069, plan DT6 D1 to D3): the annotation registry. Annotations mark
//! releases, experiments, flags, campaigns, incidents and data changes; readouts and charts read
//! them. Automatic sources insert idempotently by dedupe key; manual ones go through the REST
//! routes. Each annotation is also the external graph entity `annotation:<id>`, linked
//! `relates_to` its source task.

pub(crate) mod estimate;
pub(crate) mod events;
pub(crate) mod http;
pub(crate) mod jobs;
mod readout;
mod readout_store;
pub(crate) mod refresh;
pub(crate) mod sources;
mod store;

use std::collections::HashSet;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use garde::Validate;
use uuid::Uuid;
use wrapt_analytics_api::{
    ANNOTATION_NAMESPACE, AnalyticsError, Annotation, AnnotationList, AnnotationOrder,
    AnnotationOrigin, AnnotationService, AnnotationSource, AutoAnnotation, ListAnnotations,
    NewAnnotation, RESTRICTED_LABEL,
};
use wrapt_authz::{
    Action, Decision, Resource, Visibility, WriteDecision, agent_write_policy, decide,
};
use wrapt_core::actor::ActorKind;
use wrapt_core::id::UserId;
use wrapt_core::principal::{ModuleName, PolicyMode, Principal, PrincipalKind, Role, ScopeLevel};
use wrapt_core::refs::ExternalRef;
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_db::Tx;
use wrapt_graph::{Access, Acl, GraphError, LinkKey, LinkSource, NewExternal, NewLink};

use self::store::{After, AnnotationRow, ListQuery};
use crate::catalog::may_read_module;
use crate::project::{Term, WEB, namespace_project};
use crate::service::{Service, unavailable};
use crate::tool_request::{Seen, ToolRequest};

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;
/// The link kind that ties an annotation to its source task.
const TASK_LINK: &str = "relates_to";

fn invalid(pointer: &str, code: &str, message: &str) -> AnalyticsError {
    AnalyticsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// A garde report as field errors with JSON pointers.
fn report(report: &garde::Report) -> AnalyticsError {
    AnalyticsError::Invalid(
        report
            .iter()
            .map(|(path, error)| {
                let pointer = format!("/{}", path.to_string().replace('.', "/"));
                FieldError::new(pointer, "invalid", error.to_string())
            })
            .collect(),
    )
}

fn is_agent(cx: &Ctx) -> bool {
    let p = cx.principal();
    cx.actor().kind() == ActorKind::Agent
        || p.agent.is_some()
        || p.kind == PrincipalKind::Agent
        || p.plugin_id.is_some()
}

/// Whether an agent's grant names `product:write` explicitly. An agent without scopes does not
/// count (a scopeless principal is unrestricted for people, never for agents).
fn agent_may_write(cx: &Ctx) -> bool {
    cx.principal().scopes.as_ref().is_some_and(|scopes| {
        "product"
            .parse::<ModuleName>()
            .is_ok_and(|m| scopes.grants_module(m, ScopeLevel::Write))
    })
}

fn is_guest(cx: &Ctx) -> bool {
    let p = cx.principal();
    p.role == Role::Guest && !p.is_system()
}

/// Reads need the `product` read scope or `web` (like the catalog's reads); guests never read.
fn may_read(cx: &Ctx) -> bool {
    may_read_module(cx, "product") || may_read_module(cx, "web")
}

/// Writes need the `product` write scope.
fn may_write(cx: &Ctx) -> bool {
    if is_guest(cx) {
        return false;
    }
    let resource = Resource {
        id: Uuid::nil(),
        module: "product",
        visibility: Visibility::Org,
        acl_principals: &[],
        data_class: None,
    };
    decide(cx.principal(), Action::Write, &resource) == Decision::Allow
}

fn encode_cursor(row: &AnnotationRow, descending: bool) -> String {
    let tag = if descending { 'd' } else { 'a' };
    URL_SAFE_NO_PAD.encode(format!("{tag}:{}:{}", row.at.as_microsecond(), row.id))
}

/// Decodes a cursor; one made for the other order is refused (ADR-0004's cursor rule).
fn decode_cursor(cursor: &str, descending: bool) -> Result<After, AnalyticsError> {
    let bad = || invalid("/cursor", "invalid_cursor", "the cursor is not valid");
    let text = URL_SAFE_NO_PAD
        .decode(cursor)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(bad)?;
    let (tag, rest) = text.split_once(':').ok_or_else(bad)?;
    if tag != if descending { "d" } else { "a" } {
        return Err(bad());
    }
    let (micros, id) = rest.split_once(':').ok_or_else(bad)?;
    Ok(After {
        at: micros
            .parse::<i64>()
            .ok()
            .and_then(|m| Timestamp::from_microsecond(m).ok())
            .ok_or_else(bad)?,
        id: id.parse().map_err(|_| bad())?,
    })
}

/// The row as the API shows it; a restricted one is the placeholder (OR-25).
fn view(row: AnnotationRow, restricted: bool) -> Annotation {
    if restricted {
        return Annotation {
            id: row.id,
            namespace: row.namespace,
            project: None,
            kind: row.kind,
            at: row.at,
            ends_at: row.ends_at,
            scope: wrapt_analytics_api::AnnotationScope::default(),
            reference: None,
            label: RESTRICTED_LABEL.to_owned(),
            source: row.source,
            origin: row.origin,
            source_entity_id: None,
            created_by: None,
            created_at: row.created_at,
            archived_at: row.archived_at,
            restricted: true,
        };
    }
    Annotation {
        id: row.id,
        namespace: row.namespace,
        project: None,
        kind: row.kind,
        at: row.at,
        ends_at: row.ends_at,
        scope: row.scope,
        reference: row.reference,
        label: row.label,
        source: row.source,
        origin: row.origin,
        source_entity_id: row.source_entity_id,
        created_by: row.created_by,
        created_at: row.created_at,
        archived_at: row.archived_at,
        restricted: false,
    }
}

impl Service {
    /// The source entities among `rows` that the caller may read.
    async fn visible_sources(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        rows: &[AnnotationRow],
    ) -> Result<HashSet<Uuid>, AnalyticsError> {
        let ids: Vec<Uuid> = rows.iter().filter_map(|r| r.source_entity_id).collect();
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        self.deps
            .graph
            .filter_visible(tx, cx.principal(), &ids)
            .await
            .map_err(unavailable)
    }

    /// Whether every member of the organisation may read the source task (a task of restricted
    /// visibility makes events and the graph entity placeholders).
    async fn org_visible(&self, tx: &mut Tx, source: Option<Uuid>) -> Result<bool, AnalyticsError> {
        let Some(source) = source else {
            return Ok(true);
        };
        let everyone = Principal::new(
            UserId::from_uuid(Uuid::nil()),
            Role::Member,
            PrincipalKind::Session,
        );
        let seen = self
            .deps
            .graph
            .filter_visible(tx, &everyone, &[source])
            .await
            .map_err(unavailable)?;
        Ok(seen.contains(&source))
    }

    async fn views(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        rows: Vec<AnnotationRow>,
    ) -> Result<Vec<Annotation>, AnalyticsError> {
        let visible = self.visible_sources(tx, cx, &rows).await?;
        let ids: Vec<Uuid> = rows.iter().filter_map(|r| r.project_id).collect();
        let refs = self.project_refs(cx, &ids).await?;
        Ok(rows
            .into_iter()
            .map(|row| {
                let restricted = row
                    .source_entity_id
                    .is_some_and(|id| !visible.contains(&id));
                let project = row.project_id.and_then(|id| refs.get(&id).cloned());
                let mut annotation = view(row, restricted);
                annotation.project = project;
                annotation
            })
            .collect())
    }

    /// Sets the graph title of every annotation made from `task` to match the task's CURRENT
    /// visibility (the placeholder while restricted, the label otherwise), so the entity never
    /// keeps a title the task no longer shares (ADR-0069 section 6). Reading the current state,
    /// not the event, makes out-of-order events converge. Returns the entities touched.
    pub(crate) async fn retitle_for_task(
        &self,
        tx: &mut Tx,
        task: Uuid,
    ) -> Result<usize, AnalyticsError> {
        let rows = store::by_source(tx, task).await?;
        if rows.is_empty() {
            return Ok(0);
        }
        let restricted = !self.org_visible(tx, Some(task)).await?;
        for row in &rows {
            let title = if restricted {
                RESTRICTED_LABEL.to_owned()
            } else {
                row.label.clone()
            };
            match self
                .deps
                .graph
                .update_entity(
                    tx,
                    row.id,
                    wrapt_graph::EntityMetaPatch {
                        title: Some(title),
                        ..Default::default()
                    },
                )
                .await
            {
                Ok(()) => {}
                // An entity that is gone has no title to leak.
                Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
                Err(other) => return Err(unavailable(other)),
            }
        }
        Ok(rows.len())
    }

    /// Writes the row, its graph entity, its task link and its event. `false` when a dedupe key
    /// existed already (nothing is written then).
    /// The body of both create calls; `key` stores the request in the ledger with the row.
    async fn create_keyed(
        &self,
        cx: &Ctx,
        command: NewAnnotation,
        key: Option<&str>,
        project: Option<&str>,
    ) -> Result<Annotation, AnalyticsError> {
        self.enabled(cx)?;
        // Agents with the `product:write` scope annotate directly (plan I1: not review-gated);
        // the row names the accountable user. Every other agent is refused.
        if is_agent(cx) && !agent_may_write(cx) {
            return Err(AnalyticsError::AgentWriteUnavailable);
        }
        if !may_write(cx) {
            return Err(AnalyticsError::Forbidden);
        }
        // The agent's write policy for `product:write` decides. An annotation has no proposal
        // kind, so (ADR-0090 "Comments under policy") only `direct` writes; `review` and
        // `direct_above` refuse even at high confidence, `record_only` writes nothing.
        match agent_write_policy(
            cx.principal(),
            "product:write"
                .parse()
                .map_err(|_| AnalyticsError::Internal)?,
        ) {
            WriteDecision::Apply => {}
            WriteDecision::Deny => return Err(AnalyticsError::Forbidden),
            WriteDecision::Gate(PolicyMode::RecordOnly) => return Err(AnalyticsError::Recorded),
            WriteDecision::Gate(_) => return Err(AnalyticsError::ReviewRequired),
        }
        command.validate().map_err(|r| report(&r))?;
        let command_json = serde_json::to_value(&command).map_err(|_| AnalyticsError::Internal)?;
        // The request's project (ADR-0112 decision 4): a manual annotation belongs to it, and the
        // namespace and properties it names must too.
        let resolved = self.resolve_write(cx, WEB, project).await?;
        // With no project directory the first project owns the row (the column is contracted in PJ8b).
        let project_id = Some(
            resolved.map_or(wrapt_projects_api::DEFAULT_PROJECT_ID, |r| {
                r.project.id.as_uuid()
            }),
        );
        self.authorize_in_project(cx, WEB, wrapt_authz::Action::Write, project_id)
            .await?;
        let now = cx.now();
        let row = AnnotationRow {
            project_id,
            id: Uuid::now_v7(),
            namespace: command.namespace,
            kind: command.kind,
            at: command.at,
            ends_at: command.ends_at,
            scope: command.scope,
            reference: command.reference,
            label: command.label.trim().to_owned(),
            source: AnnotationSource::Manual,
            origin: AnnotationOrigin::Manual,
            dedupe_key: None,
            source_entity_id: None,
            created_by: Some(cx.actor().user_id().as_uuid()),
            created_at: now,
            archived_at: None,
        };
        if row.label.is_empty() {
            return Err(invalid("/label", "invalid", "the label is empty"));
        }
        let request = key.map(|key| ToolRequest::new(cx, key, &command_json));
        let mut tx = self.begin_write(cx).await?;
        if let Some(request) = &request {
            match request.load(&mut tx).await? {
                Seen::Same(value) => {
                    return serde_json::from_value(value).map_err(|_| AnalyticsError::Internal);
                }
                Seen::Reused => {
                    return Err(AnalyticsError::Conflict(
                        "the idempotency key was used for a different request".to_owned(),
                    ));
                }
                Seen::Nothing => {}
            }
        }
        if let Some(project_id) = project_id {
            self.check_names_in_project(&mut tx, project_id, &row)
                .await?;
        }
        self.store_new(&mut tx, &row).await?;
        let refs = self
            .project_refs(cx, &row.project_id.into_iter().collect::<Vec<_>>())
            .await?;
        let project = row.project_id.and_then(|id| refs.get(&id).cloned());
        let mut made = view(row, false);
        made.project = project;
        if let Some(request) = &request {
            let value = serde_json::to_value(&made).map_err(|_| AnalyticsError::Internal)?;
            request.record(&mut tx, cx, &value).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(made)
    }

    /// A manual annotation's namespace and named properties must belong to its project.
    async fn check_names_in_project(
        &self,
        tx: &mut Tx,
        project: Uuid,
        row: &AnnotationRow,
    ) -> Result<(), AnalyticsError> {
        if let Some(namespace) = &row.namespace
            && let Some(owner) = namespace_project(tx, namespace).await?
            && owner != project
        {
            return Err(invalid(
                "/namespace",
                "analytics.namespace_other_project",
                "the namespace belongs to another project",
            ));
        }
        if !row.scope.properties.is_empty() {
            let other: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM analytics.property WHERE slug = ANY($1)
                                 AND project_id IS NOT NULL AND project_id <> $2)",
            )
            .bind(&row.scope.properties)
            .bind(project)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
            if other {
                return Err(invalid(
                    "/scope/properties",
                    "analytics.property_other_project",
                    "a property belongs to another project",
                ));
            }
        }
        Ok(())
    }

    async fn store_new(&self, tx: &mut Tx, row: &AnnotationRow) -> Result<bool, AnalyticsError> {
        if !store::insert(tx, row).await? {
            return Ok(false);
        }
        let restricted = !self.org_visible(tx, row.source_entity_id).await?;
        let external =
            ExternalRef::new(ANNOTATION_NAMESPACE, &row.id.to_string()).map_err(unavailable)?;
        self.deps
            .graph
            .register_external_in_project(
                tx,
                NewExternal {
                    id: row.id,
                    external,
                    title: if restricted {
                        RESTRICTED_LABEL.to_owned()
                    } else {
                        row.label.clone()
                    },
                    chip_state: Some(row.kind.as_str().to_owned()),
                    acl: Acl::org(),
                },
                row.project_id,
            )
            .await
            .map_err(unavailable)?;
        if let Some(task) = row.source_entity_id {
            let link = self
                .deps
                .graph
                .link(
                    tx,
                    Access::System,
                    NewLink {
                        from: row.id,
                        to: task,
                        kind: TASK_LINK.to_owned(),
                        source: LinkSource::System,
                        anchor: None,
                    },
                )
                .await;
            match link {
                Ok(_) => {}
                // The task went away between the source event and now; the annotation stays.
                Err(GraphError::NotFound | GraphError::InvalidState(_)) => {
                    tracing::warn!(annotation = %row.id, "the source task cannot be linked");
                }
                Err(other) => return Err(unavailable(other)),
            }
        }
        events::emit_created(&self.deps.events, tx, row, restricted).await?;
        Ok(true)
    }
}

#[async_trait]
impl AnnotationService for Service {
    async fn list(
        &self,
        cx: &Ctx,
        filters: ListAnnotations,
    ) -> Result<AnnotationList, AnalyticsError> {
        self.list_with(cx, filters, Self::read_term(cx, WEB)).await
    }

    async fn get(&self, cx: &Ctx, id: Uuid) -> Result<Annotation, AnalyticsError> {
        self.enabled(cx)?;
        if !may_read(cx) {
            return Err(AnalyticsError::Forbidden);
        }
        let mut tx = self.begin(cx).await?;
        let row = store::fetch(&mut tx, id, false)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        if !Self::read_term(cx, WEB).allows(row.project_id) {
            return Err(AnalyticsError::NotFound);
        }
        let mut views = self.views(&mut tx, cx, vec![row]).await?;
        views.pop().ok_or(AnalyticsError::Internal)
    }

    async fn create(&self, cx: &Ctx, command: NewAnnotation) -> Result<Annotation, AnalyticsError> {
        self.create_keyed(cx, command, None, None).await
    }

    async fn create_idempotent(
        &self,
        cx: &Ctx,
        command: NewAnnotation,
        idempotency_key: &str,
    ) -> Result<Annotation, AnalyticsError> {
        self.create_keyed(cx, command, Some(idempotency_key), None)
            .await
    }

    async fn archive(&self, cx: &Ctx, id: Uuid) -> Result<Annotation, AnalyticsError> {
        self.archive_annotation(cx, id).await
    }

    async fn insert_if_absent(
        &self,
        cx: &Ctx,
        annotation: AutoAnnotation,
    ) -> Result<Option<Annotation>, AnalyticsError> {
        self.enabled(cx)?;
        let mut tx = self.begin_write(cx).await?;
        let Some(row) = self.insert_auto(&mut tx, cx, annotation).await? else {
            return Ok(None);
        };
        tx.commit().await.map_err(unavailable)?;
        // The caller is the system principal, which reads every source.
        Ok(Some(view(row, false)))
    }

    async fn retitle_for_source(
        &self,
        cx: &Ctx,
        source_entity_id: Uuid,
    ) -> Result<u64, AnalyticsError> {
        self.enabled(cx)?;
        if !cx.principal().is_system() {
            return Err(AnalyticsError::Forbidden);
        }
        let mut tx = self.begin_write(cx).await?;
        let n = self.retitle_for_task(&mut tx, source_entity_id).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(n as u64)
    }
}

impl Service {
    /// [`AnnotationService::list`] in the project the `project` parameter names (`all`: every
    /// project the caller reaches). While isolation is off the parameter is ignored.
    ///
    /// # Errors
    /// As the trait's list, plus the project refusals.
    pub async fn list_annotations_in(
        &self,
        cx: &Ctx,
        filters: ListAnnotations,
        project: Option<&str>,
    ) -> Result<AnnotationList, AnalyticsError> {
        self.enabled(cx)?;
        let (term, _) = self.resolve_read(cx, WEB, project).await?;
        self.list_with(cx, filters, term).await
    }

    /// [`AnnotationService::create`] in the project the `project` parameter names; `key` stores
    /// the request in the replay ledger.
    ///
    /// # Errors
    /// As the trait's create, plus the project refusals.
    pub async fn create_annotation_in(
        &self,
        cx: &Ctx,
        command: NewAnnotation,
        project: Option<&str>,
        key: Option<&str>,
    ) -> Result<Annotation, AnalyticsError> {
        self.create_keyed(cx, command, key, project).await
    }

    async fn archive_annotation(&self, cx: &Ctx, id: Uuid) -> Result<Annotation, AnalyticsError> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(AnalyticsError::AgentWriteUnavailable);
        }
        if !may_write(cx) {
            return Err(AnalyticsError::Forbidden);
        }
        let mut tx = self.begin_write(cx).await?;
        let mut row = store::fetch(&mut tx, id, true)
            .await?
            .ok_or(AnalyticsError::NotFound)?;
        // Decision 13: the annotation's own project decides, before anything changes.
        self.authorize_in_project(cx, WEB, wrapt_authz::Action::Write, row.project_id)
            .await?;
        if row.source != AnnotationSource::Manual {
            return Err(AnalyticsError::Conflict(
                "automatic annotations cannot be archived".to_owned(),
            ));
        }
        let caller = cx.actor().user_id().as_uuid();
        if row.created_by != Some(caller) && cx.principal().role != Role::Admin {
            return Err(AnalyticsError::Forbidden);
        }
        if row.archived_at.is_none() {
            let now = cx.now();
            if let Some(task) = row.source_entity_id {
                self.deps
                    .graph
                    .unlink(
                        &mut tx,
                        Access::System,
                        LinkKey {
                            from: row.id,
                            to: task,
                            kind: TASK_LINK.to_owned(),
                            source: LinkSource::System,
                            anchor: None,
                        },
                    )
                    .await
                    .map_err(unavailable)?;
            }
            self.deps
                .graph
                .archive(&mut tx, row.id)
                .await
                .map_err(unavailable)?;
            store::archive(&mut tx, row.id, now).await?;
            row.archived_at = Some(now);
            tx.commit().await.map_err(unavailable)?;
        }
        Ok(view(row, false))
    }

    async fn list_with(
        &self,
        cx: &Ctx,
        filters: ListAnnotations,
        term: Term,
    ) -> Result<AnnotationList, AnalyticsError> {
        self.enabled(cx)?;
        if !may_read(cx) {
            return Err(AnalyticsError::Forbidden);
        }
        let limit = filters.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(invalid("/limit", "invalid_limit", "limit is 1 to 200"));
        }
        let descending = filters.order == Some(AnnotationOrder::Desc);
        let after = filters
            .cursor
            .as_deref()
            .map(|c| decode_cursor(c, descending))
            .transpose()?;
        let query = ListQuery {
            namespace: filters.namespace.as_deref(),
            from: filters.from,
            to: filters.to,
            kind: filters.kind,
            reference: filters.reference.as_deref(),
            after,
            descending,
            limit: i64::from(limit) + 1,
            term: &term,
        };
        let mut tx = self.begin(cx).await?;
        let mut rows = store::list(&mut tx, &query).await?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next_cursor = if more {
            rows.last().map(|r| encode_cursor(r, descending))
        } else {
            None
        };
        let items = self.views(&mut tx, cx, rows).await?;
        Ok(AnnotationList { items, next_cursor })
    }
}

impl Service {
    /// Inserts an automatic annotation in `tx` (the caller commits): the row, its graph entity,
    /// its task link and its event. `None` when its dedupe key existed already. A source task
    /// that not every member may read makes the graph title and the event placeholders.
    ///
    /// # Errors
    /// Forbidden for a caller that is not the system, invalid input or a store failure.
    pub(crate) async fn insert_auto(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        annotation: AutoAnnotation,
    ) -> Result<Option<AnnotationRow>, AnalyticsError> {
        if !cx.principal().is_system() {
            return Err(AnalyticsError::Forbidden);
        }
        annotation.validate().map_err(|r| report(&r))?;
        let project_id = self.auto_project(tx, &annotation).await?;
        let row = AnnotationRow {
            project_id,
            id: Uuid::now_v7(),
            namespace: annotation.namespace,
            kind: annotation.kind,
            at: annotation.at,
            ends_at: annotation.ends_at,
            scope: annotation.scope,
            reference: annotation.reference,
            label: annotation.label,
            source: AnnotationSource::Auto,
            origin: annotation.origin,
            dedupe_key: Some(annotation.dedupe_key),
            source_entity_id: annotation.source_entity_id,
            created_by: None,
            created_at: cx.now(),
            archived_at: None,
        };
        Ok(self.store_new(tx, &row).await?.then_some(row))
    }

    /// The project of an automatic annotation (ADR-0112 decision 4): a namespace's owning
    /// project, else the source entity's project through the graph, else the first project (also with no
    /// project registry wired: the column is contracted in PJ8b).
    async fn auto_project(
        &self,
        tx: &mut Tx,
        annotation: &AutoAnnotation,
    ) -> Result<Option<Uuid>, AnalyticsError> {
        if let Some(namespace) = &annotation.namespace
            && let Some(owner) = namespace_project(tx, namespace).await?
        {
            return Ok(Some(owner));
        }
        if let Some(source) = annotation.source_entity_id
            && let Some(project) = self
                .deps
                .graph
                .project_of(tx, source)
                .await
                .map_err(unavailable)?
        {
            return Ok(Some(project));
        }
        Ok(Some(wrapt_projects_api::DEFAULT_PROJECT_ID))
    }
}
