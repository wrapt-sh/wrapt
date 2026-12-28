//! The whole collector: everything between the routes and the stores, put together once for the
//! separate edge (`wrapt-collect serve`) and for the server of an installation (ADR-0133
//! section 2).
//!
//! It stops as a whole. A purge empties the tables and the archive once the collector says
//! `quiesced`, so nothing may be written after that: not a batch, not a manifest and not a counter.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use crate::batch::Ingestor;
use crate::clock::Clock;
use crate::config::{BatchConfig, ScriptsConfig};
use crate::counters::{Flusher, run_reporter};
use crate::enrich::geo::CountryTable;
use crate::enrich::{EnrichConfig, EnrichError, Enricher};
use crate::http::Readiness;
use crate::ingest::{EdgeState, HttpSettings, ScriptFiles};
use crate::pipeline::Pipeline;
use crate::policy::PolicySigner;
use crate::sinks::{ArchiveStore, CounterSink, EventSink};
use crate::snapshot::{Quiesce, SnapshotClient, SnapshotHandle, SnapshotSource};

/// What a collector is made of.
#[derive(Debug)]
pub struct Settings {
    /// The batches, the queue and the grace period of a stop.
    pub batch: BatchConfig,
    /// The name of this process; the collector's id adds a part of its own at every start.
    pub pod_name: String,
    /// Where countries, networks and bots come from.
    pub enrich: EnrichConfig,
    /// The HTTP settings and the way in.
    pub http: HttpSettings,
    /// The built scripts.
    pub scripts: ScriptsConfig,
    /// The signer of `/_hx/policy`; without one the route answers 503.
    pub policy: Option<PolicySigner>,
    /// The key of the registry's `hash` rule; without one the rule removes the value.
    pub pii_pepper: Option<Vec<u8>>,
}

/// Where a collector writes.
pub struct Stores {
    /// The event tables.
    pub events: Arc<dyn EventSink>,
    /// The counters.
    pub counters: Arc<dyn CounterSink>,
    /// The archive.
    pub archive: Arc<dyn ArchiveStore>,
}

/// The task that writes the counters. Ending it takes one last write, so it is told to end and
/// watched until it has.
#[derive(Debug, Clone)]
struct Reporter {
    end: CancellationToken,
    ended: CancellationToken,
}

#[derive(Debug, Default)]
struct Reporting {
    reporter: Option<Reporter>,
    /// The collector is shutting down: it never starts again.
    closed: bool,
}

/// A running collector.
pub struct Collector {
    state: EdgeState,
    counters: Arc<dyn CounterSink>,
    clock: Clock,
    grace: Duration,
    reporting: Mutex<Reporting>,
}

impl std::fmt::Debug for Collector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Collector")
            .field("instance", &self.instance())
            .finish_non_exhaustive()
    }
}

impl Collector {
    /// Starts the collector. It is ready once its first snapshot arrived
    /// ([`Collector::snapshots`]). Needs a Tokio runtime.
    ///
    /// # Errors
    /// The vendored data or a configured range file is invalid.
    pub fn start(
        settings: Settings,
        stores: Stores,
        clock: Clock,
    ) -> Result<Arc<Self>, EnrichError> {
        let enricher = Enricher::new(settings.enrich)?;
        let grace = Duration::from_secs(settings.batch.shutdown_grace_secs);
        let ingestor = Arc::new(Ingestor::start(
            settings.batch,
            &settings.pod_name,
            clock,
            stores.events,
            stores.archive,
        ));
        let state = EdgeState {
            readiness: Readiness::new(),
            snapshot: SnapshotHandle::default(),
            pipeline: Arc::new(Pipeline::new(enricher).with_pii_pepper(settings.pii_pepper)),
            ingestor,
            clock,
            settings: Arc::new(settings.http),
            policy: settings.policy.map(Arc::new),
            scripts: Arc::new(ScriptFiles::load(&settings.scripts)),
        };
        let collector = Self {
            state,
            counters: stores.counters,
            clock,
            grace,
            reporting: Mutex::default(),
        };
        let first = collector.report(None);
        collector.reporting().reporter = Some(first);
        Ok(Arc::new(collector))
    }

    /// What the routes work with ([`crate::edge_router`], [`crate::installation_router`]).
    #[must_use]
    pub fn state(&self) -> EdgeState {
        self.state.clone()
    }

    /// The id of this start of the collector.
    #[must_use]
    pub fn instance(&self) -> &str {
        self.state.ingestor.pod()
    }

    /// Whether the country of an address can be looked up.
    #[must_use]
    pub fn countries(&self) -> Option<CountryTable> {
        self.state.pipeline.enricher().countries()
    }

    /// The client that keeps this collector's snapshot fresh, and stops and resumes it as the
    /// snapshot says.
    #[must_use]
    pub fn snapshots(
        self: &Arc<Self>,
        source: Arc<dyn SnapshotSource>,
        refresh: Duration,
    ) -> SnapshotClient {
        SnapshotClient::of(
            source,
            refresh,
            self.state.snapshot.clone(),
            self.state.readiness.clone(),
        )
        .with_instance(self.instance())
        .with_quiesce(Arc::clone(self) as Arc<dyn Quiesce>)
    }

    fn reporting(&self) -> std::sync::MutexGuard<'_, Reporting> {
        self.reporting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Starts the reporter. After a stop it first waits for the `previous` one and forgets what was
    /// counted meanwhile: a purge may have emptied the table those counts belong to.
    fn report(&self, previous: Option<Reporter>) -> Reporter {
        let reporter = Reporter {
            end: CancellationToken::new(),
            ended: CancellationToken::new(),
        };
        let (ingestor, snapshot) = (
            Arc::clone(&self.state.ingestor),
            self.state.snapshot.clone(),
        );
        let flusher = Flusher::new(Arc::clone(&self.counters), self.instance(), self.clock);
        let (end, ended) = (reporter.end.clone(), reporter.ended.clone());
        tokio::spawn(async move {
            // Also when the task panics.
            let _ended = ended.drop_guard();
            if let Some(previous) = previous {
                previous.ended.cancelled().await;
                let _ = ingestor.stats().take_report();
            }
            run_reporter(ingestor.stats(), snapshot, end, Some(flusher)).await;
        });
        reporter
    }

    /// Ends the reporter after a last write; what it cannot write is dropped. False when that write
    /// has not come back within the grace period: it may still reach the table.
    async fn end_reporter(&self) -> bool {
        let Some(reporter) = self.reporting().reporter.clone() else {
            return true;
        };
        reporter.end.cancel();
        let ended = tokio::time::timeout(self.grace, reporter.ended.cancelled()).await;
        if ended.is_err() {
            tracing::warn!("the last counters are still being written after the grace period");
        }
        ended.is_ok()
    }

    /// Stops for good, once no more requests arrive: seals and writes the open batch, the counters,
    /// the final manifest and the `closed` marker. After a stop for a purge it writes nothing.
    pub async fn shutdown(&self) {
        self.reporting().closed = true;
        tokio::join!(self.state.ingestor.shutdown(), self.end_reporter());
    }
}

impl Quiesce for Collector {
    fn quiesce(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        // The batches first: they still count.
        Box::pin(async { self.state.ingestor.quiesce().await && self.end_reporter().await })
    }

    fn resume(&self) {
        let mut reporting = self.reporting();
        if reporting.closed {
            return;
        }
        self.state.ingestor.resume();
        if let Some(stopped) = reporting
            .reporter
            .take_if(|reporter| reporter.end.is_cancelled())
        {
            reporting.reporter = Some(self.report(Some(stopped)));
        }
    }
}
