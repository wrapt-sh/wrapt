//! Fictional callers and a real service over a test database.
#![allow(dead_code)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::json;
use tokio::sync::Notify;
use uuid::Uuid;
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::migrate::{Databases, Migration, SchemaSpec, run};
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::id::UserId;
use wrapt_core::principal::{
    DataClass, DataClassSet, Principal, PrincipalKind, Role, Scope, ScopeSet,
};
use wrapt_core::time::ManualClock;
use wrapt_core::{Actor, Ctx};
use wrapt_db::{Schema, Tx};
use wrapt_events::{Emitter, EventSpec, Events, ModuleEvents};
use wrapt_integrations_api::events::ConnectionConnectedV1;
use wrapt_integrations_api::stripe::{
    RateProfile, StripeApiError, StripeListParams, StripeObjectKind, StripePage, StripeRaw,
};
use wrapt_integrations_api::{ConnectionId, StripeApi};
use wrapt_jobs::{Generation, JobCtx, JobError, JobHandler, JobSpec, Jobs, LateJobs};
use wrapt_revenue::NoRunner;
use wrapt_revenue::raw::{RawRow, SourceRef, WriteError, WriteHooks};
use wrapt_revenue::testing::{
    FakeCrm, FakeIntegrations, FakeKeyWrapper, FakeRawArchive, FakeRunner, FakeStarter, FakeStripe,
};
use wrapt_revenue::{LateInbox, LateRevenue, RevenueAdmins, RevenueDeps};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_shell_api::{
    InboxDraft, InboxItemId, InboxService, RaiseKind, RaiseOutcome, Raised, ShellError,
};
use wrapt_testkit::{TestDb, manual_clock};

pub fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

pub fn classes(list: &[DataClass]) -> DataClassSet {
    DataClassSet::from_iter(list.iter().copied())
}

pub fn principal(
    role: Role,
    kind: PrincipalKind,
    dcs: &[DataClass],
    scopes: Option<&[&str]>,
) -> Principal {
    let p = Principal::new(user(1), role, kind).with_data_classes(classes(dcs));
    match scopes {
        Some(list) => p.with_scopes(
            list.iter()
                .map(|s| s.parse::<Scope>().unwrap())
                .collect::<ScopeSet>(),
        ),
        None => p,
    }
}

pub fn member(dcs: &[DataClass]) -> Principal {
    principal(Role::Member, PrincipalKind::Session, dcs, None)
}
pub fn admin(dcs: &[DataClass]) -> Principal {
    principal(Role::Admin, PrincipalKind::Session, dcs, None)
}
pub fn guest(dcs: &[DataClass]) -> Principal {
    principal(Role::Guest, PrincipalKind::Session, dcs, None)
}
pub fn agent(dcs: &[DataClass], scopes: &[&str]) -> Principal {
    principal(Role::Member, PrincipalKind::Agent, dcs, Some(scopes))
}

pub struct World {
    pub test: TestDb,
    pub clock: Arc<ManualClock>,
    pub deps: RevenueDeps,
    pub events: Events,
    pub jobs: Jobs,
    pub stripe: FakeStripe,
    pub integrations: FakeIntegrations,
    pub late: LateRevenue,
    pub ch: Option<Ch>,
    pub archive: FakeRawArchive,
    pub keys: FakeKeyWrapper,
    pub runner: FakeRunner,
    pub starter: FakeStarter,
    pub crm: FakeCrm,
    pub graph: wrapt_graph::Graph,
    pub inbox: FakeInbox,
    pub admins: FakeAdmins,
    pub late_inbox_cell: LateInbox,
}

/// A prefixed ClickHouse with the revenue schema applied.
pub struct Ch {
    pub test: TestClickHouse,
    pub handle: ClickHouse,
    pub dbs: Databases,
}

impl Ch {
    pub fn raw(&self) -> String {
        self.dbs.get("revenue_raw").unwrap().to_owned()
    }

