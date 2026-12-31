//! The analytics adapter (DT2, DT3a): registers the module's migrations and its ClickHouse schema.
//! Routes, jobs and settings arrive with the rest of DT3a; the query layer with DT4.

use std::sync::{Arc, LazyLock, OnceLock};

use axum::Router;
use axum::http::header::{CACHE_CONTROL, ETAG, IF_NONE_MATCH};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use uuid::Uuid;
use wrapt_analytics::{AnalyticsDeps, ArchiveBucket, ArchiveReadError, ArchiveReader};
use wrapt_analytics_clickhouse::SCHEMA;
use wrapt_clickhouse::migrate::{Migration, SchemaSpec};
use wrapt_core::principal::{ModuleName, PrincipalKind, ScopeLevel};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_files::{ObjectStore, StoreError};
use wrapt_http::ApiError;
use wrapt_identity::{Authentication, CredentialRequest, Identity, Listener};

use crate::{AppBuilder, Platform};

/// `wrapt_analytics_clickhouse::SCHEMA` as the runner's [`SchemaSpec`]. The two types are
/// structurally identical plain data (the module library has no dependencies); the mapped
/// migration list is built once.
static MIGRATIONS: LazyLock<Vec<Migration>> = LazyLock::new(|| {
    SCHEMA
        .migrations
        .iter()
        .map(|m| Migration {
            version: m.version,
            name: m.name,
            sql: m.sql,
        })
        .collect()
});

/// The analytics ClickHouse schema as a runner spec.
pub(crate) fn schema_spec() -> SchemaSpec {
    SchemaSpec {
        owner: SCHEMA.owner,
        databases: SCHEMA.databases,
        ledger_database: SCHEMA.ledger_database,
        migrations: MIGRATIONS.as_slice(),
    }
}

pub fn deps(p: &Platform) -> AnalyticsDeps {
    wrapt_analytics::set_free_mail_domains(&p.analytics.free_mail_domains);
    AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse: p.clickhouse.clone(),
        archive: p.analytics_archive.clone(),
        jobs: p.late_jobs.clone(),
    }
}

/// The analytics service as every other module reaches it (PL7, ADR-0115): the same service,
/// but each call answers `AnalyticsError::Disabled` unless the `analytics` plugin is enabled.
/// Callers map that to their typed `analytics_unavailable` reason. The privileged privacy path
/// (the A/B subject expander, erasure) builds the ungated `wrapt_analytics::service` instead.
pub(crate) fn gated(p: &Platform) -> wrapt_analytics::Service {
    let gate = p.plugin_gate.clone();
    wrapt_analytics::service(deps(p)).with_plugin_gate(Arc::new(move || {
        gate.module_enabled(wrapt_analytics_api::MODULE)
    }))
}

/// The handles of the change-attribution sources (plan DT6 D3): the analytics ones and Tasks.
fn attribution_deps(p: &Platform) -> wrapt_analytics::AttributionDeps {
    wrapt_analytics::AttributionDeps {
        base: deps(p),
        // Optional (ADR-0115, PL7): `None` while Tasks is not enabled.
        tasks: wrapt_plugins_api::Optional::bound(
            wrapt_tasks_api::MODULE,
            Arc::new(p.plugin_gate.clone()),
            wrapt_tasks::service(super::tasks::deps(p)),
        ),
        // ADR-0112 decision 4: the automatic annotations take their project from the source.
        projects: Some(Arc::new(p.projects.clone())),
    }
}

/// `[analytics] email_pepper` as bytes (ADR-0082): the key of every email HMAC, in the identity
/// push, the CRM exports and the erasure of exported CRM keys.
pub(crate) fn email_pepper(p: &Platform) -> Option<Vec<u8>> {
    p.analytics
        .email_pepper
        .as_ref()
        .map(|s| s.expose().as_bytes().to_vec())
}

/// The CRM sync's handles (CC6 D18): the CRM's exports, keyed with the same pepper as Analytics.
fn crm_sync_deps(p: &Platform) -> wrapt_analytics::CrmSyncDeps {
    let pepper = email_pepper(p);
    wrapt_analytics::CrmSyncDeps {
        base: deps(p),
        crm: Some(super::crm::exports(p, pepper.clone())),
        email_pepper: pepper,
    }
}

