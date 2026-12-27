//! Description saves merge against ninety days of history; events never contain Markdown.
use super::*;
use wrapt_graph::Access;

impl Service {
    /// Both description editing and type-template replacements synchronize mentions as the viewer.
    pub(super) async fn description_mentions(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        r: &TaskRow,
    ) -> Result<(), Failure> {
        let handles = crate::mentions::extract_handles(&r.description_md);
        let handles: Vec<&str> = handles.iter().map(String::as_str).collect();
        let users = self
            .deps
            .identity
            .users_by_handle(&handles)
            .await
            .map_err(unavailable)?;
        let mut users: Vec<_> = users.into_values().collect();
        users.sort_unstable();
        users.dedup();
        self.deps
            .graph
            .sync_mentions_in_markdown(
                tx,
                Access::Viewer(cx.principal()),
                r.id,
                "description",
                &r.description_md,
            )
            .await?;
        self.deps
            .graph
            .sync_user_mentions(tx, r.id, "description", &users)
            .await?;
        Ok(())
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn description_edit(
        &self,
        cx: &Ctx,
        key: &str,
        input: EditDescription,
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
                s.description_in(tx, &cx, which, input, expected, client_key.as_deref())
                    .await
            })
        })
        .await
    }
    pub(crate) async fn description_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        input: EditDescription,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        let record = repo::read(tx, &self.deps.graph, cx.principal(), which, false, true).await?;
        require_row(cx, Action::Write, &record.row)?;
        self.project_writable(cx, record.row.platform_project_id)
            .await?;
        self.agent_write(cx, expected)?;
        self.check_version(&record, expected).await?;
        if producer::is_actual_producer(cx, &record.row)?
            && record
                .row
                .suggestion
                .as_ref()
                .is_some_and(|s| s["edited_by_person"].as_bool() == Some(true))
        {
            return Err(TasksError::SuggestionEdited.into());
        }
        if input.markdown.len() > 102400 {
            return Err(invalid(
                "/markdown",
                "The description must be at most 100 KiB in UTF-8 bytes.",
            )
            .into());
        }
        let old = &record.row;
        let markdown = if input.base_rev == old.description_rev {
            input.markdown.clone()
        } else {
            let base:Option<String>=sqlx::query_scalar("SELECT markdown FROM tasks.description_history WHERE task_id=$1 AND rev=$2 AND created_at >= $3 - INTERVAL '90 days'")
                        .bind(old.id).bind(input.base_rev).bind(cx.now()).fetch_optional(&mut **tx).await?;
            let merged = base
                .as_deref()
                .map(|base| diffy::merge(base, &old.description_md, &input.markdown));
            match merged {
                Some(Ok(text)) => text,
                failed => {
                    let mut current = record.task()?;
                    self.name_task(&mut current, old.platform_project_id)
                        .await?;
                    return Err(Failure::Description {
                        conflict: Box::new(DescriptionConflict {
                            current,
                            theirs: old.description_md.clone(),
                            mine: input.markdown,
                            merged_with_markers: failed.and_then(Result::err),
                        }),
                        resources: record.resources(),
                    });
                }
            }
        };
        if markdown.len() > 102400 {
            return Err(invalid(
                "/markdown",
                "The merged description must be at most 100 KiB in UTF-8 bytes.",
            )
            .into());
        }
        sqlx::query("INSERT INTO tasks.description_history (task_id,rev,markdown,created_at) VALUES ($1,$2,$3,$4)")
                    .bind(old.id).bind(old.description_rev).bind(&old.description_md).bind(cx.now()).execute(&mut **tx).await?;
        sqlx::query("DELETE FROM tasks.description_history WHERE task_id=$1 AND created_at < $2 - INTERVAL '90 days'")
                    .bind(old.id).bind(cx.now()).execute(&mut **tx).await?;
        let mut r = old.clone();
        r.description_md = markdown;
        r.description_rev = r
            .description_rev
            .checked_add(1)
            .ok_or_else(|| unavailable("description revision exhausted"))?;
        self.person_edited(cx, &mut r)?;
        self.stamp(&mut r, cx)?;
        repo::save(tx, &r).await?;
        self.description_mentions(tx, cx, &r).await?;
        let mut changes = BTreeMap::new();
        diff(
            &mut changes,
            "description",
            &old.description_rev,
            &r.description_rev,
        )?;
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
        Ok(repo::reload(tx, &self.deps.graph, cx.principal(), r.id)
            .await?
            .done()?)
    }
}