    pub async fn strings(&self, sql: &str) -> Vec<String> {
        self.handle
            .client()
            .query_raw(sql)
            .fetch_all::<String>()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    pub async fn count(&self, sql: &str) -> u64 {
        self.handle
            .client()
            .query_raw(sql)
            .fetch_one::<u64>()
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }
}

/// The revenue ClickHouse schema applied to fresh prefixed databases; `None` (skipped) without
/// `WRAPT_TEST_CLICKHOUSE_*`.
pub async fn clickhouse(name: &str) -> Option<Ch> {
    let test = TestClickHouse::require(name)?;
    test.ensure_dict_user().await;
    let dbs = test.databases(&["revenue_raw", "revenue_dict", "revenue_api"]);
    let handle = test.handle(dbs.clone());
    let migrations: &'static [Migration] = Box::leak(
        wrapt_revenue_clickhouse::SCHEMA
            .migrations
            .iter()
            .map(|m| Migration {
                version: m.version,
                name: m.name,
                sql: m.sql,
            })
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    let spec = SchemaSpec {
        owner: wrapt_revenue_clickhouse::SCHEMA.owner,
        databases: wrapt_revenue_clickhouse::SCHEMA.databases,
        ledger_database: wrapt_revenue_clickhouse::SCHEMA.ledger_database,
        migrations,
    };
    run(&handle, &spec, &dbs, &test.lock()).await.unwrap();
    Some(Ch { test, handle, dbs })
}

/// Stands in for the integrations service's `integrations.connection.connected` event type.
fn connection_events() -> ModuleEvents {
    ModuleEvents {
        schema: Schema::new("integrations"),
        module: "integrations",
        emitter: Emitter::Platform,
        events: vec![
            EventSpec::new("integrations.connection.connected").version::<ConnectionConnectedV1>(1),
        ],
        describer: None,
    }
}

/// Stands in for Analytics' `product.account.*` events.
fn product_events() -> ModuleEvents {
    use wrapt_analytics_api::events::{
        ACCOUNT_CREATED, ACCOUNT_UPDATED, AccountCreatedV1, AccountUpdatedV1,
    };
    ModuleEvents {
        schema: Schema::new("analytics"),
        module: "product",
        emitter: Emitter::Platform,
        events: vec![
            EventSpec::new(ACCOUNT_CREATED).version::<AccountCreatedV1>(1),
            EventSpec::new(ACCOUNT_UPDATED).version::<AccountUpdatedV1>(1),
        ],
        describer: None,
    }
}

/// Stands in for the CRM's events Revenue listens to.
fn crm_events() -> ModuleEvents {
    use wrapt_crm_api::{
        CompanyAccountLinkedV1, CompanyAccountUnlinkedV1, CompanyDomainAddedV1,
        CompanyDomainRemovedV1,
    };
    ModuleEvents {
        schema: Schema::new("crm"),
        module: "crm",
        emitter: Emitter::Platform,
        events: vec![
            EventSpec::new("crm.company_account.linked").version::<CompanyAccountLinkedV1>(1),
            EventSpec::new("crm.company_account.unlinked").version::<CompanyAccountUnlinkedV1>(1),
            EventSpec::new("crm.company.domain_added").version::<CompanyDomainAddedV1>(1),
            EventSpec::new("crm.company.domain_removed").version::<CompanyDomainRemovedV1>(1),
            EventSpec::new("crm.company.merged").version::<wrapt_crm_api::CompanyMergedV1>(1),
        ],
        describer: None,
    }
}

/// Stands in for the Directory's organization merge event Revenue listens to.
fn directory_events() -> ModuleEvents {
    ModuleEvents {
        schema: Schema::new("directory"),
        module: "directory",
        emitter: Emitter::Platform,
        events: vec![
            EventSpec::new("directory.organization.merged")
                .version::<wrapt_directory_api::EntityMergedV1>(1),
        ],
        describer: None,
    }
}

/// The CRM's company prefix in the graph, as the CRM registers it.
fn crm_graph() -> wrapt_graph::ModuleGraph {
    wrapt_graph::ModuleGraph {
        schema: Schema::new("crm"),
        module: "crm",
        prefixes: Box::leak(Box::new([wrapt_graph::PrefixSpec {
            prefix: wrapt_crm_api::COMPANY,
            module: "crm",
            entity_type: "company",
            children: &[],
            autodetect: false,
            route: "/crm/companies/{key}",
            previous_owner: None,
        }])),
        namespaces: &[],
        link_kinds: &[],
    }
}

/// Stands in for the integrations service's `integrations.sync` job.
struct SyncStandIn;

impl JobHandler for SyncStandIn {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(std::future::ready(Ok(())))
    }
}

