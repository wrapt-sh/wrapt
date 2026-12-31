//! The administrators' merges and their undo (ADR-0126 section 8).
//!
//! Who may merge what is decided here, by the general rules about access. The merge itself and
//! its undo are `directory_api_v1.merge` and `directory_api_v1.unmerge`, which the plugins'
//! merges ([`DirectoryWrites::merge`](wrapt_directory_api::DirectoryWrites::merge)) use too.

use std::sync::Arc;

use serde_json::json;
use sqlx::types::Json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::{Db, Tx};
use wrapt_directory_api::{
    DirectoryError, DirectoryMerges, EntityKind, MergeChoices, MergeDone, MergeEntities,
    UnmergeDone,
};
use wrapt_projects_api::{ProjectDirectory, ProjectStatus};

use crate::SCHEMA;
use crate::functions::{call_with, context};
use crate::peek::{entities_by_ids, may_merge};

/// Administrators' merges, in transactions of the Directory's own.
#[derive(Clone)]
pub struct DirectoryMerger {
    db: Db,
    projects: Option<Arc<dyn ProjectDirectory>>,
}

impl std::fmt::Debug for DirectoryMerger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryMerger").finish_non_exhaustive()
    }
}

impl DirectoryMerger {
    /// A merger over the database. `projects` is the registry that says whether a
    /// project is archived (`None`: nothing is looked up); it is asked only while project
    /// isolation is on, as the CRM does.
    #[must_use]
    pub fn new(db: Db, projects: Option<Arc<dyn ProjectDirectory>>) -> Self {
        Self { db, projects }
    }

    /// Administrators only, never an agent.
    pub(crate) fn admin_only(cx: &Ctx) -> Result<(), DirectoryError> {
        let p = cx.principal();
        let agent = p.kind == PrincipalKind::Agent
            || p.plugin_id.is_some()
            || p.agent.is_some()
            || cx.actor().kind() == wrapt_core::actor::ActorKind::Agent;
        if agent || wrapt_authz::require_admin(p).is_err() {
            return Err(DirectoryError::Forbidden);
        }
        Ok(())
    }

    /// Administrators only, never an agent; and each of the two records opens to the caller
    /// through a module that they administer ([`may_merge`]). A token that may write a module but
    /// not administer it is refused, as the CRM's own merge route refuses it (ADR-0126 section 9).
    async fn authorize(
        &self,
        cx: &Ctx,
        kind: EntityKind,
        ids: [Uuid; 2],
    ) -> Result<(), DirectoryError> {
        Self::admin_only(cx)?;
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))?;
        let rows = entities_by_ids(&mut tx, &ids).await;
        let _ = tx.rollback().await;
        let mut rows = rows.map_err(|e| db_failure(&wrapt_db::DbError::from_sqlx(e)))?;
        rows.retain(|r| r.kind == kind);
        if rows.len() != 2 {
            return Err(DirectoryError::NotFound);
        }
        if !rows.iter().all(|r| may_merge(cx.principal(), r)) {
            return Err(DirectoryError::Forbidden);
        }
        for r in &rows {
            writable(self.projects.as_deref(), cx, r.project).await?;
        }
        Ok(())
    }

    async fn merge(
        &self,
        cx: &Ctx,
        kind: EntityKind,
        loser: Uuid,
        survivor: Uuid,
        choices: &MergeChoices,
    ) -> Result<MergeDone, DirectoryError> {
        self.authorize(cx, kind, [loser, survivor]).await?;
        for _ in 0..RERUNS {
            match self.merge_in_tx(cx, kind, loser, survivor, choices).await {
                Err(error) if error.is_transient() => {}
                done => return done,
            }
        }
        self.merge_in_tx(cx, kind, loser, survivor, choices).await
    }

    async fn merge_in_tx(
        &self,
        cx: &Ctx,
        kind: EntityKind,
        loser: Uuid,
        survivor: Uuid,
        choices: &MergeChoices,
    ) -> Result<MergeDone, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))?;
        // The shared erasure lock, before any row lock: a running erasure
        // holds it exclusively (as `purge_source` does).
        if let Err(e) = sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
            .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
            .execute(&mut *tx)
            .await
        {
            let _ = tx.rollback().await;
            return Err(db_failure(&wrapt_db::DbError::from_sqlx(e)));
        }
        let request = MergeEntities {
            kind,
            loser,
            survivor,
            merge_record: Uuid::now_v7(),
            choices: json!({"directory": choices}),
        };
        let context = context(&tx, wrapt_directory_api::MODULE, true, true);
        let done: Result<MergeDone, DirectoryError> = call_with!(
            &mut tx,
            context,
            "SELECT directory_api_v1.merge($1, $2)",
            Json(&request)
        );
        ended(tx, done).await
    }

    async fn unmerge_in_tx(
        &self,
        cx: &Ctx,
        merge_record: Uuid,
    ) -> Result<UnmergeDone, DirectoryError> {
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))?;
        if let Err(e) = sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
            .bind(wrapt_directory_api::MERGE_ERASURE_LOCK)
            .execute(&mut *tx)
            .await
        {
            let _ = tx.rollback().await;
            return Err(db_failure(&wrapt_db::DbError::from_sqlx(e)));
        }
        let context = context(&tx, wrapt_directory_api::MODULE, true, true);
        let done: Result<UnmergeDone, DirectoryError> = call_with!(
            &mut tx,
            context,
            "SELECT directory_api_v1.unmerge($1, $2)",
            merge_record
        );
        ended(tx, done).await
    }
}

