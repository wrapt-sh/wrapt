//! The producer's narrow patch never assigns work or changes its workflow or source ref.
use super::*;
use wrapt_graph::{Access, LinkKey, LinkSource};

pub(super) fn from_people(patch: TaskPatch) -> Result<SuggestionPatch, TasksError> {
    for (present, pointer) in [
        (patch.type_key.is_some(), "/type"),
        (patch.status.is_some(), "/status"),
        (patch.cancel_reason.is_some(), "/cancel_reason"),
        (patch.assignee_id.is_some(), "/assignee_id"),
        (patch.labels.is_some(), "/labels"),
        (patch.parent.is_some(), "/parent"),
    ] {
        if present {
            return Err(invalid(
                pointer,
                "This field is not part of the producer's suggestion patch.",
            ));
        }
    }
    Ok(SuggestionPatch {
        title: patch.title,
        due_date: patch.due_date,
        priority: patch.priority,
        custom: patch.custom,
        ..Default::default()
    })
}

fn non_producer(patch: &SuggestionPatch) -> TasksError {
    for (present, pointer) in [
        (patch.description_md.is_some(), "/description_md"),
        (patch.assignee_hint.is_some(), "/assignee_hint"),
        (patch.owner_hint.is_some(), "/owner_hint"),
        (patch.source.is_some(), "/source"),
    ] {
        if present {
            return invalid(
                pointer,
                "Only the suggestion's producer may patch this field.",
            );
        }
    }
    TasksError::Forbidden
}

impl Service {
    #[tracing::instrument(skip_all)]
    pub(crate) async fn http_patch(
        &self,
        cx: &Ctx,
        key: &str,
        body: crate::http::PatchBody,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        if body.description_md.is_some()
            || body.assignee_hint.is_some()
            || body.owner_hint.is_some()
            || body.source.is_some()
        {
            let mut patch = from_people(body.clone().into())?;
            patch.description_md = body.description_md;
            patch.assignee_hint = body.assignee_hint;
            patch.owner_hint = body.owner_hint;
            patch.source = body.source;
            self.suggestion_update(cx, key, patch, expected, client_key)
                .await
        } else {
            self.update_task(cx, key, body.into(), expected, client_key)
                .await
        }
    }

