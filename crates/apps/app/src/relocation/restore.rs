//! The target's restore, its finish and the emptying (OV4f Group D2, plan D6).
//!
//! [`AppRestore`] is the [`RestorePipeline`] `:finish` starts: it reads the staged parts in
//! order, checks the manifest **before** it touches the database, captures the target's own
//! plugin directory, empties the database (keeping `relocation`), prepares roles, streams
//! `pg_restore`, migrates, puts every object back under the same bucket name, writes the plugin
//! files, seals the imported keys and then runs the finish step.
//!
//! The finish step ([`restore_finish`]) needs an app built **against the restored database with
//! the imported keys** (the overlay), so in production it is a child process of this binary
//! (`wrapt-server move restore-finish`, [`ChildFinish`]); tests run the same function in process
//! ([`InProcessFinish`]). It verifies the keys (D5), applies the host-bound settings, resumes
//! what the move paused, signs everybody out and replays the erasures to completion before the
//! copy may be `ready`.
//!
//! [`AppDiscard`] is the emptying a discard performs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection};
use tokio::io::AsyncWriteExt;
use tokio_util::task::TaskTracker;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::relocation::{RelocationDbError, compare_bundle, embedded_versions, empty_database};
use wrapt_files::ObjectStore;
use wrapt_relocation::bundle::{
    BundleError, BundleReader, EntryKind, ObjectMeta, PartSource, PluginFileMeta,
};
use wrapt_relocation::crypto::{Sealer, sha256};
use wrapt_relocation::pgtools::{PgConn, PgToolError, PgTools};
use wrapt_relocation::target::{
    DiscardHooks, PartStore, ReceiveRow, RestoreJob, RestorePipeline, load_manifest, load_receive,
};
use wrapt_relocation::wire::{part_key, receive_prefix};
use wrapt_relocation_api::{BUNDLE_FORMAT, FailureReason, KeyProbe, Manifest, ReceiveState, Step};

use super::keys;
use super::plugins::{Arrivals, with_programs};
use super::startup::{KEY_PURPOSE, KEY_TABLE};
use super::target::ObjectPartStore;
use crate::App;

pub(super) const COPY_BUF: usize = 256 * 1024;
/// Objects up to this size are put in one call; bigger ones go up as a multipart upload.
const SINGLE_PUT_MAX: usize = 32 * 1024 * 1024;
/// The size of a multipart piece (S3 wants at least 5 MiB for every piece but the last).
const MULTIPART_PIECE: usize = 16 * 1024 * 1024;
/// How many times the finish step replays the erasures and runs the restricted worker.
const TOMBSTONE_ROUNDS: u32 = 10;

/// Builds an app over the database as it is now: the restore needs one for the migration plan,
/// the stores and the migrations; the finish step needs one against the restored database.
#[async_trait]
pub trait AppSource: Send + Sync {
    /// A fresh app. `overlay` applies the imported keys of the moved instance (the keys the
    /// restore sealed into `relocation.key`).
    ///
    /// # Errors
    /// A message without credentials.
    async fn build(&self, overlay: bool) -> Result<App, String>;
}

/// The app source of a running server: the configuration is read from the environment again, as
/// at start, and the overlay applied when asked.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvAppSource;

#[async_trait]
impl AppSource for EnvAppSource {
    async fn build(&self, overlay: bool) -> Result<App, String> {
        // The composition future is not `Send`: it runs to its end on a blocking thread.
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            handle.block_on(async move {
                let map = crate::env::environment().map_err(|e| e.to_string())?;
                let mut config =
                    crate::config::AppConfig::load(&wrapt_config::Loader::new().environment(map))
                        .map_err(|e| e.to_string())?;
                if overlay {
                    super::startup::prepare(&mut config).await?;
                }
                crate::local_key::apply(&mut config)?;
                crate::build_with(
                    config,
                    crate::ProcessRole::Server,
                    crate::Overrides::default(),
                )
                .await
                .map_err(|e| e.to_string())
            })
        })
        .await
        .map_err(|_| "the application could not be built".to_owned())?
    }
}

/// Why a step failed: the reason code, and a redacted sentence.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StepFailure {
    /// The reason code (a [`FailureReason`] code).
    pub reason: String,
    /// A sentence without secrets.
    pub detail: String,
}

impl StepFailure {
    pub(super) fn new(reason: &str, detail: impl Into<String>) -> Self {
        Self {
            reason: reason.to_owned(),
            detail: detail.into(),
        }
    }
}

/// What the finish step did (no secrets).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FinishReport {
    /// Keys whose check value was compared.
    pub keys_checked: u32,
    /// Stores that were probed.
    pub stores_checked: u32,
    /// Host runner profiles that were disabled.
    pub host_profiles_disabled: u32,
    /// The queues resumed.
    pub queues_resumed: Vec<String>,
    /// Loops that were resumed.
    pub loops_resumed: u32,
    /// Browser sessions revoked.
    pub sessions_revoked: u64,
    /// Tombstone rounds it took.
    pub tombstone_rounds: u32,
    /// Erasures re-applied by the replay.
    pub replays_applied: u64,
}

