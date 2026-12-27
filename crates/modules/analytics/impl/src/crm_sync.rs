//! `analytics.crm_sync` (CC6 D17 to D20, ADR-0082, ADR-0062 "As built (CC6)"): copies the CRM's
//! exports ([`CrmExports`]) into the ClickHouse `dim` tables Analytics joins against.
//!
//! One run pages through each export (1,000 rows per page), maps the rows and inserts them with
//! `version` = the run's start in microseconds (`is_deleted = removed`). Runs are serialised by
//! the `analytics.crm_sync_claim` row (plan `db-external-calls-analytics` D1, see [`claim`]): a
//! short transaction commits it, the ClickHouse writes run with no transaction open and a renewed
//! lease, and a second short transaction completes the run. The erasure step (D20) waits for the
//! claim; an older release still serialises on the `analytics.job_cursor` row `crm_sync`, which
//! the claim transaction and the erasure also take `FOR UPDATE`.
//!
//! * **Incremental** (`full = false`): exports rows changed since the cursor less five minutes
//!   (a transaction that commits late is still seen); the cursor moves to the run's start only
//!   after a successful run over every table.
//! * **Full** (`full = true`): exports everything, then tombstones every key still live in
//!   ClickHouse with a version below the run's: the CRM's hard deletions (a removed domain, email
//!   or account) are absent rows, so this is how they leave. For `dim.person_email` the
//!   tombstoned keys are also deleted physically. `tables` limits the run to some tables (the
//!   consumer asks for `company_domains` after a domain removal); such a run leaves the cursor.
//!
//! **Erased people.** Every key recorded on an erasure request (`analytics.erasure_request`
//! `email_hmacs`, `person_keys`) is dropped before `dim.person_email` is written, so a subject
//! erased in Analytics never comes back through the CRM export (D20).
//!
//! Without ClickHouse, without the CRM exports or with `analytics.enabled` off the run does
//! nothing, with one warning per process. Without a pepper the CRM exports no person keys.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::{Ctx, Timestamp};
use wrapt_crm_api::{CrmExports, ExportPage, SourceKind, employee_range};
use wrapt_db::Tx;
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, LateJobs, Misfire, Overlap, StaticSchedule,
};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

pub(crate) mod claim;

use crate::identity::job::{read_cursor, write_cursor};
use crate::identity::push::Fixed64;
use crate::service::{AnalyticsDeps, unavailable};
use crate::{ENABLED, SCHEMA};

/// The kind of the job, and the name of the consumer that triggers it.
pub const CRM_SYNC_KIND: &str = "analytics.crm_sync";
/// The name of the six-hourly full run's schedule.
pub const CRM_SYNC_FULL_SCHEDULE: &str = "analytics.crm_sync_full";
/// The `analytics.job_cursor` row that holds the cursor and serialises the runs.
pub const CRM_SYNC_CURSOR: &str = "crm_sync";
/// Rows per export page.
const PAGE: u32 = 1000;
/// A transaction that commits after a later one is still seen by the next incremental run.
const OVERLAP_MINUTES: i64 = 5;
/// Keys per ClickHouse statement.
const CHUNK: usize = 500;
/// The cursor lock wait of a claim, a cleanup or an erasure may take this long.
const LOCK_TIMEOUT: Duration = Duration::from_secs(120);
/// How long a claim waits for a live holder before the attempt fails.
pub const CLAIM_WAIT: Duration = Duration::from_secs(120);

/// A `dim` table the sync writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Table {
    CompanyDomains,
    CompanyDomainsByProject,
    AccountCompany,
    CompanyRedirects,
    CrmCompanies,
    PersonEmail,
    Firmographics,
    /// `crm_company_facets`: written by the CRM sync after the Directory sync took over.
    CompanyFacets,
    /// `directory_companies`: the Directory sync's base companies.
    DirectoryCompanies,
}

impl Table {
    const ALL: [Self; 7] = [
        Self::CompanyDomains,
        Self::CompanyDomainsByProject,
        Self::AccountCompany,
        Self::CompanyRedirects,
        Self::CrmCompanies,
        Self::PersonEmail,
        Self::Firmographics,
    ];

    /// What the CRM sync writes once the Directory sync owns the base dimensions.
    const CRM_SIDE: [Self; 2] = [Self::CompanyFacets, Self::Firmographics];

    /// What the Directory sync writes.
    pub(crate) const DIRECTORY_SIDE: [Self; 6] = [
        Self::CompanyDomains,
        Self::CompanyDomainsByProject,
        Self::AccountCompany,
        Self::CompanyRedirects,
        Self::DirectoryCompanies,
        Self::PersonEmail,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::CompanyDomains => "company_domains",
            Self::CompanyDomainsByProject => "company_domains_by_project",
            Self::AccountCompany => "account_company",
            Self::CompanyRedirects => "company_redirects",
            Self::CrmCompanies => "crm_companies",
            Self::PersonEmail => "person_email",
            Self::Firmographics => "crm_company_firmographics",
            Self::CompanyFacets => "crm_company_facets",
            Self::DirectoryCompanies => "directory_companies",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .chain([Self::CompanyFacets, Self::DirectoryCompanies])
            .find(|t| t.name() == name)
    }
}

