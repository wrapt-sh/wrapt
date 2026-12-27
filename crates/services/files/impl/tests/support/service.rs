//! The service under test: a [`World`] with the graph, events, a store (in memory or Garage) and
//! the files service, plus helpers to write bytes through presigned URLs and to read the
//! database state the service leaves behind.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::Row;
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::Ctx;
use wrapt_core::principal::Principal;
use wrapt_core::time::Clock;
use wrapt_events::Events;
use wrapt_files::media::MediaToolchain;
use wrapt_files::testing::{GarageStore, MemoryStore};
use wrapt_files::{
    FilesConfig, FilesDeps, FilesLimits, ObjectStore, UnavailableStore, module_events, service,
};
use wrapt_files_api::{FilesService, PartUrl, Purpose, RegisterUpload, UploadTicket};

use super::{ALICE, BOB, CAROL, DAVE, Entity, Env, GWEN, Mod, NotesPolicy, PageRole, policies};

/// The grant key of the media tests (fictional).
pub const GRANT_KEY: &str = "fictional-media-grant-key-0123456789abcdef";

pub const PNG_MAGIC: &[u8] = b"\x89PNG\r\n\x1a\n";

/// `len` bytes that sniff as PNG.
pub fn png(len: usize) -> Vec<u8> {
    padded(PNG_MAGIC, len)
}

/// `len` bytes that sniff as PDF.
pub fn pdf(len: usize) -> Vec<u8> {
    padded(b"%PDF-1.7\n", len)
}

/// `len` bytes of plain text.
pub fn text(len: usize) -> Vec<u8> {
    padded(b"hello ", len)
}

fn padded(head: &[u8], len: usize) -> Vec<u8> {
    let mut v = head.to_vec();
    let mut i = 0u8;
    while v.len() < len {
        v.push(b'a' + (i % 26));
        i = i.wrapping_add(1);
    }
    v.truncate(len);
    v
}

pub fn sha_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn register(owner: &Entity, filename: &str, content_type: &str, size: u64) -> RegisterUpload {
    RegisterUpload {
        filename: filename.to_owned(),
        content_type: content_type.to_owned(),
        size,
        sha256: None,
        purpose: Purpose::Attachment,
        owner_ref: owner.reference.to_string(),
    }
}

pub enum Backend {
    Memory(Arc<MemoryStore>),
    Garage(GarageStore),
    Unavailable,
}

/// Everything a service test needs.
pub struct World {
    pub env: Env,
    pub events: Events,
    pub svc: Arc<dyn FilesService>,
    pub store: Arc<dyn ObjectStore>,
    pub backend: Backend,
    pub bucket: String,
    pub config: Arc<FilesConfig>,
    pub notes: Arc<NotesPolicy>,
    pub deps: FilesDeps,
    http: reqwest::Client,
}

impl World {
    /// An in-memory store (versioned) with tiny limits: single up to 1000 bytes, 100-byte parts.
    pub async fn memory() -> Self {
        let memory = Arc::new(MemoryStore::versioned());
        let mut config = FilesConfig::new("mem");
        config.limits = FilesLimits {
            single_max: 200,
            part_size: 100,
            large_part_size: 100,
            ..FilesLimits::default()
        };
        Self::build(memory.clone(), Backend::Memory(memory), config, None).await
    }

    /// As [`World::memory`] with `tweak` applied to the configuration.
    pub async fn memory_with(tweak: impl FnOnce(&mut FilesConfig)) -> Self {
        let memory = Arc::new(MemoryStore::versioned());
        let mut config = FilesConfig::new("mem");
        config.limits = FilesLimits {
            single_max: 200,
            part_size: 100,
            large_part_size: 100,
            ..FilesLimits::default()
        };
        tweak(&mut config);
        Self::build(memory.clone(), Backend::Memory(memory), config, None).await
    }

    /// An in-memory store and `toolchain` as the media toolchain, with a grant key; `tweak`
    /// adjusts the configuration.
    pub async fn memory_media(
        toolchain: Arc<dyn MediaToolchain>,
        tweak: impl FnOnce(&mut FilesConfig),
    ) -> Self {
        let memory = Arc::new(MemoryStore::versioned());
        let mut config = FilesConfig::new("mem");
        config.media.grant_key = Some(Secret::new(GRANT_KEY));
        tweak(&mut config);
        Self::build(
            memory.clone(),
            Backend::Memory(memory),
            config,
            Some(toolchain),
        )
        .await
    }

