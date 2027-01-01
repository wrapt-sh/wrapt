//! The fixture of the export and restore tests (OV4f Group D2): a source world, a target whose
//! restore pipeline, finish step and emptying are the real ones (the finish step runs in process,
//! over an app the test source builds with the key overlay), an upload helper that does what the
//! source pipeline of Group E does, and the seeds.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use sqlx::postgres::PgConnectOptions;
use uuid::Uuid;
use wrapt_app::config::AppConfig;
use wrapt_app::relocation::MoveHooks;
use wrapt_app::relocation::restore::{AppDiscard, AppRestore, AppSource, InProcessFinish};
use wrapt_app::{App, Overrides, ProcessRole, build_with};
use wrapt_config::Loader;
use wrapt_core::Ctx;
use wrapt_files::FilesConfig;
use wrapt_files::store::memory::MemoryStore;
use wrapt_http::ratelimit::RateQuota;
use wrapt_relocation::client::{Connected, MemorySeqStore, ProtocolClient, Reply, Retry, connect};
use wrapt_relocation::crypto::{Key32, b64_encode, wrap_dk};
use wrapt_relocation::export::ExportedBundle;
use wrapt_relocation::wire::{part_path, receive_path};
use wrapt_relocation_api::protocol::{BeginBundleRequestV1, FinishBundleRequestV1};
use wrapt_testkit::{TestDb, manual_clock};

use crate::fx::World;
use crate::support::{TestApp, grant_platform_roles, http_app_with_extensions, repo_config};
use crate::tgt::{AppWire, Restarts};

pub const PFX: &str = "hns-test";

#[allow(clippy::print_stderr)]
/// The Postgres tools directory, or `None` (the test skips; under CI it fails).
pub fn pg_bin() -> Option<String> {
    let dir = std::env::var("WRAPT_TEST_PG_BIN")
        .ok()
        .filter(|v| !v.is_empty());
    if dir.is_none() {
        assert!(
            std::env::var_os("CI").is_none(),
            "WRAPT_TEST_PG_BIN is not set but CI is: the move tests must run in CI"
        );
        eprintln!("skipping: WRAPT_TEST_PG_BIN is not set");
    }
    dir
}

pub fn seat_key(byte: u8) -> String {
    STANDARD.encode([byte; 32])
}

/// Builds apps over one test database, the way a server would build them at start.
#[derive(Clone)]
pub struct TestSource {
    pub url: String,
    pub opts: PgConnectOptions,
    pub timeout: Duration,
    pub clock: Arc<wrapt_core::time::ManualClock>,
    pub store: Arc<dyn wrapt_files::ObjectStore>,
    pub prefix: String,
    pub settings: Vec<(String, String)>,
}

impl TestSource {
    pub async fn make(&self, overlay: bool, hooks: Option<Arc<MoveHooks>>) -> App {
        let me = self.clone();
        let handle = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || handle.block_on(me.make_inner(overlay, hooks)))
            .await
            .unwrap()
    }

    async fn make_inner(&self, overlay: bool, hooks: Option<Arc<MoveHooks>>) -> App {
        let mut env = std::collections::HashMap::new();
        env.insert("WRAPT__DB__URL".to_owned(), self.url.clone());
        for (k, v) in &self.settings {
            env.insert(k.clone(), v.clone());
        }
        let mut cfg = AppConfig::load(&Loader::new().dir(repo_config()).environment(env)).unwrap();
        cfg.http.rate_limits.session = RateQuota::new(100_000, 1, 100_000);
        cfg.http.rate_limits.anonymous_auth = RateQuota::new(100_000, 1, 100_000);
        if overlay {
            wrapt_app::relocation::startup::prepare(&mut cfg)
                .await
                .unwrap();
        }
        let pool = wrapt_db::Db::pool_options(12, Duration::from_secs(10))
            .connect_with(self.opts.clone())
            .await
            .unwrap();
        let dyn_clock: Arc<dyn wrapt_core::time::Clock> = self.clock.clone();
        Box::pin(build_with(
            cfg,
            ProcessRole::Server,
            Overrides {
                db: Some(wrapt_db::Db::from_pool(pool, self.timeout)),
                clock: Some(dyn_clock),
                files: Some((self.store.clone(), FilesConfig::new(self.prefix.clone()))),
                move_hooks: hooks,
                // The same fixture modules as the source world, so both sides run one plan.
                extra: vec![crate::support::widgets(), crate::support::gadgets()],
                ..Overrides::default()
            },
        ))
        .await
        .unwrap()
    }
}

