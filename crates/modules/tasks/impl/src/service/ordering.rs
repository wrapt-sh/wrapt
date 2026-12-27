//! Column locks precede row locks in every manual-order operation.
use super::*;

fn bad_anchor(pointer: &str) -> TasksError {
    invalid(
        pointer,
        "The anchor must be another readable, live task in the target column.",
    )
}

impl Service {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn move_command(
        &self,
        cx: &Ctx,
        key: &str,
        input: MoveTask,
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
                s.move_in(tx, &cx, which, input, expected, client_key.as_deref())
                    .await
            })
        })
        .await
    }

    pub(super) async fn move_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        input: MoveTask,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        let observed = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false)
            .await?
            .row;
        let status = input.status.unwrap_or(observed.status()?);
        repo::column_lock(tx, status).await?;
        let mut anchors = Vec::new();
        for (pointer, key) in [
            ("/after", input.after.as_deref()),
            ("/before", input.before.as_deref()),
        ] {
            if let Some(key) = key {
                let which = repo::parse_key(key).ok_or_else(|| bad_anchor(pointer))?;
                let anchor = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false)
                    .await
                    .map_err(|e| match e {
                        Failure::Error(TasksError::NotFound) => Failure::Error(bad_anchor(pointer)),
                        other => other,
                    })?
                    .row;
                if anchor.id == observed.id {
                    return Err(bad_anchor(pointer).into());
                }
                anchors.push((pointer, anchor.id));
            }
        }
        let ids: Vec<_> = std::iter::once(observed.id)
            .chain(anchors.iter().map(|a| a.1))
            .collect();
        let records = repo::lock_many(tx, &self.deps.graph, cx.principal(), &ids)
            .await
            .map_err(|e| match e {
                Failure::Error(TasksError::NotFound) => Failure::Restart,
                other => other,
            })?;
        let record = records
            .iter()
            .find(|r| r.row.id == observed.id)
            .ok_or(TasksError::NotFound)?;
        let old = &record.row;
        if old.status != observed.status {
            return Err(Failure::Restart);
        }
        require_row(cx, Action::Write, old)?;
        self.project_writable(cx, old.platform_project_id).await?;
        agent_write(cx, expected)?;
        self.check_version(record, expected).await?;
        let mut r = old.clone();
        let reason = if status == TaskStatus::Canceled {
            old.cancel_reason.as_deref().and_then(CancelReason::parse)
        } else {
            None
        };
        r.apply_workflow(
            old.workflow()?
                .change(status, reason, old.suggestion_triage(), cx.now())
                .map_err(|e| TasksError::Invalid(vec![e]))?,
        );
        for (pointer, id) in &anchors {
            let row = &records
                .iter()
                .find(|r| r.row.id == *id)
                .ok_or_else(|| bad_anchor(pointer))?
                .row;
            if row.status != status.as_str()
                || row.archived_at.is_some()
                || !super::project::same_project(row.platform_project_id, r.platform_project_id)
            {
                return Err(bad_anchor(pointer).into());
            }
        }
        let rank_of = |pointer| {
            anchors
                .iter()
                .find(|a| a.0 == pointer)
                .and_then(|a| records.iter().find(|r| r.row.id == a.1))
                .map(|r| r.row.rank.as_str())
        };
        // Neighbours stay the column's global ones: a midpoint between the anchor and the next
        // rank of any project never meets another project's rank, and the order inside a project
        // is the same as with per-project neighbours (ADR-0112, plan decision 7).
        r.rank = if let Some(after) = rank_of("/after") {
            let next:Option<String>=sqlx::query_scalar("SELECT rank FROM tasks.task WHERE status=$1 AND deleted_at IS NULL AND archived_at IS NULL AND id<>$2 AND rank>$3 ORDER BY rank LIMIT 1")
                .bind(status.as_str()).bind(r.id).bind(after).fetch_optional(&mut **tx).await?;
            wrapt_core::rank::between(Some(after), next.as_deref()).map_err(unavailable)?
        } else if let Some(before) = rank_of("/before") {
            let previous:Option<String>=sqlx::query_scalar("SELECT rank FROM tasks.task WHERE status=$1 AND deleted_at IS NULL AND archived_at IS NULL AND id<>$2 AND rank<$3 ORDER BY rank DESC LIMIT 1")
                .bind(status.as_str()).bind(r.id).bind(before).fetch_optional(&mut **tx).await?;
            wrapt_core::rank::between(previous.as_deref(), Some(before)).map_err(unavailable)?
        } else {
            repo::top_rank(tx, status, r.id).await?
        };
        let mut changes = BTreeMap::new();
        // Rank is always present, including a status move whose columns happen to use the same key.
        changes.insert(
            "rank".into(),
            FieldChange {
                from: json!(old.rank),
                to: json!(r.rank),
            },
        );
        diff(&mut changes, "status", &old.status, &r.status)?;
        diff(&mut changes, "started_at", &old.started_at, &r.started_at)?;
        diff(
            &mut changes,
            "completed_at",
            &old.completed_at,
            &r.completed_at,
        )?;
        diff(
            &mut changes,
            "canceled_at",
            &old.canceled_at,
            &r.canceled_at,
        )?;
        diff(
            &mut changes,
            "cancel_reason",
            &old.cancel_reason,
            &r.cancel_reason,
        )?;
        producer::person_edited(cx, &mut r)?;
        stamp(&mut r, cx)?;
        self.clear_due(tx, old, &mut r, client_key).await?;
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
            client_key,
            None,
        )
        .await?;
        if old.status != r.status {
            self.emit(
                tx,
                "tasks.task.status_changed",
                &r,
                &TaskStatusChangedV1 {
                    from: old.status()?,
                    to: status,
                    cause: None,
                },
                client_key,
                None,
            )
            .await?;
        }
        Ok(repo::reload(tx, &self.deps.graph, cx.principal(), r.id)
            .await?
            .done()?)
    }

    /// Internal housekeeping primitive; column locks precede every affected task row lock.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn rebalance_column(&self, status: TaskStatus) -> Result<(), Failure> {
        let cx = Ctx::system("tasks.rebalance", self.deps.clock.clone());
        self.enabled(&cx)?;
        let s = self.clone();
        let caller = cx.clone();
        retry_rank_tx(&self.deps.db, &cx, move |tx| {
            let (s, cx) = (s.clone(), caller.clone());
            Box::pin(async move { s.rebalance_in(tx, &cx, status).await })
        })
        .await
    }

    pub(super) async fn rebalance_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        status: TaskStatus,
    ) -> Result<(), Failure> {
        repo::column_lock(tx, status).await?;
        let mut q = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "SELECT t.id FROM tasks.task t WHERE t.deleted_at IS NULL AND t.archived_at IS NULL AND t.status=",
        );
        q.push_bind(status.as_str()).push(" AND ");
        repo::visible(&mut q, cx.principal(), "t")?;
        q.push(" ORDER BY t.id FOR UPDATE OF t");
        let ids: Vec<Uuid> = q.build_query_scalar().fetch_all(&mut **tx).await?;
        let mut records = repo::lock_many(tx, &self.deps.graph, cx.principal(), &ids).await?;
        records.retain(|r| r.row.status == status.as_str() && r.row.archived_at.is_none());
        records.sort_by(|a, b| a.row.rank.cmp(&b.row.rank));
        let ranks = wrapt_core::rank::n_between(None, None, records.len()).map_err(unavailable)?;
        for record in &records {
            sqlx::query("UPDATE tasks.task SET rank='~' || id::text WHERE id=$1")
                .bind(record.row.id)
                .execute(&mut **tx)
                .await?;
        }
        for (record, rank) in records.into_iter().zip(ranks) {
            let mut r = record.row;
            let old = std::mem::replace(&mut r.rank, rank);
            if old == r.rank {
                repo::save(tx, &r).await?;
                continue;
            }
            stamp(&mut r, cx)?;
            repo::save(tx, &r).await?;
            let mut changes = BTreeMap::new();
            diff(&mut changes, "rank", &old, &r.rank)?;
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
        }
        Ok(())
    }
}