    #[tracing::instrument(skip_all)]
    pub(crate) async fn suggestion_update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: SuggestionPatch,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(TasksError::NotFound)?;
        let (s, caller, client_key) = (self.clone(), cx.clone(), client_key.map(str::to_owned));
        retry_rank_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, patch, client_key) =
                (s.clone(), caller.clone(), patch.clone(), client_key.clone());
            Box::pin(async move {
                let record =
                    repo::read(tx, &s.deps.graph, cx.principal(), which, false, true).await?;
                s.suggestion_update_locked(tx, &cx, record, patch, expected, client_key.as_deref())
                    .await
            })
        })
        .await
    }

    pub(super) async fn suggestion_update_locked(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        record: Record,
        patch: SuggestionPatch,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<repo::Done, Failure> {
        let old = &record.row;
        require_row(cx, Action::Write, old)?;
        self.project_writable(cx, old.platform_project_id).await?;
        self.agent_write(cx, expected)?;
        if !producer::is_producer(cx, old)? {
            return Err(non_producer(&patch).into());
        }
        let suggestion = old
            .suggestion
            .as_ref()
            .ok_or_else(|| invalid("/status", "Only a suggestion may receive a producer patch."))?;
        if suggestion["edited_by_person"].as_bool() == Some(true) {
            return Err(TasksError::SuggestionEdited.into());
        }
        if old.status != "suggested" {
            return Err(invalid(
                "/status",
                "Only a suggestion awaiting triage may receive a producer patch.",
            )
            .into());
        }
        self.check_version(&record, expected).await?;
        let mut r = old.clone();
        let mut changes = BTreeMap::new();
        if let Some(value) = patch.title {
            r.title = title(&value)?.into();
        }
        if let Some(value) = patch.priority {
            r.priority = value.as_i64();
        }
        if let Some(value) = patch.due_date {
            r.due_date = value;
        }
        if let Some(custom) = patch.custom {
            let scope = self.type_scope(cx, r.platform_project_id);
            let definitions = self.field_defs(tx, &r.type_key, scope).await?;
            let values = r
                .custom
                .as_object_mut()
                .ok_or_else(|| unavailable("custom"))?;
            for (key, value) in custom {
                if !definitions.iter().any(|f| f.key == key) {
                    return Err(invalid(
                        &format!("/custom/{}", key.replace('~', "~0").replace('/', "~1")),
                        "The field is not defined for this type.",
                    )
                    .into());
                }
                if value.is_null() {
                    values.remove(&key);
                } else {
                    values.insert(key, value);
                }
            }
        }
        let scope = self.type_scope(cx, r.platform_project_id);
        self.validate_custom(tx, &r.type_key, scope, &r.custom)
            .await?;
        for (field, hint) in [
            ("assignee_hint", patch.assignee_hint),
            ("owner_hint", patch.owner_hint),
        ] {
            if let Some(hint) = hint {
                self.valid_hint(&r, hint.map(|u| u.as_uuid()), &format!("/{field}"))
                    .await?;
                r.suggestion
                    .as_mut()
                    .ok_or_else(|| unavailable("suggestion"))?[field] = json!(hint);
            }
        }
        if let Some(source) = patch.source {
            if r.source_ref.is_none() {
                return Err(invalid("/source", "This suggestion has no source.").into());
            }
            if let Some(anchor) = source.anchor {
                r.source_anchor = anchor;
            }
            if let Some(meta) = source.meta {
                r.source_meta = meta;
            }
            if let Some(excerpt) = source.excerpt {
                r.source_excerpt = excerpt;
            }
            Self::source_fields(r.source_anchor.as_deref(), r.source_excerpt.as_deref())?;
            self.object_4k(tx, r.source_meta.as_ref(), "/source/meta")
                .await?;
            let reference = r
                .source_ref
                .as_deref()
                .ok_or_else(|| unavailable("source"))?;
            let resolved = self.source_acl(tx, cx, reference).await?;
            // Lock the source even if the edge exists, then re-read its ACL. Source privacy
            // cannot change between this check and committing a replacement excerpt.
            self.source_link(tx, cx, &r, resolved.id).await?;
            let locked = self.source_acl(tx, cx, reference).await?;
            if r.source_excerpt.is_some() && locked.acl.visibility == Visibility::Restricted {
                return Err(invalid(
                    "/source/excerpt",
                    "A restricted source cannot supply an excerpt.",
                )
                .into());
            }
            if old.source_anchor != r.source_anchor {
                let actor: wrapt_core::Actor =
                    serde_json::from_value(old.created_via.clone()).map_err(unavailable)?;
                let source = match actor.kind() {
                    ActorKind::System | ActorKind::Integration => LinkSource::System,
                    ActorKind::Agent => LinkSource::Agent,
                    ActorKind::User => LinkSource::User,
                };
                let access = if matches!(
                    cx.actor().kind(),
                    ActorKind::System | ActorKind::Integration
                ) {
                    Access::System
                } else {
                    Access::Viewer(cx.principal())
                };
                self.deps
                    .graph
                    .unlink(
                        tx,
                        access,
                        LinkKey {
                            from: r.id,
                            to: resolved.id,
                            kind: "created_from".into(),
                            source,
                            anchor: old
                                .source_anchor
                                .as_deref()
                                .map(wrapt_core::refs::Anchor::parse)
                                .transpose()
                                .map_err(unavailable)?,
                        },
                    )
                    .await?;
            }
        }
        if let Some(markdown) = patch.description_md {
            if markdown.len() > 102400 {
                return Err(invalid(
                    "/description_md",
                    "The description must be at most 100 KiB in UTF-8 bytes.",
                )
                .into());
            }
            sqlx::query("INSERT INTO tasks.description_history (task_id,rev,markdown,created_at) VALUES ($1,$2,$3,$4)")
                .bind(r.id).bind(old.description_rev).bind(&old.description_md).bind(cx.now()).execute(&mut **tx).await?;
            r.description_md = markdown;
            r.description_rev = r
                .description_rev
                .checked_add(1)
                .ok_or_else(|| unavailable("description revision exhausted"))?;
            diff(
                &mut changes,
                "description",
                &old.description_rev,
                &r.description_rev,
            )?;
        }
        for (field, from, to) in [
            ("title", json!(old.title), json!(r.title)),
            (
                "priority",
                json!(Priority::from_i64(old.priority)),
                json!(Priority::from_i64(r.priority)),
            ),
            ("due_date", json!(old.due_date), json!(r.due_date)),
            (
                "source_anchor",
                json!(old.source_anchor),
                json!(r.source_anchor),
            ),
            ("source_meta", json!(old.source_meta), json!(r.source_meta)),
            // Do not copy quoted source content into an update event.
            (
                "source_excerpt",
                json!(old.source_excerpt.is_some()),
                json!(r.source_excerpt.is_some()),
            ),
        ] {
            diff(&mut changes, field, &from, &to)?;
        }
        for field in ["assignee_hint", "owner_hint"] {
            diff(
                &mut changes,
                field,
                &suggestion[field],
                &r.suggestion
                    .as_ref()
                    .ok_or_else(|| unavailable("suggestion"))?[field],
            )?;
        }
        if old.source_excerpt != r.source_excerpt {
            changes.insert(
                "source_excerpt".into(),
                FieldChange {
                    from: json!(old.source_excerpt.is_some()),
                    to: json!(r.source_excerpt.is_some()),
                },
            );
        }
        let before = old
            .custom
            .as_object()
            .ok_or_else(|| unavailable("custom"))?;
        let after = r.custom.as_object().ok_or_else(|| unavailable("custom"))?;
        let keys: std::collections::BTreeSet<_> = before.keys().chain(after.keys()).collect();
        for key in keys {
            diff(
                &mut changes,
                &format!("custom.{key}"),
                &before.get(key),
                &after.get(key),
            )?;
        }
        if changes.is_empty() && old.source_excerpt == r.source_excerpt {
            return Ok(record.done()?);
        }
        self.stamp(&mut r, cx)?;
        self.clear_due(tx, old, &mut r, client_key).await?;
        repo::save(tx, &r).await?;
        self.graph_update(tx, &r).await?;
        if r.description_rev != old.description_rev {
            self.description_mentions(tx, cx, &r).await?;
        }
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
        let previous = privacy::recipient(old);
        let current = privacy::recipient(&r);
        if old
            .suggestion
            .as_ref()
            .map(|s| (&s["assignee_hint"], &s["owner_hint"]))
            != r.suggestion
                .as_ref()
                .map(|s| (&s["assignee_hint"], &s["owner_hint"]))
        {
            self.emit(
                tx,
                "tasks.task.suggestion_rerouted",
                &r,
                &SuggestionReroutedV1 {
                    previous,
                    current,
                    status: Some(r.status()?),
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
}
