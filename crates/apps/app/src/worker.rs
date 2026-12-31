//! The worker runtime (plan D11): everything a `wrapt-worker` process runs, as supervised tasks.
//!
//! One [`Singletons`] per process (holder `<hostname>-<pid>-<uuid>`) elects the leaders of:
//!
//! * `events.publisher`: [`Publisher::run_as_singleton`];
//! * `events.consumer.<name>` for every consumer in `Events::consumer_names()`, woken by type
//!   through one `ConsumerWakes` and one `FeedListener` (one `LISTEN` connection for
//!   `events_feed`, `events_wake` and the job queues' `jobs_wake`), with a 30 s fallback poll;
//! * `search.queue`: the records that wait for the search index;
//! * `jobs.reaper` and `jobs.scheduler`.
//!
//! The job worker itself is not a singleton: it serves the configured queues (all by default),
//! waking on `jobs_wake` from the same listener (10 s fallback poll).
//! Every task gets the token's cancellation; see [`supervise`](crate::supervise) for what a
//! failure or a slow drain does. [`tasks`] returns the tasks without running them, so
//! `wrapt-server serve --with-worker` can add the HTTP server to the same supervisor.

use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use wrapt_core::Ctx;
use wrapt_jobs::{ReaperConfig, SchedulerConfig, SingletonConfig, Singletons, WorkerConfig};
use wrapt_realtime::{Broadcaster, Notifier, PgBroadcaster, PgBroadcasterConfig};

use crate::App;
use crate::supervise::{SuperviseError, Task, supervise};

/// The default time the tasks get to drain after a cancellation.
pub const DEFAULT_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

/// What a worker process is told.
pub struct WorkerOptions {
    /// The queues the job worker serves; empty serves every registered queue.
    pub queues: Vec<String>,
    /// How long the tasks get to stop after a cancellation before they are aborted.
    pub drain_timeout: Duration,
    /// Replaces the singleton settings (holder, ttl, heartbeat, poll); tests use short ones.
    /// `None` is the defaults with the holder `<hostname>-<pid>-<uuid>`.
    pub singletons: Option<SingletonConfig>,
    /// Further tasks under the same supervisor (tests inject failures; `serve --with-worker`
    /// adds the HTTP server).
    pub extra_tasks: Vec<Task>,
    /// The broadcaster that carries the worker's activity notices when this process also serves
    /// the realtime socket (`serve --with-worker` shares the server's); `None` starts the
    /// worker's own.
    pub broadcaster: Option<Arc<wrapt_realtime::PgBroadcaster>>,
}

impl Default for WorkerOptions {
    fn default() -> Self {
        Self {
            queues: Vec::new(),
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
            singletons: None,
            extra_tasks: Vec::new(),
            broadcaster: None,
        }
    }
}

impl std::fmt::Debug for WorkerOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerOptions")
            .field("queues", &self.queues)
            .field("drain_timeout", &self.drain_timeout)
            .field("singletons", &self.singletons)
            .field("extra_tasks", &self.extra_tasks.len())
            .finish()
    }
}

