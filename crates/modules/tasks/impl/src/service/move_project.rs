//! `POST /tasks/{key}:moveToProject` (ADR-0112 "Creating and listing", PJ3 decision 8): a root
//! task and its sub-tasks change project in one transaction. The key, relations, ACL entries and
//! comments stay; the graph and the search copy follow at once; the event carries the destination
//! project only.
use super::*;
use wrapt_core::FieldError;
use wrapt_projects_api::{DEFAULT_PROJECT_ID, resolve_project};

fn catalog_mismatch(missing: &[String]) -> TasksError {
    TasksError::CodedConflict(vec![FieldError::new(
        "/project",
        "tasks.move_catalog_mismatch",
        format!(
            "The target project does not have: {}. Labels can be dropped with `drop_labels`.",
            missing.join(", ")
        ),
    )])
}

fn custom_mismatch(problems: &[String]) -> TasksError {
    TasksError::CodedConflict(vec![FieldError::new(
        "/project",
        "tasks.move_custom_invalid",
        format!(
            "Custom values do not fit the target project's field definitions: {}.",
            problems.join("; ")
        ),
    )])
}

/// Where a task goes and what to do with the labels the target lacks.
#[derive(Clone, Copy)]
struct Destination {
    project: Uuid,
    drop_labels: bool,
}

