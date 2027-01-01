//! The `Jobs` handle, its builder and the deploy-time reconciler (plan D3).
//!
//! Registration has no global state: a cloneable [`Jobs`] is built once at composition from the
//! queues, job kinds (with handlers) and static schedules the binary knows. Building validates
//! everything, so a bad registration is a startup failure that names the item.
//!
//! Two functions put the definitions in the database. [`Jobs::sync`] is the **deploy-time
//! reconciler**: the deploy's migrate step calls it once per release, with the release's
//! [`Generation`], and a call with an older generation than the stored one changes nothing.
//! [`Jobs::check`] runs at every process start and never writes.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Weak};
use std::time::Duration;

use regex::Regex;
use serde_json::Value;
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_db::{Db, DbError, RetryPolicy, Tx, begin_bounded, retry_tx};

use crate::cron::{CronSchedule, format_local};
use crate::error::{JobsError, RegistryError};
use crate::handler::JobHandler;
use crate::metrics::Metrics;
use crate::wake::JobNotifier;
use crate::workflow::{WorkflowEntry, engine};
use crate::{SCHEMA, ScheduleId};
use crate::{Workflow, WorkflowRegistration, WorkflowVersion};

/// ADR-0007's initial queues and their cluster-wide concurrency limits.
pub const INITIAL_QUEUES: [QueueSpec; 8] = [
    QueueSpec::new("default", 16),
    QueueSpec::new("llm", 8),
    QueueSpec::new("stt", 4),
    QueueSpec::new("media", 4),
    QueueSpec::new("sync", 8),
    QueueSpec::new("webhooks", 8),
    QueueSpec::new("bulk", 2),
    QueueSpec::new("maintenance", 2),
];

const MAX_NAME_BYTES: usize = 100;
const MIN_TIMEOUT: Duration = Duration::from_secs(1);
const MAX_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

static DOTTED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$").unwrap_or_else(|_| unreachable!())
});
static QUEUE_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_]*$").unwrap_or_else(|_| unreachable!()));

/// A queue and its cluster-wide concurrency limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueSpec {
    /// The name: lower case letters, digits and underscores.
    pub name: &'static str,
    /// How many jobs of this queue run at once across every worker process.
    pub max_concurrency: u32,
}

impl QueueSpec {
    /// A queue.
    #[must_use]
    pub const fn new(name: &'static str, max_concurrency: u32) -> Self {
        Self {
            name,
            max_concurrency,
        }
    }
}

/// A job kind a module registers with its handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JobSpec {
    /// `module.verb`, such as `meetings.transcribe`.
    pub kind: &'static str,
    /// The queue jobs of this kind run on unless the draft names another.
    pub queue: &'static str,
    /// How many attempts a job may use (at least 1).
    pub max_attempts: u32,
    /// How long one attempt may run (1 second to 24 hours).
    pub timeout: Duration,
    /// Whether a discarded job of this kind raises an alert.
    pub critical: bool,
}

/// What to do about a fire time that was missed (the scheduler was down or late).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Misfire {
    /// Fire once for the latest missed occurrence.
    RunOnce,
    /// Fire nothing; wait for the next occurrence.
    Skip,
}

impl Misfire {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::RunOnce => "run_once",
            Self::Skip => "skip",
        }
    }
}

/// What to do when the previous job of a schedule has not finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overlap {
    /// Enqueue nothing.
    Skip,
    /// Enqueue anyway.
    Queue,
    /// Cancel the unfinished jobs, then enqueue.
    CancelPrevious,
}

impl Overlap {
    /// The stored value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::Queue => "queue",
            Self::CancelPrevious => "cancel_previous",
        }
    }
}

/// A schedule defined in code and reconciled into `jobs.schedule` by the deploy step.
#[derive(Debug, Clone, PartialEq)]
pub struct StaticSchedule {
    /// The unique name, `module.name`.
    pub name: &'static str,
    /// A standard 5-field cron pattern (minute resolution).
    pub cron: &'static str,
    /// The IANA zone the pattern is read in.
    pub timezone: &'static str,
    /// The job kind to enqueue.
    pub kind: &'static str,
    /// The job's arguments: a JSON object.
    pub args: Value,
    /// The queue, when not the kind's own.
    pub queue: Option<&'static str>,
    /// What to do about a missed fire time.
    pub misfire: Misfire,
    /// What to do when the previous job has not finished.
    pub overlap: Overlap,
}

/// The number that grows with every release, passed to [`Jobs::sync`] (the CI build number or
/// the release's build timestamp). An older generation can never overwrite a newer one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Generation(pub u64);

pub(crate) struct KindEntry {
    pub(crate) spec: JobSpec,
    pub(crate) handler: Arc<dyn JobHandler>,
}

pub(crate) struct ScheduleEntry {
    pub(crate) def: StaticSchedule,
    pub(crate) cron: CronSchedule,
}