/// Runs the finish step of a restore against the restored database.
#[async_trait]
pub trait FinishRunner: Send + Sync {
    /// Verifies and finishes receive `receive_id`.
    ///
    /// # Errors
    /// The failure to record at the `verifying` step.
    async fn run(&self, receive_id: Uuid) -> Result<FinishReport, StepFailure>;
}

/// The finish step in this process, over an app the source builds (tests).
pub struct InProcessFinish {
    source: Arc<dyn AppSource>,
}

impl InProcessFinish {
    /// A runner that builds its app with `source` (with the overlay).
    #[must_use]
    pub fn new(source: Arc<dyn AppSource>) -> Self {
        Self { source }
    }
}

#[async_trait]
impl FinishRunner for InProcessFinish {
    async fn run(&self, receive_id: Uuid) -> Result<FinishReport, StepFailure> {
        let app = self
            .source
            .build(true)
            .await
            .map_err(|e| StepFailure::new("verify_failed", e))?;
        restore_finish(&app, receive_id).await
    }
}

/// What the child prints in front of its JSON report, so the parent finds it among log lines.
pub const REPORT_PREFIX: &str = "MOVE-FINISH-REPORT ";

/// The finish step as a child process of this binary (`wrapt-server move restore-finish`), with
/// the same environment, so the app is built fresh against the restored database with the key
/// overlay. The child prints a JSON report on stdout and exits non-zero on failure.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChildFinish;

#[async_trait]
impl FinishRunner for ChildFinish {
    async fn run(&self, receive_id: Uuid) -> Result<FinishReport, StepFailure> {
        let exe = std::env::current_exe()
            .map_err(|_| StepFailure::new("verify_failed", "the server binary was not found"))?;
        let output = tokio::process::Command::new(exe)
            .args([
                "move",
                "restore-finish",
                "--receive",
                &receive_id.to_string(),
            ])
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output()
            .await
            .map_err(|e| {
                StepFailure::new(
                    "verify_failed",
                    format!("the finish step could not start: {}", e.kind()),
                )
            })?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let last = stdout
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix(REPORT_PREFIX));
        if output.status.success() {
            return last
                .and_then(|l| serde_json::from_str::<FinishReport>(l).ok())
                .ok_or_else(|| {
                    StepFailure::new("verify_failed", "the finish step gave no readable report")
                });
        }
        Err(last
            .and_then(|l| serde_json::from_str::<StepFailure>(l).ok())
            .unwrap_or_else(|| {
                StepFailure::new(
                    "verify_failed",
                    format!("the finish step exited with {}", output.status),
                )
            }))
    }
}

/// The restore pipeline over this app (plan D6).
pub struct AppRestore {
    source: Arc<dyn AppSource>,
    finish: Arc<dyn FinishRunner>,
}

impl AppRestore {
    /// A pipeline that builds its app with `source` and runs the finish step with `finish`.
    #[must_use]
    pub fn new(source: Arc<dyn AppSource>, finish: Arc<dyn FinishRunner>) -> Self {
        Self { source, finish }
    }
}

pub(super) struct PartsSource {
    parts: Arc<dyn PartStore>,
    receive_id: String,
    bundle_id: String,
}

#[async_trait]
impl PartSource for PartsSource {
    async fn get(&mut self, index: u64) -> Result<Option<Vec<u8>>, BundleError> {
        let Ok(index) = u32::try_from(index) else {
            return Ok(None);
        };
        self.parts
            .get(&part_key(&self.receive_id, &self.bundle_id, index))
            .await
            .map(|found| found.map(|bytes| bytes.to_vec()))
            .map_err(BundleError::Storage)
    }
}

pub(super) fn corrupt(error: &BundleError) -> StepFailure {
    match error {
        BundleError::Storage(_) | BundleError::Misuse(_) => {
            StepFailure::new("restore_failed", error.to_string())
        }
        BundleError::Corrupt(_) => {
            StepFailure::new(FailureReason::BUNDLE_CORRUPT, error.to_string())
        }
    }
}

pub(super) fn pg_failure(error: &PgToolError) -> StepFailure {
    let code = match error {
        PgToolError::Missing { .. } => FailureReason::PG_TOOL_MISSING,
        _ => FailureReason::PG_TOOL_FAILED,
    };
    StepFailure::new(code, error.to_string())
}

pub(super) type Reader = BundleReader<PartsSource>;

async fn read_all(reader: &mut Reader, limit: usize) -> Result<Vec<u8>, StepFailure> {
    let mut out = Vec::new();
    while let Some(chunk) = reader.read_chunk(COPY_BUF).await.map_err(|e| corrupt(&e))? {
        out.extend_from_slice(&chunk);
        if out.len() > limit {
            return Err(StepFailure::new(
                FailureReason::BUNDLE_CORRUPT,
                "an entry is larger than it may be",
            ));
        }
    }
    Ok(out)
}

