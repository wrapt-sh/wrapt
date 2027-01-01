//! Root-owned console adapter, including the files object-store bridge.
use crate::{AppBuilder, Platform};
use async_trait::async_trait;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use wrapt_console::{ConsoleDeps, ConsoleError, ConsoleService, RecordingStore, StoreError};
use wrapt_core::time::Clock;
use wrapt_files::ObjectStore;

/// The service's public routes, migrator, events and privacy entry (the recordings retention
/// runs through the privacy sweeper).
pub(crate) fn register(app: &mut AppBuilder) {
    app.service(wrapt_console_api::SERVICE, wrapt_console::SCHEMA)
        .migrations(wrapt_console::migrator_spec())
        .events(wrapt_console::module_events());
    app.routes_with(|p| wrapt_console::routes(p.console_service.clone()));
    app.job_kind_with(|p| wrapt_console::retention_logs::retention_job((*p.retention).clone()));
    app.schedule(wrapt_console::retention_logs::retention_schedule());
    app.privacy_with(|p| {
        wrapt_console::privacy_entry(
            Arc::new(wrapt_console::ConsolePrivacy::new(
                p.console_service.clone(),
            )),
            p.console.recordings_retention_days,
        )
    });
}

/// Constructs a service over the root's already composed dependencies.
pub(crate) fn service(deps: ConsoleDeps) -> Result<ConsoleService, ConsoleError> {
    ConsoleService::new(deps)
}

impl Platform {
    /// The console core service for other root-owned integrations.
    #[must_use]
    pub fn console_service(&self) -> &ConsoleService {
        &self.console_service
    }
}

struct FilesRecordingStore {
    store: Arc<dyn ObjectStore>,
    bucket: String,
    clock: Arc<dyn Clock>,
    /// The gateway that uploads the recordings runs beside this server.
    beside: bool,
    verified: Mutex<HashMap<String, String>>,
}

/// Uses a separate purpose bucket; an unavailable files store leaves recordings disabled.
/// `beside` is whether the gateway that uploads them runs beside this server.
pub(crate) async fn recording_store(
    files: &crate::FilesHandle,
    clock: Arc<dyn Clock>,
    prepare: bool,
    beside: bool,
    http: &wrapt_http::HttpConfig,
) -> Option<Arc<dyn RecordingStore>> {
    // Registered whatever the provisioning says: the move's inventory (OV4f D4).
    files
        .inventory
        .register(&crate::relocation::storage::bucket_name(
            &files.config.bucket_prefix,
            crate::relocation::storage::suffix::RECORDINGS,
        ));
    if files.store.is_available() && prepare {
        let setup = wrapt_files::BucketSetup {
            cors_origin: http.app_origin.clone(),
            abort_incomplete_after_days: 7,
            staging_expire_after_days: 1,
        };
        let bucket = crate::relocation::storage::bucket_name(
            &files.config.bucket_prefix,
            crate::relocation::storage::suffix::RECORDINGS,
        );
        if !matches!(
            tokio::time::timeout(
                Duration::from_secs(30),
                files.store.ensure_bucket(&bucket, &setup)
            )
            .await,
            Ok(Ok(()))
        ) {
            tracing::warn!(%bucket, "recording bucket setup failed; recording storage is unavailable until the next start");
            return None;
        }
    }
    files.store.is_available().then(|| {
        Arc::new(FilesRecordingStore {
            store: files.store.clone(),
            bucket: crate::relocation::storage::bucket_name(
                &files.config.bucket_prefix,
                crate::relocation::storage::suffix::RECORDINGS,
            ),
            clock,
            beside,
            verified: Mutex::default(),
        }) as Arc<dyn RecordingStore>
    })
}

#[async_trait]
impl RecordingStore for FilesRecordingStore {
    async fn presign_put(&self, key: &str, ttl: Duration) -> Result<String, StoreError> {
        if !key.starts_with("incoming/recordings/") {
            return Err(StoreError);
        }
        let now = self.clock.now();
        let url = if self.beside {
            self.store
                .presign_put_beside(&self.bucket, key, ttl, now)
                .await
        } else {
            self.store.presign_put(&self.bucket, key, ttl, now).await
        };
        url.map_err(|_| StoreError)
    }
    async fn head(&self, key: &str) -> Result<Option<u64>, StoreError> {
        self.store
            .head(&self.bucket, key)
            .await
            .map(|v| v.map(|h| h.size))
            .map_err(|_| StoreError)
    }
    async fn sha256(&self, key: &str) -> Result<[u8; 32], StoreError> {
        let before = self
            .store
            .head(&self.bucket, key)
            .await
            .map_err(|_| StoreError)?
            .ok_or(StoreError)?;
        let digest = self
            .store
            .sha256(&self.bucket, key)
            .await
            .map_err(|_| StoreError)?;
        let after = self
            .store
            .head(&self.bucket, key)
            .await
            .map_err(|_| StoreError)?
            .ok_or(StoreError)?;
        if before != after {
            return Err(StoreError);
        }
        if key.starts_with("incoming/recordings/") {
            self.verified
                .lock()
                .map_err(|_| StoreError)?
                .insert(key.into(), after.etag);
        }
        Ok(digest)
    }
    async fn copy(&self, from: &str, to: &str) -> Result<(), StoreError> {
        // A presigned PUT can still mutate staging after verification. CopySourceIfMatch fences
        // the exact ETag hashed above; the final destination is writable only by this service.
        let etag = self
            .verified
            .lock()
            .map_err(|_| StoreError)?
            .remove(from)
            .ok_or(StoreError)?;
        if self
            .store
            .head(&self.bucket, to)
            .await
            .map_err(|_| StoreError)?
            .is_some()
        {
            return Err(StoreError);
        }
        self.store
            .copy(&self.bucket, from, to, &etag)
            .await
            .map_err(|_| StoreError)
    }
    async fn delete(&self, key: &str) -> Result<(), StoreError> {
        self.verified.lock().map_err(|_| StoreError)?.remove(key);
        self.store
            .delete_all_versions(&self.bucket, key)
            .await
            .map(|_| ())
            .map_err(|_| StoreError)
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        self.store
            .list_keys(&self.bucket, prefix)
            .await
            .map_err(|_| StoreError)
    }
}
