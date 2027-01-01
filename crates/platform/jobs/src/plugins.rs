//! The jobs of plugins that are programs of their own.
//!
//! Such a plugin runs its own workers, so its job kinds have no handler here. The server knows
//! them from the plugin's description: it writes the plugin's queues and schedules, fires the
//! schedules, returns the jobs of a program that died to the queue, and removes everything when
//! the plugin is purged.

use std::sync::PoisonError;

use wrapt_core::Ctx;
use wrapt_db::{Db, DbError, RetryPolicy, Tx, retry_tx};

use crate::SCHEMA;
use crate::error::JobsError;
use crate::module_schedules::ModuleSchedule;
use crate::registry::Jobs;

/// A job kind that a plugin's own workers run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginKind {
    /// The kind, `<module>.<verb>`.
    pub kind: String,
    /// The queue it waits in.
    pub queue: String,
    /// How many attempts a job may use.
    pub max_attempts: u32,
    /// Whether its schedules fire now: the plugin is on, or the kind also runs while it is off.
    pub fires: bool,
}

/// What the jobs of a plugin need in the database.
#[derive(Debug, Clone, Default)]
pub struct PluginWork {
    /// Its queues: the name and how many jobs run at once.
    pub queues: Vec<(String, u32)>,
    /// Its schedules. `owner_ref` is the plugin; any other schedule it owned before goes.
    pub schedules: Vec<ModuleSchedule>,
}

impl Jobs {
    /// Replaces the job kinds of all plugins that run their own workers.
    pub fn set_plugin_kinds(&self, kinds: Vec<PluginKind>) {
        *self
            .registry
            .plugin_kinds
            .write()
            .unwrap_or_else(PoisonError::into_inner) =
            kinds.into_iter().map(|k| (k.kind.clone(), k)).collect();
    }

    pub(crate) fn plugin_kind(&self, kind: &str) -> Option<PluginKind> {
        self.registry
            .plugin_kinds
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(kind)
            .cloned()
    }