    /// A service whose store is the unavailable one (no `[files.s3]`).
    pub async fn unavailable() -> Self {
        let mut config = FilesConfig::new("none");
        config.limits = FilesLimits {
            single_max: 200,
            part_size: 100,
            large_part_size: 100,
            ..FilesLimits::default()
        };
        Self::build(
            Arc::new(UnavailableStore),
            Backend::Unavailable,
            config,
            None,
        )
        .await
    }

    /// Garage, or `None` (skipped) when it is not configured. Single uploads up to 1 MiB, 5 MiB
    /// parts. The clock is set to the wall time: Garage checks signatures against it.
    pub async fn garage() -> Option<Self> {
        let garage = GarageStore::connect().await?;
        let bucket = garage.bucket("files").await;
        garage.bucket("media").await;
        let mut config = FilesConfig::new(garage.prefix.clone());
        config.limits = FilesLimits {
            single_max: 1024 * 1024,
            part_size: 5 * 1024 * 1024,
            ..FilesLimits::default()
        };
        assert_eq!(config.bucket(), bucket);
        let store: Arc<dyn ObjectStore> = garage.store.clone();
        let world = Self::build(store, Backend::Garage(garage), config, None).await;
        world.env.clock.set(wrapt_core::time::SystemClock.now());
        Some(world)
    }

    async fn build(
        store: Arc<dyn ObjectStore>,
        backend: Backend,
        config: FilesConfig,
        toolchain: Option<Arc<dyn MediaToolchain>>,
    ) -> Self {
        let env = Env::new().await;
        let notes = NotesPolicy::with_roles(&[
            (ALICE, PageRole::Editor),
            (BOB, PageRole::Viewer),
            (CAROL, PageRole::Commenter),
            (DAVE, PageRole::Editor),
            (GWEN, PageRole::Viewer),
        ]);
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(module_events())
            .build()
            .unwrap();
        let config = Arc::new(config);
        let bucket = config.bucket();
        let clock: Arc<dyn Clock> = env.clock.clone();
        let deps = FilesDeps {
            db: env.db().clone(),
            graph: env.graph.clone(),
            events: events.clone(),
            clock,
            store: store.clone(),
            config: config.clone(),
            policies: policies(notes.clone(), true),
            media_toolchain: toolchain,
        };
        let svc = service(deps.clone());
        Self {
            deps,
            env,
            events,
            svc,
            store,
            backend,
            bucket,
            config,
            notes,
            http: {
                let _ = rustls::crypto::ring::default_provider().install_default();
                reqwest::Client::new()
            },
        }
    }

    pub fn memory_store(&self) -> &Arc<MemoryStore> {
        match &self.backend {
            Backend::Memory(m) => m,
            _ => panic!("the test needs the memory store"),
        }
    }

    pub fn cx(&self, n: u128) -> Ctx {
        self.env.ctx_of(n)
    }

    pub fn cx_for(&self, principal: Principal) -> Ctx {
        self.env.ctx(principal)
    }

    /// The context the privacy stub and jobs run with.
    pub fn system_cx(&self) -> Ctx {
        let clock: Arc<dyn Clock> = self.env.clock.clone();
        Ctx::system("privacy.test", clock)
    }

    /// An org-visible `tasks` owner.
    pub async fn task(&self) -> Entity {
        self.env.org_owner(Mod::Tasks).await
    }

    /// Moves the service clock forward.
    pub fn advance(&self, secs: i64) {
        self.env
            .clock
            .advance(jiff::SignedDuration::from_secs(secs));
    }

    pub fn now(&self) -> wrapt_core::Timestamp {
        self.env.clock.now()
    }

    /// Writes `data` through a presigned PUT URL; returns the ETag the store answered.
    pub async fn put(&self, url: &str, data: Vec<u8>) -> String {
        if url.starts_with("memory://") {
            let (bucket, key, query) = split_memory_url(url);
            let memory = self.memory_store();
            if let (Some(id), Some(n)) = (
                query_param(&query, "uploadId"),
                query_param(&query, "partNumber"),
            ) {
                return memory
                    .put_part(&bucket, &key, &id, n.parse().unwrap(), data)
                    .unwrap();
            }
            memory.put_object(&bucket, &key, data);
            return String::new();
        }
        let response = self.http.put(url).body(data).send().await.unwrap();
        assert!(
            response.status().is_success(),
            "PUT failed: {}",
            response.status()
        );
        response
            .headers()
            .get("etag")
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default()
    }

    /// PUTs the single-upload URL of a ticket.
    pub async fn put_single(&self, ticket: &UploadTicket, data: Vec<u8>) {
        self.put(&ticket.parts[0].url, data).await;
    }

