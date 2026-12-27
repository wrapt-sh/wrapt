//! Publishing a build to the stable `revenue_api` views (plan DT7c D13, ADR-0075 section 4).
//!
//! ClickHouse cannot replace two views atomically and Analytics reads them directly, so the views
//! never point at "the new build" by themselves. Each is a `UNION ALL` of one branch per build
//! database that is published or being published, and each branch answers only while the
//! publication pointer (`revenue_api.publication`, append-only) names its build. Publishing is:
//!
//! 1. apply the erasures that happened since the build started to its database (D9);
//! 2. replace both views with branches for {current, new}: the pointer still names the current
//!    build, so a failure between the two replacements is invisible;
//! 3. append the pointer row `(generation + 1, new build, ...)`: one insert switches both views;
//! 4. in one Postgres transaction mark the new build current and emit `revenue.build.published`:
//!    the API and the Analytics watermark read Postgres, so between 3 and 4 the watermark is older
//!    than the data (conservative, never ahead);
//! 5. replace the views with branches for {new, previous} and drop every other build database
//!    except the one in flight (at most three exist, REV-FR-07).
//!
//! Every step is safe to repeat. [`Publisher::reconcile`] (run by the build tick) finishes step 4
//! for a build in `publishing`, or moves the pointer back to the build Postgres marks current, so a
//! crash at any point converges to one build in both stores.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::{Ctx, Timestamp};
use wrapt_revenue_api::{BuildKind, BuildPublishedV1, RevenueError};

use crate::RevenueDeps;
use crate::events::emit;
use crate::pii::literal;
use crate::service::unavailable;

const FACTS: &str = include_str!("../sql/publish/facts.sql");
const FACTS_BRANCH: &str = include_str!("../sql/publish/facts_branch.sql");
const SUMMARY: &str = include_str!("../sql/publish/summary.sql");
const SUMMARY_BRANCH: &str = include_str!("../sql/publish/summary_branch.sql");

/// A place in the publish steps where a test can make the publisher fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishPoint {
    /// The facts view was replaced, the summary view was not.
    AfterFactsView,
    /// Both views were replaced, the pointer was not appended.
    AfterViews,
    /// The pointer row was appended, Postgres was not touched.
    AfterPointer,
    /// The Postgres transaction did its writes and is about to commit.
    BeforeCommit,
}

/// Fault injection for the publish steps; production code passes none.
#[async_trait]
pub trait PublishFaults: Send + Sync {
    /// Called at each [`PublishPoint`]; an error makes the publisher stop there.
    async fn at(&self, point: PublishPoint) -> Result<(), String>;
}

/// The build being published, as the publisher needs it.
#[derive(Debug, Clone)]
pub struct PublishTarget {
    /// Row id.
    pub id: Uuid,
    /// Build number.
    pub number: i64,
    /// The build database.
    pub database: String,
    /// Kind.
    pub kind: BuildKind,
    /// The cutoff of the raw inputs.
    pub data_through: Timestamp,
    /// When the build started (erasures since then are applied).
    pub started_at: Timestamp,
}

/// What a reconciliation found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reconciled {
    /// The pointer and Postgres name the same build.
    Consistent,
    /// Step 4 was finished for this build number.
    Completed(i64),
    /// The pointer was moved back to the build Postgres marks current.
    RolledBack(i64),
}

/// One build database that a view reads.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Branch {
    number: i64,
    database: String,
}

/// Runs the publish steps of D13.
#[derive(Clone)]
pub struct Publisher {
    deps: RevenueDeps,
    faults: Option<Arc<dyn PublishFaults>>,
}

fn ch_error(ch: &ClickHouse, error: &clickhouse::error::Error) -> RevenueError {
    unavailable(ch.map_error(error))
}