/// A point a test can hold a job at: `pass` returns at once unless armed, then it reports that it
/// was reached and waits for `release`.
#[derive(Default)]
pub struct Gate {
    armed: AtomicBool,
    entered: Notify,
    release: Notify,
}

impl Gate {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn arm(&self) {
        self.armed.store(true, Ordering::SeqCst);
    }

    pub async fn pass(&self) {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
    }

    pub async fn wait_entered(&self) {
        self.entered.notified().await;
    }

    pub fn release(&self) {
        self.release.notify_one();
    }
}

/// The in-memory Stripe, held after a `retrieve` has its answer (the response is in flight).
struct PausingStripe {
    inner: FakeStripe,
    gate: Option<Arc<Gate>>,
    /// Advances the manual clock by this much after each retrieve answered (a slow response).
    slow: Option<(Arc<ManualClock>, jiff::SignedDuration)>,
}

#[async_trait]
impl StripeApi for PausingStripe {
    async fn retrieve(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        kind: StripeObjectKind,
        id: &str,
        expand: &[&str],
    ) -> Result<Option<StripeRaw>, StripeApiError> {
        let answer = self.inner.retrieve(cx, connection, kind, id, expand).await;
        if let Some(gate) = &self.gate {
            gate.pass().await;
        }
        if let Some((clock, step)) = &self.slow {
            clock.advance(*step);
        }
        answer
    }

    async fn list_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        kind: StripeObjectKind,
        params: StripeListParams,
        profile: RateProfile,
    ) -> Result<StripePage, StripeApiError> {
        self.inner
            .list_page(cx, connection, kind, params, profile)
            .await
    }

    async fn invoice_lines_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        invoice_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        self.inner
            .invoice_lines_page(cx, connection, invoice_id, starting_after)
            .await
    }

    async fn subscription_items_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        subscription_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        self.inner
            .subscription_items_page(cx, connection, subscription_id, starting_after)
            .await
    }

    async fn refunds_for_charge_page(
        &self,
        cx: &Ctx,
        connection: ConnectionId,
        charge_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        self.inner
            .refunds_for_charge_page(cx, connection, charge_id, starting_after)
            .await
    }
}

/// Holds the raw writer before it writes (after the retrieve, before `served_gen`).
struct PauseWrite(Arc<Gate>, Arc<dyn WriteHooks>);

#[async_trait]
impl WriteHooks for PauseWrite {
    async fn before_write(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        batch: Uuid,
        rows: &mut Vec<RawRow>,
    ) -> Result<Vec<String>, WriteError> {
        self.0.pass().await;
        self.1.before_write(tx, source, batch, rows).await
    }

    async fn archive_event(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        event: &wrapt_revenue::raw::EventRecord<'_>,
    ) -> Result<(), WriteError> {
        self.1.archive_event(tx, source, event).await
    }
}

/// Holds the raw writer just before its inserts (`insert`) and after them (`complete`).
pub struct HoldInsert {
    pub insert: Option<Arc<Gate>>,
    pub complete: Option<Arc<Gate>>,
    pub before_complete: Option<Arc<Gate>>,
    pub inner: Arc<dyn WriteHooks>,
}

#[async_trait]
impl WriteHooks for HoldInsert {
    async fn before_write(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        batch: Uuid,
        rows: &mut Vec<RawRow>,
    ) -> Result<Vec<String>, WriteError> {
        self.inner.before_write(tx, source, batch, rows).await
    }

    async fn archive_event(
        &self,
        tx: &mut Tx,
        source: &SourceRef,
        event: &wrapt_revenue::raw::EventRecord<'_>,
    ) -> Result<(), WriteError> {
        self.inner.archive_event(tx, source, event).await
    }