    /// PUTs part `part.n` of a multipart upload; returns its ETag.
    pub async fn put_part(&self, part: &PartUrl, data: Vec<u8>) -> String {
        self.put(&part.url, data).await
    }

    /// Reads the bytes behind a presigned GET URL.
    pub async fn fetch(&self, url: &str) -> (Vec<u8>, Vec<(String, String)>) {
        if url.starts_with("memory://") {
            let (bucket, key, _) = split_memory_url(url);
            let data = self.memory_store().get_object(&bucket, &key).unwrap();
            return (data, Vec::new());
        }
        let response = self.http.get(url).send().await.unwrap();
        assert!(response.status().is_success(), "GET {}", response.status());
        let headers = response
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_owned(), v.to_str().unwrap_or("").to_owned()))
            .collect();
        (response.bytes().await.unwrap().to_vec(), headers)
    }

    /// The bytes stored at a key, from either backend.
    pub async fn object(&self, key: &str) -> Option<Vec<u8>> {
        let head = self.store.head(&self.bucket, key).await.unwrap()?;
        Some(
            self.store
                .read_range(&self.bucket, key, 0..head.size)
                .await
                .unwrap(),
        )
    }

    pub async fn exists(&self, key: &str) -> bool {
        self.store.head(&self.bucket, key).await.unwrap().is_some()
    }

    pub fn pool(&self) -> &sqlx::PgPool {
        self.env.test.admin()
    }

    /// `(key, status, size_bytes, content_type)` of a file row.
    pub async fn row(&self, id: Uuid) -> (String, String) {
        let r = sqlx::query("SELECT key, status FROM files.object WHERE id = $1")
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap();
        (r.get("key"), r.get("status"))
    }

    pub async fn get_status(&self, id: Uuid) -> String {
        self.row(id).await.1
    }

    pub async fn key_of(&self, id: Uuid) -> String {
        self.row(id).await.0
    }

    pub async fn upload_row_exists(&self, id: Uuid) -> bool {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM files.upload WHERE object_id = $1")
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap()
            == 1
    }

    pub async fn url_expires_at(&self, id: Uuid) -> wrapt_core::Timestamp {
        sqlx::query_scalar("SELECT url_expires_at FROM files.upload WHERE object_id = $1")
            .bind(id)
            .fetch_one(self.pool())
            .await
            .unwrap()
    }

    /// `(key, reason, multipart_id, not_before)` of every ledger row, ordered by key.
    pub async fn ledger(&self) -> Vec<LedgerRow> {
        sqlx::query(
            "SELECT key, reason, multipart_id, not_before, object_id FROM files.cleanup ORDER BY key",
        )
        .fetch_all(self.pool())
        .await
        .unwrap()
        .iter()
        .map(|r| LedgerRow {
            key: r.get("key"),
            reason: r.get("reason"),
            multipart_id: r.get("multipart_id"),
            not_before: r.get("not_before"),
            object_id: r.get("object_id"),
        })
        .collect()
    }

    pub async fn ledger_keys(&self) -> Vec<String> {
        self.ledger().await.into_iter().map(|l| l.key).collect()
    }

    pub async fn attempts(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT key FROM files.attempt ORDER BY key")
            .fetch_all(self.pool())
            .await
            .unwrap()
    }

    /// Outbox rows of a type: `(subject_ref, subject_id, subject_version, payload, acl, facets)`.
    pub async fn outbox(&self, event_type: &str) -> Vec<OutboxRow> {
        sqlx::query(
            "SELECT subject_ref, subject_id, subject_version, payload, acl, facets \
             FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id",
        )
        .bind(event_type)
        .fetch_all(self.pool())
        .await
        .unwrap()
        .iter()
        .map(|r| OutboxRow {
            subject_ref: r.get("subject_ref"),
            subject_id: r.get("subject_id"),
            subject_version: r.get("subject_version"),
            payload: r.get("payload"),
            acl: r.get("acl"),
            facets: r.get("facets"),
        })
        .collect()
    }

    /// The `details` of every audit entry with `action`.
    pub async fn audit(&self, action: &str) -> Vec<AuditRow> {
        sqlx::query(
            "SELECT category, subject_ref, subject_id, outcome, details FROM audit.entry \
             WHERE action = $1 ORDER BY occurred_at, id",
        )
        .bind(action)
        .fetch_all(self.pool())
        .await
        .unwrap()
        .iter()
        .map(|r| AuditRow {
            category: r.get("category"),
            subject_ref: r.get("subject_ref"),
            subject_id: r.get("subject_id"),
            outcome: r.get("outcome"),
            details: r.get("details"),
        })
        .collect()
    }

    /// Activity summaries on a subject, oldest first.
    pub async fn activity(&self, subject: Uuid) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT summary FROM events.activity WHERE subject_id = $1 ORDER BY occurred_at, id",
        )
        .bind(subject)
        .fetch_all(self.pool())
        .await
        .unwrap()
    }

    pub async fn drain(&self) {
        wrapt_testkit::events::drain(&self.events, self.env.db())
            .await
            .unwrap();
    }

    pub fn url_ttl(&self) -> Duration {
        Duration::from_secs(self.config.limits.url_ttl_s)
    }
}