/// The SQL without its comment lines (they may mention placeholders).
pub(crate) fn code(text: &str) -> String {
    text.lines()
        .filter(|l| !l.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The `CREATE OR REPLACE VIEW` statement of one stable view over the given builds.
fn render_view(wrapper: &str, branch: &str, builds: &[Branch], dict: &str, api: &str) -> String {
    let branches = builds
        .iter()
        .map(|b| {
            code(branch)
                .replace("${build_number}", &b.number.to_string())
                .replace("${build}", &format!("`{}`", b.database))
                .replace("${revenue_dict}", dict)
                .replace("${revenue_api}", api)
        })
        .collect::<Vec<_>>()
        .join("\nUNION ALL\n");
    code(wrapper)
        .replace("${build_branches}", &branches)
        .replace("${revenue_api}", api)
}

fn millis(ts: Timestamp) -> String {
    ts.as_jiff().strftime("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

impl Publisher {
    /// A publisher over the module's handles.
    #[must_use]
    pub fn new(deps: RevenueDeps) -> Self {
        Self { deps, faults: None }
    }

    /// The same publisher failing at the given points.
    #[must_use]
    pub fn with_faults(mut self, faults: Arc<dyn PublishFaults>) -> Self {
        self.faults = Some(faults);
        self
    }

    fn cx(&self) -> Ctx {
        Ctx::system("revenue.publish", self.deps.clock.clone())
    }

    fn ch(&self) -> Result<&ClickHouse, RevenueError> {
        self.deps.clickhouse.as_ref().ok_or_else(|| {
            tracing::error!("revenue publish needs [clickhouse]");
            RevenueError::Unavailable
        })
    }

    fn db(ch: &ClickHouse, name: &str) -> String {
        ch.databases().get(name).unwrap_or(name).to_owned()
    }

    async fn fault(&self, point: PublishPoint) -> Result<(), RevenueError> {
        if let Some(faults) = &self.faults {
            faults.at(point).await.map_err(|message| {
                tracing::warn!(?point, message, "injected publish failure");
                RevenueError::Unavailable
            })?;
        }
        Ok(())
    }

    /// The target of build `number`.
    ///
    /// # Errors
    /// `NotFound` for an unknown number, `Unavailable` when the store fails.
    pub async fn target(&self, number: i64) -> Result<PublishTarget, RevenueError> {
        let service = crate::service(self.deps.clone());
        let mut tx = service.begin_w(&self.cx()).await?;
        let row = sqlx::query(
            "SELECT id, number, database, kind, data_through, COALESCE(started_at, created_at) FROM revenue.build WHERE number = $1",
        )
        .bind(number)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?
        .ok_or(RevenueError::NotFound)?;
        tx.rollback().await.map_err(unavailable)?;
        let kind: String = row.get(3);
        Ok(PublishTarget {
            id: row.get(0),
            number: row.get(1),
            database: row.get(2),
            kind: BuildKind::parse(&kind).ok_or_else(|| unavailable("build kind"))?,
            data_through: row
                .try_get::<Option<Timestamp>, _>(4)
                .map_err(unavailable)?
                .ok_or_else(|| unavailable("build without data_through"))?,
            started_at: row.get(5),
        })
    }

    async fn u64(ch: &ClickHouse, sql: &str) -> Result<u64, RevenueError> {
        ch.client()
            .query_raw(sql)
            .fetch_one::<u64>()
            .await
            .map_err(|e| ch_error(ch, &e))
    }

    async fn strings(ch: &ClickHouse, sql: &str) -> Result<Vec<String>, RevenueError> {
        ch.client()
            .query_raw(sql)
            .fetch_all::<String>()
            .await
            .map_err(|e| ch_error(ch, &e))
    }

    async fn exec(ch: &ClickHouse, sql: &str) -> Result<(), RevenueError> {
        ch.client()
            .query_raw(sql)
            .execute()
            .await
            .map_err(|e| ch_error(ch, &e))
    }

    async fn database_exists(ch: &ClickHouse, name: &str) -> Result<bool, RevenueError> {
        Ok(Self::u64(
            ch,
            &format!(
                "SELECT count() FROM system.databases WHERE name = {}",
                literal(name)
            ),
        )
        .await?
            == 1)
    }

    /// The pointer: the build it names (0 for none) and its generation.
    async fn pointer(ch: &ClickHouse, api: &str) -> Result<(i64, u64), RevenueError> {
        let build = Self::u64(
            ch,
            &format!("SELECT argMax(build, generation) FROM `{api}`.publication"),
        )
        .await?;
        let generation = Self::u64(
            ch,
            &format!("SELECT max(generation) FROM `{api}`.publication"),
        )
        .await?;
        Ok((i64::try_from(build).map_err(unavailable)?, generation))
    }

    async fn append_pointer(
        ch: &ClickHouse,
        api: &str,
        number: i64,
        database: &str,
        data_through: Timestamp,
        now: Timestamp,
    ) -> Result<(), RevenueError> {
        Self::exec(
            ch,
            &format!(
                "INSERT INTO `{api}`.publication (generation, build, build_db, data_through, published_at)
                 SELECT coalesce(max(generation), 0) + 1, {number}, {}, toDateTime64({}, 3, 'UTC'), toDateTime64({}, 3, 'UTC') FROM `{api}`.publication",
                literal(database),
                literal(&millis(data_through)),
                literal(&millis(now)),
            ),
        )
        .await
    }

    /// Replaces both stable views with branches for `builds` (those whose database exists).
    async fn replace_views(
        &self,
        ch: &ClickHouse,
        builds: &[Branch],
        faults: bool,
    ) -> Result<(), RevenueError> {
        let api = Self::db(ch, "revenue_api");
        let dict = Self::db(ch, "revenue_dict");
        let mut live = Vec::new();
        for b in builds {
            if Self::database_exists(ch, &b.database).await? {
                live.push(b.clone());
            }
        }
        if live.is_empty() {
            return Ok(());
        }
        Self::exec(ch, &render_view(FACTS, FACTS_BRANCH, &live, &dict, &api)).await?;
        if faults {
            self.fault(PublishPoint::AfterFactsView).await?;
        }
        Self::exec(
            ch,
            &render_view(SUMMARY, SUMMARY_BRANCH, &live, &dict, &api),
        )
        .await?;
        if faults {
            self.fault(PublishPoint::AfterViews).await?;
        }
        Ok(())
    }

    async fn current_build(&self) -> Result<Option<(PublishTarget, String)>, RevenueError> {
        let service = crate::service(self.deps.clone());
        let mut tx = service.begin_w(&self.cx()).await?;
        let number: Option<i64> =
            sqlx::query_scalar("SELECT number FROM revenue.build WHERE is_current")
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        match number {
            Some(n) => {
                let target = self.target(n).await?;
                let database = target.database.clone();
                Ok(Some((target, database)))
            }
            None => Ok(None),
        }
    }

    /// Publishes `target` (steps 1 to 5); every step is safe to repeat.
    ///
    /// # Errors
    /// `Unavailable` when a store fails or a fault fires.
    pub async fn publish(&self, target: &PublishTarget) -> Result<(), RevenueError> {
        let ch = self.ch()?;
        let api = Self::db(ch, "revenue_api");
        self.check_status(target).await?;
        // 1. Erasures since the build started.
        crate::apply_pending_erasures(&self.deps, &target.database, target.started_at)
            .await
            .map_err(|e| unavailable(format!("pending erasures: {e}")))?;
        // 2. Views over {current, new}; the pointer still names the current build.
        let mut builds = Vec::new();
        if let Some((current, database)) = self.current_build().await?
            && current.number != target.number
        {
            builds.push(Branch {
                number: current.number,
                database,
            });
        }
        builds.push(Branch {
            number: target.number,
            database: target.database.clone(),
        });
        self.replace_views(ch, &builds, true).await?;
        // 3. One insert switches both views.
        let (pointed, _) = Self::pointer(ch, &api).await?;
        if pointed != target.number {
            Self::append_pointer(
                ch,
                &api,
                target.number,
                &target.database,
                target.data_through,
                self.deps.clock.now(),
            )
            .await?;
        }
        self.fault(PublishPoint::AfterPointer).await?;
        // 4. Postgres.
        self.mark_current(target).await?;
        // 5. Cleanup; the build is published either way, so a failure here is logged, not raised.
        if let Err(error) = self.cleanup(ch, target).await {
            tracing::warn!(
                build = target.number,
                ?error,
                "revenue build cleanup failed; the next publish repeats it"
            );
        }
        Ok(())
    }

    async fn check_status(&self, target: &PublishTarget) -> Result<(), RevenueError> {
        let service = crate::service(self.deps.clone());
        let mut tx = service.begin_w(&self.cx()).await?;
        let status: String = sqlx::query_scalar("SELECT status FROM revenue.build WHERE id = $1")
            .bind(target.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        if matches!(status.as_str(), "publishing" | "published") {
            Ok(())
        } else {
            tracing::error!(
                build = target.number,
                status,
                "a build that is not publishing cannot be published"
            );
            Err(RevenueError::Unavailable)
        }
    }

    /// Step 4: the new build is current, the previous one is not, and the event is emitted.
    async fn mark_current(&self, target: &PublishTarget) -> Result<(), RevenueError> {
        let service = crate::service(self.deps.clone());
        let cx = self.cx();
        let mut tx = service.begin_w(&cx).await?;
        let row = sqlx::query(
            "SELECT is_current, kind, data_through, COALESCE(models_ok, 0), COALESCE(tests_passed, 0), COALESCE(tests_warned, 0)
             FROM revenue.build WHERE id = $1 FOR UPDATE",
        )
        .bind(target.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if row.get::<bool, _>(0) {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(());
        }
        sqlx::query("UPDATE revenue.build SET is_current = false WHERE is_current AND id <> $1")
            .bind(target.id)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        sqlx::query("UPDATE revenue.build SET status = 'published', is_current = true, finished_at = $2 WHERE id = $1")
            .bind(target.id)
            .bind(self.deps.clock.now())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        emit(
            &self.deps.events,
            &mut tx,
            "revenue.build.published",
            "build",
            &target.number.to_string(),
            target.id,
            &BuildPublishedV1 {
                build_id: target.id,
                number: target.number,
                kind: target.kind.as_str().to_owned(),
                data_through: target.data_through,
                models_ok: i32::try_from(row.get::<i64, _>(3)).unwrap_or(i32::MAX),
                tests_passed: i32::try_from(row.get::<i64, _>(4)).unwrap_or(i32::MAX),
                tests_warned: i32::try_from(row.get::<i64, _>(5)).unwrap_or(i32::MAX),
            },
        )
        .await?;
        self.fault(PublishPoint::BeforeCommit).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(())
    }

    /// Step 5.
    async fn cleanup(&self, ch: &ClickHouse, target: &PublishTarget) -> Result<(), RevenueError> {
        let service = crate::service(self.deps.clone());
        let mut tx = service.begin_w(&self.cx()).await?;
        let previous: Option<(i64, String)> = sqlx::query_as(
            "SELECT number, database FROM revenue.build WHERE status = 'published' AND number < $1 ORDER BY number DESC LIMIT 1",
        )
        .bind(target.number)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut builds = Vec::new();
        if let Some((number, database)) = &previous {
            builds.push(Branch {
                number: *number,
                database: database.clone(),
            });
        }
        builds.push(Branch {
            number: target.number,
            database: target.database.clone(),
        });
        self.replace_views(ch, &builds, false).await?;
        // List the databases first, then ask which builds are in flight: a build queued after the
        // listing cannot have its database in it.
        let stem = Self::db(ch, "revenue_raw");
        let stem = stem.strip_suffix("_raw").unwrap_or(&stem).to_owned();
        let existing = Self::strings(
            ch,
            &format!(
                "SELECT name FROM system.databases WHERE match(name, {}) ORDER BY name",
                literal(&format!("^{stem}_b[0-9]+$"))
            ),
        )
        .await?;
        let mut tx = service.begin_w(&self.cx()).await?;
        let in_flight: Vec<String> = sqlx::query_scalar(
            "SELECT database FROM revenue.build WHERE status IN ('queued', 'running', 'testing', 'publishing')",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut keep: BTreeSet<String> = in_flight.into_iter().collect();
        keep.insert(target.database.clone());
        if let Some((_, database)) = previous {
            keep.insert(database);
        }
        for name in existing.into_iter().filter(|n| !keep.contains(n)) {
            Self::exec(ch, &format!("DROP DATABASE IF EXISTS `{name}` SYNC")).await?;
        }
        Ok(())
    }

    /// Makes the ClickHouse pointer and Postgres agree again after a crash.
    ///
    /// # Errors
    /// `Unavailable` when a store fails.
    pub async fn reconcile(&self) -> Result<Reconciled, RevenueError> {
        let Some(ch) = self.deps.clickhouse.as_ref() else {
            return Ok(Reconciled::Consistent);
        };
        let api = Self::db(ch, "revenue_api");
        let (pointed, _) = Self::pointer(ch, &api).await?;
        let current = self.current_build().await?;
        let current_number = current.as_ref().map_or(0, |(t, _)| t.number);
        if pointed == current_number {
            return Ok(Reconciled::Consistent);
        }
        let service = crate::service(self.deps.clone());
        let mut tx = service.begin_w(&self.cx()).await?;
        let status: Option<String> =
            sqlx::query_scalar("SELECT status FROM revenue.build WHERE number = $1")
                .bind(pointed)
                .fetch_optional(&mut *tx)
                .await
                .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        if pointed > 0 && status.as_deref() == Some("publishing") {
            let target = self.target(pointed).await?;
            self.mark_current(&target).await?;
            if let Err(error) = self.cleanup(ch, &target).await {
                tracing::warn!(
                    build = pointed,
                    ?error,
                    "revenue build cleanup failed; the next publish repeats it"
                );
            }
            return Ok(Reconciled::Completed(pointed));
        }
        // The pointer names a build that is not (or no longer) the published one: move it back.
        match current {
            Some((target, database)) => {
                self.replace_views(
                    ch,
                    &[Branch {
                        number: target.number,
                        database: database.clone(),
                    }],
                    false,
                )
                .await?;
                Self::append_pointer(
                    ch,
                    &api,
                    target.number,
                    &database,
                    target.data_through,
                    self.deps.clock.now(),
                )
                .await?;
            }
            None => {
                Self::append_pointer(
                    ch,
                    &api,
                    0,
                    "",
                    Timestamp::from_jiff(jiff::Timestamp::UNIX_EPOCH),
                    self.deps.clock.now(),
                )
                .await?;
            }
        }
        Ok(Reconciled::RolledBack(current_number))
    }
}