/// Copies the open entry into `to`, and closes it. A reader that went away is no failure here: the
/// tool that read says why.
pub(super) async fn feed(
    reader: &mut Reader,
    mut to: tokio::io::DuplexStream,
) -> Result<(), StepFailure> {
    while let Some(chunk) = reader.read_chunk(COPY_BUF).await.map_err(|e| corrupt(&e))? {
        if to.write_all(&chunk).await.is_err() {
            break;
        }
    }
    let _ = to.shutdown().await;
    Ok(())
}

async fn expect_entry(
    reader: &mut Reader,
    kind: EntryKind,
) -> Result<wrapt_relocation::bundle::EntryHeader, StepFailure> {
    match reader.next_entry().await.map_err(|e| corrupt(&e))? {
        Some(header) if header.kind == kind => Ok(header),
        _ => Err(StepFailure::new(
            FailureReason::BUNDLE_CORRUPT,
            "the bundle's entries are not in order",
        )),
    }
}

/// A relative path that stays inside its base: normal components only.
fn safe_relative(path: &str) -> Option<PathBuf> {
    let p = Path::new(path);
    let mut out = PathBuf::new();
    for component in p.components() {
        match component {
            std::path::Component::Normal(part) => out.push(part),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// The list the restore keeps of the plugin files it wrote, so a discard removes exactly those.
fn written_list(dir: &Path, receive_id: Uuid) -> PathBuf {
    dir.join(format!(".move-restore-{receive_id}.list"))
}

/// Where the restore records the directory it writes plugin files into, in the receive's staged
/// parts: a discard finds it without the database (a restored database holds the source's
/// `plugins.store_dir`, not this host's).
fn plugin_dir_key(receive_id: Uuid) -> String {
    format!("{}plugin-dir", receive_prefix(&receive_id.to_string()))
}

fn list_failure(e: &std::io::Error) -> StepFailure {
    StepFailure::new(
        "restore_failed",
        format!("the plugin file list could not be written: {}", e.kind()),
    )
}

/// The cleanup journal of the plugin files a restore writes: each path is appended and flushed
/// before its file is created, so a restore cut short at any point leaves nothing a discard
/// cannot find.
struct PluginJournal {
    dir: PathBuf,
    receive_id: Uuid,
    parts: Arc<dyn PartStore>,
    tasks: TaskTracker,
    list: Option<tokio::fs::File>,
}

impl PluginJournal {
    /// Writes down where this restore keeps plugins, before the first thing is put there.
    async fn open(&mut self) -> Result<&mut tokio::fs::File, StepFailure> {
        let io = |e: std::io::Error| list_failure(&e);
        if self.list.is_none() {
            let (parts, key) = (Arc::clone(&self.parts), plugin_dir_key(self.receive_id));
            let dir = self.dir.to_string_lossy().into_owned();
            written(&self.tasks, async move {
                parts.put(&key, Bytes::from(dir.into_bytes())).await
            })
            .await?;
            // Made here and now, as every file below: when the restore is stopped, none appears
            // afterwards.
            std::fs::create_dir_all(&self.dir).map_err(io)?;
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(written_list(&self.dir, self.receive_id))
                .map_err(io)?;
            self.list = Some(tokio::fs::File::from_std(file));
        }
        self.list
            .as_mut()
            .ok_or_else(|| StepFailure::new("restore_failed", "there is no plugin file list"))
    }

    async fn record(&mut self, path: &str) -> Result<(), StepFailure> {
        let file = self.open().await?;
        let io = |e: std::io::Error| list_failure(&e);
        file.write_all(format!("{path}\n").as_bytes())
            .await
            .map_err(io)?;
        file.flush().await.map_err(io)
    }
}

#[async_trait]
impl RestorePipeline for AppRestore {
    async fn run(&self, job: RestoreJob) {
        let outcome = self.restore(&job).await;
        match outcome {
            Ok(()) => {}
            Err((step, failure)) => {
                tracing::warn!(reason = %failure.reason, ?step, "move: the restore failed");
                if let Err(error) = job
                    .fail(step, &FailureReason::new(failure.reason), &failure.detail)
                    .await
                {
                    tracing::error!(%error, "move: the failure could not be recorded");
                }
            }
        }
    }
}

impl AppRestore {
    async fn restore(&self, job: &RestoreJob) -> Result<(), (Step, StepFailure)> {
        let restoring = |f: StepFailure| (Step::Restoring, f);
        let app = self
            .source
            .build(false)
            .await
            .map_err(|e| restoring(StepFailure::new("restore_failed", e)))?;
        let platform = &app.platform;
        let receive_id = job.receive_id.to_string();
        let store = platform.files.store.clone();
        let prefix = platform.files.config.bucket_prefix.clone();
        let parts: Arc<dyn PartStore> = Arc::new(ObjectPartStore::new(store.clone(), &prefix));
        let parts_store = Arc::clone(&parts);
        let mut reader = BundleReader::new(
            PartsSource {
                parts,
                receive_id,
                bundle_id: job.bundle_id.clone(),
            },
            job.dk.clone(),
            &job.bundle_id,
        );

        // 1 and 2: the manifest, checked before the database is touched.
        expect_entry(&mut reader, EntryKind::Manifest)
            .await
            .map_err(restoring)?;
        let manifest_json = read_all(&mut reader, 8 * 1024 * 1024)
            .await
            .map_err(restoring)?;
        let manifest: Manifest = serde_json::from_slice(&manifest_json).map_err(|_| {
            restoring(StepFailure::new(
                FailureReason::BUNDLE_CORRUPT,
                "the manifest cannot be read",
            ))
        })?;
        if manifest.format != BUNDLE_FORMAT {
            return Err(restoring(StepFailure::new(
                FailureReason::BUNDLE_FORMAT_UNKNOWN,
                "this version does not know the bundle's format",
            )));
        }
        let bundle: wrapt_db::relocation::MigrationSet = manifest
            .migrations
            .iter()
            .map(|(schema, list)| {
                (
                    schema.clone(),
                    list.iter()
                        .map(|m| wrapt_db::relocation::AppliedMigration {
                            version: m.version,
                            checksum: m.checksum.clone(),
                        })
                        .collect(),
                )
            })
            .collect();
        if let Some(problem) = compare_bundle(&bundle, &embedded_versions(&app.plan)).first() {
            return Err(restoring(StepFailure::new(
                problem.reason_code(),
                problem.to_string(),
            )));
        }
        let manifest_value = serde_json::to_value(&manifest).map_err(|_| {
            restoring(StepFailure::new(
                "restore_failed",
                "the manifest cannot be kept",
            ))
        })?;
        job.store_manifest(&manifest_value)
            .await
            .map_err(|e| restoring(StepFailure::new("restore_failed", e.to_string())))?;
        let manifest_hash = sha256(&manifest_json);

        expect_entry(&mut reader, EntryKind::Keys)
            .await
            .map_err(restoring)?;
        let keys_json = read_all(&mut reader, 1024 * 1024)
            .await
            .map_err(restoring)?;
        let imported: BTreeMap<String, String> =
            serde_json::from_slice(&keys_json).map_err(|_| {
                restoring(StepFailure::new(
                    FailureReason::BUNDLE_CORRUPT,
                    "the keys entry cannot be read",
                ))
            })?;
        drop(keys_json);
        expect_entry(&mut reader, EntryKind::Db)
            .await
            .map_err(restoring)?;

        // 3: host-local settings, before the database is emptied.
        platform
            .settings
            .load()
            .await
            .map_err(|e| restoring(StepFailure::new("restore_failed", e.to_string())))?;
        let plugins_dir = platform.settings.get(&crate::services::plugins::STORE_DIR);

        super::plugins::check_arrivals(&manifest.plugins, Path::new(&plugins_dir))
            .map_err(restoring)?;
        let mut arriving =
            Arrivals::new(&app, &manifest.plugins, Path::new(&plugins_dir), &job.tasks);

        // 4: empty the database and prepare roles (no schema).
        let mut conn = PgConnection::connect_with(app.migrator_options())
            .await
            .map_err(|e| restoring(StepFailure::new("restore_failed", e.to_string())))?;
        let prepared = async {
            arriving.clear().await?;
            empty_database(&mut conn, &["relocation"])
                .await
                .map_err(|e| match e {
                    RelocationDbError::ForeignSchema { .. } => {
                        StepFailure::new(FailureReason::FOREIGN_SCHEMA, e.to_string())
                    }
                    RelocationDbError::Database(_) => {
                        StepFailure::new("restore_failed", e.to_string())
                    }
                })?;
            wrapt_db::migrate::prepare_roles(&mut conn, &app.plan)
                .await
                .map_err(|e| StepFailure::new(FailureReason::MISSING_ROLE, e.to_string()))?;
            arriving.create_roles().await
        }
        .await;
        let _ = conn.close().await;
        prepared.map_err(restoring)?;

        // 5: pg_restore from the `db` entry, streamed into its stdin.
        let tools = PgTools::new(app.relocation.pg_bin_dir.clone());
        let pg = PgConn::from_url(app.migrator_url())
            .and_then(|c| c.with_role("harness_migrator"))
            .map_err(|e| restoring(pg_failure(&e)))?;
        let (tx, mut rx) = tokio::io::duplex(COPY_BUF);
        let feed = feed(&mut reader, tx);
        let restore = tools.restore(&pg, &mut rx);
        let (fed, restored) = tokio::join!(feed, restore);
        fed.map_err(restoring)?;
        restored.map_err(|e| restoring(pg_failure(&e)))?;

        // 6: the normal bootstrap, migrations and platform grants.
        crate::migrate::run(&app, None).await.map_err(|e| {
            restoring(StepFailure::new(
                "migration_failed",
                format!("the migrations failed: {e}"),
            ))
        })?;

        // 7: the plugins that are programs, the files, then the rest of the plugin store.
        let mut journal = PluginJournal {
            dir: PathBuf::from(&plugins_dir),
            receive_id: job.receive_id,
            parts: Arc::clone(&parts_store),
            tasks: job.tasks.clone(),
            list: None,
        };
        loop {
            let Some(header) = reader
                .next_entry()
                .await
                .map_err(|e| restoring(corrupt(&e)))?
            else {
                break;
            };
            match header.kind {
                EntryKind::Package => {
                    journal.open().await.map_err(restoring)?;
                    arriving
                        .package(header.meta, &mut reader)
                        .await
                        .map_err(restoring)?;
                }
                EntryKind::PluginDb => {
                    arriving
                        .schema(header.meta, &mut reader)
                        .await
                        .map_err(restoring)?;
                }
                EntryKind::Object => {
                    let meta: ObjectMeta = serde_json::from_value(header.meta.unwrap_or_default())
                        .map_err(|_| {
                            restoring(StepFailure::new(
                                FailureReason::BUNDLE_CORRUPT,
                                "an object header cannot be read",
                            ))
                        })?;
                    put_object(&store, &mut reader, &meta, &job.tasks)
                        .await
                        .map_err(restoring)?;
                }
                EntryKind::PluginFile => {
                    let meta: PluginFileMeta =
                        serde_json::from_value(header.meta.unwrap_or_default()).map_err(|_| {
                            restoring(StepFailure::new(
                                FailureReason::BUNDLE_CORRUPT,
                                "a plugin file header cannot be read",
                            ))
                        })?;
                    journal.record(&meta.path).await.map_err(restoring)?;
                    write_plugin_file(Path::new(&plugins_dir), &mut reader, &meta)
                        .await
                        .map_err(restoring)?;
                }
                // The summary: the next call confirms the stream ends cleanly right after it.
                EntryKind::End => {
                    read_all(&mut reader, 1024 * 1024)
                        .await
                        .map_err(restoring)?;
                }
                _ => {
                    return Err(restoring(StepFailure::new(
                        FailureReason::BUNDLE_CORRUPT,
                        "the bundle's entries are not in order",
                    )));
                }
            }
        }
        arriving.complete().map_err(restoring)?;
        // The plugin directory is a property of this host, not of the source.
        let cx = Ctx::system("relocation.restore", platform.clock.clone());
        platform
            .settings
            .update(
                &cx,
                crate::services::plugins::STORE_DIR.name(),
                wrapt_settings::SettingPatch::Merge(serde_json::json!(plugins_dir)),
                None,
            )
            .await
            .map_err(|e| restoring(StepFailure::new("restore_failed", e.to_string())))?;

        // 8: the imported keys, sealed; the overlay applies at every start from now on.
        let sealer = app
            .relocation
            .seal_key_required(&platform.env_name)
            .map(Sealer::new)
            .map_err(|e| restoring(StepFailure::new("restore_failed", e.to_string())))?;
        seal_keys(&sealer, job, &imported)
            .await
            .map_err(restoring)?;
        drop(imported);

        job.advance(wrapt_relocation::state::ReceiveEvent::Restored)
            .await
            .map_err(|e| restoring(StepFailure::new("restore_failed", e.to_string())))?;

        // The finish step: verification and everything that lets the copy be ready.
        match self.finish.run(job.receive_id).await {
            Ok(report) => {
                tracing::info!(?report, "move: the restore finished");
                let ready = job.session.ready_mac(&job.bundle_id, &manifest_hash);
                job.mark_ready(&manifest_hash, &ready).await.map_err(|e| {
                    (
                        Step::Verifying,
                        StepFailure::new("restore_failed", e.to_string()),
                    )
                })
            }
            Err(failure) => Err((Step::Verifying, failure)),
        }
    }
}

async fn seal_keys(
    sealer: &Sealer,
    job: &RestoreJob,
    imported: &BTreeMap<String, String>,
) -> Result<(), StepFailure> {
    let mut known: Vec<(&str, &str)> = Vec::with_capacity(imported.len());
    for (name, value) in imported {
        if keys::key(name).is_none() {
            tracing::warn!(key = %name, "move: the bundle holds a key this version does not know; ignored");
            continue;
        }
        known.push((name.as_str(), value.as_str()));
    }
    job.seal_imported_keys(sealer, KEY_PURPOSE, KEY_TABLE, &known)
        .await
        .map_err(|e| StepFailure::new("restore_failed", e.to_string()))
}

/// Writes something into the file store, to the end also when the restore is stopped.
async fn written<T: Send + 'static, E: std::fmt::Display + Send + 'static>(
    tasks: &TaskTracker,
    work: impl Future<Output = Result<T, E>> + Send + 'static,
) -> Result<T, StepFailure> {
    let done = tasks.spawn(work).await.map_err(|e| e.to_string());
    done.and_then(|done| done.map_err(|e| e.to_string()))
        .map_err(|e| {
            StepFailure::new(
                "restore_failed",
                format!("a file could not be written: {e}"),
            )
        })
}

async fn put_object(
    store: &Arc<dyn ObjectStore>,
    reader: &mut Reader,
    meta: &ObjectMeta,
    tasks: &TaskTracker,
) -> Result<(), StepFailure> {
    if meta.bucket.ends_with("-move") {
        return Err(StepFailure::new(
            FailureReason::BUNDLE_CORRUPT,
            "the bundle names the move bucket",
        ));
    }
    let mut buffer: Vec<u8> = Vec::new();
    let mut upload: Option<(String, Vec<wrapt_files_api::CompletedPart>)> = None;
    while let Some(chunk) = reader.read_chunk(COPY_BUF).await.map_err(|e| corrupt(&e))? {
        buffer.extend_from_slice(&chunk);
        if buffer.len() > SINGLE_PUT_MAX || (upload.is_some() && buffer.len() >= MULTIPART_PIECE) {
            if upload.is_none() {
                let (store, meta) = (store.clone(), meta.clone());
                let begin = async move {
                    store
                        .create_multipart_typed(&meta.bucket, &meta.key, &meta.content_type)
                        .await
                };
                upload = Some((written(tasks, begin).await?, Vec::new()));
            }
            while buffer.len() >= MULTIPART_PIECE {
                let rest = buffer.split_off(MULTIPART_PIECE);
                let piece = std::mem::replace(&mut buffer, rest);
                send_piece(store, meta, upload.as_mut(), piece, tasks).await?;
            }
        }
    }
    if upload.is_some() && !buffer.is_empty() {
        let last = std::mem::take(&mut buffer);
        send_piece(store, meta, upload.as_mut(), last, tasks).await?;
    }
    let (store, meta) = (store.clone(), meta.clone());
    let end = async move {
        match upload {
            None => {
                store
                    .put_object(&meta.bucket, &meta.key, &meta.content_type, buffer)
                    .await
            }
            Some((id, done)) => {
                store
                    .complete_multipart(&meta.bucket, &meta.key, &id, &done)
                    .await
            }
        }
    };
    written(tasks, end).await
}

async fn send_piece(
    store: &Arc<dyn ObjectStore>,
    meta: &ObjectMeta,
    upload: Option<&mut (String, Vec<wrapt_files_api::CompletedPart>)>,
    piece: Vec<u8>,
    tasks: &TaskTracker,
) -> Result<(), StepFailure> {
    let Some((id, done)) = upload else {
        return Ok(());
    };
    let n = u32::try_from(done.len() + 1).unwrap_or(u32::MAX);
    let (store, meta, id) = (store.clone(), meta.clone(), id.clone());
    let send = async move {
        store
            .upload_part(&meta.bucket, &meta.key, &id, n, Bytes::from(piece))
            .await
    };
    let etag = written(tasks, send).await?;
    done.push(wrapt_files_api::CompletedPart { n, etag });
    Ok(())
}

async fn write_plugin_file(
    dir: &Path,
    reader: &mut Reader,
    meta: &PluginFileMeta,
) -> Result<(), StepFailure> {
    let relative = safe_relative(&meta.path).ok_or_else(|| {
        StepFailure::new(
            FailureReason::BUNDLE_CORRUPT,
            "a plugin file path leaves the plugin store",
        )
    })?;
    let target = dir.join(relative);
    let io = |e: std::io::Error| {
        StepFailure::new(
            "restore_failed",
            format!("a plugin file could not be written: {}", e.kind()),
        )
    };
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    let mut file = tokio::fs::File::from_std(std::fs::File::create(&target).map_err(io)?);
    while let Some(chunk) = reader.read_chunk(COPY_BUF).await.map_err(|e| corrupt(&e))? {
        file.write_all(&chunk).await.map_err(io)?;
    }
    file.flush().await.map_err(io)
}

// ---- the finish step ----

fn verifying(reason: &str, detail: impl Into<String>) -> StepFailure {
    StepFailure::new(reason, detail)
}

/// The finish step against the restored database, in an app built with the imported keys (plan D5
/// target verification, D6 step 9).
///
/// # Errors
/// The failure to record at the `verifying` step.
pub async fn restore_finish(app: &App, receive_id: Uuid) -> Result<FinishReport, StepFailure> {
    let platform = &app.platform;
    let cx = Ctx::system("relocation.restore_finish", platform.clock.clone());
    let manifest = load_manifest(&platform.db, &platform.clock, receive_id)
        .await
        .map_err(|e| verifying("verify_failed", e.to_string()))?
        .ok_or_else(|| verifying("verify_failed", "the receive has no manifest"))?;
    // The fenced mode decides what the worker may run: only what finishes erasures.
    platform
        .mode
        .refresh()
        .await
        .map_err(|e| verifying("verify_failed", e.to_string()))?;
    platform
        .settings
        .load()
        .await
        .map_err(|e| verifying("verify_failed", e.to_string()))?;
    let mut report = FinishReport::default();

    // (a) keys, by check value and by probe.
    let probes = platform
        .key_report()
        .await
        .map_err(|e| verifying("verify_failed", e.to_string()))?;
    for key in manifest.keys.iter().filter(|k| k.configured) {
        report.keys_checked += 1;
        let ours = probes.keys.iter().find(|k| k.name == key.name);
        let matches = ours.is_some_and(|k| k.configured && k.check.as_deref() == Some(&key.check));
        if !matches {
            return Err(verifying(FailureReason::KEY_MISMATCH, key.name.clone()));
        }
    }
    for store in &manifest.stores {
        report.stores_checked += 1;
        let found = probes
            .keys
            .iter()
            .flat_map(|k| &k.stores)
            .find(|s| s.name == store.name);
        let ok = found.is_some_and(|s| {
            if store.has_rows {
                s.probe == KeyProbe::Ok
            } else {
                s.probe == KeyProbe::Empty
            }
        });
        if !ok {
            return Err(verifying(FailureReason::KEY_MISMATCH, store.key.clone()));
        }
    }

    // (b) what is bound to the old computer.
    let threads = wrapt_threads::service(crate::modules::threads::deps(platform));
    match threads.after_move_restore(&cx).await {
        Ok(disabled) => report.host_profiles_disabled = disabled,
        Err(wrapt_threads_api::ThreadsError::Disabled) => {}
        Err(error) => return Err(verifying("verify_failed", error.to_string())),
    }
    // (c) exactly the queues the move paused. The queues of plugins wait until their programs
    // have stopped again: nothing of theirs runs before the switch.
    let (now, later): (Vec<_>, Vec<_>) = manifest
        .queues_paused_by_move
        .iter()
        .partition(|queue| super::own_queue(&app.jobs, queue));
    resume_queues(app, &cx, &now, &mut report).await?;
    // (d) the loops the move paused.
    if let Some(loops) = platform.loops_link.service() {
        match loops.unfreeze_after_move(&cx).await {
            Ok(result) => report.loops_resumed = result.changed,
            Err(wrapt_loops_api::LoopsError::Disabled) => {}
            Err(error) => return Err(verifying("verify_failed", error.to_string())),
        }
    }
    // (e) nobody is signed in on the new server; personal access tokens stay.
    report.sessions_revoked = platform
        .identity
        .sessions()
        .revoke_all(&cx, "moved")
        .await
        .map_err(|e| verifying("verify_failed", e.to_string()))?;
    // (f) every plugin's program starts here, and erasures come to completion before the copy may
    // be ready.
    Box::pin(with_programs(app, async |programs| {
        if let Some(programs) = programs {
            programs
                .all_start()
                .await
                .map_err(super::plugins::failure)?;
        }
        finish_erasures(app, &cx, &mut report).await
    }))
    .await?;
    resume_queues(app, &cx, &later, &mut report).await?;
    Ok(report)
}

async fn resume_queues(
    app: &App,
    cx: &Ctx,
    queues: &[&String],
    report: &mut FinishReport,
) -> Result<(), StepFailure> {
    for queue in queues {
        super::hold_queue(&app.jobs, &app.platform.db, cx, queue, false)
            .await
            .map_err(|e| verifying("verify_failed", e.to_string()))?;
        report.queues_resumed.push((*queue).clone());
    }
    Ok(())
}

pub(crate) async fn finish_erasures(
    app: &App,
    cx: &Ctx,
    report: &mut FinishReport,
) -> Result<(), StepFailure> {
    let platform = &app.platform;
    let deadline = Instant::now() + Duration::from_secs(app.relocation.freeze_timeout_s);
    let worker = app.jobs.worker(
        platform.db.clone(),
        cx.clone(),
        Arc::new(app.actor_guard()),
        wrapt_jobs::WorkerConfig {
            queues: vec!["privacy".to_owned(), "maintenance".to_owned()],
            poll_interval: Duration::from_millis(50),
            ..wrapt_jobs::WorkerConfig::default()
        },
    );
    let mut last = String::from("the erasures did not finish");
    for round in 1..=TOMBSTONE_ROUNDS {
        report.tombstone_rounds = round;
        let replay = platform
            .privacy
            .restore_tombstones()
            .await
            .map_err(|e| verifying(FailureReason::ERASURE_UNFINISHED, e.to_string()))?;
        report.replays_applied += replay.replays_applied;
        if let Some(message) = replay.failure_message() {
            last = message;
            if replay.failed > 0 {
                break;
            }
        } else {
            tracing::info!(
                tombstone_rounds = round,
                replays_applied = report.replays_applied,
                "move: the erasures are finished"
            );
            return Ok(());
        }
        if Instant::now() >= deadline {
            break;
        }
        // The restricted worker: the `privacy` queue and `files.sweep` only (the kind gate of a
        // fenced target allows nothing else), until those jobs are idle.
        let mut idle = 0;
        while idle < 3 && Instant::now() < deadline {
            let run = worker
                .run_once()
                .await
                .map_err(|e| verifying(FailureReason::ERASURE_UNFINISHED, e.to_string()))?;
            if run.claimed == 0 {
                idle += 1;
                tokio::time::sleep(Duration::from_millis(100)).await;
            } else {
                idle = 0;
            }
        }
    }
    Err(verifying(FailureReason::ERASURE_UNFINISHED, last))
}

// ---- the emptying ----

/// The emptying of a discard: the database except `relocation`, every object of every namespace
/// except the move bucket, the plugin files the restore wrote. Afterwards the migrations run, so
/// the instance is a fresh instance again.
pub struct AppDiscard {
    source: Arc<dyn AppSource>,
}

impl AppDiscard {
    /// An emptying that builds its app with `source`.
    #[must_use]
    pub fn new(source: Arc<dyn AppSource>) -> Self {
        Self { source }
    }
}

#[async_trait]
impl DiscardHooks for AppDiscard {
    async fn empty(&self, receive_id: Uuid) -> Result<(), String> {
        let app = self.source.build(false).await?;
        let platform = &app.platform;
        let row: Option<ReceiveRow> = load_receive(&platform.db, &platform.clock, receive_id)
            .await
            .map_err(|e| e.to_string())?;
        // A receive that never got to `restoring` wrote nothing: nothing to empty.
        let wrote = row
            .is_some_and(|r| !matches!(r.state, ReceiveState::Claimed | ReceiveState::Receiving));
        if !wrote {
            return Ok(());
        }
        let store = &platform.files.store;
        for bucket in platform.files.inventory.buckets() {
            match store.list_keys(&bucket, "").await {
                Ok(keys) => {
                    for key in keys {
                        store
                            .delete_all_versions(&bucket, &key)
                            .await
                            .map_err(|e| e.to_string())?;
                    }
                }
                Err(wrapt_files::StoreError::NotFound) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        // A restore that failed before its database was in place (`pg_restore` itself failed)
        // left the instance with no `settings` schema and wrote no plugin file either: there is
        // no list to read, and the emptying below must still run.
        let parts = ObjectPartStore::new(
            platform.files.store.clone(),
            &platform.files.config.bucket_prefix,
        );
        let recorded = match parts.get(&plugin_dir_key(receive_id)).await {
            Ok(Some(bytes)) => Some(PathBuf::from(String::from_utf8_lossy(&bytes).into_owned())),
            _ => None,
        };
        let dir = match (recorded, platform.settings.load().await) {
            (Some(dir), _) => Some(dir),
            (None, Ok(())) => Some(PathBuf::from(
                platform.settings.get(&crate::services::plugins::STORE_DIR),
            )),
            (None, Err(error)) => {
                tracing::info!(%error, "move: no settings to read while emptying; no plugin files were written");
                None
            }
        };
        if let Some(dir) = &dir {
            let list = written_list(dir, receive_id);
            if let Ok(text) = tokio::fs::read_to_string(&list).await {
                for line in text.lines() {
                    if let Some(relative) = safe_relative(line) {
                        let _ = tokio::fs::remove_file(dir.join(relative)).await;
                    }
                }
                let _ = tokio::fs::remove_file(&list).await;
            }
        }
        let manifest = load_manifest(&platform.db, &platform.clock, receive_id)
            .await
            .map_err(|e| e.to_string())?;
        let plugins: Vec<String> = manifest
            .map(|m| m.plugins.into_iter().map(|p| p.id).collect())
            .unwrap_or_default();
        super::plugins::remove(app.migrator_url(), dir.as_deref(), &plugins).await?;
        let mut conn = PgConnection::connect_with(app.migrator_options())
            .await
            .map_err(|e| e.to_string())?;
        let emptied = empty_database(&mut conn, &["relocation"]).await;
        let _ = conn.close().await;
        emptied.map_err(|e| e.to_string())?;
        super::plugins::remove(app.migrator_url(), None, &plugins).await?;
        // A fresh instance again: the schemas, roles and grants of this version.
        crate::migrate::run(&app, None)
            .await
            .map(|_| ())
            .map_err(|e| format!("the migrations failed: {e}"))
    }
}

/// Reads a stream into the memory-bounded chunks the export hands the bundle writer.
pub(crate) struct StoreBytes {
    pub(crate) stream: wrapt_files::ByteStream,
}

#[async_trait]
impl wrapt_relocation::export::ByteSource for StoreBytes {
    async fn next(&mut self) -> Result<Option<Bytes>, String> {
        match self.stream.next().await {
            Some(Ok(bytes)) => Ok(Some(bytes)),
            Some(Err(error)) => Err(error.to_string()),
            None => Ok(None),
        }
    }
}
