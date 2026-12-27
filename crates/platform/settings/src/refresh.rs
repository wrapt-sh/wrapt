//! The sole reload path, change hooks and notification/poll refresh (KR11 D7).

use std::sync::Arc;
use std::time::Duration;

use sqlx::postgres::PgListener;
use tokio::task::JoinHandle;
use tokio::time::{Instant, Interval, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use wrapt_core::Ctx;

use crate::settings::ChangeHook;
use crate::snapshot::{Snapshot, SnapshotEntry};
use crate::{Settings, SettingsError};

impl Settings {
    /// Reads and installs rows through the one serialized reload path.
    ///
    /// Holds one async mutex across the read, install and hooks. Stored entries
    /// only advance to higher versions. Returns sorted keys whose versions rose.
    ///
    /// # Errors
    /// A database read or transaction failure; the old snapshot remains installed.
    pub async fn reload(&self) -> Result<Vec<String>, SettingsError> {
        let _reload = self.inner.reload.lock().await;
        let cx = Ctx::system("settings", self.inner.clock.clone());
        let rows = self.read_rows(&cx).await?;
        if let Some(pause) = &self.inner.config.before_install {
            pause().await;
        }
        let mut incoming = Snapshot::default();
        {
            let mut warnings = self
                .inner
                .warnings
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for row in rows {
                let Some(spec) = self.registry().get(&row.key) else {
                    if warnings.unknown.insert(row.key.clone()) {
                        tracing::warn!(key = %row.key, "ignoring an unregistered stored setting");
                    }
                    continue;
                };
                let key = row.key.clone();
                let entry = SnapshotEntry::stored(spec, row);
                if entry.invalid && warnings.invalid.insert((key.clone(), entry.version())) {
                    tracing::warn!(%key, version = %entry.version(), "invalid stored setting; using its default");
                }
                incoming.entries.insert(key, entry);
            }
        }
        let mut next = (*self.snapshot()).clone();
        let changed = next.install(incoming);
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(next);
        if !changed.is_empty() {
            // Clone the hooks and release the sync lock so hooks may read Settings
            // or register another hook. The async reload lock still orders callbacks.
            let hooks = self
                .inner
                .hooks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            for hook in hooks {
                hook(self, &changed);
            }
        }
        Ok(changed)
    }

    /// Registers a synchronous hook called after an install raises key versions.
    ///
    /// Hooks run inside the reload critical section and may read the new snapshot.
    /// Keep hooks short; they must not block waiting for another reload or update.
    pub fn on_change(&self, hook: ChangeHook) {
        self.inner
            .hooks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(hook);
    }

    /// Starts LISTEN and interval polling until `shutdown` is cancelled.
    ///
    /// Reconnects with backoff from 1 s doubling to 30 s, reloads after connecting,
    /// and continues polling while disconnected. All refreshes call [`reload`](Self::reload).
    /// The caller should start one task per process and await it during shutdown.
    #[must_use]
    pub fn spawn_refresher(&self, shutdown: CancellationToken) -> JoinHandle<()> {
        let settings = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => {}
                () = settings.refresh_loop() => {}
            }
        })
    }

    async fn refresh_loop(&self) {
        let interval = self
            .inner
            .config
            .refresh_interval
            .max(Duration::from_millis(1));
        let mut poll = tokio::time::interval_at(Instant::now() + interval, interval);
        poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut delay = Duration::ZERO;
        let mut backoff = Duration::from_secs(1);
        loop {
            // Polls continue even while a listener is connecting or backing off.
            let connecting = async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let mut listener = PgListener::connect_with(self.inner.db.listener_pool()).await?;
                listener.eager_reconnect(false);
                listener.listen(&self.inner.config.channel).await?;
                Ok::<_, sqlx::Error>(listener)
            };
            tokio::pin!(connecting);
            let connected = loop {
                tokio::select! {
                    result = &mut connecting => break result,
                    _ = poll.tick() => self.reload_or_warn().await,
                }
            };
            let mut listener = match connected {
                Ok(listener) => listener,
                Err(error) => {
                    tracing::warn!(%error, "settings listener could not connect");
                    delay = backoff;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                    continue;
                }
            };
            backoff = Duration::from_secs(1);
            // LISTEN before reading closes the reconnect/initial-load notification gap.
            self.reload_or_warn().await;
            if let Some(ready) = &self.inner.config.after_listen {
                ready();
            }
            poll.reset();
            self.listen(&mut listener, &mut poll).await;
            delay = backoff;
        }
    }

    async fn listen(&self, listener: &mut PgListener, poll: &mut Interval) {
        loop {
            tokio::select! {
                result = listener.try_recv() => {
                    match result {
                        Ok(Some(_)) => self.reload_or_warn().await,
                        Ok(None) => {
                            tracing::warn!("settings listener lost its connection");
                            return;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "settings listener failed");
                            return;
                        }
                    }
                }
                _ = poll.tick() => self.reload_or_warn().await,
            }
        }
    }

    async fn reload_or_warn(&self) {
        if let Err(error) = self.reload().await {
            tracing::warn!(%error, "settings refresh failed");
        }
    }
}
