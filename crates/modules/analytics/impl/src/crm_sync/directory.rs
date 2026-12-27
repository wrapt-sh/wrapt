//! `analytics.directory_sync` (DR4 task 6, ADR-0126 section 14): copies the Directory's base rows
//! ([`DirectoryExports`]) into the ClickHouse `dim` tables Analytics joins against, and takes
//! those tables over from `analytics.crm_sync`.
//!
//! **Takeover.** Until the Directory sync completes its first run, the CRM sync writes all seven
//! tables as it always did. The first run of the Directory sync happens only when the Directory
//! serves reads ([`DirectoryServes`]: the plugin is enabled and its back-fill and drift checks
//! say it is ready); it is a full run over every base table, and its completion writes the
//! cursor row `directory_sync`, which is the takeover. From then on:
//!
//! * the Directory sync owns `company_domains`, `company_domains_by_project`, `account_company`,
//!   `company_redirects`, `person_email` and `directory_companies`, runs whenever the Directory
//!   plugin is enabled (the CRM may be off) and reconciles on its full runs like the CRM sync
//!   did (keys it no longer exports are tombstoned);
//! * the CRM sync writes only `crm_company_facets` (owner and relationship) and the
//!   firmographics, and is held while the CRM is off, so the facets are never reconciled as
//!   empty because a page is empty;
//! * `crm_companies` stays a table with today's columns (a previous binary still inserts into it
//!   and reads it, ADR-0003): both syncs write it again for the companies they touched as the
//!   base joined with the facets, with today's defaults (no owner, relationship empty) for a
//!   company without a facet. A full run writes every company.
//!
//! The takeover run first copies the owner and relationship the CRM sync wrote into
//! `crm_companies` into the facets, so nothing the CRM knew is lost before its next run.
//!
//! Both syncs and both cleanups serialise on the same `analytics.crm_sync_claim` row.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_directory_api::{DirectoryDimensionsPurge, DirectoryError, DirectoryExports, ExportPage};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

use super::{
    AccountRow, CHUNK, CLAIM_WAIT, CrmSyncProbe, CrmSyncReport, DomainByProjectRow, DomainRow,
    ErasedKeys, OVERLAP_MINUTES, PAGE, PersonRow, RedirectDimRow, Table, WARNED_PEPPER, claim,
    crm_error, delete_tombstoned_person_keys, erased_keys, flag, gate, insert_rows, micros,
    properties_by_namespace, taken_over, tombstone_absent,
};
use crate::identity::job::{read_cursor, write_cursor};
use crate::identity::push::Fixed64;
use crate::service::{AnalyticsDeps, unavailable};
use crate::{ENABLED, SCHEMA};

/// The kind of the job.
pub const DIRECTORY_SYNC_KIND: &str = "analytics.directory_sync";
/// The name of the six-hourly full run's schedule.
pub const DIRECTORY_SYNC_FULL_SCHEDULE: &str = "analytics.directory_sync_full";
/// The `analytics.job_cursor` row that holds the cursor; a cursor in it is the takeover.
pub const DIRECTORY_SYNC_CURSOR: &str = "directory_sync";

#[derive(Debug, clickhouse::Row, Serialize)]
struct BaseCompanyRow {
    #[serde(with = "super::uuid_col")]
    company_id: Uuid,
    company_key: String,
    name: String,
    status: String,
    version: u64,
    is_deleted: u8,
}

/// Whether the Directory serves reads now (the composition root binds `DirectoryGate`).
pub trait DirectoryServes: Send + Sync {
    /// `true` when the Directory plugin is enabled and ready.
    fn serves<'a>(&'a self, cx: &'a Ctx) -> BoxFuture<'a, bool>;
}

/// The arguments of a run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectorySyncArgs {
    /// Export everything and tombstone what the Directory no longer holds.
    #[serde(default)]
    pub full: bool,
    /// Only these tables (`company_domains`, `company_domains_by_project`, `account_company`,
    /// `company_redirects`, `directory_companies`, `person_email`); all when absent. Only
    /// meaningful after the takeover.
    #[serde(default)]
    pub tables: Option<Vec<String>>,
}