    /// Writes the queues and schedules of a plugin and removes the schedules it no longer has.
    ///
    /// # Errors
    /// [`JobsError::Invalid`] for a bad pattern, a name that belongs to somebody else or a queue
    /// of the server; a database error.
    pub async fn sync_plugin(
        &self,
        db: &Db,
        cx: &Ctx,
        plugin: &str,
        work: &PluginWork,
    ) -> Result<(), JobsError> {
        if let Some((name, _)) = work
            .queues
            .iter()
            .find(|(name, _)| self.registry.queues.contains_key(name.as_str()))
        {
            return Err(JobsError::Invalid(format!(
                "the queue `{name}` belongs to the server"
            )));
        }
        let jobs = self.clone();
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let (jobs, plugin, work) = (jobs.clone(), plugin.to_owned(), work.clone());
            Box::pin(async move {
                let now = jobs.clock.now();
                for (name, max) in &work.queues {
                    sqlx::query(
                        "INSERT INTO jobs.queue (name, max_concurrency, paused, updated_at) \
                         VALUES ($1, $2, false, $3) ON CONFLICT (name) DO UPDATE \
                         SET max_concurrency = EXCLUDED.max_concurrency, \
                             updated_at = EXCLUDED.updated_at \
                         WHERE jobs.queue.max_concurrency <> EXCLUDED.max_concurrency",
                    )
                    .bind(name)
                    .bind(i64::from(*max))
                    .bind(now)
                    .execute(&mut **tx)
                    .await
                    .map_err(DbError::from_sqlx)?;
                }
                for schedule in &work.schedules {
                    let owner: Option<Option<String>> =
                        sqlx::query_scalar("SELECT owner_ref FROM jobs.schedule WHERE name = $1")
                            .bind(&schedule.name)
                            .fetch_optional(&mut **tx)
                            .await
                            .map_err(DbError::from_sqlx)?;
                    if owner.is_some_and(|o| o.as_deref() != Some(plugin.as_str())) {
                        return Err(JobsError::Invalid(format!(
                            "the schedule `{}` belongs to somebody else",
                            schedule.name
                        )));
                    }
                    jobs.upsert_in(tx, schedule).await?;
                }
                let names: Vec<&str> = work.schedules.iter().map(|s| s.name.as_str()).collect();
                sqlx::query(
                    "DELETE FROM jobs.schedule WHERE source = 'dynamic' AND owner_ref = $1 \
                       AND name <> ALL($2)",
                )
                .bind(&plugin)
                .bind(names)
                .execute(&mut **tx)
                .await
                .map_err(DbError::from_sqlx)?;
                Ok::<_, JobsError>(())
            })
        })
        .await
    }

    /// The queues of the plugins, and whether each is paused.
    ///
    /// # Errors
    /// A database error.
    pub async fn plugin_queues(&self, db: &Db, cx: &Ctx) -> Result<Vec<(String, bool)>, JobsError> {
        let own: Vec<&str> = self.registry.queues.keys().copied().collect();
        let mut tx = Tx::begin(db, SCHEMA, cx).await?;
        let queues = sqlx::query_as(
            "SELECT name, paused FROM jobs.queue WHERE name <> ALL($1) ORDER BY name",
        )
        .bind(own)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(queues)
    }

    /// Stops or starts the claims of the plugins' own workers from `queue`; running jobs finish.
    ///
    /// # Errors
    /// [`JobsError::UnknownQueue`] for a queue of the server or none; a database error.
    pub async fn hold_plugin_queue(
        &self,
        db: &Db,
        cx: &Ctx,
        queue: &str,
        held: bool,
    ) -> Result<(), JobsError> {
        let (jobs, queue) = (self.clone(), queue.to_owned());
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let (jobs, queue) = (jobs.clone(), queue.clone());
            Box::pin(async move {
                let found = !jobs.registry.queues.contains_key(queue.as_str())
                    && sqlx::query(
                        "UPDATE jobs.queue SET paused = $2, updated_at = $3 WHERE name = $1",
                    )
                    .bind(&queue)
                    .bind(held)
                    .bind(jobs.clock.now())
                    .execute(&mut **tx)
                    .await
                    .map_err(DbError::from_sqlx)?
                    .rows_affected()
                        > 0;
                if !found {
                    return Err(JobsError::UnknownQueue(queue));
                }
                if !held {
                    jobs.notifier.notify_after_commit(tx, &queue);
                }
                Ok(())
            })
        })
        .await
    }

    /// Whether a job of one of `kinds` is due or runs.
    ///
    /// # Errors
    /// A database error.
    pub async fn plugin_work_waits(
        &self,
        db: &Db,
        cx: &Ctx,
        kinds: &[String],
    ) -> Result<bool, JobsError> {
        if kinds.is_empty() {
            return Ok(false);
        }
        let now = self.clock.now();
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let kinds = kinds.to_vec();
            Box::pin(async move {
                let waits: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM jobs.job WHERE kind = ANY($1) \
                       AND (state = 'running' \
                            OR (state IN ('available', 'retryable') AND run_at <= $2)))",
                )
                .bind(kinds)
                .bind(now)
                .fetch_one(&mut **tx)
                .await
                .map_err(DbError::from_sqlx)?;
                Ok::<_, JobsError>(waits)
            })
        })
        .await
    }

    /// Removes the schedules, the jobs and the queues of a purged plugin, whatever their state:
    /// its program does not run any more. `module` is the first part of its job kinds.
    /// Idempotent.
    ///
    /// # Errors
    /// A database error.
    pub async fn purge_plugin(
        &self,
        db: &Db,
        cx: &Ctx,
        plugin: &str,
        module: &str,
        queues: &[String],
    ) -> Result<(), JobsError> {
        if module.is_empty() {
            return Err(JobsError::Invalid("the module is empty".to_owned()));
        }
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let (plugin, own) = (plugin.to_owned(), format!("{module}."));
            let queues = queues.to_vec();
            Box::pin(async move {
                for statement in [
                    "DELETE FROM jobs.schedule WHERE owner_ref = $1 AND starts_with(kind, $2)",
                    "DELETE FROM jobs.job WHERE starts_with(kind, $2) AND $1 <> ''",
                    "DELETE FROM jobs.singleton WHERE starts_with(name, $2) AND $1 <> ''",
                ] {
                    sqlx::query(statement)
                        .bind(&plugin)
                        .bind(&own)
                        .execute(&mut **tx)
                        .await
                        .map_err(DbError::from_sqlx)?;
                }
                sqlx::query(
                    "DELETE FROM jobs.queue q WHERE q.name = ANY($1) \
                       AND NOT EXISTS (SELECT 1 FROM jobs.job j WHERE j.queue = q.name)",
                )
                .bind(queues)
                .execute(&mut **tx)
                .await
                .map_err(DbError::from_sqlx)?;
                Ok::<_, JobsError>(())
            })
        })
        .await
    }
}