pub(crate) struct Registry {
    pub(crate) queues: BTreeMap<&'static str, QueueSpec>,
    pub(crate) kinds: HashMap<&'static str, KindEntry>,
    pub(crate) schedules: Vec<ScheduleEntry>,
    pub(crate) workflows: HashMap<&'static str, Arc<WorkflowEntry>>,
    /// Whether a kind may be dispatched and scheduled (the plugin runtime gate); `None` allows all.
    pub(crate) kind_gate: Option<KindGate>,
    /// The kinds of plugins that run their own workers; they come and go while the server runs.
    pub(crate) plugin_kinds: std::sync::RwLock<BTreeMap<String, crate::PluginKind>>,
}

/// Decides per job kind whether it runs: `false` leaves its jobs waiting and its schedules idle.
pub type KindGate = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// The jobs handle modules clone at composition. Cloning is cheap.
#[derive(Clone)]
pub struct Jobs {
    pub(crate) registry: Arc<Registry>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) metrics: Arc<Metrics>,
    pub(crate) notifier: JobNotifier,
}

/// A jobs handle that does not keep the registry or its handlers alive.
///
/// A service that enqueues jobs and is itself held by a job handler must keep this weak handle:
/// holding [`Jobs`] strongly would form a cycle through the registry's handlers. The clock and
/// metrics are retained strongly because they own no handlers. Upgrade for each enqueue call.
#[derive(Clone)]
pub struct WeakJobs {
    registry: Weak<Registry>,
    clock: Arc<dyn Clock>,
    metrics: Arc<Metrics>,
    notifier: JobNotifier,
}

impl std::fmt::Debug for WeakJobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WeakJobs").finish_non_exhaustive()
    }
}

impl WeakJobs {
    /// Recovers a strong jobs handle while some owner still holds the registry.
    /// Returns `None` after its last strong handle has been dropped.
    #[must_use]
    pub fn upgrade(&self) -> Option<Jobs> {
        Some(Jobs {
            registry: self.registry.upgrade()?,
            clock: Arc::clone(&self.clock),
            metrics: Arc::clone(&self.metrics),
            notifier: self.notifier.clone(),
        })
    }
}

impl std::fmt::Debug for Jobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Jobs")
            .field("queues", &self.registry.queues.keys().collect::<Vec<_>>())
            .field("kinds", &self.registry.kinds.keys().collect::<Vec<_>>())
            .field(
                "schedules",
                &self
                    .registry
                    .schedules
                    .iter()
                    .map(|s| s.def.name)
                    .collect::<Vec<_>>(),
            )
            .finish_non_exhaustive()
    }
}

/// Collects queues, job kinds, workflows and schedules, then validates them together.
pub struct JobsBuilder {
    clock: Arc<dyn Clock>,
    queues: Vec<QueueSpec>,
    explicit_queues: Vec<&'static str>,
    kinds: Vec<(JobSpec, Arc<dyn JobHandler>)>,
    schedules: Vec<StaticSchedule>,
    workflows: Vec<WorkflowRegistration>,
    kind_gate: Option<KindGate>,
}

impl Jobs {
    /// Whether jobs of `kind` are dispatched and scheduled (always, without a gate).
    pub(crate) fn kind_runs(&self, kind: &str) -> bool {
        self.registry
            .kind_gate
            .as_ref()
            .is_none_or(|gate| gate(kind))
    }

    /// Makes a weak handle for services that are also retained by registered job handlers.
    /// This breaks the reference cycle that a strong [`Jobs`] in such a service would create.
    #[must_use]
    pub fn downgrade(&self) -> WeakJobs {
        WeakJobs {
            registry: Arc::downgrade(&self.registry),
            clock: Arc::clone(&self.clock),
            metrics: Arc::clone(&self.metrics),
            notifier: self.notifier.clone(),
        }
    }

    /// Starts a registry with ADR-0007's eight queues. Every time the crate reads or writes comes
    /// from `clock`.
    #[must_use]
    pub fn builder(clock: Arc<dyn Clock>) -> JobsBuilder {
        JobsBuilder {
            clock,
            queues: INITIAL_QUEUES.to_vec(),
            explicit_queues: Vec::new(),
            kinds: Vec::new(),
            schedules: Vec::new(),
            workflows: Vec::new(),
            kind_gate: None,
        }
    }

    /// The in-process metrics of this handle and its clones.
    #[must_use]
    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }

    /// The clock every read and write of this crate uses.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// The registered queues, sorted by name.
    #[must_use]
    pub fn queues(&self) -> Vec<QueueSpec> {
        self.registry.queues.values().copied().collect()
    }

    /// The registered job kinds, sorted by kind.
    #[must_use]
    pub fn kinds(&self) -> Vec<JobSpec> {
        let mut v: Vec<JobSpec> = self.registry.kinds.values().map(|k| k.spec).collect();
        v.sort_by_key(|s| s.kind);
        v
    }

    /// The spec of a registered kind.
    #[must_use]
    pub fn kind(&self, kind: &str) -> Option<JobSpec> {
        self.registry.kinds.get(kind).map(|k| k.spec)
    }

    /// The registered static schedules, in registration order.
    #[must_use]
    pub fn schedules(&self) -> Vec<StaticSchedule> {
        self.registry
            .schedules
            .iter()
            .map(|s| s.def.clone())
            .collect()
    }
}