/// The Directory sync's handles (DR4 task 6): the Directory's base-row exports, keyed with the
/// same pepper, and the gate that says when the Directory serves (the takeover waits for it).
fn directory_sync_deps(p: &Platform) -> wrapt_analytics::DirectorySyncDeps {
    let pepper = email_pepper(p);
    wrapt_analytics::DirectorySyncDeps {
        base: deps(p),
        directory: Some(super::directory::exports(p, pepper.clone())),
        serves: Some(Arc::new(super::directory::gate(p))),
        email_pepper: pepper,
    }
}

/// The CRM sync job while the CRM may be off (PL7): a run does nothing, and is logged, while the
/// CRM plugin is not enabled; the six-hourly full run catches up after the enable.
struct CrmOptional {
    inner: Arc<dyn wrapt_jobs::JobHandler>,
    crm: wrapt_plugins_api::Optional<()>,
}

impl wrapt_jobs::JobHandler for CrmOptional {
    fn run<'a>(
        &'a self,
        job: &'a wrapt_jobs::JobCtx,
    ) -> futures_core::future::BoxFuture<'a, Result<(), wrapt_jobs::JobError>> {
        Box::pin(async move {
            if !self.crm.is_available() {
                tracing::info!("the CRM is not enabled; the analytics CRM sync is skipped");
                return Ok(());
            }
            self.inner.run(job).await
        })
    }
}

/// The one analytics service of this process, built on first use.
fn shared_service(
    cell: &OnceLock<wrapt_analytics::Service>,
    p: &Platform,
) -> wrapt_analytics::Service {
    cell.get_or_init(|| {
        // Gated (PL7): the `product.*` tools and the C8 apply handler read this service, so they
        // do not reach Analytics while it is not enabled.
        gated(p)
            .with_projects(Arc::new(p.projects.clone()))
            .with_revenue_watermark(super::revenue::watermark(p))
    })
    .clone()
}

/// The identity job's handles (plan DT3 D20): the shared ones plus the events handle, the
/// platform privacy service (re-ingestion checks, ADR-0019) and the email pepper (ADR-0082).
fn identity_deps(p: &Platform) -> wrapt_analytics::IdentityDeps {
    wrapt_analytics::IdentityDeps {
        base: deps(p),
        events: p.events.clone(),
        privacy: Some(Arc::new(p.privacy.clone())),
        email_pepper: email_pepper(p),
    }
}

/// The archive buckets (plan DT3 D3): event objects and manifests keep 30 days, identify traits
/// 7 days (the queue's own retention).
const RAW_EXPIRY_DAYS: u32 = 30;
const PII_EXPIRY_DAYS: u32 = 7;

/// [`ArchiveReader`] over the files service's [`ObjectStore`] (plan DT3 D3): `list_keys`, and
/// `head` plus `read_range` for a whole object.
#[derive(Debug, Clone)]
pub struct StoreArchiveReader {
    store: Arc<dyn ObjectStore>,
    raw_bucket: String,
    pii_bucket: String,
}

impl StoreArchiveReader {
    /// A reader of the two analytics buckets.
    #[must_use]
    pub fn new(
        store: Arc<dyn ObjectStore>,
        raw_bucket: impl Into<String>,
        pii_bucket: impl Into<String>,
    ) -> Self {
        Self {
            store,
            raw_bucket: raw_bucket.into(),
            pii_bucket: pii_bucket.into(),
        }
    }

    fn bucket(&self, bucket: ArchiveBucket) -> &str {
        match bucket {
            ArchiveBucket::Events => &self.raw_bucket,
            ArchiveBucket::Pii => &self.pii_bucket,
        }
    }
}

fn read_error(error: StoreError) -> ArchiveReadError {
    match error {
        StoreError::NotFound => ArchiveReadError::NotFound,
        other => ArchiveReadError::Unavailable(other.to_string()),
    }
}

#[async_trait::async_trait]
impl ArchiveReader for StoreArchiveReader {
    async fn list(
        &self,
        bucket: ArchiveBucket,
        prefix: &str,
    ) -> Result<Vec<String>, ArchiveReadError> {
        self.store
            .list_keys(self.bucket(bucket), prefix)
            .await
            .map_err(read_error)
    }

    async fn get(&self, bucket: ArchiveBucket, key: &str) -> Result<Vec<u8>, ArchiveReadError> {
        let bucket = self.bucket(bucket);
        let head = self
            .store
            .head(bucket, key)
            .await
            .map_err(read_error)?
            .ok_or(ArchiveReadError::NotFound)?;
        self.store
            .read_range(bucket, key, 0..head.size)
            .await
            .map_err(read_error)
    }

