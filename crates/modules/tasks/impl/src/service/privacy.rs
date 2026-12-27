//! Sharing and producer privacy keep ACLs, recipients, graph and events in one transaction.
use super::*;

pub(super) fn recipient(row: &TaskRow) -> Option<Uuid> {
    let suggestion = row.suggestion.as_ref()?;
    ["assignee_hint", "owner_hint"].into_iter().find_map(|key| {
        suggestion
            .get(key)
            .and_then(Value::as_str)
            .and_then(|s| Uuid::parse_str(s).ok())
    })
}

impl Service {
    pub(super) async fn source_allows_widening(
        &self,
        tx: &mut Tx,
        row: &TaskRow,
        visibility: TaskVisibility,
        principals: &[Uuid],
    ) -> Result<(), Failure> {
        if row.source_excerpt.is_none() {
            return Ok(());
        }
        if let Some(reference) = &row.source_ref {
            let unsafe_source =
                || TasksError::Conflict("Clear the source excerpt before widening access.".into());
            let reference = reference.parse::<Ref>().map_err(|_| unsafe_source())?;
            let system = Principal::system();
            let resolved = self.deps.graph.resolve_one(tx, &system, &reference).await?;
            let id = resolved.id.ok_or_else(unsafe_source)?;
            let source = self
                .deps
                .graph
                .entity_acl(tx, &system, &[id])
                .await?
                .remove(&id)
                .ok_or_else(unsafe_source)?;
            if source.acl.visibility == Visibility::Restricted
                && (visibility == TaskVisibility::Org
                    || !principals
                        .iter()
                        .all(|id| source.acl.principals.contains(id)))
            {
                return Err(unsafe_source().into());
            }
        }
        Ok(())
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn visibility_set(
        &self,
        cx: &Ctx,
        key: &str,
        input: SetVisibility,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(TasksError::Forbidden.into());
        }
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let (s, caller, client_key) = (self.clone(), cx.clone(), client_key.map(str::to_owned));
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, input, client_key) =
                (s.clone(), caller.clone(), input.clone(), client_key.clone());
            Box::pin(async move {
                let mut record =
                    repo::read(tx, &s.deps.graph, cx.principal(), which, false, true).await?;
                let old = &record.row;
                let producer = producer::is_producer(&cx, old)?;
                require_row(
                    &cx,
                    if producer {
                        Action::Write
                    } else {
                        Action::Share
                    },
                    old,
                )?;
                s.project_writable(&cx, old.platform_project_id).await?;
                s.check_version(&record, expected).await?;
                if input.principals.len() > MAX_PRINCIPALS {
                    return Err(
                        invalid("/principals", "A task may have at most 100 principals.").into(),
                    );
                }
                let mut principals = input.principals;
                let mut data_class = old.data_class.clone();
                if let Some(requested) = input.data_class.as_deref() {
                    if requested.parse::<DataClass>().is_err() {
                        return Err(invalid("/data_class", "Unknown data class.").into());
                    }
                    if !producer {
                        return Err(invalid(
                            "/data_class",
                            "Only the producing module sets a data class.",
                        )
                        .into());
                    }
                    match &old.data_class {
                        Some(current) if current != requested => {
                            return Err(TasksError::Forbidden.into());
                        }
                        _ => data_class = Some(requested.to_owned()),
                    }
                }
                if producer {
                    let narrows = input.visibility == TaskVisibility::Restricted
                        && (old.visibility == "org"
                            || principals.iter().all(|id| old.acl_principals.contains(id)));
                    if !narrows {
                        return Err(TasksError::Forbidden.into());
                    }
                } else {
                    if input.visibility == TaskVisibility::Restricted {
                        principals.push(cx.principal().user_id.as_uuid());
                    }
                    let widens = (input.visibility == TaskVisibility::Org
                        && old.visibility != "org")
                        || principals.iter().any(|id| !old.acl_principals.contains(id));
                    if widens {
                        s.source_allows_widening(tx, old, input.visibility, &principals)
                            .await?;
                    }
                }
                principals.sort_unstable();
                principals.dedup();
                if principals.len() > MAX_PRINCIPALS {
                    return Err(invalid(
                        "/principals",
                        "A task may have at most 100 principals including the caller.",
                    )
                    .into());
                }
                let previous = recipient(old);
                let mut r = old.clone();
                r.visibility = input.visibility.to_string();
                r.acl_principals = principals;
                r.data_class = data_class;
                if r.visibility == "restricted" {
                    let mut users: Vec<Uuid> = sqlx::query_scalar(
                        "SELECT user_id FROM tasks.subscription WHERE task_id=$1",
                    )
                    .bind(r.id)
                    .fetch_all(&mut **tx)
                    .await?;
                    users.extend(r.assignee_id);
                    for key in ["assignee_hint", "owner_hint"] {
                        users.extend(r.suggestion.as_ref().and_then(|s| {
                            s.get(key)
                                .and_then(Value::as_str)
                                .and_then(|s| Uuid::parse_str(s).ok())
                        }));
                    }
                    users.sort_unstable();
                    users.dedup();
                    let mut readers = Vec::new();
                    // Resolve each affected user once under the prospective ACL, including
                    // their groups, module membership sets and data-class grants.
                    for id in users {
                        if s.user_can_read(&r, id).await? {
                            readers.push(id);
                        }
                    }
                    if r.assignee_id.is_some_and(|id| !readers.contains(&id)) {
                        r.assignee_id = None;
                    }
                    if let Some(suggestion) = r.suggestion.as_mut().and_then(Value::as_object_mut) {
                        for key in ["assignee_hint", "owner_hint"] {
                            if suggestion
                                .get(key)
                                .and_then(Value::as_str)
                                .and_then(|s| Uuid::parse_str(s).ok())
                                .is_some_and(|id| !readers.contains(&id))
                            {
                                suggestion.insert(key.into(), Value::Null);
                            }
                        }
                    }
                    sqlx::query(
                        "DELETE FROM tasks.subscription WHERE task_id=$1 AND NOT (user_id=ANY($2))",
                    )
                    .bind(r.id)
                    .bind(&readers)
                    .execute(&mut **tx)
                    .await?;
                }
                let current = recipient(&r);
                let mut changes = BTreeMap::new();
                diff(&mut changes, "visibility", &old.visibility, &r.visibility)?;
                diff(
                    &mut changes,
                    "principals",
                    &old.acl_principals,
                    &r.acl_principals,
                )?;
                diff(
                    &mut changes,
                    "assignee_id",
                    &old.assignee_id,
                    &r.assignee_id,
                )?;
                for hint in ["assignee_hint", "owner_hint"] {
                    diff(
                        &mut changes,
                        hint,
                        &old.suggestion.as_ref().and_then(|s| s.get(hint)),
                        &r.suggestion.as_ref().and_then(|s| s.get(hint)),
                    )?;
                }
                producer::person_edited(&cx, &mut r)?;
                stamp(&mut r, &cx)?;
                s.clear_due(tx, old, &mut r, client_key.as_deref()).await?;
                repo::save(tx, &r).await?;
                s.graph_update(tx, &r).await?;
                if !changes.is_empty() {
                    s.emit(
                        tx,
                        "tasks.task.updated",
                        &r,
                        &TaskUpdatedV1 {
                            changes,
                            cause: None,
                        },
                        client_key.as_deref(),
                        None,
                    )
                    .await?;
                }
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
                if previous != current
                    || ["assignee_hint", "owner_hint"].iter().any(|key| {
                        old.suggestion.as_ref().and_then(|s| s.get(key))
                            != r.suggestion.as_ref().and_then(|s| s.get(key))
                    })
                {
                    s.emit(
                        tx,
                        "tasks.task.suggestion_rerouted",
                        &r,
                        &SuggestionReroutedV1 {
                            previous,
                            current,
                            status: Some(r.status()?),
                        },
                        client_key.as_deref(),
                        None,
                    )
                    .await?;
                }
                let snapshot = acl_snapshot(&r)?;
                s.emit(
                    tx,
                    "tasks.task.visibility_changed",
                    &r,
                    &VisibilityChangedV1 {
                        acl: event_acl(&snapshot),
                    },
                    client_key.as_deref(),
                    Some(snapshot),
                )
                .await?;
                if require_row(&cx, Action::Read, &r).is_ok() {
                    return Ok(repo::reload(tx, &s.deps.graph, cx.principal(), r.id)
                        .await?
                        .done()?);
                }
                // A producer may deliberately remove itself. Return the already-authorized
                // locked projection, with its new ACL, instead of rolling the privacy write back.
                record.row = r;
                let mut done = record.done()?;
                done.task.subscribed = false;
                Ok(done)
            })
        })
        .await
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn excerpt_clear(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(TasksError::Forbidden.into());
        }
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let (s, caller, client_key) = (self.clone(), cx.clone(), client_key.map(str::to_owned));
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, client_key) = (s.clone(), caller.clone(), client_key.clone());
            Box::pin(async move {
                let record =
                    repo::read(tx, &s.deps.graph, cx.principal(), which, false, true).await?;
                if !producer::is_producer(&cx, &record.row)? {
                    return Err(TasksError::Forbidden.into());
                }
                require_row(&cx, Action::Write, &record.row)?;
                s.project_writable(&cx, record.row.platform_project_id)
                    .await?;
                s.check_version(&record, expected).await?;
                if record.row.source_excerpt.is_none() {
                    return Ok(record.done()?);
                }
                let mut r = record.row;
                r.source_excerpt = None;
                producer::person_edited(&cx, &mut r)?;
                stamp(&mut r, &cx)?;
                repo::save(tx, &r).await?;
                let mut changes = BTreeMap::new();
                diff(&mut changes, "source_excerpt", &true, &false)?;
                s.emit(
                    tx,
                    "tasks.task.updated",
                    &r,
                    &TaskUpdatedV1 {
                        changes,
                        cause: None,
                    },
                    client_key.as_deref(),
                    None,
                )
                .await?;
                Ok(repo::reload(tx, &s.deps.graph, cx.principal(), r.id)
                    .await?
                    .done()?)
            })
        })
        .await
    }
}
