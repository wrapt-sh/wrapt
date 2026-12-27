//! Subscriptions serialize with privacy writes; atomic batches lock columns, then rows once.
use super::*;
use wrapt_core::{ErrorCode, HasErrorCode, Problem};
use wrapt_tasks_api::TaskFavourites;

pub(crate) struct BatchDone {
    pub(crate) results: Vec<BatchUpdateResult>,
    pub(crate) resources: Vec<Uuid>,
}

fn problem(error: Failure, cx: &Ctx) -> Problem {
    let error = TasksError::from(error);
    let problem = Problem::new(error.error_code())
        .detail(error.to_string())
        .request_id(cx.request_id());
    match error {
        TasksError::Invalid(errors) => problem.errors(errors),
        TasksError::VersionConflict { current } => {
            problem.extension("current_version", current.get())
        }
        _ => problem,
    }
}
fn resources(error: &Failure) -> Vec<Uuid> {
    match error {
        Failure::Stale { current, .. } => vec![current.id.as_uuid()],
        _ => Vec::new(),
    }
}
fn failed(key: String, problem: Problem) -> BatchUpdateResult {
    BatchUpdateResult {
        key,
        status: problem.status,
        version: None,
        problem: Some(problem),
    }
}
fn rollback(items: &[BatchUpdateItem], index: usize, error: Failure, cx: &Ctx) -> Failure {
    if error.is_transient_conflict()
        || matches!(&error, Failure::Db(DbError::Conflict {constraint:Some(name),..}) if crate::service::is_rank_conflict(name))
    {
        return error;
    }
    let resources = resources(&error);
    let cause = problem(error, cx);
    let results = items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            failed(
                item.key.clone(),
                if i == index {
                    cause.clone()
                } else {
                    Problem::new(ErrorCode::Conflict)
                        .detail("The atomic batch was rolled back; no items were committed.")
                        .request_id(cx.request_id())
                },
            )
        })
        .collect();
    Failure::Batch { results, resources }
}

impl Service {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn subscription(
        &self,
        cx: &Ctx,
        key: &str,
        subscribe: bool,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let record = repo::read(
            &mut tx,
            &self.deps.graph,
            cx.principal(),
            which,
            false,
            true,
        )
        .await?;
        require_row(cx, Action::Read, &record.row)?;
        if subscribe {
            repo::subscribe(
                &mut tx,
                record.row.id,
                cx.principal().user_id.as_uuid(),
                "manual",
                cx.now(),
            )
            .await?;
        } else {
            sqlx::query("DELETE FROM tasks.subscription WHERE task_id=$1 AND user_id=$2")
                .bind(record.row.id)
                .bind(cx.principal().user_id.as_uuid())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Adds or removes the caller's favourite mark on a readable task, idempotently.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn favourite(
        &self,
        cx: &Ctx,
        key: &str,
        favourite: bool,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let record = repo::read(
            &mut tx,
            &self.deps.graph,
            cx.principal(),
            which,
            false,
            true,
        )
        .await?;
        require_row(cx, Action::Read, &record.row)?;
        repo::set_favourite(
            &mut tx,
            record.row.id,
            cx.principal().user_id.as_uuid(),
            favourite,
            cx.now(),
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The caller's favourite task keys; unreadable and trashed tasks drop out.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn favourites(&self, cx: &Ctx) -> Result<TaskFavourites, Failure> {
        self.enabled(cx)?;
        let mut tx = self.begin(cx).await?;
        let keys = repo::favourite_keys(&mut tx, cx.principal()).await?;
        tx.rollback().await?;
        Ok(TaskFavourites { keys })
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn batch_command(
        &self,
        cx: &Ctx,
        input: BatchUpdate,
        client_key: Option<&str>,
    ) -> Result<BatchDone, Failure> {
        self.enabled(cx)?;
        if input.items.len() > 200 {
            return Err(invalid("/items", "A batch may contain at most 200 items.").into());
        }
        wrapt_authz::check_batch(cx.principal(), input.items.len()).map_err(denied)?;
        if is_agent(cx) && input.items.len() > 20 {
            return Err(TasksError::Forbidden.into());
        }
        if !input.atomic {
            let mut results = Vec::new();
            let mut ids = Vec::new();
            for item in input.items {
                match self
                    .update_task(cx, &item.key, item.patch, item.if_match, client_key)
                    .await
                {
                    Ok(done) => {
                        ids.push(done.task.id.as_uuid());
                        results.push(BatchUpdateResult {
                            key: item.key,
                            status: 200,
                            version: Some(done.task.version),
                            problem: None,
                        });
                    }
                    Err(error) => {
                        ids.extend(resources(&error));
                        results.push(failed(item.key, problem(error, cx)));
                    }
                }
            }
            ids.sort_unstable();
            ids.dedup();
            return Ok(BatchDone {
                results,
                resources: ids,
            });
        }
        let people: Vec<Uuid> = input
            .items
            .iter()
            .flat_map(|i| i.patch.assignee_id.flatten())
            .map(|u| u.as_uuid())
            .collect();
        let (s, caller, client_key) = (
            self.with_people(&people).await?,
            cx.clone(),
            client_key.map(str::to_owned),
        );
        let outcome = retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, input, client_key) =
                (s.clone(), caller.clone(), input.clone(), client_key.clone());
            Box::pin(async move {
                s.batch_in(tx, &cx, &input.items, client_key.as_deref())
                    .await
            })
        })
        .await;
        match outcome {
            Err(Failure::Batch { results, resources }) => Ok(BatchDone { results, resources }),
            other => other,
        }
    }

