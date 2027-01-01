//! What the moved source does in the background (OV4f Group E, plan D10, D12): the commit retry
//! loop, the releases of earlier cancelled moves and the fallback deletion timer
//! ([`AppMovedTasks`], the [`MovedHooks`] the moved server starts with), and what only the app can
//! delete when the copy goes ([`AppRetention`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use tokio_util::sync::CancellationToken;
use wrapt_config::Secret;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_db::relocation::empty_database;
use wrapt_files::ObjectStore;
use wrapt_relocation::client::TransportFactory;
use wrapt_relocation::crypto::Sealer;
use wrapt_relocation::moved::{MovedTuning, RetentionEnv, commit_loop, retention_loop};
use wrapt_relocation::release::recover_releases;
use wrapt_relocation::reverse::{ReverseHub, ReverseRoute, ReverseTransports, Waits};
use wrapt_relocation::source::Attempts;
use wrapt_relocation::target::PartStore;

use super::follow::Follow;
use super::serve::MovedHooks;
use super::storage::StorageInventory;
use super::target::ObjectPartStore;

/// Deletes what the copy this computer keeps is made of (plan D12), idempotently.
pub struct AppRetention {
    db: Db,
    clock: Arc<dyn Clock>,
    store: Arc<dyn ObjectStore>,
    inventory: StorageInventory,
    bucket_prefix: String,
    migrator: Secret,
    plugins_dir: Option<PathBuf>,
    follow: Option<Follow>,
}

impl std::fmt::Debug for AppRetention {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppRetention").finish_non_exhaustive()
    }
}

impl AppRetention {
    /// Deletion over this server's store, inventory and migrator credentials. `plugins_dir` is
    /// the plugin store when known; otherwise it is read from the settings (before they are
    /// deleted) or taken from the environment default.
    #[must_use]
    pub fn new(
        db: Db,
        clock: Arc<dyn Clock>,
        store: Arc<dyn ObjectStore>,
        inventory: StorageInventory,
        bucket_prefix: String,
        migrator: Secret,
        plugins_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            db,
            clock,
            store,
            inventory,
            bucket_prefix,
            migrator,
            plugins_dir,
            follow: None,
        }
    }

    /// The runner follow this retention stops before it deletes the copy and asks about the
    /// runners that have not handed off (OV4g).
    #[must_use]
    pub fn with_follow(mut self, follow: Follow) -> Self {
        self.follow = Some(follow);
        self
    }

    fn plugin_dir(&self, recorded: Option<&str>) -> PathBuf {
        if let Some(dir) = &self.plugins_dir {
            return dir.clone();
        }
        PathBuf::from(
            recorded.map_or_else(crate::services::plugins::default_store_dir, str::to_owned),
        )
    }
}

