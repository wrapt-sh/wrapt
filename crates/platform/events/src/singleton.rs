//! Running the publisher and the consumers as singletons (plan D14, D11): one leader per
//! publisher and per consumer across all processes, by a lease in `jobs.singleton`.
//!
//! The lease is the first guard; the publisher's `pg_advisory_xact_lock` stays as the second, and
//! a consumer's handlers deduplicate through [`dedupe`](crate::dedupe), so a leader that has lost
//! its lease without knowing yet can at worst repeat work whose effects are recorded once.
//!
//! - **Graceful stop** (`stopping`): the current batch (publisher) or event (consumer) is
//!   finished, nothing new starts, the function returns and only then is the lease released.
//! - **Lost lease** (`lost`): the work future is dropped at once. A dropped handler's transaction
//!   rolls back and the cursor does not move; the next leader starts from the committed cursor.

use std::future::Future;

use wrapt_jobs::Singletons;

use crate::error::EventsError;
use crate::publisher::Publisher;
use crate::runner::ConsumerRunner;

/// The singleton name the publisher runs under.
pub const PUBLISHER_SINGLETON: &str = "events.publisher";

/// The singleton name the consumer `consumer` runs under: `events.consumer.<name>`.
#[must_use]
pub fn consumer_singleton_name(consumer: &str) -> String {
    format!("events.consumer.{consumer}")
}

impl Publisher {
    /// Publishes as the leader of the singleton `events.publisher` until `shutdown` resolves;
    /// a standby waits for the lease. On shutdown the current batch is finished first. When the
    /// lease is lost the in-flight batch is dropped and its transaction rolls back.
    ///
    /// # Errors
    /// [`EventsError::Jobs`] as for [`Singletons::run`].
    pub async fn run_as_singleton(
        self,
        singletons: &Singletons,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), EventsError> {
        singletons
            .run(PUBLISHER_SINGLETON, shutdown, |leader| {
                let publisher = self.clone();
                async move {
                    publisher
                        .run_loop(leader.stopping().clone().cancelled_owned())
                        .await;
                }
            })
            .await?;
        Ok(())
    }
}

impl ConsumerRunner {
    /// Runs the consumer as the leader of the singleton `events.consumer.<name>` until
    /// `shutdown` resolves. The runner checks the lease before each event and races every
    /// handler call and backoff sleep against its loss: a lost lease drops the handler future
    /// (its transaction rolls back, the cursor does not move) and the next leader continues from
    /// the committed cursor. On shutdown the current event is finished, then the runner returns
    /// and the lease is released. [`run`](Self::run) is unchanged and takes no lease.
    ///
    /// # Errors
    /// [`EventsError::Jobs`] as for [`Singletons::run`].
    pub async fn run_as_singleton(
        self,
        singletons: &Singletons,
        shutdown: impl Future<Output = ()> + Send,
    ) -> Result<(), EventsError> {
        let name = consumer_singleton_name(self.spec_name());
        singletons
            .run(&name, shutdown, |leader| {
                let mut runner = self.clone();
                async move {
                    let stop = leader.stopping().clone().cancelled_owned();
                    runner.leader = Some(leader);
                    runner.run_loop(stop).await;
                }
            })
            .await?;
        Ok(())
    }
}