#[async_trait::async_trait]
impl AppSource for TestSource {
    async fn build(&self, overlay: bool) -> Result<App, String> {
        Ok(self.make(overlay, None).await)
    }
}

/// A fresh target whose restore is the real pipeline.
pub struct Dst {
    pub t: TestApp,
    pub wire: AppWire,
    pub restarts: Restarts,
    pub store: Arc<dyn wrapt_files::ObjectStore>,
    pub code: String,
    pub source: Arc<TestSource>,
    pub seq: MemorySeqStore,
}

impl Dst {
    pub async fn new(bin: &str, settings: &[(&str, &str)]) -> Self {
        Self::build(bin, settings, Arc::new(MemoryStore::new()), PFX).await
    }

    /// A target over `store` with the bucket prefix `prefix`.
    pub async fn build(
        bin: &str,
        settings: &[(&str, &str)],
        store: Arc<dyn wrapt_files::ObjectStore>,
        prefix: &str,
    ) -> Self {
        let test = TestDb::new().await.unwrap();
        grant_platform_roles(&test).await;
        // What the self-host role script gives the migrator: the restore creates the schemas.
        for statement in [
            format!(
                "GRANT CREATE ON DATABASE \"{}\" TO harness_migrator",
                test.name()
            ),
            "GRANT CREATE ON SCHEMA public TO harness_migrator".to_owned(),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(test.admin())
                .await
                .unwrap();
        }
        let clock = manual_clock();
        let mut all: Vec<(String, String)> = vec![
            ("WRAPT__RELOCATION__PG_BIN_DIR".to_owned(), bin.to_owned()),
            (
                "WRAPT__RELOCATION__PART_BYTES".to_owned(),
                "262144".to_owned(),
            ),
        ];
        all.extend(
            settings
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
        );
        let source = Arc::new(TestSource {
            url: test.url_with_password(),
            opts: test.connect_options(),
            timeout: test.db().statement_timeout(),
            clock: clock.clone(),
            store: store.clone(),
            prefix: prefix.to_owned(),
            settings: all,
        });
        let restarts = Restarts::default();
        let as_source: Arc<dyn AppSource> = source.clone();
        let hooks = MoveHooks {
            reexec: Arc::new(restarts.clone()),
            restore: Arc::new(AppRestore::new(
                as_source.clone(),
                Arc::new(InProcessFinish::new(as_source.clone())),
            )),
            discard: Arc::new(AppDiscard::new(as_source)),
            ..MoveHooks::default()
        };
        let app = source.make(false, Some(Arc::new(hooks))).await;
        let t = TestApp { test, app, clock };
        let issued = t
            .app
            .platform
            .identity
            .instance()
            .issue_token(false)
            .await
            .unwrap();
        let (http, _tasks) = http_app_with_extensions(&t);
        Self {
            wire: AppWire(Arc::new(std::sync::Mutex::new(http))),
            t,
            restarts,
            store,
            code: issued.code().to_owned(),
            source,
            seq: MemorySeqStore::default(),
        }
    }

    /// The target process restarts: a new app over the same database and store, nothing in
    /// memory, behind the same wire.
    pub async fn restart(&mut self) {
        let as_source: Arc<dyn AppSource> = self.source.clone();
        let hooks = MoveHooks {
            reexec: Arc::new(self.restarts.clone()),
            restore: Arc::new(AppRestore::new(
                as_source.clone(),
                Arc::new(InProcessFinish::new(as_source.clone())),
            )),
            discard: Arc::new(AppDiscard::new(as_source)),
            ..MoveHooks::default()
        };
        let app = self.source.make(false, Some(Arc::new(hooks))).await;
        drop(std::mem::replace(&mut self.t.app, app));
        let (http, _tasks) = http_app_with_extensions(&self.t);
        *self.wire.0.lock().unwrap() = http;
    }

