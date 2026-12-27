//! `GET /threads/branches`: branch names for the composer's *Branch from* picker
//! (threads-composer TC3).

use sqlx::{Postgres, QueryBuilder, Row};
use wrapt_core::{Ctx, principal::Role};
use wrapt_threads_api::{ThreadBranches, ThreadsError};

use super::{Service, is_agent, unavailable};
use crate::repo;

/// At most this many names together, bases first.
const MAX_NAMES: usize = 50;

fn escape_like(q: &str) -> String {
    q.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

impl Service {
    /// Each repository's base branch in the project and the branches of the project's threads
    /// the caller can read (newest first), filtered by `q`, at most 50 together. People only, as
    /// `/threads/runners`: an agent is refused, and a guest gets empty lists (`/threads/options`
    /// gives guests no projects or repositories).
    ///
    /// # Errors
    /// `403` for an agent or without a read of the project; `Unavailable`.
    pub(crate) async fn branches_for(
        &self,
        cx: &Ctx,
        project: Option<&str>,
        q: Option<&str>,
    ) -> Result<ThreadBranches, ThreadsError> {
        let principal = cx.principal();
        if is_agent(cx) {
            return Err(ThreadsError::Forbidden);
        }
        let key = project.map(str::trim).filter(|p| !p.is_empty());
        // A project the caller does not belong to is a `403` here (the plan's rule for this
        // route), whether or not it exists, so nothing leaks.
        let resolved = match self.project_for(principal, key, false).await {
            Err(ThreadsError::NotFound) => return Err(ThreadsError::Forbidden),
            other => other?,
        };
        if principal.role == Role::Guest {
            return Ok(ThreadBranches {
                bases: Vec::new(),
                branches: Vec::new(),
            });
        }
        let project_id = resolved.project.id.as_uuid();
        let needle = q
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_lowercase);
        let matches = |name: &str| {
            needle
                .as_deref()
                .is_none_or(|n| name.to_lowercase().contains(n))
        };

        // The bindings only: no GitHub call.
        let sys = Ctx::system("threads.branches", self.deps.clock.clone());
        let bindings = self
            .deps
            .bindings
            .list(&sys, resolved.project.id, Some("github_repo"))
            .await
            .map_err(unavailable)?;
        let mut bases: Vec<String> = Vec::new();
        for b in &bindings {
            let base = b
                .config
                .get("base_branch")
                .and_then(serde_json::Value::as_str)
                .filter(|v| super::create::valid_branch(v))
                .unwrap_or("main")
                .to_owned();
            if matches(&base) && !bases.contains(&base) {
                bases.push(base);
            }
        }
        bases.truncate(MAX_NAMES);

        let room = MAX_NAMES - bases.len();
        let mut branches = Vec::new();
        if room > 0 {
            let mut tx = self.begin(cx).await?;
            let mut sql = QueryBuilder::<Postgres>::new(
                "SELECT tr.branch FROM threads.thread_repo tr \
                 JOIN threads.thread t ON t.id = tr.thread_id \
                 WHERE t.deleted_at IS NULL AND t.platform_project_id = ",
            );
            sql.push_bind(project_id).push(" AND ");
            repo::push_visible(&mut sql, principal, "t")?;
            if let Some(n) = &needle {
                sql.push(" AND lower(tr.branch) LIKE ")
                    .push_bind(format!("%{}%", escape_like(n)))
                    .push(" ESCAPE '\\'");
            }
            if !bases.is_empty() {
                sql.push(" AND tr.branch <> ALL(")
                    .push_bind(bases.clone())
                    .push(")");
            }
            // UUIDv7 ids order by creation, and their text form sorts the same way.
            sql.push(" GROUP BY tr.branch ORDER BY max(t.id::text) DESC LIMIT ")
                .push_bind(i64::try_from(room).map_err(unavailable)?);
            let rows = sql.build().fetch_all(&mut *tx).await.map_err(unavailable)?;
            for row in rows {
                branches.push(row.try_get::<String, _>("branch").map_err(unavailable)?);
            }
        }
        Ok(ThreadBranches { bases, branches })
    }
}