impl Service {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn move_to_project(
        &self,
        cx: &Ctx,
        key: &str,
        project: &str,
        drop_labels: bool,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        if project.trim().is_empty() {
            return Err(invalid("/project", "Name the project to move the task to.").into());
        }
        // The target: reachable, the module on, not archived. Unknown and unreachable are the
        // same 404.
        let target = resolve_project(
            &*self.deps.directory,
            cx.principal(),
            Some(project.trim()),
            MODULE,
            true,
        )
        .await
        .map_err(project::mapped)?
        .project
        .id
        .as_uuid();
        let (s, caller, client_key) = (self.clone(), cx.clone(), client_key.map(str::to_owned));
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, client_key) = (s.clone(), caller.clone(), client_key.clone());
            Box::pin(async move {
                let to = Destination {
                    project: target,
                    drop_labels,
                };
                s.move_in_tx(tx, &cx, which, to, expected, client_key.as_deref())
                    .await
            })
        })
        .await
    }

    async fn move_in_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        to: Destination,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        let Destination {
            project: target,
            drop_labels,
        } = to;
        // Lock order as everywhere: the status column, then the hierarchy, then the rows.
        let seen = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false)
            .await?
            .row;
        repo::column_lock(tx, seen.status()?).await?;
        Self::hierarchy_locks(
            tx,
            &seen
                .parent_id
                .into_iter()
                .chain([seen.id])
                .collect::<Vec<_>>(),
        )
        .await?;
        let record = repo::read(tx, &self.deps.graph, cx.principal(), which, false, true).await?;
        if record.row.status != seen.status || record.row.parent_id != seen.parent_id {
            return Err(Failure::Restart);
        }
        let root = &record.row;
        // Write on the task in its project, and in the target (the same row seen there).
        require_row(cx, Action::Write, root)?;
        self.project_writable(cx, root.platform_project_id).await?;
        let mut there = root.clone();
        there.platform_project_id = Some(target);
        require_row(cx, Action::Write, &there)?;
        self.project_writable(cx, Some(target)).await?;
        self.agent_write(cx, expected)?;
        if root.parent_id.is_some() {
            return Err(TasksError::Invalid(vec![FieldError::new(
                "/key",
                "tasks.move_root_only",
                "Only a top-level task moves to another project; its sub-tasks go with it.",
            )])
            .into());
        }
        self.check_version(&record, expected).await?;
        if project::same_project(root.platform_project_id, Some(target)) {
            return Ok(record.done()?);
        }

        // The whole subtree: the root and every sub-task, deleted or archived ones included.
        let child_ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM tasks.task WHERE parent_id=$1 ORDER BY id FOR UPDATE",
        )
        .bind(root.id)
        .fetch_all(&mut **tx)
        .await?;
        // Every sub-task is authorized as the caller before anything changes: write in its own
        // project and in the target. One refusal rejects the whole move (nothing was modified yet).
        let mut rows = vec![root.clone()];
        for id in &child_ids {
            let child = repo::read(
                tx,
                &self.deps.graph,
                cx.principal(),
                Which::Id(*id),
                true,
                true,
            )
            .await
            .map_err(|e| match e {
                Failure::Error(TasksError::NotFound) => Failure::from(TasksError::Forbidden),
                other => other,
            })?;
            require_row(cx, Action::Write, &child.row).map_err(|_| TasksError::Forbidden)?;
            let mut child_there = child.row.clone();
            child_there.platform_project_id = Some(target);
            require_row(cx, Action::Write, &child_there).map_err(|_| TasksError::Forbidden)?;
            rows.push(child.row);
        }
        let ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();

        // The catalog: labels, the type and the custom field definitions must exist in the target.
        let labels: Vec<(Uuid, Uuid, String, Option<Uuid>)> = sqlx::query_as(
            "SELECT tl.task_id, l.id, l.name, l.project_id FROM tasks.task_label tl JOIN tasks.label l ON l.id=tl.label_id WHERE tl.task_id = ANY($1) ORDER BY lower(l.name), l.id",
        )
        .bind(&ids)
        .fetch_all(&mut **tx)
        .await?;
        let foreign_labels: Vec<&(Uuid, Uuid, String, Option<Uuid>)> = labels
            .iter()
            .filter(|(_, _, _, home)| home.unwrap_or(DEFAULT_PROJECT_ID) != target)
            .collect();
        let mut missing: Vec<String> = Vec::new();
        if !drop_labels {
            for (_, _, name, _) in &foreign_labels {
                let text = format!("label {name}");
                if !missing.contains(&text) {
                    missing.push(text);
                }
            }
        }
        // Types resolve in the target the way a task there resolves them: its own row (a target
        // with no types is seeded first), one lookup per distinct key.
        let mut type_keys: Vec<&String> = rows.iter().map(|r| &r.type_key).collect();
        type_keys.sort();
        type_keys.dedup();
        for key in type_keys {
            if self.type_row(tx, key, Some(target)).await?.is_none() {
                missing.push(format!("type {key}"));
            }
        }
        // A custom field is usable when the target defines it itself.
        let field_keys: Vec<String> = rows
            .iter()
            .filter_map(|r| r.custom.as_object())
            .flat_map(|o| o.keys().cloned())
            .collect();
        let defined: Vec<(String, Uuid)> = sqlx::query_as(
            "SELECT key, project_id FROM tasks.custom_field_def WHERE entity_type='task' AND key = ANY($1) ORDER BY key",
        )
        .bind(&field_keys)
        .fetch_all(&mut **tx)
        .await?;
        let mut checked: Vec<&String> = Vec::new();
        for key in &field_keys {
            if checked.contains(&key) {
                continue;
            }
            checked.push(key);
            // A key some project defines, but not the target, cannot follow the task there.
            let anywhere = defined.iter().any(|(k, _)| k == key);
            if anywhere && !defined.iter().any(|(k, home)| k == key && *home == target) {
                missing.push(format!("custom field {key}"));
            }
        }
        if !missing.is_empty() {
            return Err(catalog_mismatch(&missing).into());
        }
        // Every moved task's custom values must hold against its type's mapped definitions in the
        // target, before any row changes: one refusal rejects the whole subtree.
        let mut invalid_values: Vec<String> = Vec::new();
        for r in &rows {
            match self
                .validate_custom(tx, &r.type_key, Some(target), &r.custom)
                .await
            {
                Ok(()) => {}
                Err(Failure::Error(TasksError::Invalid(errors))) => {
                    for e in errors {
                        invalid_values.push(format!("{} {}: {}", r.key(), e.pointer, e.message));
                    }
                }
                Err(other) => return Err(other),
            }
        }
        if !invalid_values.is_empty() {
            return Err(custom_mismatch(&invalid_values).into());
        }
        // The move.
        let from = json!(root.platform_project_id.unwrap_or(DEFAULT_PROJECT_ID));
        let mut moved_root = None;
        for old in &rows {
            let mut r = old.clone();
            r.platform_project_id = Some(target);
            let is_root = old.id == root.id;
            if is_root {
                r.rank = repo::top_rank(tx, r.status()?, r.id).await?;
            }
            let mut changes = BTreeMap::new();
            diff(&mut changes, "project", &from, &json!(target))?;
            if is_root {
                diff(&mut changes, "rank", &old.rank, &r.rank)?;
            }
            let drops: Vec<Uuid> = if drop_labels {
                foreign_labels
                    .iter()
                    .filter(|(task, _, _, _)| *task == old.id)
                    .map(|(_, label, _, _)| *label)
                    .collect()
            } else {
                Vec::new()
            };
            if !drops.is_empty() {
                let mut before: Vec<Uuid> = labels
                    .iter()
                    .filter(|(task, _, _, _)| *task == old.id)
                    .map(|(_, label, _, _)| *label)
                    .collect();
                before.sort_unstable();
                let after: Vec<Uuid> = before
                    .iter()
                    .copied()
                    .filter(|label| !drops.contains(label))
                    .collect();
                sqlx::query("DELETE FROM tasks.task_label WHERE task_id=$1 AND label_id = ANY($2)")
                    .bind(old.id)
                    .bind(&drops)
                    .execute(&mut **tx)
                    .await?;
                diff(&mut changes, "labels", &before, &after)?;
            }
            self.person_edited(cx, &mut r)?;
            self.stamp(&mut r, cx)?;
            repo::save(tx, &r).await?;
            if is_root {
                moved_root = Some((r, changes));
            } else {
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
        }
        // The graph and, through the event below, the search copy follow the move.
        self.deps.graph.set_project(tx, &ids, target).await?;
        let (r, changes) = moved_root.ok_or_else(|| unavailable("moved root"))?;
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