/// What the Directory sync needs.
#[derive(Clone)]
pub struct DirectorySyncDeps {
    /// The shared analytics handles.
    pub base: AnalyticsDeps,
    /// The Directory's exports; `None` leaves the job idle.
    pub directory: Option<Arc<dyn DirectoryExports>>,
    /// Whether the Directory serves; `None` never starts the takeover.
    pub serves: Option<Arc<dyn DirectoryServes>>,
    /// `[analytics] email_pepper`; unset: no person keys.
    pub email_pepper: Option<Vec<u8>>,
}

impl std::fmt::Debug for DirectorySyncDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectorySyncDeps").finish_non_exhaustive()
    }
}

static WARNED_IDLE: AtomicBool = AtomicBool::new(false);

fn idle(why: &'static str) -> CrmSyncReport {
    if !WARNED_IDLE.swap(true, Ordering::Relaxed) {
        tracing::warn!("the Directory sync does nothing: {why}");
    }
    CrmSyncReport {
        skipped: Some(why),
        ..CrmSyncReport::default()
    }
}

fn selected(args: &DirectorySyncArgs) -> Result<BTreeSet<Table>, AnalyticsError> {
    let Some(names) = &args.tables else {
        return Ok(Table::DIRECTORY_SIDE.into_iter().collect());
    };
    names
        .iter()
        .map(|n| {
            Table::DIRECTORY_SIDE
                .into_iter()
                .find(|t| t.name() == n)
                .ok_or_else(|| unavailable(format!("unknown Directory sync table `{n}`")))
        })
        .collect()
}

// -- crm_companies as the base joined with the facets ---------------------------------------------

/// `INSERT INTO crm_companies` for the base companies matching `filter` (a `WHERE` clause over
/// `company_id`, or empty for all), joined with the live facets. The newest row of each key
/// decides (`argMax`, which also sees tombstones; a Nullable column goes through `tuple`, because a bare
/// `argMax` skips NULLs and would bring back a cleared owner). The version is the run's, raised above every
/// version already in the table so the new row always wins.
fn materialise_sql(dim: &str, version: u64, filter: &str) -> String {
    format!(
        "INSERT INTO `{dim}`.crm_companies
         SELECT b.company_id, b.k, b.n, b.st,
                if(f.live = 1, f.o, NULL), if(f.live = 1, f.r, ''),
                greatest(toUInt64({version}),
                         (SELECT ifNull(max(version), toUInt64(0)) + 1 FROM `{dim}`.crm_companies)),
                b.d
           FROM (SELECT company_id, argMax(company_key, version) AS k, argMax(name, version) AS n,
                        argMax(status, version) AS st, argMax(is_deleted, version) AS d
                   FROM `{dim}`.directory_companies {filter} GROUP BY company_id) AS b
           LEFT JOIN (SELECT company_id, argMax(tuple(owner_id), version).1 AS o,
                             argMax(relationship, version) AS r,
                             toUInt8(argMax(is_deleted, version) = 0) AS live
                        FROM `{dim}`.crm_company_facets {filter} GROUP BY company_id) AS f
             ON f.company_id = b.company_id"
    )
}

/// Tombstones the live `crm_companies` rows whose company is not in the base at all (a legacy
/// row of a company hard-deleted before the takeover has neither a base row nor a tombstone).
fn tombstone_stale_sql(dim: &str, version: u64) -> String {
    format!(
        "INSERT INTO `{dim}`.crm_companies
         SELECT company_id, company_key, name, status, NULL, relationship,
                greatest(toUInt64({version}),
                         (SELECT ifNull(max(version), toUInt64(0)) + 1 FROM `{dim}`.crm_companies)),
                1
           FROM `{dim}`.crm_companies FINAL
          WHERE is_deleted = 0
            AND company_id NOT IN (SELECT company_id FROM `{dim}`.directory_companies)"
    )
}

/// Writes every company of the base again into `crm_companies`, and tombstones the rows the base
/// does not have.
pub(crate) async fn rematerialise_all(
    ch: &ClickHouse,
    dim: &str,
    version: u64,
) -> Result<(), AnalyticsError> {
    ch.execute(&materialise_sql(dim, version, ""))
        .await
        .map_err(unavailable)?;
    ch.execute(&tombstone_stale_sql(dim, version))
        .await
        .map_err(unavailable)
}