    async fn before_insert(&self, source: &SourceRef, batch: Uuid) -> Result<(), WriteError> {
        if let Some(gate) = &self.insert {
            gate.pass().await;
        }
        self.inner.before_insert(source, batch).await
    }

    async fn before_complete(&self, source: &SourceRef, batch: Uuid) -> Result<(), WriteError> {
        if let Some(gate) = &self.before_complete {
            gate.pass().await;
        }
        self.inner.before_complete(source, batch).await
    }

    async fn after_insert(&self, tx: &mut Tx, source: &SourceRef) -> Result<(), WriteError> {
        if let Some(gate) = &self.complete {
            gate.pass().await;
        }
        self.inner.after_insert(tx, source).await
    }
}

/// Holds a job after its handler returned and before the job row is completed.
struct AfterRun {
    inner: Arc<dyn JobHandler>,
    gate: Arc<Gate>,
}

impl JobHandler for AfterRun {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let result = self.inner.run(job).await;
            self.gate.pass().await;
            result
        })
    }
}

/// The fake archive, held before it stores (`put_gate`) and after it stored, before it answers
/// (`stored_gate`).
pub struct GatedArchive {
    inner: FakeRawArchive,
    put_gate: Option<Arc<Gate>>,
    stored_gate: Option<Arc<Gate>>,
    /// The first `put` stores the object and then answers with an error (the answer is lost);
    /// the put gate holds the later ones.
    answer_lost: std::sync::atomic::AtomicBool,
}

#[async_trait]
impl wrapt_revenue::RawArchive for GatedArchive {
    async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<(), wrapt_revenue::ArchiveError> {
        if self.answer_lost.swap(false, Ordering::SeqCst) {
            self.inner.put(key, bytes).await?;
            return Err(wrapt_revenue::ArchiveError::Unavailable("timeout".into()));
        }
        if let Some(gate) = &self.put_gate {
            gate.pass().await;
        }
        self.inner.put(key, bytes).await?;
        if let Some(gate) = &self.stored_gate {
            gate.pass().await;
        }
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>, wrapt_revenue::ArchiveError> {
        self.inner.get(key).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, wrapt_revenue::ArchiveError> {
        self.inner.list(prefix).await
    }

    async fn delete(&self, key: &str) -> Result<(), wrapt_revenue::ArchiveError> {
        self.inner.delete(key).await
    }
}

/// What a test may change about the world.
pub struct Options {
    pub budget: std::time::Duration,
    /// Holds `retrieve` after the answer was computed.
    pub retrieve_gate: Option<Arc<Gate>>,
    /// Advances the clock by this much after every `retrieve` answered.
    pub retrieve_advance: Option<jiff::SignedDuration>,
    /// Holds the raw write.
    pub write_gate: Option<Arc<Gate>>,
    /// Holds the raw write just before its ClickHouse inserts.
    pub insert_gate: Option<Arc<Gate>>,
    /// Holds the raw write after its inserts, before the completion.
    pub complete_gate: Option<Arc<Gate>>,
    /// Holds the raw write once its inserts are answered, right before the completion transaction.
    pub before_complete_gate: Option<Arc<Gate>>,
    /// Holds the fetch job after its handler returned.
    pub after_fetch_gate: Option<Arc<Gate>>,
    /// Holds an archive `put` before it stores the object.
    pub archive_put_gate: Option<Arc<Gate>>,
    /// Holds an archive `put` after it stored the object, before it answers.
    pub archive_stored_gate: Option<Arc<Gate>>,
    /// The first archive `put` stores the object and then answers with a timeout error.
    pub archive_answer_lost: bool,
    /// A configured fake dbt runner instead of none.
    pub runner: bool,
    /// The real `revenue.build` workflow behind the tick instead of the recording starter.
    pub workflow: Option<WorkflowOptions>,
}

/// The pieces a workflow test replaces.
#[derive(Default)]
pub struct WorkflowOptions {
    pub after: Option<Arc<dyn wrapt_revenue::AfterPublish>>,
    pub faults: Option<Arc<dyn wrapt_revenue::PublishFaults>>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            budget: RevenueDeps::BACKFILL_BUDGET,
            retrieve_gate: None,
            retrieve_advance: None,
            write_gate: None,
            insert_gate: None,
            complete_gate: None,
            before_complete_gate: None,
            after_fetch_gate: None,
            archive_put_gate: None,
            archive_stored_gate: None,
            archive_answer_lost: false,
            runner: false,
            workflow: None,
        }
    }
}