    async fn batch_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        items: &[BatchUpdateItem],
        client_key: Option<&str>,
    ) -> Result<BatchDone, Failure> {
        let mut observed = Vec::with_capacity(items.len());
        let mut columns = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let which = repo::parse_key(&item.key).ok_or(TasksError::NotFound);
            let record = match which {
                Ok(which) => {
                    repo::read(tx, &self.deps.graph, cx.principal(), which, false, false).await
                }
                Err(e) => Err(e.into()),
            }
            .map_err(|error| rollback(items, index, error, cx))?;
            columns.push(item.patch.status.unwrap_or(record.row.status()?));
            observed.push(record.row);
        }
        repo::column_locks(tx, &columns).await?;
        // One lock set for the whole batch: every task that patches `parent`, its observed parent
        // and its new parent, taken once in ascending id order.
        let mut reparented = Vec::new();
        let mut hierarchy = Vec::new();
        for (item, row) in items.iter().zip(&observed) {
            let Some(new_parent) = &item.patch.parent else {
                continue;
            };
            reparented.push((row.id, row.parent_id));
            hierarchy.push(row.id);
            hierarchy.extend(row.parent_id);
            if let Some(key) = new_parent.as_deref().and_then(repo::parse_key) {
                hierarchy.extend(Self::task_links(tx, key).await?.map(|(id, _)| id));
            }
        }
        let this = if reparented.is_empty() {
            self.clone()
        } else {
            Self::hierarchy_locks(tx, &hierarchy).await?;
            self.with_locked_parents(hierarchy)
        };
        let mut ids: Vec<_> = observed.iter().map(|r| r.id).collect();
        ids.sort_unstable();
        ids.dedup();
        for id in &ids {
            let index = observed
                .iter()
                .position(|r| r.id == *id)
                .ok_or_else(|| unavailable("batch row"))?;
            let locked = repo::read(
                tx,
                &self.deps.graph,
                cx.principal(),
                Which::Id(*id),
                false,
                true,
            )
            .await
            .map_err(|e| rollback(items, index, e, cx))?;
            if observed
                .iter()
                .any(|old| old.id == *id && old.status != locked.row.status)
            {
                return Err(Failure::Restart);
            }
            if reparented
                .iter()
                .any(|(task, parent)| task == id && *parent != locked.row.parent_id)
            {
                return Err(Failure::Restart);
            }
        }
        let mut results = Vec::with_capacity(items.len());
        for (index, (item, old)) in items.iter().zip(observed).enumerate() {
            // Every row is already locked, including later items. Re-read for repeated keys
            // so their preconditions and patches see earlier writes in this same transaction.
            let record = repo::read(
                tx,
                &self.deps.graph,
                cx.principal(),
                Which::Id(old.id),
                false,
                false,
            )
            .await?;
            let done = this
                .update_locked(
                    tx,
                    cx,
                    record,
                    item.patch.clone(),
                    item.if_match,
                    client_key,
                )
                .await
                .map_err(|error| rollback(items, index, error, cx))?;
            results.push(BatchUpdateResult {
                key: item.key.clone(),
                status: 200,
                version: Some(done.task.version),
                problem: None,
            });
        }
        Ok(BatchDone {
            results,
            resources: ids,
        })
    }
}
