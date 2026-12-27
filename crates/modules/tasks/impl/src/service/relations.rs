//! Relations lock both readable endpoints by UUID, and disclose them under a conjunction ACL.
use super::*;
use wrapt_graph::{Access, LinkKey, LinkSource, NewLink};

pub(crate) struct RelationDone {
    pub(crate) relation: Relation,
    pub(crate) resources: Vec<Uuid>,
}

fn relation_of(row: &sqlx::postgres::PgRow) -> Result<Relation, Failure> {
    Ok(Relation {
        id: RelationId::from_uuid(row.try_get("id")?),
        kind: row
            .try_get::<String, _>("kind")?
            .parse()
            .map_err(unavailable)?,
        from: format!("T-{}", row.try_get::<i64, _>("from_number")?),
        to: format!("T-{}", row.try_get::<i64, _>("to_number")?),
        created_at: row.try_get("created_at")?,
        created_by: wrapt_core::id::UserId::from_uuid(row.try_get("created_by")?),
    })
}

impl Service {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn relations_list(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<(Vec<Relation>, Vec<Uuid>), Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let task = repo::read(
            &mut tx,
            &self.deps.graph,
            cx.principal(),
            which,
            false,
            false,
        )
        .await?
        .row;
        require_row(cx, Action::Read, &task)?;
        let mut q = sqlx::QueryBuilder::<sqlx::Postgres>::new(
            "SELECT r.*,f.number AS from_number,t.number AS to_number FROM tasks.relation r JOIN tasks.task f ON f.id=r.from_id JOIN tasks.task t ON t.id=r.to_id WHERE (r.from_id=",
        );
        q.push_bind(task.id)
            .push(" OR r.to_id=")
            .push_bind(task.id)
            .push(") AND f.deleted_at IS NULL AND t.deleted_at IS NULL AND ");
        repo::visible(&mut q, cx.principal(), "f")?;
        q.push(" AND ");
        repo::visible(&mut q, cx.principal(), "t")?;
        q.push(" ORDER BY r.created_at,r.id");
        let rows = q.build().fetch_all(&mut *tx).await?;
        let mut ids = vec![task.id];
        let mut relations = Vec::new();
        for row in rows {
            ids.push(row.try_get("from_id")?);
            ids.push(row.try_get("to_id")?);
            relations.push(relation_of(&row)?);
        }
        ids.sort_unstable();
        ids.dedup();
        Ok((relations, ids))
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn relation_add(
        &self,
        cx: &Ctx,
        key: &str,
        input: NewRelation,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<RelationDone, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        // A duplicate copies the subscribers that can read the target: resolve them before the
        // transaction takes the column lock (the ones who subscribe meanwhile resolve later).
        let people = if input.kind == RelationKind::DuplicateOf {
            let subscribers = self.subscribers_of(cx, which).await?;
            self.with_people(&subscribers).await?
        } else {
            self.clone()
        };
        let (s, caller, client_key) = (people, cx.clone(), client_key.map(str::to_owned));
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, client_key, input) =
                (s.clone(), caller.clone(), client_key.clone(), input.clone());
            Box::pin(async move {
                s.relation_add_in(
                    tx,
                    &cx,
                    which,
                    input.clone(),
                    expected,
                    client_key.as_deref(),
                )
                .await
            })
        })
        .await
    }

    /// The task's subscribers as seen now, read in a short transaction of their own.
    async fn subscribers_of(&self, cx: &Ctx, which: Which) -> Result<Vec<Uuid>, Failure> {
        let mut tx = self.begin(cx).await?;
        let users = match which {
            Which::Id(id) => {
                sqlx::query_scalar("SELECT user_id FROM tasks.subscription WHERE task_id=$1")
                    .bind(id)
                    .fetch_all(&mut *tx)
                    .await?
            }
            Which::Number(number) => {
                sqlx::query_scalar(
                    "SELECT s.user_id FROM tasks.subscription s JOIN tasks.task t ON t.id=s.task_id WHERE t.number=$1",
                )
                .bind(number)
                .fetch_all(&mut *tx)
                .await?
            }
        };
        tx.rollback().await?;
        Ok(users)
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn relation_remove(
        &self,
        cx: &Ctx,
        key: &str,
        id: RelationId,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let (s, caller, client_key) = (self.clone(), cx.clone(), client_key.map(str::to_owned));
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, client_key) = (s.clone(), caller.clone(), client_key.clone());
            Box::pin(async move {
                s.relation_remove_in(tx, &cx, which, id, expected, client_key.as_deref())
                    .await
            })
        })
        .await
    }
    pub(crate) async fn relation_add_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        input: NewRelation,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<RelationDone, Failure> {
        let target = repo::parse_key(&input.target).ok_or(TasksError::NotFound)?;
        if input.kind == RelationKind::DuplicateOf {
            repo::column_lock(tx, TaskStatus::Canceled).await?;
        }
        let from = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false)
            .await?
            .row;
        let to = repo::read(tx, &self.deps.graph, cx.principal(), target, false, false)
            .await?
            .row;
        if from.id == to.id {
            return Err(invalid("/target", "A task cannot relate to itself.").into());
        }
        let records =
            repo::lock_many(tx, &self.deps.graph, cx.principal(), &[from.id, to.id]).await?;
        let from = records
            .iter()
            .find(|r| r.row.id == from.id)
            .ok_or(TasksError::NotFound)?;
        let to = records
            .iter()
            .find(|r| r.row.id == to.id)
            .ok_or(TasksError::NotFound)?;
        require_row(cx, Action::Write, &from.row)?;
        require_row(cx, Action::Read, &to.row)?;
        self.project_writable(cx, from.row.platform_project_id)
            .await?;
        self.agent_write(cx, expected)?;
        self.check_version(from, expected).await?;
        let (a, b) = if input.kind == RelationKind::RelatesTo && from.row.id > to.row.id {
            (to.row.id, from.row.id)
        } else {
            (from.row.id, to.row.id)
        };
        let existing=sqlx::query("SELECT r.*,f.number AS from_number,t.number AS to_number FROM tasks.relation r JOIN tasks.task f ON f.id=r.from_id JOIN tasks.task t ON t.id=r.to_id WHERE r.kind=$1 AND r.from_id=$2 AND r.to_id=$3")
                    .bind(input.kind.as_str()).bind(a).bind(b).fetch_optional(&mut **tx).await?;
        let resources = vec![a, b];
        if let Some(row) = existing {
            return Ok(RelationDone {
                relation: relation_of(&row)?,
                resources,
            });
        }
        let mut r = from.row.clone();
        if input.kind == RelationKind::DuplicateOf {
            let done = self
                .update_locked(
                    tx,
                    cx,
                    from.clone(),
                    TaskPatch {
                        status: Some(TaskStatus::Canceled),
                        cancel_reason: Some(Some(CancelReason::Duplicate)),
                        ..Default::default()
                    },
                    expected,
                    client_key,
                )
                .await?;
            r = repo::read(
                tx,
                &self.deps.graph,
                cx.principal(),
                Which::Id(done.task.id.as_uuid()),
                false,
                false,
            )
            .await?
            .row;
            let subscribers: Vec<Uuid> = sqlx::query_scalar(
                "SELECT user_id FROM tasks.subscription WHERE task_id=$1 ORDER BY user_id",
            )
            .bind(r.id)
            .fetch_all(&mut **tx)
            .await?;
            let principals = self.principals_of(&subscribers).await?;
            for user in subscribers {
                if let Some(principal) = principals.get(&user).cloned().flatten() {
                    let reader = Ctx::builder(
                        wrapt_core::Actor::User {
                            user_id: principal.user_id,
                        },
                        principal,
                        self.deps.clock.clone(),
                    )
                    .build()
                    .map_err(unavailable)?;
                    if require_row(&reader, Action::Read, &to.row).is_ok() {
                        repo::subscribe(tx, to.row.id, user, "duplicate", cx.now()).await?;
                    }
                }
            }
        }
        self.person_edited(cx, &mut r)?;
        if r.version == from.row.version {
            self.stamp(&mut r, cx)?;
            repo::save(tx, &r).await?;
        }
        let mut relation = Relation {
            id: RelationId::new(),
            kind: input.kind,
            from: if a == r.id { r.key() } else { to.row.key() },
            to: if b == r.id { r.key() } else { to.row.key() },
            created_at: cx.now(),
            created_by: self.author.as_ref().unwrap_or(cx.actor()).user_id(),
        };
        if let Some(original) = &self.relation_restore {
            if original.kind != relation.kind
                || original.from != relation.from
                || original.to != relation.to
            {
                return Err(
                    invalid("/inverse", "the removed relation does not match this link").into(),
                );
            }
            relation.id = original.id;
            relation.created_at = original.created_at;
            relation.created_by = original.created_by;
        }
        sqlx::query("INSERT INTO tasks.relation (id,kind,from_id,to_id,created_at,created_by) VALUES ($1,$2,$3,$4,$5,$6)")
                    .bind(relation.id.as_uuid()).bind(input.kind.as_str()).bind(a).bind(b).bind(relation.created_at).bind(relation.created_by.as_uuid()).execute(&mut **tx).await?;
        // One Tasks relation owns one graph edge, independent of the caller's actor kind.
        self.deps
            .graph
            .link(
                tx,
                Access::Viewer(cx.principal()),
                NewLink {
                    from: a,
                    to: b,
                    kind: input.kind.to_string(),
                    source: LinkSource::User,
                    anchor: None,
                },
            )
            .await?;
        let conjunction = AclSnapshot::conjunction(&acl_snapshot(&r)?, &acl_snapshot(&to.row)?);
        self.emit(
            tx,
            "tasks.relation.added",
            &r,
            &RelationAddedV1 {
                id: relation.id.as_uuid(),
                kind: input.kind,
                target_id: to.row.id,
                target: to.row.key(),
                acl: event_acl(&conjunction),
            },
            client_key,
            Some(conjunction),
        )
        .await?;
        Ok(RelationDone {
            relation,
            resources,
        })
    }

    pub(crate) async fn relation_remove_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        id: RelationId,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<(), Failure> {
        let from = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false)
            .await?
            .row;
        let stored:Option<(String,Uuid,Uuid)>=sqlx::query_as("SELECT kind,from_id,to_id FROM tasks.relation WHERE id=$1 AND (from_id=$2 OR (kind='relates_to' AND to_id=$2))")
                    .bind(id.as_uuid()).bind(from.id).fetch_optional(&mut **tx).await?;
        let (kind, a, b) = stored.ok_or(TasksError::NotFound)?;
        let target = if a == from.id { b } else { a };
        let records =
            repo::lock_many(tx, &self.deps.graph, cx.principal(), &[from.id, target]).await?;
        let from = records
            .iter()
            .find(|r| r.row.id == from.id)
            .ok_or(TasksError::NotFound)?;
        let to = records
            .iter()
            .find(|r| r.row.id == target)
            .ok_or(TasksError::NotFound)?;
        require_row(cx, Action::Write, &from.row)?;
        require_row(cx, Action::Read, &to.row)?;
        self.project_writable(cx, from.row.platform_project_id)
            .await?;
        self.agent_write(cx, expected)?;
        self.check_version(from, expected).await?;
        let removed = sqlx::query("DELETE FROM tasks.relation WHERE id=$1")
            .bind(id.as_uuid())
            .execute(&mut **tx)
            .await?
            .rows_affected();
        if removed == 0 {
            return Err(TasksError::NotFound.into());
        }
        let mut r = from.row.clone();
        self.person_edited(cx, &mut r)?;
        self.stamp(&mut r, cx)?;
        repo::save(tx, &r).await?;
        self.deps
            .graph
            .unlink(
                tx,
                Access::Viewer(cx.principal()),
                LinkKey {
                    from: a,
                    to: b,
                    kind: kind.clone(),
                    source: LinkSource::User,
                    anchor: None,
                },
            )
            .await?;
        let conjunction = AclSnapshot::conjunction(&acl_snapshot(&r)?, &acl_snapshot(&to.row)?);
        self.emit(
            tx,
            "tasks.relation.removed",
            &r,
            &RelationRemovedV1 {
                id: id.as_uuid(),
                kind: kind.parse().map_err(unavailable)?,
                target_id: target,
                target: to.row.key(),
                acl: event_acl(&conjunction),
            },
            client_key,
            Some(conjunction),
        )
        .await?;
        Ok(())
    }
}
