//! Root-owned adapter of the privacy service (ADR-0019, SV7): the schema, migrator, events, queue,
//! job kinds, schedules, routes, the service's own registry entry, and the two seams the service
//! leaves to the composition: the object store (over the files service's `ObjectStore`) and the
//! directory of active admins (over identity).
//!
//! Modules and services register their own entries with
//! [`AppBuilder::privacy_with`](crate::AppBuilder::privacy_with) and resolvers with
//! [`AppBuilder::privacy_resolver_with`](crate::AppBuilder::privacy_resolver_with); the
//! composition builds the registry from them (`wiring.rs`).

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_events::Events;
use wrapt_files::{BucketSetup, ObjectStore};
use wrapt_graph::Graph;
use wrapt_http::HttpConfig;
use wrapt_identity::{Identity, UserKey, UserStatus};
use wrapt_privacy::{
    AdminDirectory, Privacy, PrivacyConfig, PrivacyDeps, PrivacyStore, StoreBucket, StoreError,
};

use crate::{AppBuilder, BuildError, FilesHandle};

/// How long the exports bucket keeps objects (days).
const EXPORT_DAYS: u32 = 7;
/// How long the replay bucket keeps objects: longer than any backup (35 days, ADR-0016).
const REPLAY_DAYS: u32 = 40;

/// The service's migrator, events, queue, job kinds, schedules, routes and own entry.
pub(crate) fn register(app: &mut AppBuilder) {
    app.service(wrapt_privacy_api::MODULE, wrapt_privacy::SCHEMA)
        .migrations(wrapt_privacy::migrator_spec())
        .events(wrapt_privacy::module_events());
    app.queue(wrapt_privacy::queue_spec());
    app.job_kind_with(|p| wrapt_privacy::ledger_job(p.privacy.clone()));
    app.job_kind_with(|p| wrapt_privacy::handle_request_job(p.privacy.clone()));
    app.job_kind_with(|p| wrapt_privacy::assemble_export_job(p.privacy.clone()));
    app.job_kind_with(|p| wrapt_privacy::sweep_job(p.privacy.clone()));
    app.job_kind_with(|p| wrapt_privacy::retention_logs::retention_job((*p.retention).clone()));
    app.job_kind_with(|p| wrapt_privacy::expire_job(p.privacy.clone()));
    app.job_kind_with(|p| wrapt_privacy::deadlines_job(p.privacy.clone()));
    app.schedule(wrapt_privacy::sweep_schedule())
        .schedule(wrapt_privacy::retention_logs::retention_schedule())
        .schedule(wrapt_privacy::deadlines_schedule());
    app.routes_with(|p| wrapt_privacy::http::routes(p.privacy.clone()));
    app.privacy_with(|p| wrapt_privacy::privacy_entry(p.privacy.clone()));
}

/// What [`build`] needs from the composition.
pub(crate) struct BuildInputs<'a> {
    pub(crate) config: &'a PrivacyConfig,
    pub(crate) env_name: &'a str,
    pub(crate) db: &'a Db,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) events: Events,
    pub(crate) graph: Graph,
    pub(crate) identity: Identity,
    pub(crate) files: &'a FilesHandle,
    pub(crate) http: &'a HttpConfig,
}

/// Builds the service over the files store and identity. The registry, the resolvers and the
/// jobs are bound later (`wiring.rs`).
pub(crate) fn build(inputs: BuildInputs<'_>) -> Result<Privacy, BuildError> {
    let BuildInputs {
        config,
        env_name,
        db,
        clock,
        events,
        graph,
        identity,
        files,
        http,
    } = inputs;
    let pepper = config
        .pepper_bytes(env_name)
        .map_err(|message| BuildError::Registration {
            problems: vec![message],
        })?;
    let provision = crate::config::provisions_buckets_in(env_name);
    // Registered whatever the provisioning says: the move's inventory (OV4f D4).
    for suffix in [
        crate::relocation::storage::suffix::PRIVACY_EXPORTS,
        crate::relocation::storage::suffix::PRIVACY_LEDGER,
        crate::relocation::storage::suffix::PRIVACY_REPLAY,
    ] {
        files
            .inventory
            .register(&crate::relocation::storage::bucket_name(
                &files.config.bucket_prefix,
                suffix,
            ));
    }
    let privacy = Privacy::new(PrivacyDeps {
        db: db.clone(),
        clock,
        events,
        graph,
        registry: None,
        resolvers: Vec::new(),
        store: Arc::new(ObjectStorePrivacy::new(
            files.store.clone(),
            &files.config.bucket_prefix,
            files.config.provisions_buckets(provision),
            http.app_origin.clone(),
        )),
        pepper,
    });
    privacy.bind_admins(Arc::new(IdentityAdmins(identity)));
    Ok(privacy)
}

