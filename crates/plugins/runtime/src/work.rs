//! The plugin's own workers: its jobs and its events.
//!
//! Wrapt keeps the queue and the event feed and fires the schedules; what the plugin registered
//! runs here, with the same rules as in the server: at least once, with a pause before each new
//! attempt, set aside after the last one.

use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use wrapt_core::Ctx;
use wrapt_events::{ConsumerWakes, Events, FeedListener};
use wrapt_jobs::{
    ActorGuard, ActorRejection, JobActor, JobCtx, JobError, JobHandler, JobWakes, Jobs,
    WorkerConfig,
};
use wrapt_plugin_link::Mode;

use crate::asks;
use crate::builder::Host;
use crate::core::{ActorError, Core};
use crate::gate::{Gate, Work};
use crate::keys;
use crate::replies::{Replies, TIDY};

/// How long a job waits that was claimed in the moment the plugin was paused or switched off.
const AGAIN: Duration = Duration::from_secs(5);

/// A job handler that runs only while the plugin's mode allows it, and only as long as the person
/// or agent it works for has the rights it began with.
pub(crate) struct Gated {
    pub(crate) gate: Gate,
    pub(crate) core: Core,
    pub(crate) work: Work,
    pub(crate) inner: Arc<dyn JobHandler>,
}

impl JobHandler for Gated {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let Ok(_busy) = self.gate.enter(self.work) else {
                return Err(JobError::Snooze(AGAIN));
            };
            let work = asks::working_for(cx.cx().clone(), self.inner.run(cx));
            tokio::select! {
                done = keys::in_work(format!("job:{}", cx.job_id()), work) => done,
                // The next attempt begins with the present rights, or ends the job when there are
                // none.
                () = self.core.rights_changed(cx.cx()) => Err(JobError::Snooze(Duration::ZERO)),
            }
        })
    }
}

/// Asks Wrapt before every attempt what the job's actor may do now. An event is another matter: it
/// tells what has happened, and a consumer acts as the plugin, also when who did it has left. What
/// a consumer does in the name of a person goes through [`Core::resolve`], which it has as
/// [`Host::core`].
struct Asks(Core);

impl ActorGuard for Asks {
    fn context<'a>(&'a self, job: JobActor<'a>) -> BoxFuture<'a, Result<Ctx, ActorRejection>> {
        Box::pin(async move {
            match self.0.resolve(job.actor, Some(job.correlation_id)).await {
                Ok(cx) => Ok(cx),
                Err(ActorError::Refused { code, .. }) if code == "grant_revoked" => {
                    Err(ActorRejection::GrantRevoked)
                }
                Err(ActorError::Refused { .. }) => Err(ActorRejection::Inactive),
                Err(ActorError::Link(error)) => Err(ActorRejection::Unavailable(error.to_string())),
            }
        })
    }
}

/// Runs the jobs and consumers until `stop`; what has begun finishes first.
pub(crate) async fn run(
    host: &Host,
    jobs: Jobs,
    events: Events,
    gate: Gate,
    replies: Replies,
    stop: CancellationToken,
) {
    // A program starts paused, and gets its rights on jobs and events before it is let go.
    let mut mode = gate.changes();
    tokio::select! {
        () = stop.cancelled() => return,
        first = mode.wait_for(|mode| *mode != Mode::Paused) => if first.is_err() { return },
    }
    let cx = |label: &str| Ctx::system(label, host.clock.clone());
    let mut tasks = JoinSet::new();
    {
        let (gate, stop, clock) = (gate.clone(), stop.clone(), host.clock.clone());
        tasks.spawn(async move {
            while tokio::time::timeout(TIDY, stop.cancelled()).await.is_err() {
                let Ok(_busy) = gate.enter(Work::Care) else {
                    continue;
                };
                let cx = Ctx::system("plugin.replies", clock.clone());
                if let Err(error) = replies.tidy(&cx).await {
                    tracing::error!(%error, "old answers could not be deleted");
                }
            }
        });
    }
    let job_wakes = JobWakes::new();
    let wakes = ConsumerWakes::new().with_jobs(job_wakes.clone());
    let consumers: Vec<String> = events
        .consumer_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    if !consumers.is_empty() || !jobs.kinds().is_empty() {
        let (_, listener) = FeedListener::spawn_with_wakes(
            &host.db,
            cx("plugin.wakes"),
            wakes.clone(),
            stop.clone().cancelled_owned(),
        );
        tasks.spawn(async move {
            let _ = listener.await;
        });
    }
    for name in consumers {
        let Some(runner) = events.consumer_runner(
            &name,
            host.db.clone(),
            cx(&format!("events.consumer.{name}")),
        ) else {
            continue;
        };
        let (runner, stop) = (runner.with_wakes(&wakes), stop.clone());
        tasks.spawn(async move {
            if let Err(error) = runner.run(stop.cancelled_owned()).await {
                tracing::error!(consumer = name, %error, "the event consumer stopped");
            }
        });
    }
    let mut queues: Vec<String> = jobs.kinds().iter().map(|k| k.queue.to_owned()).collect();
    queues.sort_unstable();
    queues.dedup();
    if !queues.is_empty() {
        let worker = jobs
            .worker(
                host.db.clone(),
                cx("plugin.worker"),
                Arc::new(Asks(host.core.clone())),
                WorkerConfig {
                    queues,
                    ..WorkerConfig::default()
                },
            )
            .with_wakes(job_wakes.clone());
        let stop = stop.clone();
        tasks.spawn(async move {
            if let Err(error) = worker.run(stop.cancelled_owned()).await {
                tracing::error!(%error, "the job worker stopped");
            }
        });
    }
    // What waited while the plugin was paused or off starts at once.
    tasks.spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                changed = mode.changed() => if changed.is_err() { return },
            }
            if *mode.borrow_and_update() != Mode::Paused {
                job_wakes.notify_all();
                wakes.wake_all();
            }
        }
    });
    while tasks.join_next().await.is_some() {}
}