    async fn delete(&self, bucket: ArchiveBucket, key: &str) -> Result<(), ArchiveReadError> {
        // Every version and delete marker (the buckets are versioned): a purge must leave no
        // recoverable copy. A missing key counts as deleted.
        self.store
            .delete_all_versions(self.bucket(bucket), key)
            .await
            .map(|_| ())
            .map_err(read_error)
    }
}

/// The reader of this environment's archive, or `None` without a files store. In development
/// with `create_buckets` the buckets `<prefix>-analytics-raw` (30-day expiry) and
/// `<prefix>-analytics-pii` (7-day expiry) are created like SV5's `llm-logs` bucket; a failure
/// leaves the reconciler off for this run. `None` covers both "not configured" and "setup
/// failed": the plugin purge does not read it as an empty archive, it refuses to delete unless
/// Postgres proves the archive was never provisioned (`AnalyticsPluginPurge`).
pub(crate) async fn archive_reader(
    files: &crate::FilesHandle,
    provision: bool,
) -> Option<Arc<dyn ArchiveReader>> {
    use crate::relocation::storage::{bucket_name, suffix};
    let prefix = &files.config.bucket_prefix;
    let raw = bucket_name(prefix, suffix::ANALYTICS_RAW);
    let pii = bucket_name(prefix, suffix::ANALYTICS_PII);
    // Registered whatever the provisioning says: the move's inventory (OV4f D4).
    files.inventory.register(&raw);
    files.inventory.register(&pii);
    if !files.store.is_available() {
        tracing::info!("the analytics archive is not read: no files store is available");
        return None;
    }
    if files.config.provisions_buckets(provision) {
        let buckets = [
            (&raw, "analytics-raw", RAW_EXPIRY_DAYS),
            (&pii, "analytics-pii", PII_EXPIRY_DAYS),
        ];
        for (bucket, role, days) in buckets {
            let outcome = tokio::time::timeout(
                crate::wiring::BUCKET_SETUP_TIMEOUT,
                files.store.ensure_expiring_bucket(bucket, days),
            )
            .await;
            if !matches!(outcome, Ok(Ok(()))) {
                // The role, not the bucket name: names carry the deployment's bucket prefix.
                tracing::warn!(
                    bucket = role,
                    "an analytics archive bucket could not be set up; the reconciler is off this run"
                );
                return None;
            }
        }
    }
    Some(Arc::new(StoreArchiveReader::new(
        files.store.clone(),
        raw,
        pii,
    )))
}

#[derive(Clone)]
struct CollectState {
    service: wrapt_analytics::Service,
    deps: AnalyticsDeps,
    identity: Identity,
    accounts: Arc<[Uuid]>,
}

/// The principal must be a service account holding `web:admin` whose id is in
/// `[analytics] collect_accounts` (the id comes from identity's cached authentication, not from
/// the token id). Empty configuration fails closed.
async fn require_collect(
    state: &CollectState,
    cx: &Ctx,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    let principal = cx.principal();
    let permitted = principal.kind == PrincipalKind::ServiceAccount
        && !state.accounts.is_empty()
        && "web".parse::<ModuleName>().is_ok_and(|module| {
            principal
                .scopes
                .as_ref()
                .is_some_and(|scopes| scopes.grants_module(module, ScopeLevel::Admin))
        });
    if permitted {
        let authentication = state
            .identity
            .authenticate(&CredentialRequest {
                headers,
                listener: Listener::Sandbox,
                peer_ip: None,
            })
            .await?;
        if let Authentication::ServiceAccount { account_id, .. } = authentication
            && state.accounts.contains(&account_id)
        {
            return Ok(());
        }
    }
    Err(ApiError::from_code(ErrorCode::Forbidden).with_detail(
        "The collect snapshot requires a configured collect service account with web:admin.",
    ))
}

/// The purge handler (PL7, ADR-0115) and the hook that clears its fence when the plugin is
/// enabled again; the gate opens after it.
/// Analytics' write handle of the Directory, which its manifest names as optional.
fn directory(p: &Platform) -> Arc<dyn wrapt_directory_api::DirectoryWrites> {
    super::directory::writes_of(p, wrapt_analytics_api::MODULE)
}

