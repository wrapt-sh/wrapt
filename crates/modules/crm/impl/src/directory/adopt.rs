//! Adoption of the records the Directory created (ADR-0126 section 15, DR5b design D6).
//!
//! With the CRM off, a person another plugin creates (a Web form, a Campaigns request, a
//! meeting participant) is written by the Directory: `directory.*` rows and the legacy CRM base
//! rows with `origin = 'directory'` (the reverse dual-write). The CRM has not adopted such a
//! record: its reads hide it, its mirror, back-fill and drift checker leave it alone. When the
//! CRM runs, it adopts the record under today's intake rules: [`Service::adopt_directory_person`]
//! gives the legacy row the origin the CRM would have created it with, makes its address and
//! affiliation the CRM's own (so the mirror asserts `crm` and the `works_at` graph link exists)
//! and emits the `crm.*.updated` events DR5a's adoption emits.
//!
//! Two paths adopt, both idempotent (an adopted row is left as it is):
//! * the held consumer `crm.directory_adopt` of `directory.person.created` and
//!   `directory.organization.created`;
//! * the reconciler job `crm.directory_adopt_reconcile`, which pages the Directory's changed rows
//!   from a stored watermark. It does not depend on events, so a record whose event retention
//!   trimmed (`events.consumer_gap`) is adopted all the same. It runs on a schedule and right
//!   after the CRM is enabled ([`request_directory_adopt`]).
//!
//! A record that only a creation source made (ADR-0126 section 6) is not adopted: the CRM shows
//! what its own rules would have created. When one of them creates the record after all, the CRM
//! takes it over (`Service::create_person_tx`, `create_company_tx`).
//!
//! [`origin_for`] is the one place that maps a creating plugin and actor to an origin.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::Origin;
use wrapt_db::Tx;
use wrapt_directory_api::{Changed, DirectoryReads, EntityCreatedV1, Watermark};
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};

use crate::service::{Failure, Service, companies, unavailable};
use crate::{CrmDeps, LateCrm, SCHEMA, repo};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const ADOPT_CONSUMER: &str = "crm.directory_adopt";
/// The reconciler's job kind and schedule name.
pub const ADOPT_RECONCILE_KIND: &str = "crm.directory_adopt_reconcile";

const TYPES: &[&str] = &["directory.person.created", "directory.organization.created"];

/// Rows read from the Directory per batch.
const BATCH: usize = 200;
/// The row of `crm.directory_adopt_state` the reconciler keeps its watermark in.
const STATE: &str = "reconcile";
/// How far behind its watermark a run starts again: a transaction that began before the last
/// page and committed after it (its `updated_at` is its start time) is still seen.
const OVERLAP: Duration = Duration::from_secs(5 * 60);

/// The origin the CRM gives a record the Directory created for `source_plugin` (the plugin that
/// asserted it first) by `actor`: what the CRM's own path of that plugin would have used. Web
/// forms are `web_form`, Meetings `meeting`; the others (Campaigns' `ensure_person`, a plugin
/// without a CRM path) get what `ensure_person` gives the same actor: a loop run's `loop`,
/// else `manual`.
pub(crate) fn origin_for(source_plugin: &str, actor: Option<&Actor>) -> Origin {
    match source_plugin {
        "web-analytics" => Origin::WebForm,
        "meetings" => Origin::Meeting,
        _ => actor.map_or(Origin::Manual, companies::origin_of_actor),
    }
}

