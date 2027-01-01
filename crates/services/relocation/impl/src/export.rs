//! The export of a frozen source into a bundle (plan D4, Group D2): the manifest, the keys, the
//! database dump, every object of every storage namespace and the plugin store, written as
//! encrypted parts of `<prefix>-move` through a [`PartStore`], with a fresh random data key.
//!
//! The export streams: the dump goes from `pg_dump`'s stdout into the bundle without a temporary
//! file, and every object goes from the store to the bundle in chunks. The app implements
//! [`ExportEnv`] (the object store, the namespaces and the plugin directory); the keys it hands
//! over are written into the bundle's `keys` entry and appear nowhere else.
//!
//! On any failure the parts written so far are deleted.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use sqlx::{Connection, PgConnection};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wrapt_config::Secret;
use wrapt_db::relocation::applied_migrations;
use wrapt_relocation_api::{
    BUNDLE_FORMAT, BucketEntry, KeyEntry, Manifest, MigrationEntry, MovedPlugin, StoreEntry,
};

use crate::bundle::{
    BundleError, BundleWriter, EntryKind, ObjectMeta, PartSink, PluginFileMeta, PluginMeta,
};
use crate::crypto::{Key32, sha256};
use crate::pgtools::{PgConn, PgToolError, PgTools};
use crate::target::PartStore;

/// The key of part `index` of bundle `bundle_id` in the source's `<prefix>-move` bucket.
#[must_use]
pub fn bundle_part_key(bundle_id: &str, index: u64) -> String {
    format!("bundles/{bundle_id}/{index}")
}

/// The prefix of everything a bundle stored.
#[must_use]
pub fn bundle_prefix(bundle_id: &str) -> String {
    format!("bundles/{bundle_id}/")
}

/// A source of bytes read in chunks (an object or a plugin file).
#[async_trait]
pub trait ByteSource: Send {
    /// The next chunk, or `None` at the end.
    ///
    /// # Errors
    /// A message without personal data.
    async fn next(&mut self) -> Result<Option<Bytes>, String>;
}

/// What the app gives the export: the storage namespaces and the plugin store.
#[async_trait]
pub trait ExportEnv: Send + Sync {
    /// Every namespace of the storage inventory (the move bucket excluded) with what it holds.
    ///
    /// # Errors
    /// A message without personal data.
    async fn buckets(&self) -> Result<Vec<BucketEntry>, String>;
    /// The keys of `bucket`, sorted.
    ///
    /// # Errors
    /// A message without personal data.
    async fn objects(&self, bucket: &str) -> Result<Vec<String>, String>;
    /// Opens an object for reading; `None` when it vanished since the listing.
    ///
    /// # Errors
    /// A message without personal data.
    async fn open_object(
        &self,
        bucket: &str,
        key: &str,
    ) -> Result<Option<(String, Box<dyn ByteSource>)>, String>;
    /// The files under the effective plugin store, as paths relative to it, sorted.
    ///
    /// # Errors
    /// A message without personal data.
    async fn plugin_files(&self) -> Result<Vec<String>, String>;
    /// Opens a plugin file for reading.
    ///
    /// # Errors
    /// A message without personal data.
    async fn open_plugin_file(&self, path: &str) -> Result<Box<dyn ByteSource>, String>;
}

/// A plugin that is a program of its own, and where its parts are.
#[derive(Debug, Clone)]
pub struct PluginExport {
    /// What the manifest says about it.
    pub entry: MovedPlugin,
    /// The role that owns its schema: the dump runs as it.
    pub owner: String,
    /// Its package for the target, as a path in the plugin store.
    pub archive: String,
}

