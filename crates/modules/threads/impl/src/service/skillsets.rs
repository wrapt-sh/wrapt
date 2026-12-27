//! `GET|PATCH /threads/skillsets/{project-slug}` (ADR-0112 "Skills save contract", ADR-0094): the
//! skills a thread of a platform project starts with. Members read; project admins and workspace
//! admins write. A write is audited, takes `If-Match` on the version and emits
//! `threads.skillset.updated`. Threads keep the skills they pinned at their start.

use serde_json::json;
use uuid::Uuid;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::{Ctx, Version, principal::Role};
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, EventDraft, Subject, audit};
use wrapt_projects_api::{ProjectRole, ResolvedProject};
use wrapt_threads_api::{
    MODULE, Skillset, SkillsetSkill, SkillsetUpdatedV1, ThreadsError, UpdateSkillset,
};

use super::scope::project_ref;
use super::skillset::{self, Pinned};
use super::{Failure, Service, is_agent, unavailable};

/// The event type.
pub(crate) const UPDATED: &str = "threads.skillset.updated";

fn subject_ref(project: Uuid) -> Result<Ref, ThreadsError> {
    ExternalRef::new("thread_skillset", &project.to_string())
        .map(Ref::External)
        .map_err(unavailable)
}

fn skills_view(skills: &[Pinned]) -> Vec<SkillsetSkill> {
    skills
        .iter()
        .map(|s| SkillsetSkill {
            id: s.id,
            name: s.name.clone(),
        })
        .collect()
}

impl Service {
    fn skillset_reader(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        self.enabled(cx)?;
        if is_agent(cx) || cx.principal().role == Role::Guest {
            return Err(ThreadsError::Forbidden);
        }
        // A token scoped away from this module reads nothing here (ADR-0009).
        if !wrapt_authz::module_readable(cx.principal(), "threads") {
            return Err(ThreadsError::Forbidden);
        }
        Ok(())
    }

    /// Whether the caller administers `project`: a workspace admin, or a project `admin`.
    pub(super) async fn administers(
        &self,
        cx: &Ctx,
        project: &ResolvedProject,
    ) -> Result<bool, ThreadsError> {
        if cx.principal().role == Role::Admin {
            return Ok(true);
        }
        let members = self
            .deps
            .projects
            .members(cx, project.project.id)
            .await
            .map_err(super::scope::from_projects_error)?;
        let me = cx.principal().user_id;
        Ok(members
            .iter()
            .any(|m| m.user_id == me && m.role == ProjectRole::Admin))
    }

    async fn skillset_view(
        tx: &mut Tx,
        project: &ResolvedProject,
    ) -> Result<Skillset, ThreadsError> {
        let id = project.project.id.as_uuid();
        let skills = skillset::project_pinned(tx, id).await?;
        let setting = skillset::setting(tx, id).await?;
        Ok(Skillset {
            project: project_ref(project),
            skills: skills_view(&skills),
            include_builtins: setting.include_builtins,
            version: setting.version,
        })
    }

    /// `GET /threads/skillsets/{slug}`.
    pub(crate) async fn skillset_get(
        &self,
        cx: &Ctx,
        slug: &str,
    ) -> Result<Skillset, ThreadsError> {
        self.skillset_reader(cx)?;
        let mut tx = self.begin(cx).await?;
        let project = self.project_for(cx.principal(), Some(slug), false).await?;
        Self::skillset_view(&mut tx, &project).await
    }

    /// `PATCH /threads/skillsets/{slug}`.
    pub(crate) async fn skillset_update(
        &self,
        cx: &Ctx,
        slug: &str,
        patch: UpdateSkillset,
        expected: Option<Version>,
    ) -> Result<Skillset, ThreadsError> {
        self.skillset_reader(cx)?;
        // Writing needs the module write scope, even for a workspace admin (ADR-0009).
        if !wrapt_authz::module_writable(cx.principal(), "threads") {
            return Err(ThreadsError::Forbidden);
        }
        // Who may write is decided before anything is read or locked.
        let tx = self.begin(cx).await?;
        let project = self.project_for(cx.principal(), Some(slug), true).await?;
        tx.rollback().await.map_err(unavailable)?;
        if !self.administers(cx, &project).await? {
            return Err(ThreadsError::Forbidden);
        }
        in_tx!(self, cx, [project, patch, expected], |s, tx, c| s
            .skillset_update_in(tx, &c, &project, patch, expected)
            .await)
    }

    async fn skillset_update_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: &ResolvedProject,
        patch: UpdateSkillset,
        expected: Option<Version>,
    ) -> Result<Skillset, Failure> {
        let id = project.project.id.as_uuid();
        let skills = match &patch.skills {
            Some(ids) => Some(skillset::resolve_ids(tx, ids).await?),
            None => None,
        };
        // The setting row is the lock and the version: created on the first edit.
        sqlx::query(
            "INSERT INTO threads.project_skillset_setting (platform_project_id)
             VALUES ($1) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
        let current: (Version, bool) = sqlx::query_as(
            "SELECT version, include_builtins FROM threads.project_skillset_setting
             WHERE platform_project_id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
        if expected.is_some_and(|e| e != current.0) {
            return Err(ThreadsError::VersionConflict { current: current.0 }.into());
        }
        let next = current.0.next().ok_or_else(|| unavailable("version"))?;
        let include_builtins = patch.include_builtins.unwrap_or(current.1);
        sqlx::query(
            "UPDATE threads.project_skillset_setting
             SET include_builtins = $2, version = $3, updated_at = $4, updated_by = $5
             WHERE platform_project_id = $1",
        )
        .bind(id)
        .bind(include_builtins)
        .bind(next)
        .bind(cx.now())
        .bind(cx.principal().user_id.as_uuid())
        .execute(&mut **tx)
        .await?;
        if let Some(skills) = &skills {
            skillset::set_skillset(tx, id, skills).await?;
        }
        let view = Self::skillset_view(tx, project).await?;
        let actor = cx.principal().user_id.as_uuid();
        let payload = SkillsetUpdatedV1 {
            project_id: id,
            skills: view.skills.iter().map(|s| s.id).collect(),
            include_builtins: view.include_builtins,
            version: view.version.get(),
            actor,
        };
        let mut snapshot = wrapt_events::AclSnapshot::org();
        snapshot.project_id = Some(id);
        let subject = Subject {
            reference: subject_ref(id)?,
            id,
            version: Some(view.version),
        };
        let draft = EventDraft::new(UPDATED, subject, &payload, snapshot).map_err(unavailable)?;
        self.deps.events.emit(tx, draft).await?;
        audit::record(
            tx,
            AuditDraft::new(AuditCategory::DomainWrite, UPDATED, AuditOutcome::Success)
                .subject(subject_ref(id)?, id)
                .details(json!({
                    "module": MODULE,
                    "project": project.project.slug,
                    "skills": payload.skills,
                    "include_builtins": payload.include_builtins,
                })),
        )
        .await?;
        Ok(view)
    }
}
