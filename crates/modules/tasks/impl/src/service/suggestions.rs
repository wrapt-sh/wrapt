//! C1 source authorization, provenance and suggestion lifecycle in Tasks transactions.
use super::*;
use std::borrow::Cow;
use wrapt_core::principal::{Scope, ScopeLevel};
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

    /// The principal that reads the source of a task and links to it, or `None` for system access:
    /// the server and its integrations. People and agents use their own rights (ADR-0030).
    ///
    /// One check is lifted for an agent that names the thread or the loop run it works for: its
    /// credential names that one, so it needs no right to read threads or loops. The person's
    /// rights, the agent's projects and limits, and the state of the source decide as always.
    pub(super) fn source_viewer<'c>(
        &self,
        cx: &'c Ctx,
        source: Option<&str>,
    ) -> Option<Cow<'c, Principal>> {
        if matches!(
            cx.actor().kind(),
            ActorKind::System | ActorKind::Integration
        ) {
            return None;
        }
        let caller = cx.principal();
        let own = caller.agent.as_ref().map(|agent| &agent.subject);
        let missing = own
            .filter(|own| source.and_then(|s| s.parse().ok()).as_ref() == Some(*own))
            .and_then(Self::subject_scope);
        let (Some(scope), Some(scopes)) = (missing, &caller.scopes) else {
            return Some(Cow::Borrowed(caller));
        };
        let scopes = scopes.iter().copied().chain([scope]).collect();
        Some(Cow::Owned(caller.clone().with_scopes(scopes)))
    }

    /// The right to read what an agent works for: threads for a thread, loops for a run. Both are in
    /// every Wrapt; the registry of a program knows only the prefixes of its own plugin.
    fn subject_scope(subject: &Ref) -> Option<Scope> {
        let Ref::Key(key) = subject else { return None };
        let module = match key.key.prefix().as_str() {
            "TH" => "threads",
            "L" => "loops",
            _ => return None,
        };
        Some(Scope::Module {
            module: module.parse().ok()?,
            level: ScopeLevel::Read,
        })
    }

    /// With whose rights a link to the source is written.
    pub(super) fn source_access(viewer: Option<&Principal>) -> Access<'_> {
        viewer.map_or(Access::System, Access::Viewer)
    }

    pub(super) async fn source_acl(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        reference: &str,
    ) -> Result<EntityAcl, Failure> {
        let named: Ref = reference.parse().map_err(|_| Self::source_unavailable())?;
        let viewer = self
            .source_viewer(cx, Some(reference))
            .unwrap_or_else(|| Cow::Owned(Principal::system()));
        let resolved = self.deps.graph.resolve_one(tx, &viewer, &named).await?;
        if !matches!(
            resolved.state,
            ResolveState::Active | ResolveState::Archived
        ) {
            return Err(Self::source_unavailable().into());
        }
        let id = resolved.id.ok_or_else(Self::source_unavailable)?;
        self.deps
            .graph
            .entity_acl(tx, &viewer, &[id])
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
        let viewer = self.source_viewer(cx, r.source_ref.as_deref());
        let access = Self::source_access(viewer.as_deref());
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