/// What the export is told about the instance and the attempt.
pub struct ExportRequest<'a> {
    /// The new bundle's id (a UUID).
    pub bundle_id: String,
    /// The source's release.
    pub source_release: String,
    /// The source's public origin.
    pub source_origin: String,
    /// When the bundle is made (RFC 3339).
    pub created_at: String,
    /// The queues the move paused (the target resumes exactly these).
    pub queues_paused_by_move: Vec<String>,
    /// The people the target issues one-time links for.
    pub one_time_link_users: Vec<String>,
    /// What held this server's address, for the new server's reconnect list (OV4g plan D6).
    pub origin_inventory: Option<wrapt_relocation_api::OriginInventoryV1>,
    /// The home reservations this source leaves (OV4g3); `None` when the source cannot tell.
    pub left_homes: Option<Vec<wrapt_relocation_api::LeftHomeV1>>,
    /// The plugins that are programs of their own.
    pub plugins: Vec<PluginExport>,
    /// The key registry as the source sees it.
    pub keys: Vec<KeyEntry>,
    /// The stores the keys protect.
    pub stores: Vec<StoreEntry>,
    /// The configured value of every configured key, by registry name. Written into the `keys`
    /// entry; never logged.
    pub key_values: Vec<(String, Secret)>,
    /// Every schema of the source plan; those that exist (and are not `relocation`) are dumped.
    pub plan_schemas: Vec<String>,
    /// The migrator connection (the dump and the manifest read run as `harness_migrator`).
    pub migrator_url: &'a Secret,
    /// The Postgres tools.
    pub pg: &'a PgTools,
    /// The size of a part in ciphertext bytes (`[relocation] part_bytes`).
    pub part_bytes: usize,
}

/// A bundle that was written.
#[derive(Debug)]
pub struct ExportedBundle {
    /// The bundle.
    pub bundle_id: String,
    /// How many parts it has.
    pub part_count: u32,
    /// The data key (the caller wraps it for the target and seals it at rest).
    pub dk: Key32,
    /// The manifest as written.
    pub manifest: Manifest,
    /// `SHA-256` of the manifest's JSON bytes as written (the ready MAC covers it).
    pub manifest_hash: [u8; 32],
    /// The plaintext bytes of the bundle.
    pub plaintext_bytes: u64,
}

/// Why the export failed.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// The bundle stream failed (a part could not be stored).
    #[error(transparent)]
    Bundle(#[from] BundleError),
    /// `pg_dump` is missing or failed.
    #[error(transparent)]
    Pg(#[from] PgToolError),
    /// The object store or the plugin directory failed.
    #[error("the export could not read a file: {0}")]
    Source(String),
    /// The database failed.
    #[error("the export could not read the database: {0}")]
    Db(String),
    /// A random key could not be made.
    #[error("the export could not make a key")]
    Key,
}

impl ExportError {
    /// The reason code of the failed step.
    #[must_use]
    pub fn reason(&self) -> &'static str {
        match self {
            Self::Pg(PgToolError::Missing { .. }) => "pg_tool_missing",
            Self::Pg(_) => "pg_tool_failed",
            _ => "export_failed",
        }
    }
}

/// A [`PartSink`] over a [`PartStore`].
struct StoreSink {
    store: Arc<dyn PartStore>,
    bundle_id: String,
}

#[async_trait]
impl PartSink for StoreSink {
    async fn put(&mut self, index: u64, ciphertext: Vec<u8>) -> Result<(), BundleError> {
        self.store
            .put(
                &bundle_part_key(&self.bundle_id, index),
                Bytes::from(ciphertext),
            )
            .await
            .map_err(BundleError::Storage)
    }
}

const COPY_BUF: usize = 256 * 1024;

/// Writes the bundle of the frozen source into `parts`. On any failure the parts written so far
/// are deleted.
///
/// # Errors
/// [`ExportError`].
pub async fn export_bundle(
    env: &dyn ExportEnv,
    parts: Arc<dyn PartStore>,
    request: ExportRequest<'_>,
) -> Result<ExportedBundle, ExportError> {
    let prefix = bundle_prefix(&request.bundle_id);
    let result = write_bundle(env, Arc::clone(&parts), request).await;
    if result.is_err()
        && let Err(error) = parts.delete_prefix(&prefix).await
    {
        tracing::warn!(%error, "move: the parts of a failed export could not be deleted");
    }
    result
}

async fn read_manifest_inputs(
    request: &ExportRequest<'_>,
) -> Result<
    (
        std::collections::BTreeMap<String, Vec<MigrationEntry>>,
        Vec<String>,
    ),
    ExportError,
