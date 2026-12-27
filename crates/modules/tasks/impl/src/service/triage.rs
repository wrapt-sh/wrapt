//! Triage uses the workflow's dedicated transitions and locks rank columns before task rows.
use super::*;
use wrapt_graph::{Access, LinkSource, NewLink};

impl Service {
    fn triage_rights(cx: &Ctx, r: &TaskRow, expected: Option<Version>) -> Result<(), TasksError> {
        require_row(cx, Action::Write, r)?;
        if cx.principal().role == Role::Guest {
            return Err(TasksError::Forbidden);
        }
        agent_write(cx, expected)
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn suggestion_accept(
        &self,
        cx: &Ctx,
        key: &str,
        input: AcceptSuggestion,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let (s, caller, client_key) = (self.clone(), cx.clone(), client_key.map(str::to_owned));
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, input, client_key) =
                (s.clone(), caller.clone(), input.clone(), client_key.clone());
            Box::pin(async move {
                let status = input.status.unwrap_or(TaskStatus::Todo);
                repo::column_lock(tx, status).await?;
                let (links, locked) = if input.parent.is_some() {
                    let (links, ids) =
                        Self::lock_hierarchy_of(tx, Some(which), input.parent.as_deref()).await?;
                    (links, Some(ids))
                } else {
                    (None, None)
                };
                let record =
                    repo::read(tx, &s.deps.graph, cx.principal(), which, false, true).await?;
                let old = &record.row;
                if Self::hierarchy_drifted(links, old) {
                    return Err(Failure::Restart);
                }
                Self::triage_rights(&cx, old, expected)?;
                s.project_writable(&cx, old.platform_project_id).await?;
                s.check_version(&record, expected).await?;
                let mut r = old.clone();
                r.apply_workflow(
                    old.workflow()?
                        .accept(status, cx.now())
                        .map_err(|e| TasksError::Invalid(vec![e]))?,
                );
                r.assignee_id = input.assignee_id.map(|id| id.as_uuid());
                s.assignee(tx, &cx, &mut r, false).await?;
                if let Some(parent) = input.parent {
                    let parent = match locked {
                        Some(ids) => {
                            s.with_locked_parents(ids)
                                .parent(tx, &cx, r.id, &parent)
                                .await?
                        }
                        None => s.parent(tx, &cx, r.id, &parent).await?,
                    };
                    if !super::project::same_project(
                        parent.platform_project_id,
                        r.platform_project_id,
                    ) {
                        return Err(super::project::parent_other_project().into());
                    }
                    r.parent_id = Some(parent.id);
                }
                r.archived_at = None;
                r.rank = repo::top_rank(tx, status, r.id).await?;
                producer::person_edited(&cx, &mut r)?;
                stamp(&mut r, &cx)?;
                s.clear_due(tx, old, &mut r, client_key.as_deref()).await?;
                repo::save(tx, &r).await?;
                s.graph_update(tx, &r).await?;
                if old.archived_at.is_some() {
                    s.deps.graph.restore(tx, r.id).await?;
                }
                if let Some(id) = r.assignee_id {
                    repo::subscribe(tx, r.id, id, "assignee", cx.now()).await?;
                }
                if r.parent_id != old.parent_id {
                    s.deps
                        .graph
                        .set_fk_link(tx, r.id, r.parent_id, "subtask_of", "parent_id")
                        .await?;
                    s.parent_changed(tx, &cx, &r, old.parent_id, client_key.as_deref())
                        .await?;
                }
                s.emit(
                    tx,
                    "tasks.task.suggestion_accepted",
                    &r,
                    &SuggestionAcceptedV1 {
                        status,
                        assignee_id: r.assignee_id,
                    },
                    client_key.as_deref(),
                    None,
                )
                .await?;
                if r.assignee_id != old.assignee_id {
                    s.emit(
                        tx,
                        "tasks.task.assigned",
                        &r,
                        &TaskAssignedV1 {
                            from: old.assignee_id,
                            to: r.assignee_id,
                        },
                        client_key.as_deref(),
                        None,
                    )
                    .await?;
                }
                Ok(repo::reload(tx, &s.deps.graph, cx.principal(), r.id)
                    .await?
                    .done()?)
            })
        })
        .await
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn suggestion_dismiss(
        &self,
        cx: &Ctx,
        key: &str,
        input: DismissSuggestion,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let (s, caller, client_key) = (self.clone(), cx.clone(), client_key.map(str::to_owned));
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, input, client_key) =
                (s.clone(), caller.clone(), input.clone(), client_key.clone());
            Box::pin(async move {
                s.suggestion_dismiss_in(tx, &cx, which, input, expected, client_key.as_deref())
                    .await
            })
        })
        .await
    }

    /// Shared dismissal inside an existing transaction, including the lifecycle job's stale path.
    pub(super) async fn suggestion_dismiss_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        input: DismissSuggestion,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        let observed = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false)
            .await?
            .row;
        let target = if let Some(key) = &input.merged_into {
            let which = repo::parse_key(key)
                .ok_or_else(|| invalid("/merged_into", "Choose another readable live task."))?;
            let row = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false)
                .await?
                .row;
            if row.id == observed.id {
                return Err(invalid("/merged_into", "Choose another readable live task.").into());
            }
            Some(row.id)
        } else {
            None
        };
        let ids: Vec<_> = std::iter::once(observed.id).chain(target).collect();
        let records = repo::lock_many(tx, &self.deps.graph, cx.principal(), &ids).await?;
        let record = records
            .iter()
            .find(|r| r.row.id == observed.id)
            .ok_or(TasksError::NotFound)?;
        let old = &record.row;
        Self::triage_rights(cx, old, expected)?;
        self.check_version(record, expected).await?;
        if input.reason == CancelReason::Superseded {
            if !producer::is_producer(cx, old)? {
                return Err(TasksError::Forbidden.into());
            }
            if old
                .suggestion
                .as_ref()
                .and_then(|s| s["edited_by_person"].as_bool())
                == Some(true)
            {
                return Err(TasksError::SuggestionEdited.into());
            }
        }
        if input.reason == CancelReason::Stale && cx.actor().kind() != ActorKind::System {
            return Err(TasksError::Forbidden.into());
        }
        let reason = if target.is_some() {
            CancelReason::Duplicate
        } else {
            input.reason
        };
        let mut r = old.clone();
        r.apply_workflow(
            old.workflow()?
                .dismiss(reason, cx.now())
                .map_err(|e| TasksError::Invalid(vec![e]))?,
        );
        r.archived_at = Some(cx.now());
        producer::person_edited(cx, &mut r)?;
        stamp(&mut r, cx)?;
        self.clear_due(tx, old, &mut r, client_key).await?;
        repo::save(tx, &r).await?;
        self.graph_update(tx, &r).await?;
        // The graph still accepts links while archived, and their events retain
        // the conjunction ACL independently of the single-task dismissal event.
        self.deps.graph.archive(tx, r.id).await?;
        if let Some(id) = target {
            let target = &records
                .iter()
                .find(|r| r.row.id == id)
                .ok_or(TasksError::NotFound)?
                .row;
            if target.archived_at.is_some() {
                return Err(invalid("/merged_into", "Choose another readable live task.").into());
            }
            let relation_id:Uuid = sqlx::query_scalar("INSERT INTO tasks.relation (id,kind,from_id,to_id,created_at,created_by) VALUES ($1,'duplicate_of',$2,$3,$4,$5) ON CONFLICT (kind,from_id,to_id) DO UPDATE SET kind=tasks.relation.kind RETURNING id")
                .bind(Uuid::now_v7()).bind(r.id).bind(target.id).bind(cx.now()).bind(cx.actor().user_id().as_uuid()).fetch_one(&mut **tx).await?;
            self.deps
                .graph
                .link(
                    tx,
                    Access::Viewer(cx.principal()),
                    NewLink {
                        from: r.id,
                        to: target.id,
                        kind: "duplicate_of".into(),
                        source: LinkSource::User,
                        anchor: None,
                    },
                )
                .await?;
            let conjunction = AclSnapshot::conjunction(&acl_snapshot(&r)?, &acl_snapshot(target)?);
            self.emit(
                tx,
                "tasks.relation.added",
                &r,
                &RelationAddedV1 {
                    id: relation_id,
                    kind: RelationKind::DuplicateOf,
                    target_id: target.id,
                    target: target.key(),
                    acl: event_acl(&conjunction),
                },
                client_key,
                Some(conjunction),
            )
            .await?;
            if let Some(reference) = &r.source_ref {
                // This edge is derived from provenance already recorded on the suggestion.
                // Its own graph event carries both endpoint ACLs.
                let system = Ctx::system("tasks.merge", self.deps.clock.clone());
                let source = self.source_acl(tx, &system, reference).await?;
                if source.id != target.id {
                    let mut derived = r.clone();
                    derived.id = target.id;
                    self.source_link(tx, &system, &derived, source.id).await?;
                }
            }
        }
        self.emit(
            tx,
            "tasks.task.suggestion_dismissed",
            &r,
            &SuggestionDismissedV1 { reason },
            client_key,
            None,
        )
        .await?;
        Ok(repo::reload(tx, &self.deps.graph, cx.principal(), r.id)
            .await?
            .done()?)
    }
}