    /// The target process after the move committed: a new app over the same database with the
    /// key overlay (what a restart of a restored server reads, so the seat key of the source is
    /// the one it runs with), behind the same wire. Returns the app for the caller to serve.
    pub async fn restart_after_move(&mut self) {
        let as_source: Arc<dyn AppSource> = self.source.clone();
        let hooks = MoveHooks {
            reexec: Arc::new(self.restarts.clone()),
            restore: Arc::new(AppRestore::new(
                as_source.clone(),
                Arc::new(InProcessFinish::new(as_source.clone())),
            )),
            discard: Arc::new(AppDiscard::new(as_source)),
            ..MoveHooks::default()
        };
        let app = self.source.make(true, Some(Arc::new(hooks))).await;
        drop(std::mem::replace(&mut self.t.app, app));
        let (http, _tasks) = http_app_with_extensions(&self.t);
        *self.wire.0.lock().unwrap() = http;
    }

    pub async fn connect(&self, src: &App) -> Connected {
        let params = wrapt_relocation::client::HelloParams {
            source_origin: "https://old.example".to_owned(),
            source_release: "1.0.0".to_owned(),
            migrations_max: wrapt_app::relocation::target::embedded_max(&src.plan),
            bucket_prefix: src.platform.files.config.bucket_prefix.clone(),
        };
        connect(&self.wire, &self.code, &params).await.unwrap()
    }

    pub fn client(&self, connected: &Connected) -> ProtocolClient {
        ProtocolClient::new(
            Arc::new(self.wire.clone()),
            connected.receive_id,
            connected.keys.clone(),
            Arc::new(self.seq.clone()),
        )
        .with_retry(Retry {
            attempts: 2,
            backoff: Duration::from_millis(1),
        })
    }

    pub async fn receive(&self) -> (String, Option<String>, Option<String>) {
        let row: (String, Option<String>, Option<String>) = sqlx::query_as(
            "SELECT state, failure_reason, failure_detail FROM relocation.receive \
             ORDER BY claimed_at DESC LIMIT 1",
        )
        .fetch_one(self.t.test.admin())
        .await
        .unwrap();
        row
    }