fn check_name(what: &'static str, name: &str, dotted: bool) -> Result<(), RegistryError> {
    let bad = |reason| RegistryError::BadName {
        what,
        name: name.to_owned(),
        reason,
    };
    if name.len() > MAX_NAME_BYTES {
        return Err(bad("longer than 100 bytes"));
    }
    if dotted {
        if !DOTTED.is_match(name) {
            return Err(bad(
                "expected `module.name` in lower case letters, digits and underscores",
            ));
        }
    } else if !QUEUE_NAME.is_match(name) {
        return Err(bad(
            "expected lower case letters, digits and underscores, starting with a letter",
        ));
    }
    Ok(())
}

impl JobsBuilder {
    /// Adds a queue, or overrides one of the initial eight.
    #[must_use]
    pub fn queue(mut self, spec: QueueSpec) -> Self {
        self.explicit_queues.push(spec.name);
        if let Some(existing) = self.queues.iter_mut().find(|q| q.name == spec.name) {
            *existing = spec;
        } else {
            self.queues.push(spec);
        }
        self
    }

    /// Registers a job kind with its handler.
    #[must_use]
    pub fn job_kind(mut self, spec: JobSpec, handler: Arc<dyn JobHandler>) -> Self {
        self.kinds.push((spec, handler));
        self
    }

    /// Registers a durable workflow and its step job kind.
    #[must_use]
    pub fn workflow<W: Workflow>(self, workflow: Arc<W>) -> Self {
        self.workflow_registration(WorkflowRegistration::new(workflow))
    }

    /// Registers an erased workflow value supplied by a composition factory.
    #[must_use]
    pub fn workflow_registration(mut self, workflow: WorkflowRegistration) -> Self {
        self.workflows.push(workflow);
        self
    }

    /// Sets the gate that decides per kind whether jobs are dispatched and schedules enqueue.
    #[must_use]
    pub fn kind_gate(mut self, gate: KindGate) -> Self {
        self.kind_gate = Some(gate);
        self
    }

    /// Registers a static schedule.
    #[must_use]
    pub fn schedule(mut self, schedule: StaticSchedule) -> Self {
        self.schedules.push(schedule);
        self
    }

    /// Validates everything and builds the handle.
    ///
    /// # Errors
    /// The first [`RegistryError`] found; each names the item.
    pub fn build(self) -> Result<Jobs, RegistryError> {
        let mut seen = HashSet::new();
        for name in &self.explicit_queues {
            if !seen.insert(*name) {
                return Err(RegistryError::Duplicate {
                    what: "queue",
                    name: (*name).to_owned(),
                });
            }
        }
        let mut queues = BTreeMap::new();
        for q in &self.queues {
            check_name("queue", q.name, false)?;
            queues.insert(q.name, *q);
        }

        let mut kinds = HashMap::new();
        for (spec, handler) in self.kinds {
            check_name("job kind", spec.kind, true)?;
            if !queues.contains_key(spec.queue) {
                return Err(RegistryError::UnknownQueue {
                    item: format!("job kind `{}`", spec.kind),
                    queue: spec.queue.to_owned(),
                });
            }
            if spec.max_attempts == 0 {
                return Err(RegistryError::BadMaxAttempts(spec.kind.to_owned()));
            }
            if spec.timeout < MIN_TIMEOUT || spec.timeout > MAX_TIMEOUT {
                return Err(RegistryError::BadTimeout(spec.kind.to_owned()));
            }
            if kinds
                .insert(spec.kind, KindEntry { spec, handler })
                .is_some()
            {
                return Err(RegistryError::Duplicate {
                    what: "job kind",
                    name: spec.kind.to_owned(),
                });
            }
        }

        let mut workflows = HashMap::new();
        for registration in self.workflows {
            let entry = registration.entry;
            validate_workflow(&entry, &queues)?;
            if kinds.contains_key(entry.kind) {
                return Err(RegistryError::WorkflowKindCollision(entry.kind.to_owned()));
            }
            kinds.insert(
                entry.kind,
                KindEntry {
                    spec: JobSpec {
                        kind: entry.kind,
                        queue: entry.routes.queue(entry.start),
                        max_attempts: entry.max_attempts,
                        timeout: entry.timeout,
                        critical: entry.critical,
                    },
                    handler: registration.handler,
                },
            );
            workflows.insert(entry.kind, entry);
        }
        if !workflows.is_empty() {
            let handlers: [(JobSpec, Arc<dyn JobHandler>); 2] = [
                (engine::SIGNAL_SPEC, Arc::new(engine::SignalHandler)),
                (engine::DEADLINE_SPEC, Arc::new(engine::DeadlineHandler)),
            ];
            for (spec, handler) in handlers {
                if kinds
                    .insert(spec.kind, KindEntry { spec, handler })
                    .is_some()
                {
                    return Err(RegistryError::WorkflowKindCollision(spec.kind.to_owned()));
                }
            }
        }

        let mut names = HashSet::new();
        let mut schedules = Vec::new();
        for def in self.schedules {
            check_name("schedule", def.name, true)?;
            if !names.insert(def.name) {
                return Err(RegistryError::Duplicate {
                    what: "schedule",
                    name: def.name.to_owned(),
                });
            }
            if !kinds.contains_key(def.kind) {
                return Err(RegistryError::UnknownKind {
                    schedule: def.name.to_owned(),
                    kind: def.kind.to_owned(),
                });
            }
            if let Some(q) = def.queue
                && !queues.contains_key(q)
            {
                return Err(RegistryError::UnknownQueue {
                    item: format!("schedule `{}`", def.name),
                    queue: q.to_owned(),
                });
            }
            if !def.args.is_object() {
                return Err(RegistryError::BadArgs(def.name.to_owned()));
            }
            let cron = CronSchedule::parse(def.cron, def.timezone).map_err(|source| {
                RegistryError::BadCron {
                    schedule: def.name.to_owned(),
                    source,
                }
            })?;
            schedules.push(ScheduleEntry { def, cron });
        }

        Ok(Jobs {
            registry: Arc::new(Registry {
                queues,
                kinds,
                schedules,
                workflows,
                kind_gate: self.kind_gate,
                plugin_kinds: std::sync::RwLock::default(),
            }),
            clock: self.clock,
            metrics: Arc::new(Metrics::default()),
            notifier: JobNotifier::default(),
        })
    }
}