> {
    let options = request
        .migrator_url
        .expose()
        .parse::<sqlx::postgres::PgConnectOptions>()
        .map_err(|_| ExportError::Db("the migrator URL cannot be parsed".into()))?;
    let mut conn = PgConnection::connect_with(&options)
        .await
        .map_err(|e| ExportError::Db(e.to_string()))?;
    // A plugin brings its migrations in its package, and its schema has a dump of its own.
    let plugins = request.plugins.iter().map(|p| p.entry.schema.as_str());
    let other: Vec<&str> = plugins.chain(["relocation"]).collect();
    let result = async {
        let applied = applied_migrations(&mut conn, &other)
            .await
            .map_err(|e| ExportError::Db(e.to_string()))?;
        let existing: Vec<String> = sqlx::query_scalar(
            "SELECT nspname::text FROM pg_namespace WHERE nspname = ANY($1) ORDER BY 1",
        )
        .bind(&request.plan_schemas)
        .fetch_all(&mut conn)
        .await
        .map_err(|e| ExportError::Db(e.to_string()))?;
        Ok::<_, ExportError>((applied, existing))
    }
    .await;
    let _ = conn.close().await;
    let (applied, existing) = result?;
    let migrations = applied
        .into_iter()
        .map(|(schema, list)| {
            (
                schema,
                list.into_iter()
                    .map(|m| MigrationEntry {
                        version: m.version,
                        checksum: m.checksum,
                    })
                    .collect(),
            )
        })
        .collect();
    let dumped = existing
        .into_iter()
        .filter(|s| !other.contains(&s.as_str()))
        .collect();
    Ok((migrations, dumped))
}

async fn write_bundle(
    env: &dyn ExportEnv,
    parts: Arc<dyn PartStore>,
    request: ExportRequest<'_>,
) -> Result<ExportedBundle, ExportError> {
    let dk = Key32::random().map_err(|_| ExportError::Key)?;
    let (migrations, dumped) = read_manifest_inputs(&request).await?;
    let buckets = env.buckets().await.map_err(ExportError::Source)?;
    let manifest = Manifest {
        format: BUNDLE_FORMAT.to_owned(),
        source_release: request.source_release.clone(),
        source_origin: request.source_origin.clone(),
        created_at: request.created_at.clone(),
        migrations,
        buckets: buckets.clone(),
        queues_paused_by_move: request.queues_paused_by_move.clone(),
        keys: request.keys.clone(),
        stores: request.stores.clone(),
        one_time_link_users: request.one_time_link_users.clone(),
        origin_inventory: request.origin_inventory.clone(),
        left_homes: request.left_homes.clone(),
        plugins: request.plugins.iter().map(|p| p.entry.clone()).collect(),
    };
    let manifest_json = serde_json::to_vec(&manifest)
        .map_err(|_| ExportError::Db("the manifest cannot be written".into()))?;
    let manifest_hash = sha256(&manifest_json);
    let mut writer = BundleWriter::new(
        StoreSink {
            store: parts,
            bundle_id: request.bundle_id.clone(),
        },
        dk.clone(),
        &request.bundle_id,
        request.part_bytes,
    )?;
    writer
        .write_entry(EntryKind::Manifest, None, &manifest_json)
        .await?;
    // The keys: `{name: value}`. The only place a key value is written.
    let key_map: std::collections::BTreeMap<&str, &str> = request
        .key_values
        .iter()
        .map(|(name, value)| (name.as_str(), value.expose()))
        .collect();
    let keys_json = serde_json::to_vec(&key_map)
        .map_err(|_| ExportError::Db("the keys cannot be written".into()))?;
    writer
        .write_entry(EntryKind::Keys, None, &keys_json)
        .await?;
    drop(key_map);

    // The database, streamed from pg_dump's stdout into the bundle.
    writer.begin_entry(EntryKind::Db, None).await?;
    let mut writer = dump_into(writer, &request, "harness_migrator", &dumped).await?;
    writer.end_entry().await?;
    writer = write_plugins(writer, env, &request).await?;

    for bucket in buckets.iter().map(|b| b.name.as_str()) {
        for key in env.objects(bucket).await.map_err(ExportError::Source)? {
            let Some((content_type, mut source)) = env
                .open_object(bucket, &key)
                .await
                .map_err(ExportError::Source)?
            else {
                continue;
            };
            let meta = serde_json::to_value(ObjectMeta {
                bucket: bucket.to_owned(),
                key,
                content_type,
            })
            .map_err(|_| ExportError::Source("an object header".into()))?;
            writer.begin_entry(EntryKind::Object, Some(&meta)).await?;
            while let Some(chunk) = source.next().await.map_err(ExportError::Source)? {
                writer.write(&chunk).await?;
            }
            writer.end_entry().await?;
        }
    }
    for path in env.plugin_files().await.map_err(ExportError::Source)? {
        let mut source = env
            .open_plugin_file(&path)
            .await
            .map_err(ExportError::Source)?;
        let meta = serde_json::to_value(PluginFileMeta { path })
            .map_err(|_| ExportError::Source("a plugin file header".into()))?;
        writer
            .begin_entry(EntryKind::PluginFile, Some(&meta))
            .await?;
        while let Some(chunk) = source.next().await.map_err(ExportError::Source)? {
            writer.write(&chunk).await?;
        }
        writer.end_entry().await?;
    }
    let (_sink, stats, _summary) = writer.finish().await?;
    Ok(ExportedBundle {
        bundle_id: request.bundle_id,
        part_count: u32::try_from(stats.parts).unwrap_or(u32::MAX),
        dk,
        manifest,
        manifest_hash,
        plaintext_bytes: stats.plaintext_bytes,
    })
}

