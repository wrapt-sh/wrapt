//! Task relations use their service transaction; generic edges use the graph API only.
use super::*;
use serde::Deserialize;
use wrapt_core::Actor;
use wrapt_graph::{Access, LinkDirection, LinkItem, LinkSource, LinksQuery, NewLink, ResolveState};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LinkInput {
    pub(crate) op: String,
    pub(crate) kind: String,
    pub(crate) target: String,
}

pub(crate) fn link_value(item: Option<&LinkItem>) -> Value {
    item.map_or(Value::Null, |item| json!({"id":item.link_id,"kind":item.kind,"source":item.source,"created_at":item.created_at,"other":item.other.id}))
}

impl Service {
    pub(crate) async fn matching_link(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        from: Uuid,
        to: Uuid,
        kind: &str,
        source: &str,
    ) -> Result<Option<LinkItem>, Failure> {
        let mut query = LinksQuery {
            kind: Some(kind.into()),
            limit: LinksQuery::MAX_LIMIT,
            ..Default::default()
        };
        loop {
            let page = self
                .deps
                .graph
                .links(tx, cx.principal(), from, &query)
                .await?;
            if let Some(item) = page.items.into_iter().find(|item| {
                item.other.id == to
                    && item.source == source
                    && item.anchor.is_none()
                    && (kind == "relates_to" || item.direction != LinkDirection::In)
            }) {
                return Ok(Some(item));
            }
            match page.next {
                Some(cursor) => query.after = Some(cursor),
                None => return Ok(None),
            }
        }
    }