/// Writes the base companies `ids` again into `crm_companies`.
pub(crate) async fn rematerialise_ids(
    ch: &ClickHouse,
    dim: &str,
    version: u64,
    ids: &[Uuid],
) -> Result<(), AnalyticsError> {
    for chunk in ids.chunks(CHUNK) {
        let list = chunk
            .iter()
            .map(|id| format!("toUUID('{}')", id.hyphenated()))
            .collect::<Vec<_>>()
            .join(",");
        ch.execute(&materialise_sql(
            dim,
            version,
            &format!("WHERE company_id IN ({list})"),
        ))
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

/// The takeover run's first step: the owner and relationship the CRM sync wrote into
/// `crm_companies` become facets (a company without either has no facet row, which reads the
/// same).
async fn seed_facets(ch: &ClickHouse, dim: &str, version: u64) -> Result<(), AnalyticsError> {
    ch.execute(&format!(
        "INSERT INTO `{dim}`.crm_company_facets
         SELECT company_id, owner_id, relationship, toUInt64({version}), toUInt8(0)
           FROM `{dim}`.crm_companies FINAL
          WHERE is_deleted = 0 AND (owner_id IS NOT NULL OR relationship != '')"
    ))
    .await
    .map_err(unavailable)
}

// -- the run ------------------------------------------------------------------------------------

struct Start {
    taken: bool,
    cursor: Option<Timestamp>,
    seen: Option<Timestamp>,
    erased: ErasedKeys,
    properties: BTreeMap<String, Vec<u16>>,
}

async fn start_tx(
    deps: &DirectorySyncDeps,
    cx: &Ctx,
    s: &claim::Session,
    tables: &BTreeSet<Table>,
) -> Result<Start, AnalyticsError> {
    // fence-ok: the claim transaction checked the fence; this one only reads and marks the claim.
    let mut tx = Tx::begin(&deps.base.db, SCHEMA, cx)
        .await
        .map_err(unavailable)?;
    let read = async {
        let seen: Option<Option<Timestamp>> = sqlx::query_scalar(
            "UPDATE analytics.crm_sync_claim
                SET cursor_seen = (SELECT updated_at FROM analytics.job_cursor WHERE job = $2)
              WHERE holder = $1 RETURNING cursor_seen",
        )
        .bind(s.holder)
        .bind(super::CRM_SYNC_CURSOR)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let Some(seen) = seen else {
            tracing::error!("the Directory sync claim is gone");
            return Err(AnalyticsError::Internal);
        };
        let cursor = read_cursor(&mut tx, DIRECTORY_SYNC_CURSOR).await?;
        let taken = taken_over(&mut tx).await?;
        let erased = erased_keys(&mut tx).await?;
        let properties = if tables.contains(&Table::AccountCompany) {
            properties_by_namespace(&mut tx).await?
        } else {
            BTreeMap::new()
        };
        Ok(Start {
            taken,
            cursor,
            seen,
            erased,
            properties,
        })
    }
    .await;
    match read {
        Ok(start) => {
            tx.commit().await.map_err(unavailable)?;
            Ok(start)
        }
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

/// One run.
///
/// # Errors
/// A store, ClickHouse or Directory failure; the cursor stays.
pub async fn run_directory_sync(
    deps: &DirectorySyncDeps,
    cx: &Ctx,
    args: &DirectorySyncArgs,
) -> Result<CrmSyncReport, AnalyticsError> {
    run_directory_sync_with(deps, cx, args, &CrmSyncProbe::default()).await
}

/// [`run_directory_sync`] with the test seam.
///
/// # Errors
/// As [`run_directory_sync`].
#[doc(hidden)]
#[allow(clippy::too_many_lines)]
pub async fn run_directory_sync_with(
    deps: &DirectorySyncDeps,
    cx: &Ctx,
    args: &DirectorySyncArgs,
    probe: &CrmSyncProbe,
) -> Result<CrmSyncReport, AnalyticsError> {
    crate::fence::check(&deps.base.db, cx).await?;
    let base = &deps.base;
    if !base.settings.is_on(&ENABLED, cx.principal()) {
        return Ok(idle("analytics is turned off"));
    }
    let Some(ch) = &base.clickhouse else {
        return Ok(idle("no ClickHouse is configured"));
    };
    let Some(directory) = &deps.directory else {
        return Ok(idle("the Directory exports are not wired"));
    };
    let Some(dim) = ch.databases().get("dim").map(str::to_owned) else {
        return Ok(idle("no dim database is registered"));
    };
    let requested = selected(args)?;
    if deps.email_pepper.as_ref().is_none_or(Vec::is_empty)
        && requested.contains(&Table::PersonEmail)
        && !WARNED_PEPPER.swap(true, Ordering::Relaxed)
    {
        tracing::warn!(
            "[analytics] email_pepper is not set: the Directory sync writes no dim.person_email rows"
        );
    }

    let timing = probe.timing.unwrap_or_default();
    let claimed = claim::claim(
        &base.db,
        cx,
        claim::Kind::Run,
        timing,
        probe.claim_wait.unwrap_or(CLAIM_WAIT),
    )
    .await?;
    let session = claim::Session::start(&base.db, cx, ch, dim.clone(), &claimed, timing);
    let mut held = claim::Held::new(session, !probe.no_release_on_drop, claimed.taken.is_some());
    if let Some(taken) = claimed.taken {
        let s = held.session();
        if !s.settle_old(taken.old).await? {
            return Err(claim::busy());
        }
        held.old_settled();
        gate(&probe.in_repair, claimed.holder).await;
        held.session().repair(taken.cursor_seen).await?;
    }
    let s = held.session();
    let Start {
        taken,
        cursor,
        seen,
        erased,
        properties,
    } = start_tx(deps, cx, s, &requested).await?;
    s.set_seen(seen);
    // The takeover starts only when the Directory serves, and only as a full run of everything.
    if !taken {
        let serving = match &deps.serves {
            Some(serves) => serves.serves(cx).await,
            None => false,
        };
        if !serving || args.tables.is_some() {
            if !s.delete_row().await? {
                tracing::error!("the Directory sync claim was taken over before it finished");
                return Err(AnalyticsError::Internal);
            }
            held.done();
            return Ok(idle("the Directory does not serve yet"));
        }
    }
    gate(&probe.after_claim, claimed.holder).await;
    let first = !taken;
    let full = args.full || first;
    let tables: BTreeSet<Table> = if first {
        Table::DIRECTORY_SIDE.into_iter().collect()
    } else {
        requested
    };

    let started = cx.now();
    let version = micros(started);
    let since = if full {
        None
    } else {
        cursor.map(|c| {
            Timestamp::from_jiff(
                c.as_jiff()
                    .checked_add(jiff::SignedDuration::from_mins(-OVERLAP_MINUTES))
                    .unwrap_or(c.as_jiff()),
            )
        })
    };
    let mut report = CrmSyncReport {
        version,
        ..CrmSyncReport::default()
    };
    let first_insert = AtomicBool::new(true);
    let work = async {
        let ch = &s.ch;
        let dim = dim.as_str();
        let mut changed: Vec<Uuid> = Vec::new();
        for table in &tables {
            let written = match table {
                Table::CompanyDomains => {
                    drain!(
                        directory,
                        company_domains,
                        since,
                        s,
                        probe,
                        first_insert,
                        |rows| {
                            let out: Vec<DomainRow> = rows
                                .into_iter()
                                .map(|r| DomainRow {
                                    domain: r.domain,
                                    company_id: r.company_id,
                                    company_key: r.company_key,
                                    version,
                                    is_deleted: flag(r.removed),
                                })
                                .collect();
                            insert_rows(ch, dim, table.name(), &out).await?;
                            out.len() as u64
                        }
                    )
                }
                Table::CompanyDomainsByProject => {
                    drain!(
                        directory,
                        company_domains_by_project,
                        since,
                        s,
                        probe,
                        first_insert,
                        |rows| {
                            // A company without a project is in the first project (ADR-0112).
                            let out: Vec<DomainByProjectRow> = rows
                                .into_iter()
                                .map(|r| DomainByProjectRow {
                                    project_id: r.project_id.unwrap_or(DEFAULT_PROJECT_ID),
                                    domain: r.domain,
                                    company_id: r.company_id,
                                    company_key: r.company_key,
                                    version,
                                    is_deleted: flag(r.removed),
                                })
                                .collect();
                            insert_rows(ch, dim, table.name(), &out).await?;
                            out.len() as u64
                        }
                    )
                }
                Table::AccountCompany => {
                    drain!(
                        directory,
                        account_companies,
                        since,
                        s,
                        probe,
                        first_insert,
                        |rows| {
                            let mut out: Vec<AccountRow> = Vec::new();
                            for r in rows {
                                for property in properties.get(&r.namespace).into_iter().flatten() {
                                    out.push(AccountRow {
                                        property_id: *property,
                                        namespace: r.namespace.clone(),
                                        account_id: r.account_id.clone(),
                                        company_id: r.company_id,
                                        company_key: r.company_key.clone(),
                                        version,
                                        is_deleted: flag(r.removed),
                                    });
                                }
                            }
                            insert_rows(ch, dim, table.name(), &out).await?;
                            out.len() as u64
                        }
                    )
                }
                Table::CompanyRedirects => {
                    drain!(
                        directory,
                        company_redirects,
                        since,
                        s,
                        probe,
                        first_insert,
                        |rows| {
                            let out: Vec<RedirectDimRow> = rows
                                .into_iter()
                                .map(|r| RedirectDimRow {
                                    from_id: r.from_id,
                                    from_key: r.from_key,
                                    to_id: r.to_id,
                                    to_key: r.to_key,
                                    version,
                                    is_deleted: 0,
                                })
                                .collect();
                            insert_rows(ch, dim, table.name(), &out).await?;
                            out.len() as u64
                        }
                    )
                }
                Table::DirectoryCompanies => {
                    drain!(
                        directory,
                        companies,
                        since,
                        s,
                        probe,
                        first_insert,
                        |rows| {
                            changed.extend(rows.iter().map(|r| r.id));
                            let out: Vec<BaseCompanyRow> = rows
                                .into_iter()
                                .map(|r| BaseCompanyRow {
                                    company_id: r.id,
                                    company_key: r.key,
                                    name: r.name,
                                    status: r.status.as_str().to_owned(),
                                    version,
                                    is_deleted: flag(r.removed),
                                })
                                .collect();
                            insert_rows(ch, dim, table.name(), &out).await?;
                            out.len() as u64
                        }
                    )
                }
                Table::PersonEmail => {
                    let mut skipped = 0u64;
                    let written = drain!(
                        directory,
                        person_email_keys,
                        since,
                        s,
                        probe,
                        first_insert,
                        |rows| {
                            let mut out: Vec<PersonRow> = Vec::new();
                            for r in rows {
                                if erased.hmacs.contains(&r.email_hmac)
                                    || erased.persons.contains(&r.person_key)
                                {
                                    skipped += 1;
                                    continue;
                                }
                                out.push(PersonRow {
                                    email_hmac: Fixed64::from_hex(&r.email_hmac),
                                    person_id: r.person_id,
                                    person_key: r.person_key,
                                    version,
                                    is_deleted: flag(r.removed),
                                });
                            }
                            insert_rows(ch, dim, table.name(), &out).await?;
                            out.len() as u64
                        }
                    );
                    report.erased_skipped += skipped;
                    written
                }
                // Not Directory tables.
                Table::CrmCompanies | Table::Firmographics | Table::CompanyFacets => 0,
            };
            report.written.insert(table.name(), written);
        }

        if full {
            for table in &tables {
                s.ensure()?;
                tombstone_absent(ch, dim, *table, version, 0).await?;
            }
            if tables.contains(&Table::PersonEmail) {
                s.ensure()?;
                delete_tombstoned_person_keys(ch, dim).await?;
            }
        }
        if first {
            s.ensure()?;
            seed_facets(ch, dim, version).await?;
        }
        if tables.contains(&Table::DirectoryCompanies) {
            s.ensure()?;
            if full {
                rematerialise_all(ch, dim, version).await?;
            } else {
                rematerialise_ids(ch, dim, version, &changed).await?;
            }
        }
        Ok::<_, AnalyticsError>(())
    };
    s.guard(work).await?;
    gate(&probe.after_writes, claimed.holder).await;
    let truncated = s.repair(seen).await?;
    gate(&probe.before_complete, claimed.holder).await;
    let covers_all = tables.len() == Table::DIRECTORY_SIDE.len();
    report.cursor_moved = complete(deps, cx, s, started, covers_all && !truncated).await?;
    held.done();
    Ok(report)
}

/// The completion transaction (unfenced: it only releases): deletes the holder's row and moves
/// the cursor, which for the first run is the takeover.
async fn complete(
    deps: &DirectorySyncDeps,
    cx: &Ctx,
    s: &claim::Session,
    started: Timestamp,
    move_cursor: bool,
) -> Result<bool, AnalyticsError> {
    // fence-ok: the completion only releases the holder's own claim and moves a watermark.
    let mut tx = Tx::begin(&deps.base.db, SCHEMA, cx)
        .await
        .map_err(unavailable)?;
    let done = async {
        let deleted = sqlx::query("DELETE FROM analytics.crm_sync_claim WHERE holder = $1")
            .bind(s.holder)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?
            .rows_affected();
        if deleted != 1 {
            tracing::error!("the Directory sync claim was taken over before the run completed");
            return Err(AnalyticsError::Internal);
        }
        if move_cursor {
            write_cursor(&mut tx, DIRECTORY_SYNC_CURSOR, started, started).await?;
        }
        Ok(move_cursor)
    }
    .await;
    match done {
        Ok(moved) => {
            tx.commit().await.map_err(unavailable)?;
            Ok(moved)
        }
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

/// Queues an immediate full run (after a CRM cleanup that emptied the Directory's CRM rows).
///
/// # Errors
/// A store failure.
pub(crate) async fn request_full_run(base: &AnalyticsDeps, cx: &Ctx) -> Result<(), AnalyticsError> {
    let Some(jobs) = base.jobs.get() else {
        tracing::warn!("the jobs registry is not bound; no full Directory run was queued");
        return Ok(());
    };
    let mut tx = Tx::begin(&base.db, SCHEMA, cx).await.map_err(unavailable)?;
    let queued = jobs
        .enqueue(
            &mut tx,
            JobDraft::new(
                DIRECTORY_SYNC_KIND,
                &DirectorySyncArgs {
                    full: true,
                    tables: None,
                },
            ),
        )
        .await;
    match queued {
        Ok(_) => tx.commit().await.map_err(unavailable),
        Err(e) => {
            let _ = tx.rollback().await;
            Err(unavailable(e))
        }
    }
}

// -- registration -------------------------------------------------------------------------------

struct DirectorySync {
    deps: DirectorySyncDeps,
}

impl JobHandler for DirectorySync {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: DirectorySyncArgs = job.args()?;
            if let Err(e) = selected(&args) {
                return Err(JobError::permanent("invalid_args", e.to_string()));
            }
            let cx = Ctx::system("analytics", self.deps.base.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run_directory_sync(&self.deps, &cx, &args) => result.map(|report| {
                    tracing::debug!(?report, "analytics directory sync run");
                }).map_err(|e| {
                    tracing::error!(error = %e, "analytics directory sync run failed");
                    JobError::retryable("the Directory sync run failed")
                }),
            }
        })
    }
}

/// `analytics.directory_sync`.
#[must_use]
pub fn directory_sync_job(deps: DirectorySyncDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DIRECTORY_SYNC_KIND,
            queue: "default",
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(DirectorySync { deps }),
    )
}

/// `analytics.directory_sync_full`: a full run every six hours, half an hour after the CRM's.
#[must_use]
pub fn directory_sync_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DIRECTORY_SYNC_FULL_SCHEDULE,
        cron: "30 */6 * * *",
        timezone: "UTC",
        kind: DIRECTORY_SYNC_KIND,
        args: json!({"full": true}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

// -- the Directory purge's cleanup -----------------------------------------------------------------

/// The Analytics-side cleanup of the Directory plugin purge (ADR-0126 sections 11 and 14): deletes
/// the base `dim` rows (the email-HMAC person mappings included) and undoes the takeover. It
/// claims like a run (so it waits for a sync in flight), unfenced.
#[derive(Clone)]
pub struct DirectoryDimensions {
    base: AnalyticsDeps,
}

/// The cleanup port over the shared analytics handles.
#[must_use]
pub fn directory_dimensions_purge(base: AnalyticsDeps) -> Arc<dyn DirectoryDimensionsPurge> {
    Arc::new(DirectoryDimensions { base })
}

/// [`DirectoryDimensionsPurge::purge_directory_dimensions`] with the test seam.
///
/// # Errors
/// As the port: ClickHouse configured but unreachable fails, a missing ClickHouse succeeds.
#[doc(hidden)]
pub async fn purge_directory_dimensions_with(
    base: &AnalyticsDeps,
    cx: &Ctx,
    probe: &CrmSyncProbe,
) -> Result<(), AnalyticsError> {
    let Some(ch) = &base.clickhouse else {
        return Ok(());
    };
    let Some(dim) = ch.databases().get("dim").map(str::to_owned) else {
        return Ok(());
    };
    let timing = probe.timing.unwrap_or_default();
    // The claim transaction deletes the Directory cursor (the takeover is undone from here: the
    // CRM sync owns the base dimensions again) and resets the CRM cursor, so its next run is a
    // full export. A cleanup that fails half-way is retried by the purge.
    let claimed = claim::claim(
        &base.db,
        cx,
        claim::Kind::DirectoryCleanup,
        timing,
        probe.claim_wait.unwrap_or(CLAIM_WAIT),
    )
    .await?;
    let session = claim::Session::start(&base.db, cx, ch, dim, &claimed, timing);
    let mut held = claim::Held::new(session, !probe.no_release_on_drop, claimed.taken.is_some());
    if let Some(taken) = claimed.taken {
        let s = held.session();
        if !s.settle_old(taken.old).await? {
            return Err(claim::busy());
        }
        held.old_settled();
        gate(&probe.in_repair, claimed.holder).await;
        held.session().repair(taken.cursor_seen).await?;
    }
    let s = held.session();
    gate(&probe.after_claim, claimed.holder).await;
    s.guard(s.truncate_directory_base()).await?;
    gate(&probe.after_writes, claimed.holder).await;
    if !s.delete_row().await? {
        tracing::error!("the Directory cleanup's claim was taken over before it finished");
        return Err(AnalyticsError::Internal);
    }
    held.done();
    Ok(())
}

#[async_trait::async_trait]
impl DirectoryDimensionsPurge for DirectoryDimensions {
    async fn purge_directory_dimensions(&self, cx: &Ctx) -> Result<(), DirectoryError> {
        purge_directory_dimensions_with(&self.base, cx, &CrmSyncProbe::default())
            .await
            .map_err(|e| {
                tracing::warn!(error = %e, "the Directory dimensions could not be purged");
                DirectoryError::Unavailable
            })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_schedule_is_a_full_run_every_six_hours() {
        let s = directory_sync_schedule();
        assert_eq!(
            (s.cron, s.timezone, s.kind),
            ("30 */6 * * *", "UTC", DIRECTORY_SYNC_KIND)
        );
        assert_eq!(s.args, json!({"full": true}));
        assert!(matches!(s.overlap, Overlap::Skip));
    }

    #[test]
    fn arguments_default_to_an_incremental_run_of_every_base_table() {
        let a: DirectorySyncArgs = serde_json::from_value(json!({})).unwrap();
        assert_eq!(a, DirectorySyncArgs::default());
        assert_eq!(selected(&a).unwrap().len(), 6);
        let b = DirectorySyncArgs {
            full: true,
            tables: Some(vec!["company_domains".to_owned()]),
        };
        assert_eq!(
            selected(&b).unwrap(),
            BTreeSet::from([Table::CompanyDomains])
        );
        for name in ["crm_companies", "crm_company_facets", "nope"] {
            let bad = DirectorySyncArgs {
                full: false,
                tables: Some(vec![name.to_owned()]),
            };
            assert!(selected(&bad).is_err(), "{name}");
        }
    }

    #[test]
    fn the_materialising_statement_keeps_the_columns_of_crm_companies_in_order() {
        let sql = materialise_sql("dim", 7, "WHERE company_id IN (toUUID('x'))");
        assert!(sql.starts_with("INSERT INTO `dim`.crm_companies"));
        assert_eq!(sql.matches("WHERE company_id IN").count(), 2);
        assert!(!materialise_sql("dim", 7, "").contains("WHERE company_id"));
    }

    #[test]
    fn the_materialising_statement_never_aggregates_a_nullable_column_with_a_bare_argmax() {
        // `argMax` skips NULLs, so a cleared owner would bring back the previous one.
        let sql = materialise_sql("dim", 7, "");
        assert!(!sql.contains("argMax(owner_id, version)"), "{sql}");
    }
}
