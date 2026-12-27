//! Operations a source module asks of Tasks through the `-api` crate (Campaigns A3 and A6): copy
//! the source's ACL onto one task, list the tasks of a source (archived ones included), and
//! cancel the open tasks of a source. All are platform calls: only the system principal may
//! make them.
use super::*;

fn platform_only(cx: &Ctx) -> Result<(), TasksError> {
    if cx.principal().is_system() {
        Ok(())
    } else {
        Err(TasksError::Forbidden)
    }
}

impl Service {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn source_acl_set(
        &self,
        cx: &Ctx,
        key: &str,
        source_ref: &str,
        acl: SourceAcl,
    ) -> Result<Task, Failure> {
        self.enabled(cx)?;
        platform_only(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        if acl.principals.len() > MAX_PRINCIPALS {
            return Err(invalid("/principals", "A task may have at most 100 principals.").into());
        }
        let (s, caller, source_ref) = (self.clone(), cx.clone(), source_ref.to_owned());
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, acl, source_ref) =
                (s.clone(), caller.clone(), acl.clone(), source_ref.clone());
            Box::pin(async move { s.source_acl_in(tx, &cx, which, &source_ref, acl).await })
        })
        .await
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn source_keys(
        &self,
        cx: &Ctx,
        source_ref: &str,
    ) -> Result<Vec<String>, Failure> {
        self.enabled(cx)?;
        platform_only(cx)?;
        let mut tx = self.begin(cx).await?;
        let numbers: Vec<i64> = sqlx::query_scalar(
            "SELECT number FROM tasks.task WHERE source_ref=$1 AND deleted_at IS NULL ORDER BY number",
        )
        .bind(source_ref)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(numbers
            .into_iter()
            .map(|n| format!("{}-{n}", wrapt_tasks_api::PREFIX))
            .collect())
    }

    async fn source_acl_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        source_ref: &str,
        acl: SourceAcl,
    ) -> Result<Task, Failure> {
        let record = repo::read(tx, &self.deps.graph, cx.principal(), which, false, true).await?;
        let old = &record.row;
        if old.source_ref.as_deref() != Some(source_ref) {
            return Err(invalid("/source", "The task does not belong to this source.").into());
        }
        let mut principals = if acl.visibility == TaskVisibility::Restricted {
            acl.principals
        } else {
            Vec::new()
        };
        principals.sort_unstable();
        principals.dedup();
        if old.visibility == acl.visibility.as_str() && old.acl_principals == principals {
            return Ok(record.done()?.task);
        }
        let previous = privacy::recipient(old);
        let mut r = old.clone();
        r.visibility = acl.visibility.to_string();
        r.acl_principals = principals;
        if r.visibility == "restricted" {
            let mut users: Vec<Uuid> =
                sqlx::query_scalar("SELECT user_id FROM tasks.subscription WHERE task_id=$1")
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
            for id in users {
                if self.user_can_read(&r, id).await? {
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
        let current = privacy::recipient(&r);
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
        stamp(&mut r, cx)?;
        self.clear_due(tx, old, &mut r, None).await?;
        repo::save(tx, &r).await?;
        self.graph_update(tx, &r).await?;
        self.emit(
            tx,
            "tasks.task.updated",
            &r,
            &TaskUpdatedV1 {
                changes,
                cause: None,
            },
            None,
            None,
        )
        .await?;
        if r.assignee_id != old.assignee_id {
            self.emit(
                tx,
                "tasks.task.assigned",
                &r,
                &TaskAssignedV1 {
                    from: old.assignee_id,
                    to: r.assignee_id,
                },
                None,
                None,
            )
            .await?;
        }
        if previous != current {
            self.emit(
                tx,
                "tasks.task.suggestion_rerouted",
                &r,
                &SuggestionReroutedV1 {
                    previous,
                    current,
                    status: Some(r.status()?),
                },
                None,
                None,
            )
            .await?;
        }
        let snapshot = acl_snapshot(&r)?;
        self.emit(
            tx,
            "tasks.task.visibility_changed",
            &r,
            &VisibilityChangedV1 {
                acl: event_acl(&snapshot),
            },
            None,
            Some(snapshot),
        )
        .await?;
        Ok(repo::reload(tx, &self.deps.graph, cx.principal(), r.id)
            .await?
            .done()?
            .task)
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn source_cancel(
        &self,
        cx: &Ctx,
        source_ref: &str,
        actor: wrapt_core::id::UserId,
    ) -> Result<CancelBySource, Failure> {
        self.enabled(cx)?;
        platform_only(cx)?;
        let mut tx = self.begin(cx).await?;
        let ids: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, status FROM tasks.task WHERE source_ref=$1 AND deleted_at IS NULL \
             AND archived_at IS NULL AND status NOT IN ('done','canceled') ORDER BY id",
        )
        .bind(source_ref)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        // The tasks are cancelled as the person who stopped the campaign, with that person's
        // rights: a task they cannot write stays open and is reported as such.
        let principal = self
            .deps
            .identity
            .principal_for(actor, PrincipalKind::Session)
            .await
            .map_err(unavailable)?
            .ok_or(TasksError::Forbidden)?;
        let by = Ctx::builder(
            wrapt_core::Actor::User { user_id: actor },
            principal,
            self.deps.clock.clone(),
        )
        .build()
        .map_err(unavailable)?;
        let mut out = CancelBySource::default();
        for (id, _) in ids {
            let (s, caller, source_ref) = (self.clone(), by.clone(), source_ref.to_owned());
            let result = retry_rank_tx(&self.deps.db, &by, move |tx| {
                let (s, cx, source_ref) = (s.clone(), caller.clone(), source_ref.clone());
                Box::pin(async move {
                    // The list above was read earlier. Lock the task and look again: it may have
                    // been completed, cancelled, archived, deleted or moved off the source since.
                    let held: Option<(Option<String>, bool, bool, String)> = sqlx::query_as(
                        "SELECT source_ref, archived_at IS NOT NULL, deleted_at IS NOT NULL, status \
                         FROM tasks.task WHERE id=$1 FOR UPDATE",
                    )
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await?;
                    let Some((source, archived, deleted, status)) = held else {
                        return Ok(false);
                    };
                    if source.as_deref() != Some(source_ref.as_str())
                        || archived
                        || deleted
                        || matches!(status.as_str(), "done" | "canceled")
                    {
                        return Ok(false);
                    }
                    if status == "suggested" {
                        let input = DismissSuggestion {
                            reason: CancelReason::Dismissed,
                            merged_into: None,
                        };
                        s.suggestion_dismiss_in(tx, &cx, Which::Id(id), input, None, None)
                            .await
                            .map(|_| true)
                    } else {
                        let patch = TaskPatch {
                            status: Some(TaskStatus::Canceled),
                            cancel_reason: Some(Some(CancelReason::Obsolete)),
                            ..TaskPatch::default()
                        };
                        s.update_in(tx, &cx, Which::Id(id), patch, None, None)
                            .await
                            .map(|_| true)
                    }
                })
            })
            .await;
            match result {
                Ok(true) => out.canceled += 1,
                // No longer open or no longer the source's: nothing to cancel.
                Ok(false) => {}
                Err(_) => {
                    tracing::warn!("a task of a source could not be cancelled");
                    out.open += 1;
                }
            }
        }
        Ok(out)
    }
}
