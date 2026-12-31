//! C1 source authorization, provenance and suggestion lifecycle in Tasks transactions.
use super::*;
use wrapt_core::refs::Anchor;
use wrapt_graph::{Access, EntityAcl, GraphError, LinkSource, NewLink, ResolveState};

/// The duplicate scan of `duplicate_hints` (`$1` the task, `$2` its title). Exposed so the plan test
/// plans the exact text.
#[doc(hidden)]
pub const DUPLICATE_SCAN_SQL: &str = "SELECT id FROM tasks.task WHERE id<>$1 AND status IN ('backlog','todo','in_progress','in_review') AND archived_at IS NULL AND deleted_at IS NULL AND visibility='org' AND data_class IS NULL AND title OPERATOR(public.%) $2 ORDER BY public.similarity(title,$2) DESC,id LIMIT 3";

impl Service {
    pub(super) fn source_unavailable() -> TasksError {
        invalid("/source/ref", "the source is unavailable")
    }

    pub(super) async fn object_4k(
        &self,
        tx: &mut Tx,
        value: Option<&Value>,
        pointer: &str,
    ) -> Result<(), Failure> {
        if let Some(value) = value {
            if !value.is_object() {
                return Err(
                    invalid(pointer, "The value must be an object of at most 4 KiB.").into(),
                );
            }
            let bytes: i32 = sqlx::query_scalar("SELECT octet_length($1::jsonb::text)")
                .bind(value)
                .fetch_one(&mut **tx)
                .await?;
            if bytes > 4096 {
                return Err(
                    invalid(pointer, "The value must be an object of at most 4 KiB.").into(),
                );
            }
        }
        Ok(())
    }

    pub(super) fn source_fields(
        anchor: Option<&str>,
        excerpt: Option<&str>,
    ) -> Result<(), TasksError> {
        if let Some(anchor) = anchor {
            Anchor::parse(anchor).map_err(|_| {
                invalid(
                    "/source/anchor",
                    "The anchor must follow the reference anchor grammar.",
                )
            })?;
        }
        if excerpt.is_some_and(|s| s.chars().count() > 500) {
            return Err(invalid(
                "/source/excerpt",
                "The excerpt must contain at most 500 characters.",
            ));
        }
        Ok(())
    }

    pub(super) async fn validate_provenance(
        &self,
        tx: &mut Tx,
        input: &CreateTask,
    ) -> Result<(), Failure> {
        if input
            .confidence
            .is_some_and(|n| !n.is_finite() || !(0.0..=1.0).contains(&n))
        {
            return Err(invalid("/confidence", "Confidence must be between zero and one.").into());
        }
        self.object_4k(tx, input.ai_provenance.as_ref(), "/ai_provenance")
            .await?;
        if let Some(source) = &input.source {
            Self::source_fields(source.anchor.as_deref(), source.excerpt.as_deref())?;
            self.object_4k(tx, source.meta.as_ref(), "/source/meta")
                .await?;
        }
        Ok(())
    }

    pub(super) async fn idempotent_task(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: Option<&str>,
    ) -> Result<Option<repo::Done>, Failure> {
        let Some(key) = key else { return Ok(None) };
        // This existence-only lookup discloses no content. The projection below authorizes
        // and fetches content in one statement; unreadable replays return a generic conflict.
        let id: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM tasks.task WHERE idempotency_key=$1")
                .bind(key)
                .fetch_optional(&mut **tx)
                .await?;
        let Some(id) = id else { return Ok(None) };
        let record = repo::read(
            tx,
            &self.deps.graph,
            cx.principal(),
            Which::Id(id),
            false,
            false,
        )
        .await
        .map_err(|e| match e {
            Failure::Error(TasksError::NotFound) => Failure::from(TasksError::Conflict(
                "The idempotency key is already in use.".into(),
            )),
            other => other,
        })?;
        let mut done = record.done()?;
        done.replayed = true;
        Ok(Some(done))
    }

    /// Whether the caller may name `source` without being able to read it. The server and its
    /// integrations may, and an agent may name the thread or loop run it works for: its credential
    /// proves that one, so it needs no right to read threads or loops.
    fn trusted_source(cx: &Ctx, source: Option<&Ref>) -> bool {
        matches!(
            cx.actor().kind(),
            ActorKind::System | ActorKind::Integration
        ) || cx
            .principal()
            .agent
            .as_ref()
            .is_some_and(|agent| Some(&agent.subject) == source)
    }