fn validate_workflow(
    entry: &WorkflowEntry,
    queues: &BTreeMap<&'static str, QueueSpec>,
) -> Result<(), RegistryError> {
    check_name("workflow kind", entry.kind, true)?;
    if entry.min_version == 0 || entry.min_version > entry.version {
        return Err(RegistryError::BadWorkflowVersions {
            kind: entry.kind.to_owned(),
            min_version: entry.min_version,
            version: entry.version,
        });
    }
    if entry.max_attempts == 0 {
        return Err(RegistryError::BadWorkflowMaxAttempts(entry.kind.to_owned()));
    }
    if entry.timeout < MIN_TIMEOUT || entry.timeout > MAX_TIMEOUT {
        return Err(RegistryError::BadWorkflowTimeout(entry.kind.to_owned()));
    }
    let mut seen = HashSet::new();
    for step in entry.steps {
        if let Err(RegistryError::BadName { reason, .. }) = check_name("workflow step", step, false)
        {
            return Err(RegistryError::BadWorkflowStep {
                kind: entry.kind.to_owned(),
                step: (*step).to_owned(),
                reason,
            });
        }
        if !seen.insert(*step) {
            return Err(RegistryError::BadWorkflowStep {
                kind: entry.kind.to_owned(),
                step: (*step).to_owned(),
                reason: "duplicate step",
            });
        }
        let queue = entry.routes.queue(step);
        if !queues.contains_key(queue) {
            return Err(RegistryError::UnknownWorkflowQueue {
                kind: entry.kind.to_owned(),
                step: (*step).to_owned(),
                queue: queue.to_owned(),
            });
        }
        if entry.routes.max_attempts(step) == 0 {
            return Err(RegistryError::BadWorkflowStepAttempts {
                kind: entry.kind.to_owned(),
                step: (*step).to_owned(),
            });
        }
    }
    for (what, step) in [
        ("START", Some(entry.start)),
        ("COMPENSATE", entry.compensate),
    ] {
        if let Some(step) = step
            && !seen.contains(step)
        {
            return Err(RegistryError::UnknownWorkflowStep {
                kind: entry.kind.to_owned(),
                step: step.to_owned(),
                what,
            });
        }
    }
    Ok(())
}

/// What [`Jobs::sync`] changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncReport {
    /// Queues inserted or whose limit changed.
    pub queues_changed: Vec<String>,
    /// Schedules inserted.
    pub schedules_created: Vec<String>,
    /// Schedules whose definition changed (or that were enabled again).
    pub schedules_updated: Vec<String>,
    /// Static schedules that neither this version nor an installed plugin has, now disabled.
    pub schedules_disabled: Vec<String>,
}

/// What [`Jobs::check`] found. Nothing here stops the process except a missing queue row, which
/// [`Jobs::check`] returns as an error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckReport {
    /// Queues whose stored limit differs from this binary's.
    pub queue_limits_differ: Vec<String>,
    /// Registered schedules whose stored definition differs.
    pub schedules_differ: Vec<String>,
    /// Registered schedules with no row.
    pub schedules_missing: Vec<String>,
    /// Registered schedules whose row is disabled.
    pub schedules_disabled: Vec<String>,
    /// Live run counts per workflow kind and version, sorted by kind and version. Unsupported
    /// entries are logged at `error` but do not stop startup during rolling deploys.
    pub workflow_versions: Vec<WorkflowVersion>,
}

#[derive(Debug)]
struct StoredSchedule {
    id: uuid::Uuid,
    source: String,
    cron: String,
    timezone: String,
    kind: String,
    args: Value,
    queue: Option<String>,
    misfire: String,
    overlap: String,
    enabled: bool,
}

impl StoredSchedule {
    fn matches(&self, e: &ScheduleEntry) -> bool {
        self.cron == e.def.cron
            && self.timezone == e.def.timezone
            && self.kind == e.def.kind
            && self.args == e.def.args
            && self.queue.as_deref() == e.def.queue
            && self.misfire == e.def.misfire.as_str()
            && self.overlap == e.def.overlap.as_str()
    }
}