/// The arguments of a run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrmSyncArgs {
    /// Export everything and tombstone what the CRM no longer holds.
    #[serde(default)]
    pub full: bool,
    /// Only these tables (`company_domains`, `account_company`, `company_redirects`,
    /// `crm_companies`, `person_email`, `crm_company_firmographics`,
    /// `company_domains_by_project`); all when absent. After the Directory sync took over, only
    /// `crm_companies` (read as the facets) and `crm_company_firmographics` are the CRM's.
    #[serde(default)]
    pub tables: Option<Vec<String>>,
}

/// What the sync needs.
#[derive(Clone)]
pub struct CrmSyncDeps {
    /// The shared analytics handles.
    pub base: AnalyticsDeps,
    /// The CRM's exports; `None` leaves the job idle.
    pub crm: Option<Arc<dyn CrmExports>>,
    /// `[analytics] email_pepper`, the pepper the CRM keys its emails with (also the pepper of the
    /// erasure keys). Unset: the CRM exports no person keys.
    pub email_pepper: Option<Vec<u8>>,
}

impl std::fmt::Debug for CrmSyncDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrmSyncDeps").finish_non_exhaustive()
    }
}

/// What one run did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrmSyncReport {
    /// Why the run did nothing, when it did not run.
    pub skipped: Option<&'static str>,
    /// The run's `version` (its start in microseconds).
    pub version: u64,
    /// Rows written per table, tombstones from the CRM's `removed` rows included.
    pub written: BTreeMap<&'static str, u64>,
    /// Person keys dropped because an erasure request records them.
    pub erased_skipped: u64,
    /// Whether the cursor moved.
    pub cursor_moved: bool,
}

// -- ClickHouse rows ----------------------------------------------------------------------------

mod uuid_col {
    pub(super) use clickhouse::serde::uuid::serialize;
}

mod uuid_opt {
    pub(super) use clickhouse::serde::uuid::option::serialize;
}

#[derive(Debug, clickhouse::Row, Serialize)]
struct DomainRow {
    domain: String,
    #[serde(with = "uuid_col")]
    company_id: Uuid,
    company_key: String,
    version: u64,
    is_deleted: u8,
}

#[derive(Debug, clickhouse::Row, Serialize)]
struct DomainByProjectRow {
    #[serde(with = "uuid_col")]
    project_id: Uuid,
    domain: String,
    #[serde(with = "uuid_col")]
    company_id: Uuid,
    company_key: String,
    version: u64,
    is_deleted: u8,
}

#[derive(Debug, clickhouse::Row, Serialize)]
struct AccountRow {
    property_id: u16,
    namespace: String,
    account_id: String,
    #[serde(with = "uuid_col")]
    company_id: Uuid,
    company_key: String,
    version: u64,
    is_deleted: u8,
}

#[derive(Debug, clickhouse::Row, Serialize)]
struct RedirectDimRow {
    #[serde(with = "uuid_col")]
    from_id: Uuid,
    from_key: String,
    #[serde(with = "uuid_col")]
    to_id: Uuid,
    to_key: String,
    version: u64,
    is_deleted: u8,
}

#[derive(Debug, clickhouse::Row, Serialize)]
struct CompanyRow {
    #[serde(with = "uuid_col")]
    company_id: Uuid,
    company_key: String,
    name: String,
    status: String,
    #[serde(with = "uuid_opt")]
    owner_id: Option<Uuid>,
    relationship: String,
    version: u64,
    is_deleted: u8,
}

/// The CRM's part of an organization, written once the Directory sync owns the base columns.
#[derive(Debug, clickhouse::Row, Serialize)]
struct FacetRow {
    #[serde(with = "uuid_col")]
    company_id: Uuid,
    #[serde(with = "uuid_opt")]
    owner_id: Option<Uuid>,
    relationship: String,
    version: u64,
    is_deleted: u8,
}

#[derive(Debug, clickhouse::Row, Serialize)]
struct PersonRow {
    email_hmac: Fixed64,
    #[serde(with = "uuid_col")]
    person_id: Uuid,
    person_key: String,
    version: u64,
    is_deleted: u8,
}

#[derive(Debug, clickhouse::Row, Serialize)]
struct FirmographicsDimRow {
    #[serde(with = "uuid_col")]
    company_id: Uuid,
    org_size: String,
    employee_range: String,
    industry: String,
    hq_country: String,
    founded_year: Option<u16>,
    source_kind: String,
    observed_at: i64,
    updated_at: i64,
    is_deleted: u8,
}