impl Service {
    /// Adopts a person the Directory created and the CRM has not adopted: the person with the
    /// origin, its address and its affiliations made the CRM's (the affiliation's graph link
    /// included). With `with_companies` the companies it works at are adopted first, as the web
    /// intake does (`adopt_hit`); a CRM path that adopts the company of its own resolution passes
    /// `false`. Returns whether it adopted; a person that is adopted, created by the CRM or
    /// unknown is left as it is.
    pub(crate) async fn adopt_directory_person(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        origin: Origin,
        with_companies: bool,
    ) -> Result<bool, Failure> {
        let current: Option<String> =
            sqlx::query_scalar("SELECT origin FROM crm.person WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?;
        if current.as_deref() != Some(repo::UNADOPTED_ORIGIN) {
            return Ok(false);
        }
        let affiliations: Vec<(Uuid, bool)> = sqlx::query_as(
            "SELECT company_id, is_current FROM crm.affiliation \
             WHERE person_id = $1 AND source = $2 ORDER BY company_id",
        )
        .bind(id)
        .bind(repo::UNADOPTED_ORIGIN)
        .fetch_all(&mut **tx)
        .await?;
        if with_companies {
            for (company, _) in &affiliations {
                self.adopt_company(tx, cx, *company, origin).await?;
            }
        }
        sqlx::query(
            "UPDATE crm.person_email SET source = 'manual' WHERE person_id = $1 AND source = $2",
        )
        .bind(id)
        .bind(repo::UNADOPTED_ORIGIN)
        .execute(&mut **tx)
        .await?;
        sqlx::query("UPDATE crm.affiliation SET source = $2 WHERE person_id = $1 AND source = $3")
            .bind(id)
            .bind(origin.as_str())
            .bind(repo::UNADOPTED_ORIGIN)
            .execute(&mut **tx)
            .await?;
        // The mirror inside the adoption asserts `crm` on the address and the relations.
        self.adopt_person(tx, cx, id, origin).await?;
        for (company, current) in affiliations {
            if current {
                self.sync_works_at(tx, id, company, true).await?;
            }
        }
        Ok(true)
    }

    /// Adopts a company the Directory created and the CRM has not adopted. Returns whether it
    /// adopted.
    pub(crate) async fn adopt_directory_company(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        origin: Origin,
    ) -> Result<bool, Failure> {
        let current: Option<String> =
            sqlx::query_scalar("SELECT origin FROM crm.company WHERE id = $1 FOR UPDATE")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await?;
        if current.as_deref() != Some(repo::UNADOPTED_ORIGIN) {
            return Ok(false);
        }
        sqlx::query(
            "UPDATE crm.company_domain SET source = $2 WHERE company_id = $1 AND source = $3",
        )
        .bind(id)
        .bind(origin.as_str())
        .bind(repo::UNADOPTED_ORIGIN)
        .execute(&mut **tx)
        .await?;
        self.adopt_company(tx, cx, id, origin).await?;
        Ok(true)
    }
}

// ----------------------------------------------------------------------------- the consumer

/// The `crm.directory_adopt` consumer over the late-bound CRM handles. The composition holds it
/// while the CRM (its owner) or the Directory is not enabled, so its cursor stays and it catches
/// up on enable.
#[must_use]
pub fn directory_adopt_consumer(late: LateCrm) -> ConsumerSpec {
    ConsumerSpec::new(
        ADOPT_CONSUMER,
        EventFilter::Types(TYPES.to_vec()),
        Arc::new(Adopt(late)),
    )
}

struct Adopt(LateCrm);

fn retryable<T>(_: T) -> HandlerError {
    HandlerError::retryable("the crm adoption of a directory record is unavailable")
}

impl EventHandler for Adopt {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the directory event version is unknown",
                ));
            }
            let created: EntityCreatedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the directory event has no source"))?;
            let deps = self
                .0
                .deps()
                .ok_or_else(|| HandlerError::retryable("the crm is not wired yet"))?;
            let service = Service::new(deps.clone());
            let origin = origin_for(&created.source_plugin, Some(&event.actor));
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx())
                .await
                .map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let made = service
                .source_made(&mut tx, &[event.subject.id])
                .await
                .map_err(retryable)?;
            if !made.is_empty() {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            if event.event_type == "directory.person.created" {
                service
                    .adopt_directory_person(&mut tx, cx.ctx(), event.subject.id, origin, true)
                    .await
                    .map_err(retryable)?;
            } else {
                service
                    .adopt_directory_company(&mut tx, cx.ctx(), event.subject.id, origin)
                    .await
                    .map_err(retryable)?;
            }
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}

// --------------------------------------------------------------------------- the reconciler

/// What a run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectoryAdoptProgress {
    /// Directory rows looked at.
    pub seen: u64,
    /// Records adopted by this run.
    pub adopted: u64,
}

/// Pages the Directory's changed people and organizations and adopts the unadopted ones. Cheap to
/// clone.
#[derive(Clone)]
pub struct CrmDirectoryAdopt {
    deps: CrmDeps,
    reads: Arc<dyn DirectoryReads>,
}

impl std::fmt::Debug for CrmDirectoryAdopt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrmDirectoryAdopt").finish_non_exhaustive()
    }
}