/// The privacy handler over the platform handles.
#[doc(hidden)]
#[must_use]
pub fn privacy(p: &Platform) -> wrapt_analytics::AnalyticsPrivacy {
    wrapt_analytics::AnalyticsPrivacy::new(deps(p))
        .with_email_pepper(email_pepper(p))
        .with_directory(directory(p))
}

fn register_purge(p: &Platform) {
    let search = Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        projects: None,
    }));
    p.plugin_purges.register(Arc::new(
        wrapt_analytics::AnalyticsPluginPurge::new(deps(p), search)
            // A/B empties its own first-exposure table (ADR-0002): Analytics never truncates
            // another module's table.
            .with_derived(super::ab_derived::derived_purges(p))
            .with_directory(directory(p)),
    ));
    let for_enable = deps(p);
    p.plugin_gate.on_enable(
        wrapt_analytics_api::MODULE,
        Arc::new(move |started| {
            let deps = for_enable.clone();
            Box::pin(async move {
                let cx = Ctx::system("analytics.enable", deps.clock.clone());
                // Only a fence set before this enable began: a later purge keeps it.
                wrapt_analytics::clear_purge_fence_before(&deps, &cx, started)
                    .await
                    .map_err(|e| e.to_string())?;
                // The product users of the people in Contacts, asserted at once.
                wrapt_analytics::request_directory_identifiers(&deps, &cx, started).await
            })
        }),
    );
}

/// The header a collector instance reports its state in (`accepting` or `quiesced`).
const COLLECT_STATE_HEADER: &str = "x-collect-state";
/// The header that names the collector instance (the pod incarnation id).
const COLLECT_INSTANCE_HEADER: &str = "x-collect-instance";

async fn snapshot(
    axum::extract::State(state): axum::extract::State<CollectState>,
    cx: wrapt_http::Ctx,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require_collect(&state, &cx, &headers).await?;
    // The purge quiescence protocol (PL7): remember which instance reported which state.
    if let Some(instance) = headers
        .get(COLLECT_INSTANCE_HEADER)
        .and_then(|v| v.to_str().ok())
    {
        let reported = headers
            .get(COLLECT_STATE_HEADER)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("accepting");
        wrapt_analytics::record_collector_seen(&state.deps, &cx, instance, reported)
            .await
            .map_err(ApiError::from)?;
    }
    let document = state
        .service
        .collect_snapshot(&cx)
        .await
        .map_err(|e| match e {
            wrapt_analytics_api::AnalyticsError::Disabled => {
                ApiError::from_code(ErrorCode::ServiceUnavailable)
                    .with_detail("The analytics module is turned off.")
            }
            other => ApiError::from(other),
        })?;
    let tag = wrapt_analytics::snapshot_etag(&document).map_err(ApiError::from)?;
    let matches = headers
        .get_all(IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| t.trim().trim_start_matches("W/") == tag || t.trim() == "*");
    let mut response = if matches {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        axum::Json(&document).into_response()
    };
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&tag) {
        headers.insert(ETAG, value);
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    build(app, late.product_tools.clone());
}

/// What Analytics adds to the shell: the proposal kind `product.event_definition` (an agent's
/// proposed event), the tracking-health alert for an event's owner (DT6b I4, PA-FR-48), and the
/// proposal gate `product.propose_event` files through.
pub(crate) fn shell(parts: &mut super::shell_parts::ShellParts, late: &super::lates::Lates) {
    let tools = late.product_tools.clone();
    parts.proposals(wrapt_analytics::apply_handlers(&tools));
    parts.inbox(
        wrapt_analytics_api::MODULE,
        wrapt_analytics::inbox_types(),
        wrapt_analytics::inbox_describers(),
    );
    parts.bind(move |_, shell| {
        tools.set_gate(shell.proposals());
    });
}

