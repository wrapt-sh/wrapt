//! The app's side of the export (OV4f Group D2, plan D4): the storage namespaces and the plugin
//! store as the bundle writer reads them, and [`App::export_move_bundle`], which assembles a
//! frozen source's manifest inputs (keys, stores, queues, one-time-link people) and writes the
//! bundle into the source's own `<prefix>-move` bucket.
//!
//! Group E's source pipeline calls [`App::export_move_bundle`] after the freeze: it gets the
//! bundle id, the part count, the data key (which it wraps for the target with `k_wrap` and seals
//! at rest) and the manifest hash the target's ready MAC covers.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use tokio::io::AsyncReadExt;
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::Ctx;
use wrapt_files::ObjectStore;
use wrapt_relocation::export::{
    ByteSource, ExportEnv, ExportError, ExportRequest, ExportedBundle, export_bundle,
};
use wrapt_relocation::pgtools::PgTools;
use wrapt_relocation::target::PartStore;
use wrapt_relocation_api::{BucketEntry, LeftHomeV1, Via};
use wrapt_threads_api::HomeReservation;

use super::keys;
use super::restore::StoreBytes;
use super::source::{MoveEnv, MoveError};
use super::storage::StorageInventory;
use super::target::ObjectPartStore;
use crate::{App, Platform};

const FILE_CHUNK: usize = 256 * 1024;

/// The storage namespaces and the plugin store of this app, as the export reads them.
pub struct AppExportEnv {
    store: Arc<dyn ObjectStore>,
    inventory: StorageInventory,
    plugins_dir: PathBuf,
}

impl AppExportEnv {
    /// The environment over `store`, the registered namespaces and the plugin directory.
    #[must_use]
    pub fn new(
        store: Arc<dyn ObjectStore>,
        inventory: StorageInventory,
        plugins_dir: PathBuf,
    ) -> Self {
        Self {
            store,
            inventory,
            plugins_dir,
        }
    }
}

struct FileBytes {
    file: tokio::fs::File,
}

#[async_trait]
impl ByteSource for FileBytes {
    async fn next(&mut self) -> Result<Option<Bytes>, String> {
        let mut buf = vec![0u8; FILE_CHUNK];
        let n = self
            .file
            .read(&mut buf)
            .await
            .map_err(|e| format!("a plugin file could not be read: {}", e.kind()))?;
        if n == 0 {
            return Ok(None);
        }
        buf.truncate(n);
        Ok(Some(Bytes::from(buf)))
    }
}

fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) -> std::io::Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            // The packages of process plugins travel beside their data, and only for the new
            // server's platform.
            if path != base.join(wrapt_plugins::PROGRAMS) {
                walk(&path, base, out)?;
            }
        } else if kind.is_file()
            && let Ok(relative) = path.strip_prefix(base)
            && let Some(text) = relative.to_str()
            // The restore's own bookkeeping is not part of the plugin store.
            && !text.starts_with(".move-restore-")
        {
            out.push(text.to_owned());
        }
    }
    Ok(())
}

#[async_trait]
impl ExportEnv for AppExportEnv {
    async fn buckets(&self) -> Result<Vec<BucketEntry>, String> {
        self.inventory
            .usage(self.store.as_ref())
            .await
            .map_err(|e| e.to_string())
    }