fn failed(error: impl std::fmt::Display) -> String {
    tracing::warn!(%error, "the crm directory adoption failed a batch");
    "the adoption of a batch of directory records failed".to_owned()
}

impl CrmDirectoryAdopt {
    /// A reconciler over the CRM's dependencies and the Directory's reads.
    #[must_use]
    pub const fn new(deps: CrmDeps, reads: Arc<dyn DirectoryReads>) -> Self {
        Self { deps, reads }
    }

    /// Reads the watermark, backed off by [`OVERLAP`].
    async fn watermark(&self, cx: &Ctx) -> Result<Option<Watermark>, String> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        let row = sqlx::query(
            "SELECT after_updated_at, after_id FROM crm.directory_adopt_state WHERE name = $1",
        )
        .bind(STATE)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        let _ = tx.rollback().await;
        let Some(row) = row else { return Ok(None) };
        let at: Option<wrapt_core::Timestamp> = row.try_get("after_updated_at").map_err(failed)?;
        Ok(at.and_then(|at| {
            at.as_jiff()
                .checked_sub(jiff::SignedDuration::try_from(OVERLAP).ok()?)
                .ok()
                .map(|t| Watermark {
                    updated_at: wrapt_core::Timestamp::from_jiff(t),
                    id: Uuid::nil(),
                })
        }))
    }

    /// Adopts every unadopted record the Directory changed since the stored watermark, `batch`
    /// rows per transaction (0 means [`BATCH`]), and stores the new watermark with each batch.
    ///
    /// # Errors
    /// A storage or Directory failure, to retry; the batches committed before it stay.
    pub async fn run(&self, cx: &Ctx, batch: usize) -> Result<DirectoryAdoptProgress, String> {
        let size = if batch == 0 { BATCH } else { batch };
        let limit = i64::try_from(size).map_err(failed)?;
        let mut progress = DirectoryAdoptProgress::default();
        let mut after = self.watermark(cx).await?;
        loop {
            let page = self
                .reads
                .changed_since(cx, after, limit)
                .await
                .map_err(failed)?;
            let Some(last) = page.last().map(Changed::watermark) else {
                return Ok(progress);
            };
            let adopted = self.adopt_page(cx, &page, last).await?;
            progress.seen += u64::try_from(page.len()).map_err(failed)?;
            progress.adopted += adopted;
            after = Some(last);
            if page.len() < size {
                return Ok(progress);
            }
        }
    }

    /// One transaction: adopts the unadopted records of `page` and stores `last` as the
    /// watermark. A fence set by a purge in progress stops the run.
    async fn adopt_page(&self, cx: &Ctx, page: &[Changed], last: Watermark) -> Result<u64, String> {
        let service = Service::new(self.deps.clone());
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        if crate::fence::is_set(&mut tx).await.map_err(failed)? {
            return Err("the crm purge fence is set".to_owned());
        }
        let people: Vec<Uuid> = page
            .iter()
            .filter_map(|c| match c {
                Changed::Person(p) => Some(p.row.id),
                Changed::Organization(_) => None,
            })
            .collect();
        let companies: Vec<Uuid> = page
            .iter()
            .filter_map(|c| match c {
                Changed::Organization(o) => Some(o.row.id),
                Changed::Person(_) => None,
            })
            .collect();
        let open_people: std::collections::HashSet<Uuid> =
            sqlx::query_scalar("SELECT id FROM crm.person WHERE id = ANY($1) AND origin = $2")
                .bind(&people)
                .bind(repo::UNADOPTED_ORIGIN)
                .fetch_all(&mut *tx)
                .await
                .map_err(failed)?
                .into_iter()
                .collect();
        let open_companies: std::collections::HashSet<Uuid> =
            sqlx::query_scalar("SELECT id FROM crm.company WHERE id = ANY($1) AND origin = $2")
                .bind(&companies)
                .bind(repo::UNADOPTED_ORIGIN)
                .fetch_all(&mut *tx)
                .await
                .map_err(failed)?
                .into_iter()
                .collect();
        let open: Vec<Uuid> = open_people.iter().chain(&open_companies).copied().collect();
        let made = service
            .source_made(&mut tx, &open)
            .await
            .map_err(|_| failed("source made"))?;
        let mut adopted = 0u64;
        for changed in page {
            let (id, sources, via, person) = match changed {
                Changed::Person(p)
                    if open_people.contains(&p.row.id) && !made.contains(&p.row.id) =>
                {
                    (p.row.id, &p.sources, &p.row.standard.created_via, true)
                }
                Changed::Organization(o)
                    if open_companies.contains(&o.row.id) && !made.contains(&o.row.id) =>
                {
                    (o.row.id, &o.sources, &o.row.standard.created_via, false)
                }
                _ => continue,
            };
            // The creating plugin is the first source that is not the CRM (a record the CRM
            // asserts is adopted already); the actor is the row's `created_via`.
            let source = sources
                .iter()
                .find(|s| *s != "crm")
                .map_or("", String::as_str);
            let actor: Option<Actor> = serde_json::from_value(via.clone()).ok();
            let origin = origin_for(source, actor.as_ref());
            let done = if person {
                service
                    .adopt_directory_person(&mut tx, cx, id, origin, true)
                    .await
            } else {
                service
                    .adopt_directory_company(&mut tx, cx, id, origin)
                    .await
            }
            .map_err(|_| failed("adopt"))?;
            adopted += u64::from(done);
        }
        sqlx::query(
            "INSERT INTO crm.directory_adopt_state (name, after_updated_at, after_id) \
             VALUES ($1, $2, $3) ON CONFLICT (name) DO UPDATE SET \
             after_updated_at = EXCLUDED.after_updated_at, after_id = EXCLUDED.after_id, \
             updated_at = now()",
        )
        .bind(STATE)
        .bind(last.updated_at)
        .bind(last.id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(adopted)
    }
}