fn build(app: &mut AppBuilder, tools: wrapt_analytics::LateProductTools) {
    app.module(wrapt_analytics_api::MODULE, wrapt_analytics::SCHEMA)
        .migrations(wrapt_analytics::migrator_spec())
        .graph(wrapt_analytics::module_graph())
        .events(wrapt_analytics::account_module_events())
        .events(wrapt_analytics::module_events());
    app.registry_source_with(|db| wrapt_analytics::registry_source(db.clone()));
    // `MET-n` in ⌘K and /search.
    app.search_provider_with(|db| wrapt_analytics::search_provider(db.clone()));
    for spec in wrapt_analytics::settings() {
        app.setting(spec);
    }
    // The REST routes and the `product` tools share one service, so one executor: the pool of
    // four agent queries and the response cache (plan DT4 D16).
    let shared: Arc<OnceLock<wrapt_analytics::Service>> = Arc::new(OnceLock::new());
    for tool in wrapt_analytics::mcp_tools(tools.clone()) {
        app.mcp_tool(tool);
    }
    app.job_kind_with({
        let shared = shared.clone();
        move |p| {
            // Tools run in every process role.
            tools.set(shared_service(&shared, p));
            register_purge(p);
            wrapt_analytics::salts_job(deps(p))
        }
    });
    // ADR-0112 (PJ7): the first-project backfill of properties and annotations, and the module's
    // reports to the rollout gate (`analytics`, and `web` through the property count). The reports
    // are registered before the platform exists, so the job factory binds their handles.
    let late = wrapt_analytics::LateAnalytics::new();
    app.project_adoption(wrapt_analytics::adoption(late.clone()));
    // Web is a removable plugin (PL7): it reports complete while it is not enabled.
    let web_gate: Arc<OnceLock<crate::plugin_gate::PluginGate>> = Arc::new(OnceLock::new());
    app.project_adoption(super::web::gated_adoption(
        wrapt_web::web_adoption(wrapt_analytics::property_adoption(late.clone())),
        web_gate.clone(),
    ));
    app.job_kind_with(move |p| {
        let _ = web_gate.set(p.plugin_gate.clone());
        late.bind(deps(p));
        wrapt_analytics::project_backfill_job(deps(p))
    });
    app.schedule(wrapt_analytics::project_backfill_schedule());
    // ADR-0112 (PJ7 T7): the property to project dimension, pushed every ten minutes.
    app.job_kind_with(|p| wrapt_analytics::property_project_job(deps(p)));
    app.schedule(wrapt_analytics::property_project_schedule());
    // Retention of the bookkeeping tables (retention plan D1); runs while the plugin is off.
    app.job_kind_with(|p| wrapt_analytics::retention_logs::retention_job((*p.retention).clone()));
    app.schedule(wrapt_analytics::retention_logs::retention_schedule());
    app.job_kind_with(|p| wrapt_analytics::peak_rates_job(deps(p)));
    app.schedule(wrapt_analytics::salts_schedule());
    app.schedule(wrapt_analytics::peak_rates_schedule());
    app.job_kind_with(|p| wrapt_analytics::reconcile_job(deps(p)));
    app.schedule(wrapt_analytics::reconcile_schedule());
    app.job_kind_with(|p| wrapt_analytics::identity_job(identity_deps(p)));
    app.schedule(wrapt_analytics::identity_schedule());
    app.job_kind_with(|p| {
        wrapt_analytics::sessions_job_with(deps(p), super::web::session_rules_source(p))
    });
    app.schedule(wrapt_analytics::sessions_schedule());
    app.job_kind_with(|p| {
        wrapt_analytics::sessions_nightly_job_with(deps(p), super::web::session_rules_source(p))
    });
    app.schedule(wrapt_analytics::sessions_nightly_schedule());
    // Change attribution (DT6 D3, D8): the app-version source (its factory also fills the task
    // consumer's handles), the done-task consumer, the campaign source and the readout refresh.
    let attribution = wrapt_analytics::LateAttribution::new();
    app.consumer(wrapt_analytics::annotations_tasks_consumer(
        attribution.clone(),
    ));
    app.job_kind_with(move |p| {
        wrapt_analytics::app_version_job(&attribution_deps(p), &attribution)
    });
    app.schedule(wrapt_analytics::app_version_schedule());
    app.job_kind_with(|p| wrapt_analytics::campaigns_job(&attribution_deps(p)));
    app.schedule(wrapt_analytics::campaigns_schedule());
    app.job_kind_with(|p| wrapt_analytics::impact_refresh_job(deps(p)));
    app.schedule(wrapt_analytics::impact_refresh_schedule());
    app.job_kind_with(|p| wrapt_analytics::metric_daily_today_job(deps(p)));
    app.schedule(wrapt_analytics::metric_daily_today_schedule());
    app.job_kind_with(|p| wrapt_analytics::metric_daily_nightly_job(deps(p)));
    app.schedule(wrapt_analytics::metric_daily_nightly_schedule());
    app.job_kind_with(|p| wrapt_analytics::metric_daily_backfill_job(deps(p)));
    // Tracking health (DT6b I4): key events against their same-weekday baseline and violation
    // rate; an alert is an event that the shell turns into an Inbox item for the event's owner.
    app.job_kind_with(|p| wrapt_analytics::tracking_health_job(deps(p)));
    app.schedule(wrapt_analytics::tracking_health_schedule());
    app.job_kind_with(|p| wrapt_analytics::dedupe_job(deps(p)));
    app.schedule(wrapt_analytics::dedupe_schedule());
    app.job_kind_with(|p| wrapt_analytics::optimize_job(deps(p)));
    app.schedule(wrapt_analytics::optimize_schedule());
    app.job_kind_with(|p| wrapt_analytics::compaction_job(deps(p)));
    app.schedule(wrapt_analytics::compaction_schedule());
    app.job_kind_with(|p| wrapt_analytics::pii_scan_job(deps(p)));
    app.schedule(wrapt_analytics::pii_scan_schedule());
    // CC6 D18, D19: the CRM sync job, its six-hourly full run and the consumer that triggers it.
    // The consumer enqueues through the platform's late jobs handle, bound by the job factory.
    let sync_jobs = wrapt_analytics::CrmSyncJobs::new();
    app.consumer(wrapt_analytics::crm_sync_consumer(sync_jobs.clone()));
    app.job_kind_with(move |p| {
        sync_jobs.bind(p.late_jobs.clone());
        // The CRM is optional (PL7): the sync idles while the CRM plugin is not enabled.
        let (spec, handler) = wrapt_analytics::crm_sync_job(crm_sync_deps(p));
        (
            spec,
            Arc::new(CrmOptional {
                inner: handler,
                crm: wrapt_plugins_api::Optional::bound(
                    wrapt_crm_api::MODULE,
                    Arc::new(p.plugin_gate.clone()),
                    Arc::new(()),
                ),
            }) as Arc<dyn wrapt_jobs::JobHandler>,
        )
    });
    app.schedule(wrapt_analytics::crm_sync_schedule());
    // DR4 task 6: the Directory sync takes the base dimensions over from the CRM sync once the
    // Directory serves; the plugin gate holds it while the Directory is not enabled.
    app.job_kind_with(|p| wrapt_analytics::directory_sync_job(directory_sync_deps(p)));
    app.schedule(wrapt_analytics::directory_sync_schedule());
    // The product users and accounts of the people and accounts in the Directory (ADR-0126
    // section 7); held while the Directory is not enabled.
    app.job_kind_with(|p| {
        wrapt_analytics::directory_identifiers_job(wrapt_analytics::DirectoryIdentifiersDeps {
            base: deps(p),
            directory: directory(p),
        })
    });
    app.schedule(wrapt_analytics::directory_identifiers_schedule());
    app.job_kind_with(|p| wrapt_analytics::erasure_delete_job(deps(p)));
    app.schedule(wrapt_analytics::erasure_delete_schedule());
    app.job_kind_with(|p| wrapt_analytics::erasure_purge_job(deps(p)));
    app.schedule(wrapt_analytics::erasure_purge_schedule());
    // C15 (ADR-0019, plan DT3 D23): erasure, access, and the sweeper rules `analytics.identities`
    // (25 months after last activity) and `analytics.erasure_tombstones` (60 days).
    app.privacy_with(|p| wrapt_analytics::privacy_entry(Arc::new(privacy(p))));
    // Development seed: PA-FR-25's initial metric drafts (DT4b B7). Idempotent; the owner
    // confirms them before anything is certified.
    let seeded = shared.clone();
    app.seeder(wrapt_analytics_api::MODULE, move |p, cx| {
        let service = shared_service(&seeded, p);
        Box::pin(async move {
            wrapt_analytics::seed_initial_catalog(&service, cx)
                .await
                .map(|_| ())
        })
    });
    app.routes_with(move |p| wrapt_analytics::routes_with_service(shared_service(&shared, p)));
    app.internal_routes_with(|p| {
        Router::new()
            .route("/analytics/collect/snapshot", get(snapshot))
            .with_state(CollectState {
                service: wrapt_analytics::service(deps(p)),
                deps: deps(p),
                identity: p.identity.clone(),
                accounts: p.analytics.collect_accounts.clone().into(),
            })
    });
    app.clickhouse_schema(schema_spec());
}