impl World {
    pub async fn new() -> Self {
        Self::build(false, "world", Options::default())
            .await
            .unwrap()
    }

    /// As [`new`](Self::new) with a configured (fake) dbt runner and a recording build starter.
    pub async fn with_runner() -> Self {
        Self::build(
            false,
            "world",
            Options {
                runner: true,
                ..Options::default()
            },
        )
        .await
        .unwrap()
    }

    /// A ClickHouse, the fake runner and the real build workflow behind the tick.
    pub async fn with_workflow(name: &str, options: WorkflowOptions) -> Option<Self> {
        Self::build(
            true,
            name,
            Options {
                runner: true,
                workflow: Some(options),
                ..Options::default()
            },
        )
        .await
    }

    /// As [`with_runner`](Self::with_runner) with a ClickHouse; `None` when the tests have none.
    pub async fn with_clickhouse_and_runner(name: &str) -> Option<Self> {
        Self::build(
            true,
            name,
            Options {
                runner: true,
                ..Options::default()
            },
        )
        .await
    }

    /// As [`new`](Self::new) with a ClickHouse; `None` when the tests have none.
    pub async fn with_clickhouse(name: &str) -> Option<Self> {
        Self::build(true, name, Options::default()).await
    }

    /// As [`with_clickhouse`](Self::with_clickhouse) with a backfill budget.
    pub async fn with_budget(name: &str, budget: std::time::Duration) -> Option<Self> {
        Self::build(
            true,
            name,
            Options {
                budget,
                ..Options::default()
            },
        )
        .await
    }

    /// As [`with_clickhouse`](Self::with_clickhouse) with gates.
    pub async fn with_options(name: &str, options: Options) -> Option<Self> {
        Self::build(true, name, options).await
    }