pub(crate) async fn insert_rows<T>(
    ch: &ClickHouse,
    db: &str,
    table: &str,
    rows: &[T],
) -> Result<(), AnalyticsError>
where
    T: clickhouse::Row + Serialize + for<'a> clickhouse::Row<Value<'a> = T>,
{
    if rows.is_empty() {
        return Ok(());
    }
    // No validation: the row structs list every column in table order.
    let client = ch.insert_client().with_database(db);
    let work = async {
        let mut insert = client.insert::<T>(table).await?;
        for row in rows {
            insert.write(row).await?;
        }
        insert.end().await
    };
    work.await.map_err(|e| unavailable(ch.map_error(&e)))
}

fn crm_error<E: std::fmt::Display>(error: &E) -> AnalyticsError {
    unavailable(format!("the export failed: {error}"))
}

pub(crate) fn micros(ts: Timestamp) -> u64 {
    u64::try_from(ts.as_jiff().as_microsecond()).unwrap_or_default()
}

fn flag(removed: bool) -> u8 {
    u8::from(removed)
}

// -- the run ------------------------------------------------------------------------------------

static WARNED_IDLE: AtomicBool = AtomicBool::new(false);
static WARNED_PEPPER: AtomicBool = AtomicBool::new(false);

fn idle(why: &'static str) -> CrmSyncReport {
    if !WARNED_IDLE.swap(true, Ordering::Relaxed) {
        tracing::warn!("the CRM sync does nothing: {why}");
    }
    CrmSyncReport {
        skipped: Some(why),
        ..CrmSyncReport::default()
    }
}

/// The tables a run covers.
fn selected(args: &CrmSyncArgs) -> Result<BTreeSet<Table>, AnalyticsError> {
    let Some(names) = &args.tables else {
        return Ok(Table::ALL.into_iter().collect());
    };
    names
        .iter()
        .map(|n| Table::parse(n).ok_or_else(|| unavailable(format!("unknown sync table `{n}`"))))
        .collect()
}

/// The tables a CRM run writes: before the takeover the requested ones that are the seven of
/// today; after it, the facets (requested as `crm_companies`, whose CRM part they are) and the
/// firmographics.
fn narrow(requested: &BTreeSet<Table>, taken: bool) -> BTreeSet<Table> {
    if taken {
        requested
            .iter()
            .filter_map(|t| match t {
                Table::CrmCompanies | Table::CompanyFacets => Some(Table::CompanyFacets),
                Table::Firmographics => Some(Table::Firmographics),
                _ => None,
            })
            .collect()
    } else {
        requested
            .iter()
            .copied()
            .filter(|t| Table::ALL.contains(t))
            .collect()
    }
}

/// The keys of every erasure request, which the sync must not write.
pub(crate) struct ErasedKeys {
    pub(crate) hmacs: BTreeSet<String>,
    pub(crate) persons: BTreeSet<String>,
}

pub(crate) async fn erased_keys(
    conn: &mut sqlx::postgres::PgConnection,
) -> Result<ErasedKeys, AnalyticsError> {
    let rows = sqlx::query("SELECT email_hmacs, person_keys FROM analytics.erasure_request")
        .fetch_all(conn)
        .await
        .map_err(unavailable)?;
    let mut keys = ErasedKeys {
        hmacs: BTreeSet::new(),
        persons: BTreeSet::new(),
    };
    for row in rows {
        let hmacs: Vec<String> = row.try_get("email_hmacs").map_err(unavailable)?;
        let persons: Vec<String> = row.try_get("person_keys").map_err(unavailable)?;
        keys.hmacs.extend(hmacs);
        keys.persons.extend(persons);
    }
    Ok(keys)
}

/// Takes the `crm_sync` row lock (creating the row first). The erasure step calls this too.
pub(crate) async fn lock_cursor(
    conn: &mut sqlx::postgres::PgConnection,
    now: Timestamp,
) -> Result<Option<Timestamp>, AnalyticsError> {
    sqlx::query(
        "INSERT INTO analytics.job_cursor (job, cursor, updated_at) VALUES ($1, NULL, $2)
         ON CONFLICT (job) DO NOTHING",
    )
    .bind(CRM_SYNC_CURSOR)
    .bind(now)
    .execute(&mut *conn)
    .await
    .map_err(unavailable)?;
    sqlx::query("SELECT 1 FROM analytics.job_cursor WHERE job = $1 FOR UPDATE")
        .bind(CRM_SYNC_CURSOR)
        .execute(&mut *conn)
        .await
        .map_err(unavailable)?;
    read_cursor(conn, CRM_SYNC_CURSOR).await
}

/// Whether the Directory sync took over the base dimensions: its cursor row holds a cursor. The
/// Directory sync writes it with the completion of its first full run, in the transaction that
/// releases its claim, and the Directory purge's cleanup deletes it in its claim transaction, so
/// a holder of the claim reads a settled answer.
pub(crate) async fn taken_over(
    conn: &mut sqlx::postgres::PgConnection,
) -> Result<bool, AnalyticsError> {
    Ok(read_cursor(conn, directory::DIRECTORY_SYNC_CURSOR)
        .await?
        .is_some())
}