/// Commits what `done` did, or takes it back.
async fn ended<T>(tx: Tx, done: Result<T, DirectoryError>) -> Result<T, DirectoryError> {
    if done.is_ok() {
        tx.commit().await.map_err(|e| db_failure(&e))?;
    } else {
        let _ = tx.rollback().await;
    }
    done
}

/// How often a merge or an undo starts again when the database ended it for another transaction.
/// It holds its two records and then the ends of their relations; a plugin that states something
/// about one of each holds them in the order of their ids. The next run waits where it meets it.
const RERUNS: u32 = 4;

/// Refuses a write in an archived project (`Refused("project_archived")`).
pub(crate) async fn writable(
    projects: Option<&dyn ProjectDirectory>,
    cx: &Ctx,
    project: Uuid,
) -> Result<(), DirectoryError> {
    let Some(projects) = projects else {
        return Ok(());
    };
    if !cx.principal().projects.is_scoped() {
        return Ok(());
    }
    let found = projects
        .find(&project.to_string())
        .await
        .map_err(|_| DirectoryError::Unavailable)?;
    match found {
        Some(r) if r.project.status == ProjectStatus::Archived => {
            Err(DirectoryError::Refused("project_archived".to_owned()))
        }
        _ => Ok(()),
    }
}

fn db_failure(error: &wrapt_db::DbError) -> DirectoryError {
    crate::writes::db_error(error)
}

#[async_trait::async_trait]
impl DirectoryMerges for DirectoryMerger {
    async fn merge_person_with(
        &self,
        cx: &Ctx,
        loser: Uuid,
        survivor: Uuid,
        choices: &MergeChoices,
    ) -> Result<MergeDone, DirectoryError> {
        self.merge(cx, EntityKind::Person, loser, survivor, choices)
            .await
    }

    async fn merge_organization_with(
        &self,
        cx: &Ctx,
        loser: Uuid,
        survivor: Uuid,
        choices: &MergeChoices,
    ) -> Result<MergeDone, DirectoryError> {
        self.merge(cx, EntityKind::Organization, loser, survivor, choices)
            .await
    }

    async fn unmerge(&self, cx: &Ctx, merge_record: Uuid) -> Result<UnmergeDone, DirectoryError> {
        Self::admin_only(cx)?;
        // Who and what the record names, for the authorization (the record is read again under
        // its lock below).
        let mut tx = Tx::begin(&self.db, SCHEMA, cx)
            .await
            .map_err(|e| db_failure(&e))?;
        let found = sqlx::query_as::<_, (String, Uuid, Uuid)>(
            "SELECT entity, from_id, into_id FROM directory.merge_record WHERE id = $1",
        )
        .bind(merge_record)
        .fetch_optional(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        let (entity, from, into) = found
            .map_err(|e| db_failure(&wrapt_db::DbError::from_sqlx(e)))?
            .ok_or(DirectoryError::NotFound)?;
        let kind = match entity.as_str() {
            "person" => EntityKind::Person,
            "organization" => EntityKind::Organization,
            _ => return Err(DirectoryError::Internal("merge entity".to_owned())),
        };
        self.authorize(cx, kind, [from, into]).await?;
        for _ in 0..RERUNS {
            match self.unmerge_in_tx(cx, merge_record).await {
                Err(error) if error.is_transient() => {}
                done => return done,
            }
        }
        self.unmerge_in_tx(cx, merge_record).await
    }
}