    async fn objects(&self, bucket: &str) -> Result<Vec<String>, String> {
        match self.store.list_objects(bucket, "").await {
            Ok(list) => Ok(list.into_iter().map(|o| o.key).collect()),
            Err(wrapt_files::StoreError::NotFound) => Ok(Vec::new()),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn open_object(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<Option<(String, Box<dyn ByteSource>)>, String> {
        // The content type the store kept (a file is served with the type its database row
        // records, but the object keeps its own, and the target must too).
        let content_type = match self.store.head(bucket, key).await {
            Ok(Some(head)) => head.content_type,
            Ok(None) | Err(wrapt_files::StoreError::NotFound) => None,
            Err(error) => return Err(error.to_string()),
        }
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_owned());
        match self.store.get_stream(bucket, key, None).await {
            Ok(stream) => Ok(Some((
                content_type,
                Box::new(StoreBytes {
                    stream: stream.body,
                }),
            ))),
            Err(wrapt_files::StoreError::NotFound) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn plugin_files(&self) -> Result<Vec<String>, String> {
        let dir = self.plugins_dir.clone();
        tokio::task::spawn_blocking(move || {
            let mut out = Vec::new();
            match walk(&dir, &dir, &mut out) {
                Ok(()) => Ok(out),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
                Err(e) => Err(format!("the plugin store could not be read: {}", e.kind())),
            }
        })
        .await
        .map_err(|_| "the plugin store listing failed".to_owned())?
    }

    async fn open_plugin_file(&self, path: &str) -> Result<Box<dyn ByteSource>, String> {
        let file = tokio::fs::File::open(self.plugins_dir.join(path))
            .await
            .map_err(|e| format!("a plugin file could not be opened: {}", e.kind()))?;
        Ok(Box::new(FileBytes { file }))
    }
}

/// Why [`App::export_move_bundle`] failed before or while writing.
#[derive(Debug, thiserror::Error)]
pub enum MoveExportError {
    /// The attempt or the checks could not be read.
    #[error("the export could not read the attempt: {0}")]
    Attempt(String),
    /// A plugin cannot move.
    #[error("{detail}")]
    Plugins {
        /// The reason code.
        reason: String,
        /// What is wrong, for the administrator.
        detail: String,
    },
    /// The bundle could not be written.
    #[error(transparent)]
    Export(#[from] ExportError),
}

impl MoveExportError {
    /// The reason code of the failed step.
    #[must_use]
    pub fn reason(&self) -> &str {
        match self {
            Self::Plugins { reason, .. } => reason,
            Self::Export(e) => e.reason(),
            Self::Attempt(_) => "export_failed",
        }
    }
}

impl App {
    /// Writes the bundle of the frozen source for `attempt` into this server's own
    /// `<prefix>-move` bucket and returns it with its fresh data key.
    ///
    /// # Errors
    /// [`MoveExportError`]; the parts written so far are deleted.
    pub async fn export_move_bundle(
        &self,
        attempt: Uuid,
    ) -> Result<ExportedBundle, MoveExportError> {
        self.export_move_bundle_with(attempt, &|_| {}, &|env| Box::new(env))
            .await
    }

    /// [`export_move_bundle`](Self::export_move_bundle) with the seams the tests use to inject
    /// faults: `adjust` may change the request (a wrong key value), `wrap` may wrap the
    /// environment (a read that fails, a write that lands between the dump and the files).
    ///
    /// # Errors
    /// [`MoveExportError`]; the parts written so far are deleted.
    pub async fn export_move_bundle_with(
        &self,
        attempt: Uuid,
        adjust: &(dyn Fn(&mut ExportRequest<'_>) + Send + Sync),
        wrap: &(dyn Fn(AppExportEnv) -> Box<dyn ExportEnv> + Send + Sync),
    ) -> Result<ExportedBundle, MoveExportError> {
        let env = MoveEnv::of(&self.plan, self.migrator_url());
        self.platform
            .export_bundle(&env, attempt, adjust, wrap)
            .await
    }
}

/// The reservations the move leaves (OV4g3, plan D1): every one except the machine this move
/// installs Wrapt on (the attempt's server). `None` when the move goes over a machine's link and
/// no reservation names the attempt's server: a missing fact must never make the new Wrapt clear
/// its own home.
fn left_homes_of(
    reservations: &[HomeReservation],
    server: Option<Uuid>,
    via: Option<Via>,
) -> Option<Vec<LeftHomeV1>> {
    let own = server.filter(|s| reservations.iter().any(|r| r.server == *s));
    if via == Some(Via::Link) && own.is_none() {
        tracing::warn!(
            "the move goes over a machine's link but no home reservation names its server; \
             the bundle will not list the homes it leaves"
        );
        return None;
    }
    Some(
        reservations
            .iter()
            .filter(|r| Some(r.server) != own)
            .map(|r| LeftHomeV1 {
                pairing: r.pairing,
                server: r.server,
            })
            .collect(),
    )
}

impl Platform {
    async fn left_homes(&self, cx: &Ctx, attempt: Uuid) -> Result<Option<Vec<LeftHomeV1>>, String> {
        let row = self
            .move_attempts()
            .get(attempt)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "no such attempt".to_owned())?;
        let reservations = self
            .threads_service()
            .home_reservations(cx)
            .await
            .map_err(|e| e.to_string())?;
        Ok(left_homes_of(&reservations, row.server_id, row.via))
    }

    /// The export of [`App::export_move_bundle_with`], over what the plan and the migrator
    /// credentials say (the source driver runs it from the platform alone).
    ///
    /// # Errors
    /// [`MoveExportError`]; the parts written so far are deleted.
    pub async fn export_bundle(
        &self,
        env: &MoveEnv,
        attempt: Uuid,
        adjust: &(dyn Fn(&mut ExportRequest<'_>) + Send + Sync),
        wrap: &(dyn Fn(AppExportEnv) -> Box<dyn ExportEnv> + Send + Sync),
    ) -> Result<ExportedBundle, MoveExportError> {
        let platform = self;
        let cx = Ctx::system("relocation.export", platform.clock.clone());
        let attempt_err = |e: &dyn std::fmt::Display| MoveExportError::Attempt(e.to_string());
        let (queues, link_users) = platform
            .export_facts(&cx, attempt)
            .await
            .map_err(|e| attempt_err(&e))?;
        let report = platform.key_report().await.map_err(|e| attempt_err(&e))?;
        let target_origin =
            wrapt_relocation::checks::attempt_export_inputs(&platform.db, &cx, attempt)
                .await
                .map_err(|e| attempt_err(&e))?
                .target_origin;
        let origin_inventory = platform
            .origin_inventory(&cx, attempt, target_origin.as_deref())
            .await
            .map_err(|e| attempt_err(&e))?;
        // The instance is still, so nobody installs anything any more.
        let plugins = platform
            .moving_plugins(attempt)
            .await
            .map_err(|e| match e {
                MoveError::Conflict { reason, detail } => {
                    MoveExportError::Plugins { reason, detail }
                }
                other => attempt_err(&format!("{other:?}")),
            })?;
        let left_homes = platform
            .left_homes(&cx, attempt)
            .await
            .map_err(|e| attempt_err(&e))?;
        let key_values: Vec<(String, Secret)> = keys::REGISTRY
            .iter()
            .filter_map(|def| {
                platform
                    .keys
                    .value(def.name)
                    .map(|v| (def.name.to_owned(), Secret::new(v.to_owned())))
            })
            .collect();
        platform
            .settings
            .load()
            .await
            .map_err(|e| attempt_err(&e))?;
        let plugins_dir =
            PathBuf::from(platform.settings.get(&crate::services::plugins::STORE_DIR));
        let export_env = wrap(AppExportEnv::new(
            platform.files.store.clone(),
            platform.files.inventory.clone(),
            plugins_dir,
        ));
        let parts: Arc<dyn PartStore> = Arc::new(ObjectPartStore::new(
            platform.files.store.clone(),
            &platform.files.config.bucket_prefix,
        ));
        let pg = PgTools::new(platform.relocation.pg_bin_dir.clone());
        let mut request = ExportRequest {
            bundle_id: Uuid::now_v7().to_string(),
            source_release: platform.release.version.clone(),
            source_origin: platform
                .identity
                .config()
                .public_origin
                .as_str()
                .trim_end_matches('/')
                .to_owned(),
            created_at: platform.clock.now().to_string(),
            queues_paused_by_move: queues,
            one_time_link_users: link_users,
            origin_inventory: Some(origin_inventory),
            left_homes,
            plugins,
            keys: report.manifest_keys(),
            stores: report.manifest_stores(),
            key_values,
            plan_schemas: env.plan_schemas.clone(),
            migrator_url: &env.migrator_url,
            pg: &pg,
            part_bytes: usize::try_from(platform.relocation.part_bytes).unwrap_or(8 * 1024 * 1024),
        };
        adjust(&mut request);
        Ok(export_bundle(export_env.as_ref(), parts, request).await?)
    }
}