/// One page loop over an export: `$rows` is bound to each page's rows, `$body` returns the
/// number of rows it wrote. The holder's lease is checked after every export page, before the
/// page is written; `$first` holds the run at the test gate before its first insert.
macro_rules! drain {
    ($crm:expr, $method:ident, $since:expr, $s:expr, $probe:expr, $first:expr, |$rows:ident| $body:block) => {{
        let mut cursor: Option<String> = None;
        let mut total = 0u64;
        loop {
            let batch = $crm
                .$method(
                    $since,
                    ExportPage {
                        cursor: cursor.clone(),
                        limit: PAGE,
                    },
                )
                .await
                .map_err(|e| crm_error(&e))?;
            $s.ensure()?;
            if $first.swap(false, Ordering::SeqCst) {
                gate(&$probe.before_first_insert, $s.holder).await;
            }
            let $rows = batch.rows;
            total += $body;
            if $probe.fail_after_first_insert && total > 0 {
                return Err(unavailable("injected failure after the first insert"));
            }
            match batch.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        total
    }};
}

pub(crate) mod directory;

async fn gate(gate: &Option<CrmGate>, holder: Uuid) {
    if let Some(g) = gate {
        g(holder).await;
    }
}

/// A test gate: called with the holder's id, awaited in place.
#[doc(hidden)]
pub type CrmGate = Arc<dyn Fn(Uuid) -> BoxFuture<'static, ()> + Send + Sync>;

/// The test seam of [`run_crm_sync_with`] and [`purge_crm_dimensions_with`]: async gates at the
/// points a test holds or kills a writer, timing and the claim wait.
#[doc(hidden)]
#[derive(Clone, Default)]
pub struct CrmSyncProbe {
    /// After the claim and the start transaction committed, before the first external statement.
    pub after_claim: Option<CrmGate>,
    /// The first page is exported, its insert is not sent.
    pub before_first_insert: Option<CrmGate>,
    /// Every statement answered, before the release repair.
    pub after_writes: Option<CrmGate>,
    /// After the settle of a takeover, before the repair's statements.
    pub in_repair: Option<CrmGate>,
    /// After the repair, before the completion transaction.
    pub before_complete: Option<CrmGate>,
    /// Inside the completion transaction, between the cursor read and the cursor lock.
    pub between_cursor_reads: Option<CrmGate>,
    /// Fails the run with an error after its first insert answered.
    pub fail_after_first_insert: bool,
    /// Lease timing; the default is production's.
    pub timing: Option<crate::sessions::lock::LeaseTiming>,
    /// How long a claim waits for a live holder; the default is [`CLAIM_WAIT`].
    pub claim_wait: Option<Duration>,
    /// A writer that is dropped does not settle and release (a dead process).
    pub no_release_on_drop: bool,
}

impl std::fmt::Debug for CrmSyncProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrmSyncProbe").finish_non_exhaustive()
    }
}

/// What the start transaction read.
struct Start {
    /// The Directory sync owns the base dimensions.
    taken: bool,
    cursor: Option<Timestamp>,
    seen: Option<Timestamp>,
    erased: ErasedKeys,
    properties: BTreeMap<String, Vec<u16>>,
}