fn remove_files(dir: &Path) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            remove_files(&path)?;
            // Empty directories go too; one that is not empty (a file we could not remove) stays.
            let _ = std::fs::remove_dir(&path);
        } else {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

#[async_trait]
impl RetentionEnv for AppRetention {
    async fn delete_bundle_parts(&self) -> Result<(), String> {
        ObjectPartStore::new(self.store.clone(), &self.bucket_prefix)
            .delete_prefix("bundles/")
            .await
            .map(|_| ())
    }

    async fn delete_objects(&self) -> Result<(), String> {
        for bucket in self.inventory.buckets() {
            match self.store.list_keys(&bucket, "").await {
                Ok(keys) => {
                    for key in keys {
                        self.store
                            .delete_all_versions(&bucket, &key)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                }
                Err(wrapt_files::StoreError::NotFound) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(())
    }

    async fn delete_plugin_files(&self, recorded: Option<&str>) -> Result<(), String> {
        let dir = self.plugin_dir(recorded);
        if dir.as_os_str().is_empty() || dir.parent().is_none() {
            return Err("the plugin store directory is not usable".to_owned());
        }
        tokio::task::spawn_blocking(move || remove_files(&dir))
            .await
            .map_err(|_| "the plugin files could not be deleted".to_owned())?
            .map_err(|e| format!("the plugin files could not be deleted: {}", e.kind()))
    }

    async fn runner_handoffs_pending(&self) -> bool {
        // A count that cannot be read counts as pending: the 24 hour bound ends the wait.
        !matches!(
            wrapt_threads::runner::link::moved::outstanding_handoffs(&self.db).await,
            Ok(0)
        )
    }

    async fn before_delete(&self) {
        if let Some(follow) = &self.follow {
            follow.stop().await;
        }
    }

    async fn empty_database(&self) -> Result<(), String> {
        let plugins = wrapt_plugins::places_in(&self.migrator).await?;
        super::plugins::remove(&self.migrator, None, &plugins).await?;
        let migrator: PgConnectOptions = self
            .migrator
            .expose()
            .parse()
            .map_err(|_| "the migrator URL cannot be parsed".to_owned())?;
        let mut conn = PgConnection::connect_with(&migrator)
            .await
            .map_err(|e| format!("cannot connect with the migrator credentials: {e}"))?;
        let emptied = empty_database(&mut conn, &["relocation"]).await;
        let _ = conn.close().await;
        emptied.map_err(|e| e.to_string())?;
        super::plugins::remove(&self.migrator, None, &plugins).await
    }

    async fn audit(&self, action: &str, details: serde_json::Value) {
        let cx = Ctx::system("relocation.retention", self.clock.clone());
        let result = async {
            let mut tx = wrapt_db::Tx::begin(&self.db, wrapt_events::AUDIT_SCHEMA, &cx).await?;
            let mut draft = wrapt_events::AuditDraft::new(
                wrapt_events::AuditCategory::Security,
                action,
                wrapt_events::AuditOutcome::Success,
            )
            .details(details);
            draft.request_id = Some(cx.request_id());
            wrapt_events::audit::record(&mut tx, draft).await?;
            tx.commit().await?;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        }
        .await;
        // The audit tables are gone once the database is emptied: the marker is the record.
        if let Err(error) = result {
            tracing::info!(%error, action, "move: the audit row was not written");
        }
    }
}

/// The commit retry loop, the unconfirmed releases and the fallback timer of the moved server.
pub struct AppMovedTasks {
    sealer: Result<Sealer, String>,
    transports: Arc<dyn TransportFactory>,
    tuning: MovedTuning,
    retention: Arc<dyn RetentionEnv>,
    follow: Option<Follow>,
    reverse: Option<Arc<ReverseRoute>>,
}

impl std::fmt::Debug for AppMovedTasks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppMovedTasks").finish_non_exhaustive()
    }
}

impl AppMovedTasks {
    /// The tasks with their parts.
    #[must_use]
    pub fn new(
        sealer: Result<Sealer, String>,
        transports: Arc<dyn TransportFactory>,
        tuning: MovedTuning,
        retention: Arc<dyn RetentionEnv>,
    ) -> Self {
        Self {
            sealer,
            transports,
            tuning,
            retention,
            follow: None,
            reverse: None,
        }
    }

    /// Adds the reverse route: a computer the move went to (the way back) dials this server for
    /// the commit retries, over the hub the transports of these tasks send through (OV4g D8).
    #[must_use]
    pub fn with_reverse(mut self, route: Arc<ReverseRoute>) -> Self {
        self.reverse = Some(route);
        self
    }

    /// Adds the runner follow: the moved server tells paired runners that Wrapt moved (OV4g).
    #[must_use]
    pub fn with_follow(mut self, follow: Follow) -> Self {
        self.follow = Some(follow);
        self
    }

    /// The tasks of a moved server built from its configuration (no app): `config` loses its
    /// `[files]` section, the store is built from it.
    ///
    /// # Errors
    /// A message without credentials.
    pub async fn from_config(
        config: &mut crate::config::AppConfig,
        runtime: &super::serve::MiniRuntime,
    ) -> Result<Self, String> {
        let development = config.env_name() == crate::config::DEVELOPMENT;
        let provision = crate::config::provisions_buckets_in(config.env_name());
        let files = crate::wiring::files_handle(
            config.files.take(),
            development,
            provision,
            &config.http,
            runtime.clock.clone(),
        )
        .await;
        let follow = Follow::from_config(config);
        let retention = AppRetention::new(
            runtime.db.clone(),
            runtime.clock.clone(),
            files.store.clone(),
            files.inventory.clone(),
            files.config.bucket_prefix.clone(),
            Secret::new(config.migrator_url().expose().to_owned()),
            None,
        )
        .with_follow(follow.clone());
        let sealer = config
            .relocation
            .seal_key_required(config.env_name())
            .map(Sealer::new)
            .map_err(|e| e.to_string());
        // The way back: the computer dials this server, and the commit retries go over its
        // connection (the transports send `Via::Reverse` through the same hub the route fills).
        let hub = Arc::new(ReverseHub::default());
        let route = ReverseRoute::new(
            Waits::new(runtime.db.clone(), runtime.clock.clone(), sealer.clone()),
            hub.clone(),
            None,
        );
        Ok(Self::new(
            sealer,
            Arc::new(ReverseTransports::new(
                Arc::new(wrapt_relocation::client::HttpTransports::default()),
                hub,
            )),
            MovedTuning::default(),
            Arc::new(retention),
        )
        .with_follow(follow)
        .with_reverse(route))
    }

    /// What deletes the copy.
    #[must_use]
    pub fn retention(&self) -> Arc<dyn RetentionEnv> {
        self.retention.clone()
    }

    /// The attempt repository of the tasks over `db`.
    #[must_use]
    pub fn attempts(&self, db: Db, clock: Arc<dyn Clock>) -> Attempts {
        Attempts::new(db, clock, self.sealer.clone())
    }
}

impl MovedHooks for AppMovedTasks {
    fn follow(&self) -> Option<Follow> {
        self.follow.clone()
    }

    fn reverse(&self) -> Option<Arc<ReverseRoute>> {
        self.reverse.clone()
    }

    fn spawn(&self, db: Db, clock: Arc<dyn Clock>, token: CancellationToken) {
        let attempts = self.attempts(db.clone(), clock.clone());
        if let Some(follow) = &self.follow {
            follow.start(attempts.clone(), db, clock, token.clone());
        }
        tokio::spawn(commit_loop(
            attempts.clone(),
            self.transports.clone(),
            self.tuning,
            token.clone(),
        ));
        // An earlier move, to another server that was off when it was cancelled.
        tokio::spawn(recover_releases(
            attempts.clone(),
            self.transports.clone(),
            self.tuning,
            token.clone(),
        ));
        tokio::spawn(retention_loop(
            attempts,
            self.retention.clone(),
            self.tuning,
            token,
        ));
    }
}