    async fn build(clickhouse_wanted: bool, name: &str, options: Options) -> Option<Self> {
        let budget = options.budget;
        let ch = if clickhouse_wanted {
            Some(clickhouse(name).await?)
        } else {
            None
        };
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        // The admin who connects a source is recorded as its creator.
        sqlx::query(
            "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at)
             VALUES ($1, 'maya@wrapt.example', '@maya', 'Maya Example', 'admin', 'active', now(), now())",
        )
        .bind(user(1).as_uuid())
        .execute(test.admin())
        .await
        .unwrap();
        // The composition root owns deploy-time grants; reproduce the settings audit grant so a
        // setting written by the module (the OS7c namespace backfill) can be audited.
        sqlx::raw_sql(
            "GRANT USAGE ON SCHEMA audit TO harness_settings; GRANT INSERT ON audit.entry TO harness_settings",
        )
        .execute(test.admin())
        .await
        .unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_revenue::settings()
                    .into_iter()
                    .map(|s| ("revenue".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let late = LateRevenue::new();
        let inbox = FakeInbox::default();
        let admins = FakeAdmins::default();
        let late_inbox = LateInbox::new();
        late_inbox.bind(Arc::new(inbox.clone()), Arc::new(admins.clone()));
        let events = Events::builder()
            .module(wrapt_revenue::module_events())
            .module(connection_events())
            .module(product_events())
            .module(crm_events())
            .module(directory_events())
            .consumer(wrapt_revenue::connection_consumer(late.clone()))
            .consumer(wrapt_revenue::projections_consumer(late.clone()))
            .consumer(wrapt_revenue::crm_merged_consumer(late.clone()))
            .consumer(wrapt_revenue::inbox_consumer(
                late.clone(),
                late_inbox.clone(),
            ))
            .build()
            .unwrap();
        let late_jobs = LateJobs::new();
        let stripe = FakeStripe::new(clock.clone());
        let integrations = FakeIntegrations::new(clock.clone());
        let archive = FakeRawArchive::new();
        let keys = FakeKeyWrapper::new();
        let runner = FakeRunner::new();
        let starter = FakeStarter::new();
        let crm = FakeCrm::new();
        let graph = wrapt_graph::Graph::new(
            wrapt_graph::GraphRegistry::builder()
                .module(crm_graph())
                .module(wrapt_revenue::module_graph())
                .build()
                .unwrap(),
        );
        graph
            .sync_registry(test.db(), &Ctx::system("revenue.tests", clock.clone()))
            .await
            .unwrap();
        let hooks = RevenueDeps::archive_hooks(Arc::new(keys.clone()), clock.clone());
        let hooks: Arc<dyn WriteHooks> = match &options.write_gate {
            Some(gate) => Arc::new(PauseWrite(gate.clone(), hooks)),
            None => hooks,
        };
        let hooks: Arc<dyn WriteHooks> = if options.insert_gate.is_some()
            || options.complete_gate.is_some()
            || options.before_complete_gate.is_some()
        {
            Arc::new(HoldInsert {
                insert: options.insert_gate.clone(),
                complete: options.complete_gate.clone(),
                before_complete: options.before_complete_gate.clone(),
                inner: hooks,
            })
        } else {
            hooks
        };
        let deps = RevenueDeps {
            db: test.db().clone(),
            settings,
            clock: clock.clone(),
            runner: if options.runner {
                Arc::new(runner.clone())
            } else {
                Arc::new(NoRunner)
            },
            starter: match &options.workflow {
                Some(_) => Arc::new(wrapt_revenue::WorkflowStarter::new(late_jobs.clone())),
                None => Arc::new(starter.clone()),
            },
            events: events.clone(),
            jobs: late_jobs.clone(),
            stripe: if options.retrieve_gate.is_some() || options.retrieve_advance.is_some() {
                Arc::new(PausingStripe {
                    inner: stripe.clone(),
                    gate: options.retrieve_gate.clone(),
                    slow: options.retrieve_advance.map(|step| (clock.clone(), step)),
                })
            } else {
                Arc::new(stripe.clone())
            },
            integrations: Arc::new(integrations.clone()),
            clickhouse: ch.as_ref().map(|c| c.handle.clone()),
            write_hooks: hooks,
            archive: if options.archive_put_gate.is_some()
                || options.archive_stored_gate.is_some()
                || options.archive_answer_lost
            {
                Arc::new(GatedArchive {
                    inner: archive.clone(),
                    put_gate: options.archive_put_gate.clone(),
                    stored_gate: options.archive_stored_gate.clone(),
                    answer_lost: std::sync::atomic::AtomicBool::new(options.archive_answer_lost),
                })
            } else {
                Arc::new(archive.clone())
            },
            keys: Arc::new(keys.clone()),
            crm: Arc::new(crm.clone()),
            graph: graph.clone(),
            backfill_budget: budget,
            projects: None,
            router: None,
            directory_reads: None,
            directory: None,
        };
        late.set(deps.clone());
        let (spec, handler) = wrapt_revenue::backfill_job(deps.clone());
        let (fetch_spec, fetch_handler) = wrapt_revenue::fetch_job(deps.clone());
        let fetch_handler: Arc<dyn JobHandler> = match &options.after_fetch_gate {
            Some(gate) => Arc::new(AfterRun {
                inner: fetch_handler,
                gate: gate.clone(),
            }),
            None => fetch_handler,
        };
        let (drift_spec, drift_handler) = wrapt_revenue::drift_job(deps.clone());
        let (catalog_spec, catalog_handler) = wrapt_revenue::catalog_refetch_job(deps.clone());
        let (flush_spec, flush_handler) = wrapt_revenue::archive_flush_job(deps.clone());
        let (dict_spec, dict_handler) = wrapt_revenue::dict_push_job(deps.clone());
        let (replay_spec, replay_handler) = wrapt_revenue::replay_job(deps.clone());
        let (map_spec, map_handler) = wrapt_revenue::map_customers_job(deps.clone());
        let mut builder = Jobs::builder(clock.clone());
        if let Some(workflow) = &options.workflow {
            builder = builder.workflow_registration(wrapt_revenue::build_workflow_with(
                deps.clone(),
                workflow
                    .after
                    .clone()
                    .unwrap_or_else(|| Arc::new(wrapt_revenue::NoAfterPublish)),
                workflow.faults.clone(),
            ));
        }
        let jobs = builder
            .job_kind(spec, handler)
            .job_kind(fetch_spec, fetch_handler)
            .job_kind(drift_spec, drift_handler)
            .job_kind(catalog_spec, catalog_handler)
            .job_kind(flush_spec, flush_handler)
            .job_kind(replay_spec, replay_handler)
            .job_kind(map_spec, map_handler)
            .job_kind(dict_spec, dict_handler)
            .job_kind(
                JobSpec {
                    kind: "integrations.sync",
                    queue: "sync",
                    max_attempts: 1,
                    timeout: std::time::Duration::from_secs(60),
                    critical: false,
                },
                Arc::new(SyncStandIn),
            )
            .build()
            .unwrap();
        late_jobs.bind(&jobs);
        jobs.sync(
            test.db(),
            &Ctx::system("revenue.tests", clock.clone()),
            Generation(1),
        )
        .await
        .unwrap();
        Some(Self {
            test,
            clock,
            deps,
            events,
            jobs,
            stripe,
            integrations,
            late,
            ch,
            archive,
            keys,
            runner,
            starter,
            crm,
            graph,
            inbox,
            admins,
            late_inbox_cell: late_inbox,
        })
    }

    /// A bare `revenue.source` row (no connection behind it) for tests that call the writer
    /// directly: the archive outbox references the source.
    pub async fn bare_source(&self, key: &str) -> SourceRef {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id)
             VALUES ($1, $2, $2, $3, $4, '2024-11-20.acacia', 'usd', 'UTC', '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .bind(key)
        .bind(Uuid::now_v7())
        .bind(format!("acct_DT7cBare{key}"))
        .execute(self.test.admin())
        .await
        .unwrap();
        SourceRef {
            id,
            key: key.to_owned(),
        }
    }

    pub fn late_inbox(&self) -> LateInbox {
        self.late_inbox_cell.clone()
    }

    pub fn clock_now(&self) -> wrapt_core::Timestamp {
        wrapt_core::time::Clock::now(self.clock.as_ref())
    }

    pub fn system_cx(&self) -> Ctx {
        Ctx::system("revenue.tests", self.clock.clone())
    }

    /// Emits `integrations.connection.connected` for a connection and runs the consumers.
    pub async fn announce_connection(&self, connection_id: Uuid, provider: &str) {
        let cx = self.system_cx();
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, wrapt_revenue::SCHEMA, &cx)
            .await
            .unwrap();
        let draft = wrapt_events::EventDraft::new(
            "integrations.connection.connected",
            wrapt_events::Subject {
                reference: wrapt_core::refs::Ref::External(
                    wrapt_core::refs::ExternalRef::new(
                        "integrations",
                        &format!("connection:{connection_id}"),
                    )
                    .unwrap(),
                ),
                id: connection_id,
                version: None,
            },
            &ConnectionConnectedV1 {
                connection: wrapt_integrations_api::events::ConnectionFacts {
                    connection_id,
                    provider: provider.to_owned(),
                    scope_kind: wrapt_integrations_api::ScopeKind::Org,
                    display_name: "Fictional account".to_owned(),
                },
            },
            wrapt_events::AclSnapshot::org(),
        )
        .unwrap();
        self.events.emit_platform(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
        wrapt_testkit::events::drain(&self.events, self.test.db())
            .await
            .unwrap();
    }

    /// Runs due jobs; with `wait`, advances the manual clock over waits (night windows, snoozes).
    pub async fn run_jobs(&self, wait: bool) -> wrapt_testkit::jobs::DrainReport {
        let opts = wrapt_testkit::jobs::DrainOptions::new();
        let opts = if wait {
            opts.with_clock(self.clock.clone())
        } else {
            opts
        };
        wrapt_testkit::jobs::drain_until_idle(&self.jobs, self.test.db(), opts)
            .await
            .unwrap()
    }

    /// The outbox payloads of one event type, oldest first.
    pub async fn events_of(&self, kind: &str) -> Vec<serde_json::Value> {
        sqlx::query_scalar(
            "SELECT payload FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id",
        )
        .bind(kind)
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    pub fn cx(&self, principal: Principal) -> Ctx {
        Ctx::builder(
            Actor::User {
                user_id: principal.user_id,
            },
            principal,
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }

    /// Turns the module gate on or off for everyone.
    pub async fn gate(&self, on: bool) {
        let value = json!({"all":on,"groups":[],"users":[],"percentage":0});
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('revenue.enabled', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(value)
            .bind(json!({"type":"user","user_id":user(1)}))
            .bind(wrapt_core::time::Clock::now(self.clock.as_ref()))
            .execute(self.test.admin())
            .await
            .unwrap();
        self.deps.settings.load().await.unwrap();
    }
}

/// One Inbox item as the fake service keeps it.
#[derive(Debug, Clone)]
pub struct FakeItem {
    pub recipient: UserId,
    pub type_id: String,
    pub dedupe: Option<String>,
    pub title: String,
    pub body: String,
    pub open: bool,
}

/// An Inbox service with the real one's dedupe rule: an open item with the same recipient, type
/// and dedupe key is updated, not duplicated.
#[derive(Debug, Clone, Default)]
pub struct FakeInbox(Arc<std::sync::Mutex<Vec<FakeItem>>>);

impl FakeInbox {
    pub fn items(&self) -> Vec<FakeItem> {
        self.0.lock().unwrap().clone()
    }
    pub fn open(&self, type_id: &str) -> Vec<FakeItem> {
        self.items()
            .into_iter()
            .filter(|i| i.open && i.type_id == type_id)
            .collect()
    }
}

#[async_trait]
impl InboxService for FakeInbox {
    async fn raise(&self, _cx: &Ctx, draft: InboxDraft) -> Result<RaiseOutcome, ShellError> {
        let mut items = self.0.lock().unwrap();
        let mut raised = Vec::new();
        for recipient in &draft.recipients {
            let found = items.iter_mut().find(|i| {
                i.open
                    && i.recipient == *recipient
                    && i.type_id == draft.type_id
                    && i.dedupe.is_some()
                    && i.dedupe == draft.dedupe_key
            });
            let kind = if let Some(item) = found {
                item.title = draft.title.clone();
                item.body = draft.body_md.clone();
                RaiseKind::Updated
            } else {
                items.push(FakeItem {
                    recipient: *recipient,
                    type_id: draft.type_id.clone(),
                    dedupe: draft.dedupe_key.clone(),
                    title: draft.title.clone(),
                    body: draft.body_md.clone(),
                    open: true,
                });
                RaiseKind::Created
            };
            raised.push(Raised {
                recipient_id: *recipient,
                item_id: InboxItemId::new(),
                kind,
            });
        }
        Ok(RaiseOutcome {
            raised,
            dropped: Vec::new(),
        })
    }

    async fn resolve(&self, _cx: &Ctx, type_id: &str, dedupe_key: &str) -> Result<u32, ShellError> {
        let mut count = 0;
        for item in self.0.lock().unwrap().iter_mut() {
            if item.open && item.type_id == type_id && item.dedupe.as_deref() == Some(dedupe_key) {
                item.open = false;
                count += 1;
            }
        }
        Ok(count)
    }
}

/// The revenue admins, set by the test.
#[derive(Debug, Clone, Default)]
pub struct FakeAdmins(Arc<std::sync::Mutex<Vec<UserId>>>);

impl FakeAdmins {
    pub fn set(&self, users: &[UserId]) {
        *self.0.lock().unwrap() = users.to_vec();
    }
}

#[async_trait]
impl RevenueAdmins for FakeAdmins {
    async fn revenue_admins(&self) -> Result<Vec<UserId>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
}