/// The start transaction (short, no lock): the cursor row's `updated_at` for the repair, the
/// cursor, the erased keys (every erasure that committed before this read is in them; a newer one
/// waits for the claim) and the properties.
async fn start_tx(
    deps: &CrmSyncDeps,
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
        .bind(CRM_SYNC_CURSOR)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let Some(seen) = seen else {
            tracing::error!("the CRM sync claim is gone");
            return Err(AnalyticsError::Internal);
        };
        let cursor = read_cursor(&mut tx, CRM_SYNC_CURSOR).await?;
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
/// A store, ClickHouse or CRM failure; the cursor stays.
pub async fn run_crm_sync(
    deps: &CrmSyncDeps,
    cx: &Ctx,
    args: &CrmSyncArgs,
) -> Result<CrmSyncReport, AnalyticsError> {
    run_crm_sync_with(deps, cx, args, &CrmSyncProbe::default()).await
}

/// [`run_crm_sync`] with the test seam.
///
/// # Errors
/// As [`run_crm_sync`].
#[doc(hidden)]
#[allow(clippy::too_many_lines)]
pub async fn run_crm_sync_with(
    deps: &CrmSyncDeps,
    cx: &Ctx,
    args: &CrmSyncArgs,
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
    let Some(crm) = &deps.crm else {
        return Ok(idle("the CRM exports are not wired"));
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
            "[analytics] email_pepper is not set: the CRM sync writes no dim.person_email rows"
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
        // An expired holder was taken over: settle it, then repair what it may have left.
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
    let tables = narrow(&requested, taken);
    gate(&probe.after_claim, claimed.holder).await;

    // The version is taken after the claim: runs are serialised by it, so versions grow with the
    // runs.
    let started = cx.now();
    let version = micros(started);
    let millis = i64::try_from(version / 1000).unwrap_or_default();
    let since = if args.full {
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
    // From here no transaction is open: every statement goes through the holder's tagged handle.
    let first = AtomicBool::new(true);
    let work = async {
        let ch = &s.ch;
        let dim = dim.as_str();
        // The companies whose facets this run wrote (after the takeover).
        let mut changed: Vec<Uuid> = Vec::new();
        for table in &tables {
            let written = match table {
                Table::CompanyDomains => {
                    drain!(crm, company_domains, since, s, probe, first, |rows| {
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
                    })
                }
                Table::CompanyDomainsByProject => {
                    drain!(
                        crm,
                        company_domains_by_project,
                        since,
                        s,
                        probe,
                        first,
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
                    drain!(crm, account_companies, since, s, probe, first, |rows| {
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
                    })
                }
                Table::CompanyRedirects => {
                    drain!(crm, company_redirects, since, s, probe, first, |rows| {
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
                    })
                }
                Table::CrmCompanies => {
                    drain!(crm, companies, since, s, probe, first, |rows| {
                        let out: Vec<CompanyRow> = rows
                            .into_iter()
                            .map(|r| CompanyRow {
                                company_id: r.id,
                                company_key: r.key,
                                name: r.name,
                                status: r.status.as_str().to_owned(),
                                owner_id: r.owner_id,
                                relationship: r
                                    .relationship
                                    .map(|x| x.as_str().to_owned())
                                    .unwrap_or_default(),
                                version,
                                is_deleted: flag(r.removed),
                            })
                            .collect();
                        insert_rows(ch, dim, table.name(), &out).await?;
                        out.len() as u64
                    })
                }
                Table::CompanyFacets => {
                    drain!(crm, companies, since, s, probe, first, |rows| {
                        changed.extend(rows.iter().map(|r| r.id));
                        let out: Vec<FacetRow> = rows
                            .into_iter()
                            .map(|r| FacetRow {
                                company_id: r.id,
                                owner_id: r.owner_id,
                                relationship: r
                                    .relationship
                                    .map(|x| x.as_str().to_owned())
                                    .unwrap_or_default(),
                                version,
                                is_deleted: flag(r.removed),
                            })
                            .collect();
                        insert_rows(ch, dim, table.name(), &out).await?;
                        out.len() as u64
                    })
                }
                // Written by the Directory sync only.
                Table::DirectoryCompanies => 0,
                Table::PersonEmail => {
                    let mut skipped = 0u64;
                    let written = drain!(crm, person_email_keys, since, s, probe, first, |rows| {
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
                    });
                    report.erased_skipped += skipped;
                    written
                }
                Table::Firmographics => {
                    drain!(crm, company_firmographics, since, s, probe, first, |rows| {
                        let out: Vec<FirmographicsDimRow> = rows
                            .into_iter()
                            .map(|r| FirmographicsDimRow {
                                company_id: r.company_id,
                                org_size: r.org_size.map(|n| n.to_string()).unwrap_or_default(),
                                employee_range: r
                                    .employee_range
                                    .or_else(|| employee_range(r.org_size).map(str::to_owned))
                                    .unwrap_or_default(),
                                industry: r.industry.unwrap_or_default(),
                                hq_country: r.hq_country.unwrap_or_default(),
                                founded_year: r.founded_year.and_then(|y| u16::try_from(y).ok()),
                                source_kind: r
                                    .source_kind
                                    .map(|k: SourceKind| k.as_str().to_owned())
                                    .unwrap_or_default(),
                                observed_at: r
                                    .observed_at
                                    .map(|t| t.as_jiff().as_millisecond())
                                    .unwrap_or_default(),
                                updated_at: millis,
                                is_deleted: flag(r.removed),
                            })
                            .collect();
                        insert_rows(ch, dim, table.name(), &out).await?;
                        out.len() as u64
                    })
                }
            };
            report.written.insert(table.name(), written);
        }

        if args.full {
            for table in &tables {
                s.ensure()?;
                tombstone_absent(ch, dim, *table, version, millis).await?;
            }
            if tables.contains(&Table::PersonEmail) {
                s.ensure()?;
                delete_tombstoned_person_keys(ch, dim).await?;
            }
        }
        if tables.contains(&Table::CompanyFacets) {
            // `crm_companies` is the base joined with the facets: the companies this run touched
            // (all of them in a full run) are written again.
            s.ensure()?;
            if args.full {
                directory::rematerialise_all(ch, dim, version).await?;
            } else {
                directory::rematerialise_ids(ch, dim, version, &changed).await?;
            }
        }
        Ok::<_, AnalyticsError>(())
    };
    s.guard(work).await?;
    gate(&probe.after_writes, claimed.holder).await;
    // Every statement answered: the release repair, then the completion.
    let truncated = s.repair(seen).await?;
    gate(&probe.before_complete, claimed.holder).await;
    report.cursor_moved = complete(
        deps,
        cx,
        s,
        Completion {
            seen,
            started,
            covers_all: tables.len()
                == if taken {
                    Table::CRM_SIDE.len()
                } else {
                    Table::ALL.len()
                },
            truncated,
        },
        probe,
    )
    .await?;
    held.done();
    Ok(report)
}

/// What the completion needs to know about the run.
struct Completion {
    /// The cursor row's `updated_at` when the run started.
    seen: Option<Timestamp>,
    started: Timestamp,
    /// The run covered every table.
    covers_all: bool,
    /// The repair truncated the tables (a cleanup reset the cursor meanwhile).
    truncated: bool,
}

/// The completion transaction (unfenced: it only releases): deletes the holder's row and moves
/// the cursor, unless the run overlapped a writer of an older release, in which case it queues a
/// full run instead. Returns whether the cursor moved.
async fn complete(
    deps: &CrmSyncDeps,
    cx: &Ctx,
    s: &claim::Session,
    done: Completion,
    probe: &CrmSyncProbe,
) -> Result<bool, AnalyticsError> {
    // fence-ok: the completion only releases the holder's own claim and moves a watermark.
    let mut tx = Tx::begin(&deps.base.db, SCHEMA, cx)
        .await
        .map_err(unavailable)?;
    let moved = complete_in(deps, &mut tx, s, &done, probe).await;
    match moved {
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

async fn complete_in(
    deps: &CrmSyncDeps,
    tx: &mut Tx,
    s: &claim::Session,
    done: &Completion,
    probe: &CrmSyncProbe,
) -> Result<bool, AnalyticsError> {
    let deleted = sqlx::query("DELETE FROM analytics.crm_sync_claim WHERE holder = $1")
        .bind(s.holder)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
    if deleted != 1 {
        tracing::error!("the CRM sync claim was taken over before the run completed");
        return Err(AnalyticsError::Internal);
    }
    // A plain read tells a missing row from a locked one; the lock without waiting then returns
    // the row's newest values, which the overlap check uses (a writer of an older release may
    // commit between the two statements). A row locked by someone else is a writer of an older
    // release (or an erasure waiting for this claim) that overlapped the run.
    let exists: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM analytics.job_cursor WHERE job = $1")
            .bind(CRM_SYNC_CURSOR)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
    if exists.is_none() {
        // The purge deleted the row: there is no cursor to move.
        return Ok(false);
    }
    gate(&probe.between_cursor_reads, s.holder).await;
    let locked: Option<(Option<Timestamp>, Timestamp)> = sqlx::query_as(
        "SELECT cursor, updated_at FROM analytics.job_cursor WHERE job = $1 FOR UPDATE SKIP LOCKED",
    )
    .bind(CRM_SYNC_CURSOR)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    let held_by_another = locked.is_none();
    let moved_by_another = locked.is_some_and(|(cursor, updated_at)| {
        cursor.is_some() && done.seen.is_some_and(|seen| seen != updated_at)
    });
    if held_by_another || moved_by_another {
        tracing::warn!(
            held_by_another,
            moved_by_another,
            "the CRM sync run overlapped another writer; the cursor stays and a full run is queued"
        );
        match deps.base.jobs.get() {
            Some(jobs) => {
                jobs.enqueue(
                    tx,
                    JobDraft::new(
                        CRM_SYNC_KIND,
                        &CrmSyncArgs {
                            full: true,
                            tables: None,
                        },
                    ),
                )
                .await
                .map_err(unavailable)?;
            }
            None => tracing::warn!("the jobs registry is not bound; no full run was queued"),
        }
        return Ok(false);
    }
    if done.covers_all && !done.truncated {
        write_cursor(tx, CRM_SYNC_CURSOR, done.started, done.started).await?;
        return Ok(true);
    }
    Ok(false)
}

/// namespace -> the ids of the properties that carry it.
async fn properties_by_namespace(
    conn: &mut sqlx::postgres::PgConnection,
) -> Result<BTreeMap<String, Vec<u16>>, AnalyticsError> {
    let rows = sqlx::query("SELECT id, namespace FROM analytics.property ORDER BY id")
        .fetch_all(conn)
        .await
        .map_err(unavailable)?;
    let mut out: BTreeMap<String, Vec<u16>> = BTreeMap::new();
    for row in rows {
        let id: i16 = row.try_get("id").map_err(unavailable)?;
        let namespace: String = row.try_get("namespace").map_err(unavailable)?;
        if let Ok(id) = u16::try_from(id) {
            out.entry(namespace).or_default().push(id);
        }
    }
    Ok(out)
}

/// Tombstones every key of `table` that is live with a version below this run's: the run just
/// exported everything the CRM holds, so what is older was removed there.
async fn tombstone_absent(
    ch: &ClickHouse,
    dim: &str,
    table: Table,
    version: u64,
    millis: i64,
) -> Result<(), AnalyticsError> {
    let name = table.name();
    let sql = if table == Table::Firmographics {
        format!(
            "INSERT INTO `{dim}`.{name}
             SELECT * REPLACE (fromUnixTimestamp64Milli({millis}, 'UTC') AS updated_at, toUInt8(1) AS is_deleted)
               FROM (SELECT * FROM `{dim}`.{name} FINAL
                      WHERE is_deleted = 0 AND updated_at < fromUnixTimestamp64Milli({millis}, 'UTC'))"
        )
    } else {
        format!(
            "INSERT INTO `{dim}`.{name}
             SELECT * REPLACE (toUInt64({version}) AS version, toUInt8(1) AS is_deleted)
               FROM (SELECT * FROM `{dim}`.{name} FINAL
                      WHERE is_deleted = 0 AND version < {version})"
        )
    };
    ch.execute(&sql).await.map_err(unavailable)
}

/// Physically removes the keys of `dim.person_email` whose newest row is a tombstone: the rows
/// carry a one-way key of an email, and ADR-0019 wants removed identities gone, not only hidden.
async fn delete_tombstoned_person_keys(ch: &ClickHouse, dim: &str) -> Result<(), AnalyticsError> {
    let keys: Vec<String> = ch
        .client()
        .query_raw(&format!(
            "SELECT toString(email_hmac) FROM `{dim}`.person_email
              GROUP BY email_hmac HAVING argMax(is_deleted, version) = 1"
        ))
        .fetch_all::<String>()
        .await
        .map_err(|e| unavailable(ch.map_error(&e)))?;
    for chunk in keys.chunks(CHUNK) {
        let list = chunk
            .iter()
            .map(|k| crate::erasure::literal(k))
            .collect::<Vec<_>>()
            .join(",");
        ch.execute(&format!(
            "ALTER TABLE `{dim}`.person_email DELETE WHERE email_hmac IN ({list}) SETTINGS mutations_sync = 2"
        ))
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

// -- registration -------------------------------------------------------------------------------

struct CrmSync {
    deps: CrmSyncDeps,
}

impl JobHandler for CrmSync {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: CrmSyncArgs = job.args()?;
            if let Err(e) = selected(&args) {
                return Err(JobError::permanent("invalid_args", e.to_string()));
            }
            let cx = Ctx::system("analytics", self.deps.base.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = run_crm_sync(&self.deps, &cx, &args) => result.map(|report| {
                    tracing::debug!(?report, "analytics crm sync run");
                }).map_err(|e| {
                    tracing::error!(error = %e, "analytics crm sync run failed");
                    JobError::retryable("the CRM sync run failed")
                }),
            }
        })
    }
}

/// `analytics.crm_sync`.
#[must_use]
pub fn crm_sync_job(deps: CrmSyncDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: CRM_SYNC_KIND,
            queue: "default",
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(CrmSync { deps }),
    )
}

/// `analytics.crm_sync_full`: a full run every six hours (ADR-0062).
#[must_use]
pub fn crm_sync_schedule() -> StaticSchedule {
    StaticSchedule {
        name: CRM_SYNC_FULL_SCHEDULE,
        cron: "0 */6 * * *",
        timezone: "UTC",
        kind: CRM_SYNC_KIND,
        args: json!({"full": true}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// The jobs handle the consumer enqueues through, bound by the job factory once the registry
/// exists (a consumer is registered before the platform handles are).
#[derive(Debug, Clone, Default)]
pub struct CrmSyncJobs(Arc<OnceLock<LateJobs>>);

impl CrmSyncJobs {
    /// An unbound cell.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the platform's late jobs handle; the first binding wins.
    pub fn bind(&self, jobs: LateJobs) -> bool {
        self.0.set(jobs).is_ok()
    }
}

/// The CRM events that change what the sync copies (D19).
const INCREMENTAL_TYPES: &[&str] = &[
    "crm.company.created",
    "crm.company.updated",
    "crm.company.merged",
    "crm.company.deleted",
    "crm.company.restored",
    "crm.company.domain_added",
    "crm.company_account.linked",
    "crm.company_account.unlinked",
    "crm.person.created",
    "crm.person.updated",
    "crm.person.merged",
];
const DOMAIN_REMOVED: &str = "crm.company.domain_removed";

/// The consumer `analytics.crm_sync`: a CRM change enqueues an incremental run, a removed domain
/// (the only hard deletion with an event) a full run of `company_domains`. Duplicates are
/// harmless: runs are serialised and their writes versioned.
#[must_use]
pub fn crm_sync_consumer(jobs: CrmSyncJobs) -> ConsumerSpec {
    let mut types = INCREMENTAL_TYPES.to_vec();
    types.push(DOMAIN_REMOVED);
    ConsumerSpec::new(
        CRM_SYNC_KIND,
        EventFilter::Types(types),
        Arc::new(Trigger(jobs)),
    )
}

struct Trigger(CrmSyncJobs);

fn retry<E>(_: E) -> HandlerError {
    HandlerError::retryable("the CRM sync could not be queued")
}

impl EventHandler for Trigger {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let jobs = self
                .0
                .0
                .get()
                .and_then(LateJobs::get)
                .ok_or_else(|| HandlerError::retryable("the jobs registry is not bound yet"))?;
            let tables = vec![
                Table::CompanyDomains.name().to_owned(),
                Table::CompanyDomainsByProject.name().to_owned(),
            ];
            let (args, directory_args) = if event.event_type == DOMAIN_REMOVED {
                (
                    CrmSyncArgs {
                        full: true,
                        tables: Some(tables.clone()),
                    },
                    directory::DirectorySyncArgs {
                        full: true,
                        tables: Some(tables),
                    },
                )
            } else if INCREMENTAL_TYPES.contains(&event.event_type.as_str()) {
                (
                    CrmSyncArgs::default(),
                    directory::DirectorySyncArgs::default(),
                )
            } else {
                return Ok(());
            };
            let mut tx = Tx::begin(cx.db(), SCHEMA, cx.ctx()).await.map_err(retry)?;
            jobs.enqueue(&mut tx, JobDraft::new(CRM_SYNC_KIND, &args))
                .await
                .map_err(retry)?;
            // Once the Directory sync owns the base dimensions it picks the change up too (a
            // CRM run then writes only facets); before that it is a no-op that waits for the
            // Directory to serve.
            jobs.enqueue(
                &mut tx,
                JobDraft::new(directory::DIRECTORY_SYNC_KIND, &directory_args),
            )
            .await
            .map_err(retry)?;
            tx.commit().await.map_err(retry)
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_schedule_is_a_full_run_every_six_hours() {
        let s = crm_sync_schedule();
        assert_eq!(
            (s.cron, s.timezone, s.kind),
            ("0 */6 * * *", "UTC", CRM_SYNC_KIND)
        );
        assert_eq!(s.args, json!({"full": true}));
        assert!(matches!(s.overlap, Overlap::Skip));
    }

    #[test]
    fn arguments_default_to_an_incremental_run_of_every_table() {
        let a: CrmSyncArgs = serde_json::from_value(json!({})).unwrap();
        assert_eq!(a, CrmSyncArgs::default());
        assert_eq!(selected(&a).unwrap().len(), 7);
        let b = CrmSyncArgs {
            full: true,
            tables: Some(vec!["company_domains".to_owned()]),
        };
        assert_eq!(
            selected(&b).unwrap(),
            BTreeSet::from([Table::CompanyDomains])
        );
        let bad = CrmSyncArgs {
            full: false,
            tables: Some(vec!["nope".to_owned()]),
        };
        assert!(selected(&bad).is_err());
    }
}

/// The Analytics-side cleanup of the CRM plugin purge (PL7 CRM, ADR-0115): deletes every
/// CRM-derived `dim` row, the email-HMAC person mappings included. It claims like a run (so it
/// waits for a run in flight and no run overlaps it), but unfenced, and it clears the cursor in
/// the claim transaction so a later sync starts from scratch.
#[derive(Clone)]
pub struct CrmDimensions {
    base: AnalyticsDeps,
}

/// The cleanup port over the shared analytics handles.
#[must_use]
pub fn crm_dimensions_purge(
    base: AnalyticsDeps,
) -> Arc<dyn wrapt_analytics_api::CrmDimensionsPurge> {
    Arc::new(CrmDimensions { base })
}

/// [`CrmDimensionsPurge::purge_crm_dimensions`](wrapt_analytics_api::CrmDimensionsPurge) with the
/// test seam.
///
/// # Errors
/// As the port.
#[doc(hidden)]
pub async fn purge_crm_dimensions_with(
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
    // Unfenced: the Analytics purge fence must not block a CRM purge. The claim transaction
    // resets the cursor, so a cleanup that fails half-way already leaves the next run full.
    let claimed = claim::claim(
        &base.db,
        cx,
        claim::Kind::Cleanup,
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
    // TRUNCATE removes the rows physically (a tombstone would keep the key); no transaction is
    // open.
    let taken = s.guard(s.truncate_crm_side()).await?;
    gate(&probe.after_writes, claimed.holder).await;
    if !s.delete_row().await? {
        tracing::error!("the CRM cleanup's claim was taken over before it finished");
        return Err(AnalyticsError::Internal);
    }
    held.done();
    if taken {
        // The CRM's rows left the Directory before this cleanup (the CRM purge's step 2b): a
        // full Directory run tombstones the base rows the CRM brought.
        directory::request_full_run(base, cx).await?;
    }
    Ok(())
}

#[async_trait::async_trait]
impl wrapt_analytics_api::CrmDimensionsPurge for CrmDimensions {
    async fn purge_crm_dimensions(&self, cx: &Ctx) -> Result<(), AnalyticsError> {
        purge_crm_dimensions_with(&self.base, cx, &CrmSyncProbe::default()).await
    }
}