    /// With whose rights the link from `r` to its source is written.
    pub(super) fn source_access<'c>(cx: &'c Ctx, r: &TaskRow) -> Access<'c> {
        let source = r.source_ref.as_deref().and_then(|s| s.parse().ok());
        if Self::trusted_source(cx, source.as_ref()) {
            Access::System
        } else {
            Access::Viewer(cx.principal())
        }
    }

    pub(super) async fn source_acl(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        reference: &str,
    ) -> Result<EntityAcl, Failure> {
        let reference: Ref = reference.parse().map_err(|_| Self::source_unavailable())?;
        let system = Principal::system();
        let viewer = if Self::trusted_source(cx, Some(&reference)) {
            &system
        } else {
            cx.principal()
        };
        let resolved = self.deps.graph.resolve_one(tx, viewer, &reference).await?;
        if !matches!(
            resolved.state,
            ResolveState::Active | ResolveState::Archived
        ) {
            return Err(Self::source_unavailable().into());
        }
        let id = resolved.id.ok_or_else(Self::source_unavailable)?;
        self.deps
            .graph
            .entity_acl(tx, viewer, &[id])
            .await?
            .remove(&id)
            .ok_or_else(|| Self::source_unavailable().into())
    }

    pub(super) fn inherit_source(r: &mut TaskRow, acl: &Acl) {
        r.data_class = acl.data_class.map(|c| c.to_string());
        if acl.visibility == Visibility::Restricted {
            r.visibility = "restricted".into();
            r.acl_principals = acl.principals.clone();
            r.source_excerpt = None;
        }
    }

    pub(super) async fn source_link(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        r: &TaskRow,
        source: Uuid,
    ) -> Result<(), Failure> {
        let access = Self::source_access(cx, r);
        // Keep the edge's source stable when an administrator acts as the producer.
        let producer: wrapt_core::Actor =
            serde_json::from_value(r.created_via.clone()).map_err(unavailable)?;
        let source_kind = match producer.kind() {
            ActorKind::System | ActorKind::Integration => LinkSource::System,
            ActorKind::Agent => LinkSource::Agent,
            ActorKind::User => LinkSource::User,
        };
        self.deps
            .graph
            .link(
                tx,
                access,
                NewLink {
                    from: r.id,
                    to: source,
                    kind: "created_from".into(),
                    source: source_kind,
                    anchor: r
                        .source_anchor
                        .as_deref()
                        .map(Anchor::parse)
                        .transpose()
                        .map_err(unavailable)?,
                },
            )
            .await
            .map_err(|e| match e {
                GraphError::NotFound | GraphError::InvalidState(_) => {
                    Failure::from(Self::source_unavailable())
                }
                other => other.into(),
            })?;
        Ok(())
    }

    pub(super) async fn valid_hint(
        &self,
        row: &TaskRow,
        hint: Option<Uuid>,
        pointer: &str,
    ) -> Result<(), TasksError> {
        let Some(id) = hint else { return Ok(()) };
        if !self.user_can_read(row, id).await? {
            return Err(invalid(
                pointer,
                "The hint must name an active user who can read the task.",
            ));
        }
        Ok(())
    }

    pub(super) async fn creation_hints(&self, row: &mut TaskRow) -> Result<(), TasksError> {
        for key in ["assignee_hint", "owner_hint"] {
            let hint = row
                .suggestion
                .as_ref()
                .and_then(|s| s.get(key))
                .and_then(Value::as_str)
                .and_then(|s| Uuid::parse_str(s).ok());
            if row.visibility == "restricted"
                && let Some(id) = hint
            {
                if !self.user_can_read(row, id).await?
                    && let Some(s) = row.suggestion.as_mut()
                {
                    s[key] = Value::Null;
                }
            } else {
                self.valid_hint(row, hint, &format!("/{key}")).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn duplicate_hints(
        &self,
        tx: &mut Tx,
        row: &mut TaskRow,
    ) -> Result<(), Failure> {
        // Transaction-local, so no other statement sees it; written out so the result does not
        // depend on a database or role setting. `%` is true at or above the threshold.
        sqlx::query("SELECT set_config('pg_trgm.similarity_threshold','0.3',true)")
            .execute(&mut **tx)
            .await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(DUPLICATE_SCAN_SQL)
            .bind(row.id)
            .bind(&row.title)
            .fetch_all(&mut **tx)
            .await?;
        if let Some(s) = row.suggestion.as_mut() {
            s["duplicates"] = json!(ids);
        }
        Ok(())
    }
}