#[derive(Debug, Clone)]
pub struct LedgerRow {
    pub key: String,
    pub reason: String,
    pub multipart_id: Option<String>,
    pub not_before: wrapt_core::Timestamp,
    pub object_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct OutboxRow {
    pub subject_ref: String,
    pub subject_id: Uuid,
    pub subject_version: Option<i64>,
    pub payload: Value,
    pub acl: Value,
    pub facets: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct AuditRow {
    pub category: String,
    pub subject_ref: Option<String>,
    pub subject_id: Option<Uuid>,
    pub outcome: String,
    pub details: Value,
}

fn split_memory_url(url: &str) -> (String, String, String) {
    let rest = url.strip_prefix("memory://").unwrap();
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (bucket, key) = path.split_once('/').unwrap();
    (bucket.to_owned(), key.to_owned(), query.to_owned())
}

/// The value of a query parameter of a URL, percent-decoded.
pub fn query_param(query: &str, name: &str) -> Option<String> {
    form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

/// The query part of a URL.
pub fn query_of(url: &str) -> &str {
    url.split_once('?').map_or("", |(_, q)| q)
}

/// Pauses the first `n` heads of non-staging keys (a completion attempt verifying its own
/// copy) of a [`MemoryStore`] until the test releases them.
pub struct Gates {
    reached: Vec<Arc<tokio::sync::Notify>>,
    release: Vec<Arc<tokio::sync::Notify>>,
}

impl Gates {
    /// Installs the hook on `memory`.
    pub fn on_attempt_heads(memory: &Arc<MemoryStore>, n: usize) -> Arc<Self> {
        let gates = Arc::new(Self {
            reached: (0..n)
                .map(|_| Arc::new(tokio::sync::Notify::new()))
                .collect(),
            release: (0..n)
                .map(|_| Arc::new(tokio::sync::Notify::new()))
                .collect(),
        });
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hook = gates.clone();
        memory.on(
            wrapt_files::testing::HookPoint::HeadAfter,
            move |_bucket, key| {
                let paused = if key.starts_with("incoming/") {
                    None
                } else {
                    let i = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    (i < hook.reached.len())
                        .then(|| (hook.reached[i].clone(), hook.release[i].clone()))
                };
                Box::pin(async move {
                    if let Some((reached, release)) = paused {
                        reached.notify_one();
                        release.notified().await;
                    }
                })
            },
        );
        gates
    }

    /// As [`Gates::on_attempt_heads`], on the reads of attempt keys: without a declared sha256 the
    /// sniff read is the last store call of a verification.
    pub fn on_attempt_reads(memory: &Arc<MemoryStore>, n: usize) -> Arc<Self> {
        let gates = Arc::new(Self {
            reached: (0..n)
                .map(|_| Arc::new(tokio::sync::Notify::new()))
                .collect(),
            release: (0..n)
                .map(|_| Arc::new(tokio::sync::Notify::new()))
                .collect(),
        });
        let counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hook = gates.clone();
        memory.on(
            wrapt_files::testing::HookPoint::ReadAfter,
            move |_bucket, key| {
                let paused = if key.starts_with("incoming/") {
                    None
                } else {
                    let i = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    (i < hook.reached.len())
                        .then(|| (hook.reached[i].clone(), hook.release[i].clone()))
                };
                Box::pin(async move {
                    if let Some((reached, release)) = paused {
                        reached.notify_one();
                        release.notified().await;
                    }
                })
            },
        );
        gates
    }

    /// Waits until the `i`th paused head was reached.
    pub async fn wait_reached(&self, i: usize) {
        tokio::time::timeout(Duration::from_secs(20), self.reached[i].notified())
            .await
            .expect("the attempt never reached its verification");
    }

    /// Lets the `i`th paused head go (also before it is reached).
    pub fn release(&self, i: usize) {
        self.release[i].notify_one();
    }
}