    /// Waits for the restore to leave `restoring` and `verifying`; returns the state.
    pub async fn settle(&self) -> (String, Option<String>, Option<String>) {
        for _ in 0..1200 {
            let got = self.receive().await;
            if got.0 != "restoring" && got.0 != "verifying" {
                return got;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("the restore did not settle: {:?}", self.receive().await);
    }

    pub async fn mode(&self) -> String {
        sqlx::query_scalar("SELECT mode FROM relocation.instance")
            .fetch_one(self.t.test.admin())
            .await
            .unwrap()
    }
}

/// What the test may change on the way from the source's parts to the target.
#[derive(Default)]
pub struct Upload {
    /// Wrap this key instead of the bundle's own (a wrong DK).
    pub wrong_dk: bool,
    /// Send only the first n parts and call that the bundle.
    pub only_first: Option<u32>,
    /// Replace part i with a copy of part j.
    pub substitute: Option<(u32, u32)>,
}

/// What the source pipeline does: begin, put every part, finish. Returns the finish answer.
pub async fn upload(
    src: &App,
    dst: &Dst,
    connected: &Connected,
    bundle: &ExportedBundle,
    how: Upload,
) -> Reply {
    let c = dst.client(connected);
    let id = connected.receive_id.to_string();
    let count = how.only_first.unwrap_or(bundle.part_count);
    let dk = if how.wrong_dk {
        Key32::random().unwrap()
    } else {
        bundle.dk.clone()
    };
    let wrapped = wrap_dk(&connected.keys.k_wrap, &bundle.bundle_id, &dk).unwrap();
    let begun = c
        .write(
            "POST",
            &receive_path(&id, "/bundles"),
            Bytes::from(
                serde_json::to_vec(&BeginBundleRequestV1 {
                    bundle_id: bundle.bundle_id.clone(),
                    part_count: count,
                    wrapped_dk: b64_encode(&wrapped),
                })
                .unwrap(),
            ),
            &[],
        )
        .await
        .unwrap();
    assert!(begun.is_ok(), "{:?}", begun.error_code());
    let source_store = &src.platform.files.store;
    let bucket = format!("{}-move", src.platform.files.config.bucket_prefix);
    for i in 0..count {
        let from = match how.substitute {
            Some((a, b)) if a == i => b,
            _ => i,
        };
        let bytes = source_store
            .read_range(
                &bucket,
                &format!("bundles/{}/{from}", bundle.bundle_id),
                0..u64::MAX,
            )
            .await
            .unwrap();
        let put = c
            .write(
                "PUT",
                &part_path(&id, &bundle.bundle_id, i),
                Bytes::from(bytes),
                &[],
            )
            .await
            .unwrap();
        assert!(put.is_ok(), "part {i}: {:?}", put.error_code());
    }
    c.write(
        "POST",
        &receive_path(&id, &format!("/bundles/{}:finish", bundle.bundle_id)),
        Bytes::from(serde_json::to_vec(&FinishBundleRequestV1 { part_count: count }).unwrap()),
        &[],
    )
    .await
    .unwrap()
}

/// The source world with real move settings (tools, small parts) and a frozen attempt.
pub async fn source(bin: &str, settings: &[(&str, &str)]) -> (World, Uuid) {
    let mut all: Vec<(&str, &str)> = vec![
        ("WRAPT__RELOCATION__PG_BIN_DIR", bin),
        ("WRAPT__RELOCATION__PART_BYTES", "262144"),
    ];
    all.extend_from_slice(settings);
    let w = Box::pin(World::with(&all)).await;
    let attempt = w.attempt().await;
    (w, attempt)
}

/// The system context of `t`.
pub fn cx(t: &TestApp) -> Ctx {
    Ctx::system("relocation.tests", t.clock.clone())
}

/// Seeds a row the seat key protects: sealed with `key`, as the module writes it.
pub async fn seat_row(w: &World, key: u8) {
    use wrapt_threads::seats::{AesSeatSecrets, SeatSecrets};
    let sealed = AesSeatSecrets::new(Some([key; 32]))
        .seal(
            wrapt_threads_api::CredentialType::ClaudeOauthToken,
            "sk-ant-fictional-0003",
        )
        .unwrap();
    let mut conn = w.t.test.admin().acquire().await.unwrap();
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut *conn)
        .await
        .unwrap();
    let bucket = Uuid::now_v7();
    let created_by = crate::support::MAYA.as_uuid();
    sqlx::query(
        "INSERT INTO threads.capacity_bucket (id, label, provider, sharing, created_by) \
         VALUES ($1, 'pool', 'anthropic', 'pooled', $2)",
    )
    .bind(bucket)
    .bind(created_by)
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.pool_credential
             (id, bucket_id, credential_type, ciphertext, nonce, key_id, fingerprint, created_by)
         VALUES ($1, $2, 'claude_oauth_token', $3, $4, 'aaaaaaaa', '1234', $5)",
    )
    .bind(Uuid::now_v7())
    .bind(bucket)
    .bind(sealed.ciphertext)
    .bind(sealed.nonce)
    .bind(created_by)
    .execute(&mut *conn)
    .await
    .unwrap();
}

/// Where the tests write through the real routes. A saved view is a row of the core, so a move is
/// tested on the build without our plugins as well.
pub const ROWS: &str = "/api/v1/views";

/// The body that writes the row `name` to [`ROWS`].
pub fn row_body(name: &str) -> serde_json::Value {
    serde_json::json!({"collection": "threads", "name": name, "query": {}})
}

/// Writes the row `name` through the real route.
pub async fn row(w: &World, name: &str) {
    let res = w.send(w.maya.req("POST", ROWS, Some(row_body(name)))).await;
    let status = res.status();
    let body = crate::support::body_json(res).await;
    assert_eq!(status, 201, "{body}");
}