/// Why the worker stopped abnormally.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    /// A configured queue is not registered.
    #[error("unknown queue `{0}`")]
    UnknownQueue(String),
    /// Persisted settings could not be loaded before starting background work.
    #[error(transparent)]
    Settings(#[from] wrapt_settings::SettingsError),
    /// A task failed, panicked or did not drain in time.
    #[error(transparent)]
    Supervise(#[from] SuperviseError),
}

/// The process holder name: `<hostname>-<pid>-<uuid>`.
#[must_use]
pub fn holder_name() -> String {
    let hostname = std::env::var("HOSTNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "host".to_owned());
    format!(
        "{hostname}-{}-{}",
        std::process::id(),
        uuid::Uuid::now_v7().simple()
    )
}

/// Runs the worker until `token` is cancelled or a task fails.
///
/// # Errors
/// [`WorkerError`]: an unknown queue (before anything starts), or the first task failure, panic
/// or drain timeout.
pub async fn run(
    app: &App,
    mut options: WorkerOptions,
    token: CancellationToken,
) -> Result<(), WorkerError> {
    app.platform.settings.load().await?;
    app.platform.load_plugin_states().await;
    crate::mail_settings::refresh_now(&app.platform).await;
    let drain_timeout = options.drain_timeout;
    let mut all = tasks(app, &options)?;
    all.push(crate::settings::refresher_task(
        app.platform.settings.clone(),
    ));
    all.push(crate::plugin_gate::refresher_task(
        app.platform.plugin_gate.clone(),
        app.platform.plugins.clone(),
    ));
    #[cfg(feature = "bundled-plugins")]
    all.push(crate::modules::directory::openers::task(&app.platform));
    // The instance mode of this worker: it holds back what must not run while the instance moves
    // and tells the freeze when it is quiet (OV4f, plan D2).
    app.platform
        .mode
        .set_kind(wrapt_relocation::mode::ProcessKind::Worker);
    if let Err(error) = app.platform.mode.refresh().await {
        tracing::warn!(%error, "the move mode could not be read; the watcher retries");
    }
    all.push(crate::relocation::mode_task(app.platform.mode.clone()));
    all.append(&mut options.extra_tasks);
    let result = supervise(token, drain_timeout, all).await;
    // In-process tool calls (loop runs) queued audit records: write them before the process ends.
    app.flush_audit().await;
    result.map_err(WorkerError::from)
}

/// The worker's tasks, ready for a [`supervise`] call. `options.extra_tasks` is not included.
///
/// # Errors
/// [`WorkerError::UnknownQueue`] for a queue the jobs registry does not have.
pub fn tasks(app: &App, options: &WorkerOptions) -> Result<Vec<Task>, WorkerError> {
    let registered: Vec<String> = app
        .jobs
        .queues()
        .into_iter()
        .map(|q| q.name.to_owned())
        .collect();
    if let Some(unknown) = options.queues.iter().find(|q| !registered.contains(q)) {
        return Err(WorkerError::UnknownQueue(unknown.clone()));
    }

    let platform = &app.platform;
    let db = platform.db.clone();
    let clock = platform.clock.clone();
    let cx = |label: &str| Ctx::system(label, clock.clone());
    let config = options
        .singletons
        .clone()
        .unwrap_or_else(|| SingletonConfig::new(holder_name()));
    tracing::info!(holder = %config.holder, "the worker starts");
    let singletons = Singletons::new(db.clone(), cx("worker"), clock.clone(), config);

    let mut tasks = Vec::new();

    // Activity notices: the notifier publishes through a broadcaster. `serve --with-worker` hands
    // in the server's, so one broadcaster serves the hub and the notifier; otherwise the worker
    // runs its own, as a supervised task.
    let broadcaster = match &options.broadcaster {
        Some(broadcaster) => broadcaster.clone(),
        None => {
            let stop = CancellationToken::new();
            let (broadcaster, handle) = PgBroadcaster::spawn(
                &db,
                PgBroadcasterConfig::default(),
                stop.clone().cancelled_owned(),
            );
            tasks.push(Task::new(
                "realtime.broadcaster",
                move |token: CancellationToken| async move {
                    let mut handle = handle;
                    let result = tokio::select! {
                        () = token.cancelled() => {
                            stop.cancel();
                            handle.await
                        }
                        result = &mut handle => result,
                    };
                    result.map_err(|e| format!("the broadcaster task failed: {e}"))
                },
            ));
            broadcaster
        }
    };
    app.install_activity_notifier(Arc::new(Notifier::new(broadcaster as Arc<dyn Broadcaster>)));

    let publisher = platform
        .events
        .publisher(db.clone(), cx("events.publisher"));
    let s = singletons.clone();
    tasks.push(Task::new(
        "events.publisher",
        move |token: CancellationToken| async move {
            publisher
                .run_as_singleton(&s, token.cancelled_owned())
                .await
        },
    ));

    // One listener wakes the consumers by the types of each published batch and, on the same
    // connection, the job queues by `jobs_wake`.
    let job_wakes = wrapt_jobs::JobWakes::new();
    let wakes = wrapt_events::ConsumerWakes::new().with_jobs(job_wakes.clone());
    let listener = {
        let token = CancellationToken::new();
        let (_head, handle) = wrapt_events::FeedListener::spawn_with_wakes(
            &db,
            cx("events.feed"),
            wakes.clone(),
            token.clone().cancelled_owned(),
        );
        (token, handle)
    };
    let (listener_stop, listener_handle) = listener;
    tasks.push(Task::new(
        "events.feed",
        move |token: CancellationToken| async move {
            token.cancelled().await;
            listener_stop.cancel();
            listener_handle
                .await
                .map_err(|e| format!("the feed listener task failed: {e}"))
        },
    ));

    for name in platform.events.consumer_names() {
        let Some(runner) = platform.events.consumer_runner(
            name,
            db.clone(),
            cx(&format!("events.consumer.{name}")),
        ) else {
            continue;
        };
        let runner = runner.with_wakes(&wakes);
        let s = singletons.clone();
        tasks.push(Task::new(
            format!("events.consumer.{name}"),
            move |token: CancellationToken| async move {
                runner.run_as_singleton(&s, token.cancelled_owned()).await
            },
        ));
    }

    let mode = platform.mode.clone();
    let search_queue = wrapt_search::QueueRunner::new(
        platform.search_providers.clone(),
        db.clone(),
        cx("search.queue"),
        job_wakes.clone(),
    )
    .with_gate(Arc::new(move |_name| {
        mode.admit()
            .ok()
            .map(|guard| Box::new(guard) as wrapt_events::BatchHold)
    }));
    let s = singletons.clone();
    tasks.push(Task::new(
        "search.queue",
        move |token: CancellationToken| async move {
            search_queue
                .run_as_singleton(&s, token.cancelled_owned())
                .await
        },
    ));

    let job_worker = app
        .jobs
        .worker(
            db.clone(),
            cx("worker"),
            Arc::new(app.actor_guard()),
            WorkerConfig {
                queues: options.queues.clone(),
                ..WorkerConfig::default()
            },
        )
        .with_wakes(job_wakes);
    tasks.push(Task::new(
        "jobs.worker",
        move |token: CancellationToken| async move {
            job_worker.run(token.cancelled_owned()).await
        },
    ));

    let reaper = app
        .jobs
        .reaper(db.clone(), cx("jobs.reaper"), ReaperConfig::default());
    let s = singletons.clone();
    tasks.push(Task::new(
        "jobs.reaper",
        move |token: CancellationToken| async move {
            reaper.run_as_singleton(&s, token.cancelled_owned()).await
        },
    ));

    let scheduler = app
        .jobs
        .scheduler(db, cx("jobs.scheduler"), SchedulerConfig::default());
    let s = singletons;
    tasks.push(Task::new(
        "jobs.scheduler",
        move |token: CancellationToken| async move {
            scheduler
                .run_as_singleton(&s, token.cancelled_owned())
                .await
        },
    ));

    Ok(tasks)
}