/// Writes the package and the schema of every plugin. They come right after the database: the
/// target checks a package against what the shared tables say was approved, and the references of
/// a plugin's tables lead into the shared ones.
async fn write_plugins<S: PartSink>(
    mut writer: BundleWriter<S>,
    env: &dyn ExportEnv,
    request: &ExportRequest<'_>,
) -> Result<BundleWriter<S>, ExportError> {
    for plugin in &request.plugins {
        let meta = serde_json::to_value(PluginMeta {
            id: plugin.entry.id.clone(),
        })
        .map_err(|_| ExportError::Source("a plugin header".into()))?;
        let mut package = env
            .open_plugin_file(&plugin.archive)
            .await
            .map_err(ExportError::Source)?;
        writer.begin_entry(EntryKind::Package, Some(&meta)).await?;
        while let Some(chunk) = package.next().await.map_err(ExportError::Source)? {
            writer.write(&chunk).await?;
        }
        writer.end_entry().await?;
        writer.begin_entry(EntryKind::PluginDb, Some(&meta)).await?;
        let schema = std::slice::from_ref(&plugin.entry.schema);
        writer = dump_into(writer, request, &plugin.owner, schema).await?;
        writer.end_entry().await?;
    }
    Ok(writer)
}

/// Runs `pg_dump` as `role` and copies its output into the open entry of `writer`, through a pipe.
async fn dump_into<S: PartSink>(
    mut writer: BundleWriter<S>,
    request: &ExportRequest<'_>,
    role: &str,
    schemas: &[String],
) -> Result<BundleWriter<S>, ExportError> {
    let conn = PgConn::from_url(request.migrator_url)?.with_role(role)?;
    let names: Vec<&str> = schemas.iter().map(String::as_str).collect();
    let (mut tx, rx) = tokio::io::duplex(COPY_BUF);
    let dump = async {
        let result = request.pg.dump(&conn, &names, &mut tx).await;
        let _ = tx.shutdown().await;
        drop(tx);
        result
    };
    let copy = async {
        // Moved in, so a failed copy closes the pipe and the dump stops instead of waiting.
        let mut rx = rx;
        let mut buf = vec![0u8; COPY_BUF];
        loop {
            let n = rx
                .read(&mut buf)
                .await
                .map_err(|_| BundleError::Storage("the dump pipe failed".into()))?;
            if n == 0 {
                break;
            }
            writer.write(&buf[..n]).await?;
        }
        Ok::<(), BundleError>(())
    };
    let (dumped, copied) = tokio::join!(dump, copy);
    // The tool's own failure explains better than the broken pipe it caused.
    dumped?;
    copied?;
    Ok(writer)
}