/// The active admins, read through identity's directory.
struct IdentityAdmins(Identity);

#[async_trait]
impl AdminDirectory for IdentityAdmins {
    async fn active_admins(&self, cx: &Ctx) -> Result<Vec<Uuid>, String> {
        let mut out = Vec::new();
        let mut after: Option<UserKey> = None;
        loop {
            let page = self
                .0
                .list_users(cx, after, wrapt_identity::USER_PAGE_MAX)
                .await
                .map_err(|e| format!("listing admins: {e}"))?;
            out.extend(
                page.users
                    .iter()
                    .filter(|u| u.role == Role::Admin && u.status == UserStatus::Active)
                    .map(|u| u.id.as_uuid()),
            );
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(out),
            }
        }
    }
}

/// The three buckets of the service over the files service's object store: exports (7-day
/// lifecycle), the tombstone ledger (kept) and the sealed replay records (40-day lifecycle).
///
/// In development or selfhost with `create_buckets` each bucket is created on first use, the way the AI log
/// bucket is; elsewhere the buckets are provisioned outside the process.
struct ObjectStorePrivacy {
    store: Arc<dyn ObjectStore>,
    prefix: String,
    ensure: bool,
    cors_origin: String,
    // One flag per bucket: set once the bucket is known to exist.
    ensured: [Mutex<bool>; 3],
}

impl ObjectStorePrivacy {
    fn new(store: Arc<dyn ObjectStore>, prefix: &str, ensure: bool, cors_origin: String) -> Self {
        Self {
            store,
            prefix: prefix.to_owned(),
            ensure,
            cors_origin,
            ensured: [Mutex::new(false), Mutex::new(false), Mutex::new(false)],
        }
    }

    fn name(&self, bucket: StoreBucket) -> String {
        use crate::relocation::storage::suffix;
        crate::relocation::storage::bucket_name(
            &self.prefix,
            match bucket {
                StoreBucket::Exports => suffix::PRIVACY_EXPORTS,
                StoreBucket::Ledger => suffix::PRIVACY_LEDGER,
                StoreBucket::Replay => suffix::PRIVACY_REPLAY,
            },
        )
    }

    const fn index(bucket: StoreBucket) -> usize {
        match bucket {
            StoreBucket::Exports => 0,
            StoreBucket::Ledger => 1,
            StoreBucket::Replay => 2,
        }
    }

    /// The bucket's name, creating it with its lifecycle on first use (development only).
    async fn ready(&self, bucket: StoreBucket) -> Result<String, StoreError> {
        let name = self.name(bucket);
        if !self.ensure {
            return Ok(name);
        }
        let mut done = self.ensured[Self::index(bucket)].lock().await;
        if !*done {
            let outcome = match bucket {
                StoreBucket::Exports => self.store.ensure_expiring_bucket(&name, EXPORT_DAYS).await,
                StoreBucket::Replay => self.store.ensure_expiring_bucket(&name, REPLAY_DAYS).await,
                StoreBucket::Ledger => {
                    self.store
                        .ensure_bucket(
                            &name,
                            &BucketSetup {
                                cors_origin: self.cors_origin.clone(),
                                abort_incomplete_after_days: 7,
                                staging_expire_after_days: 1,
                            },
                        )
                        .await
                }
            };
            outcome.map_err(|e| failed(&e))?;
            *done = true;
        }
        Ok(name)
    }
}

/// The text names the kind of failure, never an object's content.
fn failed(error: &wrapt_files::StoreError) -> StoreError {
    StoreError(error.to_string())
}

#[async_trait]
impl PrivacyStore for ObjectStorePrivacy {
    async fn put(
        &self,
        bucket: StoreBucket,
        key: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<(), StoreError> {
        let name = self.ready(bucket).await?;
        self.store
            .put_object(&name, key, content_type, bytes)
            .await
            .map_err(|e| failed(&e))
    }

    async fn get(&self, bucket: StoreBucket, key: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let name = self.ready(bucket).await?;
        let Some(head) = self.store.head(&name, key).await.map_err(|e| failed(&e))? else {
            return Ok(None);
        };
        match self.store.read_range(&name, key, 0..head.size).await {
            Ok(bytes) => Ok(Some(bytes)),
            Err(wrapt_files::StoreError::NotFound) => Ok(None),
            Err(e) => Err(failed(&e)),
        }
    }

    async fn list(&self, bucket: StoreBucket, prefix: &str) -> Result<Vec<String>, StoreError> {
        let name = self.ready(bucket).await?;
        self.store
            .list_keys(&name, prefix)
            .await
            .map_err(|e| failed(&e))
    }
}