struct Reconcile {
    job: CrmDirectoryAdopt,
}

impl JobHandler for Reconcile {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            if cx.cancelled().is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let system = Ctx::system(ADOPT_RECONCILE_KIND, self.job.deps.clock.clone());
            match self.job.run(&system, 0).await {
                Ok(p) => {
                    if p.adopted > 0 {
                        tracing::info!(adopted = p.adopted, "crm adopted directory records");
                    }
                    Ok(())
                }
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `crm.directory_adopt_reconcile` kind and its handler (idempotent; a retry continues from
/// the last committed watermark).
#[must_use]
pub fn directory_adopt_reconcile_job(
    deps: CrmDeps,
    reads: Arc<dyn DirectoryReads>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: ADOPT_RECONCILE_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Reconcile {
            job: CrmDirectoryAdopt::new(deps, reads),
        }),
    )
}

/// Every five minutes. A missed fire runs once, a running job is not doubled.
#[must_use]
pub fn directory_adopt_reconcile_schedule() -> StaticSchedule {
    StaticSchedule {
        name: ADOPT_RECONCILE_KIND,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind: ADOPT_RECONCILE_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// Asks for a reconciliation now: the composition calls it when the CRM is enabled, so records
/// created while it was off (and whose events retention may have trimmed) are adopted at once
/// instead of at the next scheduled run. The job stays held until the gate opens.
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_adopt(
    deps: &CrmDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let jobs = deps.jobs.get().ok_or("the jobs are not bound")?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(failed)?;
    jobs.enqueue(
        &mut tx,
        JobDraft::new(ADOPT_RECONCILE_KIND, &json!({})).unique_key(&format!("adopt:{started}")),
    )
    .await
    .map_err(|e| failed(unavailable(e)))?;
    tx.commit().await.map_err(failed)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use wrapt_core::Actor;
    use wrapt_core::id::UserId;
    use wrapt_core::principal::SYSTEM_USER_ID;

    use super::origin_for;
    use wrapt_crm_api::Origin;

    fn system() -> Actor {
        Actor::System {
            user_id: SYSTEM_USER_ID,
            component: "test".to_owned(),
        }
    }

    #[test]
    fn the_creating_plugin_decides_the_origin() {
        assert_eq!(
            origin_for("web-analytics", Some(&system())),
            Origin::WebForm
        );
        assert_eq!(origin_for("meetings", Some(&system())), Origin::Meeting);
    }

    #[test]
    fn other_plugins_get_what_the_crm_gives_the_same_actor() {
        let user = Actor::User {
            user_id: UserId::from_uuid(uuid::Uuid::now_v7()),
        };
        assert_eq!(origin_for("campaigns", Some(&user)), Origin::Manual);
        assert_eq!(origin_for("campaigns", None), Origin::Manual);
    }
}