    pub(crate) async fn link_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: &LinkInput,
        expected: Version,
    ) -> Result<(Task, Value), Failure> {
        if !["add", "remove"].contains(&input.op.as_str())
            || ![
                "blocks",
                "duplicate_of",
                "relates_to",
                "discussed_in",
                "about",
                "works_on",
            ]
            .contains(&input.kind.as_str())
        {
            return Err(invalid("/kind", "choose a supported link kind and add or remove").into());
        }
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        // Relation operations acquire their canonical endpoint/column locks themselves.
        let task = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false).await?;
        require_row(cx, Action::Write, &task.row)?;
        self.project_writable(cx, task.row.platform_project_id)
            .await?;
        self.agent_write(cx, Some(expected))?;
        self.check_version(&task, Some(expected)).await?;
        let reference: Ref = input.target.parse().map_err(|_| TasksError::NotFound)?;
        let target = self
            .deps
            .graph
            .resolve_one(tx, cx.principal(), &reference)
            .await?;
        if !matches!(
            target.state,
            ResolveState::Active | ResolveState::Archived | ResolveState::Merged
        ) {
            return Err(TasksError::NotFound.into());
        }
        let target_id = target.id.ok_or(TasksError::NotFound)?;
        let relation = matches!(input.kind.as_str(), "blocks" | "duplicate_of")
            || (input.kind == "relates_to" && target.module.as_deref() == Some(MODULE));
        if relation {
            let kind: RelationKind = input.kind.parse().map_err(unavailable)?;
            let to = repo::read(
                tx,
                &self.deps.graph,
                cx.principal(),
                Which::Id(target_id),
                false,
                false,
            )
            .await?;
            let (a, b) = if kind == RelationKind::RelatesTo && task.row.id > target_id {
                (target_id, task.row.id)
            } else {
                (task.row.id, target_id)
            };
            // Serialize before observing whether this is a no-op.
            if kind == RelationKind::DuplicateOf {
                repo::column_lock(tx, TaskStatus::Canceled).await?;
            }
            repo::lock_many(tx, &self.deps.graph, cx.principal(), &[a, b]).await?;
            let old: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM tasks.relation WHERE kind=$1 AND from_id=$2 AND to_id=$3",
            )
            .bind(kind.as_str())
            .bind(a)
            .bind(b)
            .fetch_optional(&mut **tx)
            .await?;
            let old_link = self
                .matching_link(tx, cx, task.row.id, target_id, &input.kind, "user")
                .await?;
            let mut inverse = json!({"op":input.op,"noop":false,"relation":true,"kind":input.kind,"target":to.row.key(),"relation_or_link_id":old,"link":link_value(old_link.as_ref())});
            if input.op == "add" {
                let done = self
                    .relation_add_in(
                        tx,
                        cx,
                        which,
                        NewRelation {
                            kind,
                            target: to.row.key(),
                        },
                        Some(expected),
                        None,
                    )
                    .await?;
                inverse["noop"] = json!(old.is_some());
                inverse["relation_or_link_id"] = json!(done.relation.id);
                inverse["relation_value"] = json!(done.relation);
                inverse["link"] = link_value(
                    self.matching_link(tx, cx, task.row.id, target_id, &input.kind, "user")
                        .await?
                        .as_ref(),
                );
            } else if let Some(id) = old {
                let value: Option<(wrapt_core::Timestamp, Uuid)> =
                    sqlx::query_as("SELECT created_at,created_by FROM tasks.relation WHERE id=$1")
                        .bind(id)
                        .fetch_optional(&mut **tx)
                        .await?;
                let (created_at, created_by) = value.ok_or(TasksError::NotFound)?;
                inverse["relation_value"] = json!(Relation {
                    id: RelationId::from_uuid(id),
                    kind,
                    from: if a == task.row.id {
                        task.row.key()
                    } else {
                        to.row.key()
                    },
                    to: if b == task.row.id {
                        task.row.key()
                    } else {
                        to.row.key()
                    },
                    created_at,
                    created_by: wrapt_core::id::UserId::from_uuid(created_by)
                });
                self.relation_remove_in(
                    tx,
                    cx,
                    which,
                    RelationId::from_uuid(id),
                    Some(expected),
                    None,
                )
                .await?;
            } else {
                inverse["noop"] = json!(true);
            }
            let current = repo::read(tx, &self.deps.graph, cx.principal(), which, false, false)
                .await?
                .task()?;
            return Ok((current, inverse));
        }
        let task = repo::read(tx, &self.deps.graph, cx.principal(), which, false, true).await?;
        require_row(cx, Action::Write, &task.row)?;
        self.project_writable(cx, task.row.platform_project_id)
            .await?;
        self.check_version(&task, Some(expected)).await?;
        let author = self.author.as_ref().unwrap_or(cx.actor());
        let (from, to, source) = if input.kind == "works_on" {
            let Actor::Agent { agent, .. } = author else {
                return Err(TasksError::Forbidden.into());
            };
            if agent.kind != wrapt_core::actor::AgentKind::Thread || target_id != task.row.id {
                return Err(TasksError::Forbidden.into());
            }
            let thread = self
                .deps
                .graph
                .resolve_one(tx, cx.principal(), &agent.reference)
                .await?;
            (
                thread
                    .id
                    .filter(|_| {
                        matches!(
                            thread.state,
                            ResolveState::Active | ResolveState::Archived | ResolveState::Merged
                        )
                    })
                    .ok_or(TasksError::NotFound)?,
                task.row.id,
                LinkSource::Agent,
            )
        } else {
            (
                task.row.id,
                target_id,
                if matches!(author, Actor::Agent { .. }) {
                    LinkSource::Agent
                } else {
                    LinkSource::User
                },
            )
        };
        let old = self
            .matching_link(tx, cx, from, to, &input.kind, source.as_str())
            .await?;
        let noop = if input.op == "add" {
            !self
                .deps
                .graph
                .link(
                    tx,
                    Access::Viewer(cx.principal()),
                    NewLink {
                        from,
                        to,
                        kind: input.kind.clone(),
                        source,
                        anchor: None,
                    },
                )
                .await?
        } else if let Some(old) = &old {
            !self
                .deps
                .graph
                .unlink_by_id(tx, Access::Viewer(cx.principal()), old.link_id)
                .await?
        } else {
            true
        };
        let link = if input.op == "add" {
            self.matching_link(tx, cx, from, to, &input.kind, source.as_str())
                .await?
        } else {
            old
        };
        let inverse = json!({"op":input.op,"noop":noop,"relation":false,"kind":input.kind,"target":input.target,"from":from,"to":to,"source":source.as_str(),"relation_or_link_id":link.as_ref().map(|l|l.link_id),"link":link_value(link.as_ref())});
        let mut row = task.row.clone();
        if !noop {
            self.person_edited(cx, &mut row)?;
            self.stamp(&mut row, cx)?;
            repo::save(tx, &row).await?;
            self.emit_link_change(tx, cx, &row, input, (from, to))
                .await?;
        }
        Ok((
            repo::reload(tx, &self.deps.graph, cx.principal(), row.id)
                .await?
                .task()?,
            inverse,
        ))
    }
    /// A graph-link activity row must not disclose an endpoint to readers of only the task.
    pub(crate) async fn emit_link_change(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &TaskRow,
        input: &LinkInput,
        endpoints: (Uuid, Uuid),
    ) -> Result<(), Failure> {
        let acls = self
            .deps
            .graph
            .entity_acl(tx, cx.principal(), &[endpoints.0, endpoints.1])
            .await?;
        let mut conjunction = acl_snapshot(row)?;
        for id in [endpoints.0, endpoints.1] {
            // The endpoint's whole class set (a thread carries several), not only its primary.
            let endpoint = acls.get(&id).ok_or(TasksError::NotFound)?.snapshot();
            conjunction = AclSnapshot::conjunction(&conjunction, &endpoint);
        }
        // The other endpoint's id lets the activity describer name it (`related_ids`), so a later
        // loss of access to the target is rechecked for this entry (plan D6).
        let target_id = if endpoints.0 == row.id {
            endpoints.1
        } else {
            endpoints.0
        };
        let mut changes = BTreeMap::new();
        changes.insert(
            "links".into(),
            FieldChange {
                from: json!({"linked":input.op=="remove","target_id":target_id}),
                to: json!({"linked":input.op=="add","kind":input.kind,"target":input.target,"target_id":target_id}),
            },
        );
        self.emit(
            tx,
            "tasks.task.updated",
            row,
            &TaskUpdatedV1 {
                changes,
                cause: None,
            },
            None,
            Some(conjunction),
        )
        .await
    }
}