fn actor_label(actor: &Actor) -> String {
    serde_json::to_string(actor).unwrap_or_else(|_| actor.kind().as_str().to_owned())
}

/// The check's read transaction as the jobs role, bounded by the `Db`'s statement timeout
/// (ADR-0003).
async fn begin_check_tx(db: &Db) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, DbError> {
    let mut tx = begin_bounded(db.pool(), db.statement_timeout())
        .await
        .map_err(DbError::from_sqlx)?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "SET LOCAL ROLE \"{}\"",
        SCHEMA.role()
    )))
    .execute(&mut *tx)
    .await
    .map_err(DbError::from_sqlx)?;
    Ok(tx)
}

impl Jobs {
    /// The deploy-time reconciler (plan D3): upserts every registered queue and static schedule,
    /// disables static schedules this version does not register and never touches dynamic ones or
    /// a queue's `paused` flag.
    ///
    /// It runs as one transaction that first locks the single `jobs.reconcile` row, so
    /// overlapping calls run one after the other, and a call whose `generation` is lower than the
    /// stored one changes nothing.
    ///
    /// # Errors
    /// [`JobsError::StaleGeneration`] for an older generation; a database or cron error.
    pub async fn sync(
        &self,
        db: &Db,
        cx: &Ctx,
        generation: Generation,
    ) -> Result<SyncReport, JobsError> {
        let generation = i64::try_from(generation.0)
            .map_err(|_| JobsError::Invalid("the generation does not fit in 63 bits".to_owned()))?;
        let by = actor_label(cx.actor());
        // The closure's future must outlive any transaction borrow, so it owns what it uses.
        let jobs = self.clone();
        retry_tx(db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
            let (jobs, by) = (jobs.clone(), by.clone());
            Box::pin(async move { jobs.sync_in(tx, generation, &by).await })
        })
        .await
    }

    async fn sync_in(
        &self,
        tx: &mut Tx,
        generation: i64,
        by: &str,
    ) -> Result<SyncReport, JobsError> {
        let now = self.clock.now();
        let actor = tx.actor().cloned().ok_or(JobsError::NoActor)?;
        let actor_json = serde_json::to_value(&actor)
            .map_err(|_| JobsError::Invalid("the actor cannot be stored".to_owned()))?;

        // One statement both locks the row (until commit) and checks the generation: a
        // concurrent call waits here, then re-evaluates the WHERE against the newest version.
        let stored = sqlx::query_scalar!(
            "INSERT INTO jobs.reconcile (id, generation, reconciled_at, reconciled_by) \
             VALUES (1, $1, $2, $3) \
             ON CONFLICT (id) DO UPDATE SET generation = EXCLUDED.generation, \
               reconciled_at = EXCLUDED.reconciled_at, reconciled_by = EXCLUDED.reconciled_by \
             WHERE jobs.reconcile.generation <= EXCLUDED.generation \
             RETURNING generation",
            generation,
            now,
            by,
        )
        .fetch_optional(&mut **tx)
        .await
        .map_err(DbError::from_sqlx)?;
        if stored.is_none() {
            let current: i64 =
                sqlx::query_scalar!("SELECT generation FROM jobs.reconcile WHERE id = 1")
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(DbError::from_sqlx)?;
            return Err(JobsError::StaleGeneration {
                given: u64::try_from(generation).unwrap_or(0),
                stored: u64::try_from(current).unwrap_or(0),
            });
        }

        let mut report = SyncReport::default();

        for q in self.registry.queues.values() {
            let changed = sqlx::query_scalar!(
                "INSERT INTO jobs.queue (name, max_concurrency, paused, updated_at) \
                 VALUES ($1, $2, false, $3) \
                 ON CONFLICT (name) DO UPDATE SET max_concurrency = EXCLUDED.max_concurrency, \
                   updated_at = EXCLUDED.updated_at \
                 WHERE jobs.queue.max_concurrency <> EXCLUDED.max_concurrency \
                 RETURNING name",
                q.name,
                i64::from(q.max_concurrency),
                now,
            )
            .fetch_optional(&mut **tx)
            .await
            .map_err(DbError::from_sqlx)?;
            if changed.is_some() {
                report.queues_changed.push(q.name.to_owned());
            }
        }

        for entry in &self.registry.schedules {
            let def = &entry.def;
            let existing = sqlx::query_as!(
                StoredSchedule,
                "SELECT id, source, cron, timezone, kind, args, queue, misfire, overlap, enabled \
                 FROM jobs.schedule WHERE name = $1 FOR UPDATE",
                def.name,
            )
            .fetch_optional(&mut **tx)
            .await
            .map_err(DbError::from_sqlx)?;
            match existing {
                None => {
                    let next_local = entry.cron.next_after(now)?;
                    let next_run_at = entry.cron.instant(next_local)?;
                    sqlx::query!(
                        "INSERT INTO jobs.schedule (id, name, source, cron, timezone, kind, args, \
                           queue, enabled, misfire, overlap, next_run_at, next_fire_local, actor, \
                           created_at, updated_at) \
                         VALUES ($1, $2, 'static', $3, $4, $5, $6, $7, true, $8, $9, $10, $11, $12, $13, $13)",
                        ScheduleId::new().as_uuid(),
                        def.name,
                        def.cron,
                        def.timezone,
                        def.kind,
                        def.args,
                        def.queue,
                        def.misfire.as_str(),
                        def.overlap.as_str(),
                        next_run_at,
                        format_local(next_local),
                        actor_json,
                        now,
                    )
                    .execute(&mut **tx)
                    .await
                    .map_err(DbError::from_sqlx)?;
                    report.schedules_created.push(def.name.to_owned());
                }
                Some(row) if row.source != "static" => {
                    return Err(JobsError::Invalid(format!(
                        "schedule `{}` is registered in code but a dynamic schedule has that name",
                        def.name
                    )));
                }
                Some(row) if row.matches(entry) && row.enabled => {}
                Some(row) => {
                    let next_local = entry.cron.next_after(now)?;
                    let next_run_at = entry.cron.instant(next_local)?;
                    sqlx::query!(
                        "UPDATE jobs.schedule SET cron = $2, timezone = $3, kind = $4, args = $5, \
                           queue = $6, misfire = $7, overlap = $8, enabled = true, \
                           next_run_at = $9, next_fire_local = $10, actor = $11, updated_at = $12 \
                         WHERE id = $1",
                        row.id,
                        def.cron,
                        def.timezone,
                        def.kind,
                        def.args,
                        def.queue,
                        def.misfire.as_str(),
                        def.overlap.as_str(),
                        next_run_at,
                        format_local(next_local),
                        actor_json,
                        now,
                    )
                    .execute(&mut **tx)
                    .await
                    .map_err(DbError::from_sqlx)?;
                    report.schedules_updated.push(def.name.to_owned());
                }
            }
        }

        let registered: Vec<String> = self
            .registry
            .schedules
            .iter()
            .map(|s| s.def.name.to_owned())
            .collect();
        // The schedules of installed plugins stay: their kinds are not in this binary.
        report.schedules_disabled = sqlx::query_scalar(
            "UPDATE jobs.schedule SET enabled = false, updated_at = $1 \
             WHERE source = 'static' AND enabled AND name <> ALL($2) \
               AND kind <> ALL((SELECT wrapt_api_v1.plugin_job_kinds())::text[]) RETURNING name",
        )
        .bind(now)
        .bind(&registered)
        .fetch_all(&mut **tx)
        .await
        .map_err(DbError::from_sqlx)?;
        report.schedules_disabled.sort();

        tracing::info!(
            generation,
            queues = report.queues_changed.len(),
            created = report.schedules_created.len(),
            updated = report.schedules_updated.len(),
            disabled = report.schedules_disabled.len(),
            "jobs definitions reconciled"
        );
        Ok(report)
    }

    /// Checks, without writing, that the deploy's reconcile ran for every registered queue, and
    /// logs at `warn` the static schedules whose stored definition differs from this binary's or
    /// that are missing or disabled. Lists live workflow versions and logs unsupported ones at
    /// `error` without failing startup. Run at every process start.
    ///
    /// # Errors
    /// [`JobsError::NotReconciled`] when a registered queue has no row; a database error.
    pub async fn check(&self, db: &Db) -> Result<CheckReport, JobsError> {
        let queues: Vec<&str> = self.registry.queues.keys().copied().collect();
        self.check_queues(db, &queues).await
    }

    /// [`check`](Self::check) for the queues this process serves only.
    ///
    /// # Errors
    /// As for [`check`](Self::check); a name that is not registered is [`JobsError::UnknownQueue`].
    pub async fn check_queues(&self, db: &Db, serving: &[&str]) -> Result<CheckReport, JobsError> {
        for q in serving {
            if !self.registry.queues.contains_key(q) {
                return Err(JobsError::UnknownQueue((*q).to_owned()));
            }
        }
        let mut tx = begin_check_tx(db).await?;
        let rows = sqlx::query!("SELECT name, max_concurrency FROM jobs.queue")
            .fetch_all(&mut *tx)
            .await
            .map_err(DbError::from_sqlx)?;
        let stored_queues: HashMap<String, i64> = rows
            .into_iter()
            .map(|r| (r.name, r.max_concurrency))
            .collect();

        let mut report = CheckReport::default();
        let missing: Vec<String> = serving
            .iter()
            .filter(|q| !stored_queues.contains_key(**q))
            .map(|q| (*q).to_owned())
            .collect();
        if !missing.is_empty() {
            tx.rollback().await.map_err(DbError::from_sqlx)?;
            return Err(JobsError::NotReconciled { missing });
        }
        for q in self.registry.queues.values() {
            if let Some(limit) = stored_queues.get(q.name)
                && *limit != i64::from(q.max_concurrency)
            {
                report.queue_limits_differ.push(q.name.to_owned());
            }
        }

        let stored = sqlx::query_as!(
            StoredSchedule,
            "SELECT id, source, cron, timezone, kind, args, queue, misfire, overlap, enabled \
             FROM jobs.schedule WHERE source = 'static' AND name = ANY($1)",
            &self
                .registry
                .schedules
                .iter()
                .map(|s| s.def.name.to_owned())
                .collect::<Vec<_>>(),
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(DbError::from_sqlx)?;
        // Names are not selected above; fetch them together with the rows' ids.
        let names = sqlx::query!("SELECT id, name FROM jobs.schedule WHERE source = 'static'")
            .fetch_all(&mut *tx)
            .await
            .map_err(DbError::from_sqlx)?;
        let versions = sqlx::query!(
            "SELECT kind, version, count(*) AS \"live_runs!\" FROM jobs.workflow_run \
             WHERE state IN ('running', 'waiting') \
                OR (state = 'cancelled' AND finished_at IS NULL) \
             GROUP BY kind, version ORDER BY kind, version"
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(DbError::from_sqlx)?;
        tx.rollback().await.map_err(DbError::from_sqlx)?;
        report.workflow_versions = versions
            .into_iter()
            .map(|row| {
                let supported =
                    self.registry
                        .workflows
                        .get(row.kind.as_str())
                        .is_some_and(|entry| {
                            (i64::from(entry.min_version)..=i64::from(entry.version))
                                .contains(&row.version)
                        });
                if !supported {
                    tracing::error!(
                        kind = row.kind.as_str(),
                        version = row.version,
                        live_runs = row.live_runs,
                        "jobs check: this binary does not support a live workflow version"
                    );
                }
                WorkflowVersion {
                    kind: row.kind,
                    version: row.version,
                    live_runs: row.live_runs,
                    supported,
                }
            })
            .collect();
        let name_of: HashMap<uuid::Uuid, String> =
            names.into_iter().map(|r| (r.id, r.name)).collect();
        let by_name: HashMap<&str, &StoredSchedule> = stored
            .iter()
            .filter_map(|s| name_of.get(&s.id).map(|n| (n.as_str(), s)))
            .collect();
        for entry in &self.registry.schedules {
            match by_name.get(entry.def.name) {
                None => report.schedules_missing.push(entry.def.name.to_owned()),
                Some(row) => {
                    if !row.matches(entry) {
                        report.schedules_differ.push(entry.def.name.to_owned());
                    }
                    if !row.enabled {
                        report.schedules_disabled.push(entry.def.name.to_owned());
                    }
                }
            }
        }
        for (what, names) in [
            (
                "queue limits differ from the stored ones",
                &report.queue_limits_differ,
            ),
            (
                "schedule definitions differ from the stored ones",
                &report.schedules_differ,
            ),
            ("schedules have no row", &report.schedules_missing),
            ("schedules are disabled", &report.schedules_disabled),
        ] {
            if !names.is_empty() {
                tracing::warn!(?names, "jobs check: {what}");
            }
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use std::future::ready;

    use futures_core::future::BoxFuture;
    use serde_json::json;
    use wrapt_core::time::{ManualClock, Timestamp};

    use super::*;
    use crate::handler::{JobCtx, JobError};

    struct Noop;

    impl JobHandler for Noop {
        fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
            Box::pin(ready(Ok(())))
        }
    }

    #[tokio::test]
    async fn the_queue_check_transaction_carries_the_dbs_statement_timeout() {
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        let db = test.db().with_statement_timeout(Duration::from_secs(7));
        let mut tx = begin_check_tx(&db).await.unwrap();
        let seen: String = sqlx::query_scalar("SHOW statement_timeout")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(seen, "7s");
    }

    fn clock() -> Arc<dyn Clock> {
        let start: Timestamp = "2026-10-20T13:06:11Z".parse().unwrap();
        Arc::new(ManualClock::new(start))
    }

    fn kind(kind: &'static str) -> JobSpec {
        JobSpec {
            kind,
            queue: "default",
            max_attempts: 3,
            timeout: Duration::from_secs(30),
            critical: false,
        }
    }

    fn schedule(name: &'static str, kind: &'static str) -> StaticSchedule {
        StaticSchedule {
            name,
            cron: "*/15 * * * *",
            timezone: "Europe/Berlin",
            kind,
            args: json!({}),
            queue: None,
            misfire: Misfire::RunOnce,
            overlap: Overlap::Skip,
        }
    }

    fn builder() -> JobsBuilder {
        Jobs::builder(clock())
    }

    fn err(b: JobsBuilder) -> RegistryError {
        b.build().unwrap_err()
    }

    #[test]
    fn the_initial_queues_are_present_and_queue_overrides_one() {
        let jobs = builder().build().unwrap();
        let q: Vec<(&str, u32)> = jobs
            .queues()
            .iter()
            .map(|q| (q.name, q.max_concurrency))
            .collect();
        assert_eq!(
            q,
            [
                ("bulk", 2),
                ("default", 16),
                ("llm", 8),
                ("maintenance", 2),
                ("media", 4),
                ("stt", 4),
                ("sync", 8),
                ("webhooks", 8)
            ]
        );
        let jobs = builder()
            .queue(QueueSpec::new("llm", 3))
            .queue(QueueSpec::new("extra", 1))
            .build()
            .unwrap();
        let llm = jobs.queues().into_iter().find(|q| q.name == "llm").unwrap();
        assert_eq!(llm.max_concurrency, 3);
        assert_eq!(jobs.queues().len(), 9);
    }

    #[test]
    fn a_valid_registration_builds_and_is_readable() {
        let jobs = builder()
            .job_kind(kind("meetings.transcribe"), Arc::new(Noop))
            .schedule(schedule("meetings.nightly", "meetings.transcribe"))
            .build()
            .unwrap();
        assert_eq!(jobs.kinds().len(), 1);
        assert_eq!(jobs.kind("meetings.transcribe").unwrap().max_attempts, 3);
        assert!(jobs.kind("nope.nope").is_none());
        assert_eq!(jobs.schedules()[0].name, "meetings.nightly");
        let _ = format!("{jobs:?}");
    }

    #[test]
    fn every_build_rule_fails_with_an_error_naming_the_item() {
        // Names.
        for bad in [
            "transcribe",
            "Meetings.x",
            "a.B",
            "a..b",
            ".a.b",
            "a.b-c",
            "1a.b",
        ] {
            let e = err(builder().job_kind(kind(bad), Arc::new(Noop)));
            assert!(
                matches!(&e, RegistryError::BadName { what: "job kind", name, .. } if name == bad),
                "{bad}: {e}"
            );
        }
        let long: &'static str = Box::leak(format!("a.{}", "b".repeat(100)).into_boxed_str());
        assert!(matches!(
            err(builder().job_kind(kind(long), Arc::new(Noop))),
            RegistryError::BadName { .. }
        ));
        assert!(matches!(
            err(builder().queue(QueueSpec::new("Bad-Queue", 1))),
            RegistryError::BadName { what: "queue", .. }
        ));
        assert!(matches!(
            err(builder()
                .job_kind(kind("a.b"), Arc::new(Noop))
                .schedule(schedule("nodot", "a.b"))),
            RegistryError::BadName {
                what: "schedule",
                ..
            }
        ));
        // Duplicates.
        assert!(matches!(
            err(builder()
                .job_kind(kind("a.b"), Arc::new(Noop))
                .job_kind(kind("a.b"), Arc::new(Noop))),
            RegistryError::Duplicate {
                what: "job kind",
                ..
            }
        ));
        assert!(matches!(
            err(builder()
                .queue(QueueSpec::new("x", 1))
                .queue(QueueSpec::new("x", 2))),
            RegistryError::Duplicate { what: "queue", .. }
        ));
        assert!(matches!(
            err(builder()
                .job_kind(kind("a.b"), Arc::new(Noop))
                .schedule(schedule("m.s", "a.b"))
                .schedule(schedule("m.s", "a.b"))),
            RegistryError::Duplicate {
                what: "schedule",
                ..
            }
        ));
        // Queues, kinds, limits.
        let mut spec = kind("a.b");
        spec.queue = "nowhere";
        assert!(matches!(
            err(builder().job_kind(spec, Arc::new(Noop))),
            RegistryError::UnknownQueue { queue, .. } if queue == "nowhere"
        ));
        let mut spec = kind("a.b");
        spec.max_attempts = 0;
        assert!(matches!(
            err(builder().job_kind(spec, Arc::new(Noop))),
            RegistryError::BadMaxAttempts(k) if k == "a.b"
        ));
        for timeout in [
            Duration::from_millis(999),
            Duration::from_secs(24 * 3600 + 1),
            Duration::ZERO,
        ] {
            let mut spec = kind("a.b");
            spec.timeout = timeout;
            assert!(matches!(
                err(builder().job_kind(spec, Arc::new(Noop))),
                RegistryError::BadTimeout(_)
            ));
        }
        for timeout in [Duration::from_secs(1), Duration::from_secs(24 * 3600)] {
            let mut spec = kind("a.b");
            spec.timeout = timeout;
            assert!(builder().job_kind(spec, Arc::new(Noop)).build().is_ok());
        }
        // Schedules.
        assert!(matches!(
            err(builder().schedule(schedule("m.s", "a.unknown"))),
            RegistryError::UnknownKind { kind, .. } if kind == "a.unknown"
        ));
        let with = |f: fn(&mut StaticSchedule)| {
            let mut s = schedule("m.s", "a.b");
            f(&mut s);
            builder().job_kind(kind("a.b"), Arc::new(Noop)).schedule(s)
        };
        assert!(matches!(
            err(with(|s| s.queue = Some("nowhere"))),
            RegistryError::UnknownQueue { queue, .. } if queue == "nowhere"
        ));
        assert!(matches!(
            err(with(|s| s.args = json!([1]))),
            RegistryError::BadArgs(_)
        ));
        // A seconds field (6 fields), a bad pattern and a bad zone.
        for cron in ["0 */15 * * * *", "* * * *", "nonsense", "61 * * * *"] {
            let e = err(with_cron(cron));
            assert!(
                matches!(&e, RegistryError::BadCron { schedule, .. } if schedule == "m.s"),
                "{cron}: {e}"
            );
        }
        assert!(matches!(
            err(with(|s| s.timezone = "Mars/Olympus")),
            RegistryError::BadCron { .. }
        ));
    }

    fn with_cron(cron: &'static str) -> JobsBuilder {
        let mut s = schedule("m.s", "a.b");
        s.cron = cron;
        builder().job_kind(kind("a.b"), Arc::new(Noop)).schedule(s)
    }
}
