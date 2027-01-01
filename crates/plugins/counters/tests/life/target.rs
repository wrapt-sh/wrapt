//! The server that an instance moves to, beside the one it moves from.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::Request;
use http_body_util::BodyExt as _;
use reqwest::Method;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use wrapt_app::App;
use wrapt_app::http::HttpOptions;
use wrapt_app::relocation::MoveHooks;
use wrapt_app::relocation::moved::{AppMovedTasks, AppRetention};
use wrapt_app::relocation::restore::{AppDiscard, AppRestore, AppSource, InProcessFinish};
use wrapt_app::relocation::serve::MovedHooks as _;
use wrapt_app::relocation::source::{ExportAdjust, SourceTuning};
use wrapt_files::store::memory::MemoryStore;
use wrapt_http::HttpApp;
use wrapt_relocation::client::{
    ClientError, Retry, Transport, TransportFactory, WireRequest, WireResponse,
};
use wrapt_relocation::crypto::{Key32, Sealer};
use wrapt_relocation::export::ExportRequest;
use wrapt_relocation::moved::MovedTuning;
use wrapt_testkit::TestDb;

use crate::packages::store;
use crate::world::{Place, World, grant_roles, set_store};

/// Changes what the old server exports.
type Adjust = Box<dyn Fn(&mut ExportRequest<'_>) + Send + Sync>;

/// A server that was just set up and waits for an instance.
pub(crate) struct Target {
    pub test: TestDb,
    pub store: TempDir,
    files: Arc<MemoryStore>,
    code: String,
    way: Way,
    /// The version that the program has from its next start on.
    pub release: Arc<Mutex<Option<&'static str>>>,
    _app: App,
}

/// The way from the old server to the new one, which a test may cut.
#[derive(Clone)]
pub(crate) struct Way {
    http: Arc<Mutex<Option<HttpApp>>>,
    pub(crate) down: Arc<AtomicBool>,
    /// The new server goes down when it is told to take over.
    pub(crate) dies_at_the_switch: Arc<AtomicBool>,
    /// The old server stands still before it exports; [`Target::go_on`] lets it export.
    stands: Arc<Mutex<Option<Stand>>>,
    pub(crate) adjust: Arc<Mutex<Option<Adjust>>>,
}

struct Stand {
    reached: Arc<Semaphore>,
    go_on: std::sync::mpsc::Receiver<()>,
}

#[async_trait]
impl Transport for Way {
    async fn send(&self, request: WireRequest) -> Result<WireResponse, ClientError> {
        if request.path.ends_with("commit") && self.dies_at_the_switch.load(Ordering::SeqCst) {
            self.down.store(true, Ordering::SeqCst);
        }
        let app = self.http.lock().unwrap().clone();
        let app = app.filter(|_| !self.down.load(Ordering::SeqCst));
        let Some(app) = app else {
            return Err(ClientError::Transport("the new server is off".into()));
        };
        let mut builder = Request::builder()
            .method(request.method.as_str())
            .uri(&request.path);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        let mut request = builder.body(Body::from(request.body)).unwrap();
        let from: std::net::SocketAddr = "203.0.113.9:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(from));
        let answer = app.oneshot(request).await.unwrap();
        let (parts, body) = answer.into_parts();
        let text = |(name, value): (&axum::http::HeaderName, &axum::http::HeaderValue)| {
            (name.to_string(), value.to_str().unwrap().to_owned())
        };
        Ok(WireResponse {
            status: parts.status.as_u16(),
            headers: parts.headers.iter().map(text).collect(),
            body: body.collect().await.unwrap().to_bytes(),
        })
    }
}

impl TransportFactory for Way {
    fn transport(&self, _address: &str) -> Result<Arc<dyn Transport>, ClientError> {
        Ok(Arc::new(self.clone()))
    }
}

/// Makes the apps of the new server, as each start of its program does.
struct Starts {
    place: Place,
    /// See [`Target::release`].
    release: Arc<Mutex<Option<&'static str>>>,
}

#[async_trait]
impl AppSource for Starts {
    async fn build(&self, _overlay: bool) -> Result<App, String> {
        let mut place = self.place.clone();
        place.release = *self.release.lock().unwrap();
        let handle = tokio::runtime::Handle::current();
        let app = move || handle.block_on(place.app("127.0.0.1:0", None));
        tokio::task::spawn_blocking(app)
            .await
            .map_err(|e| e.to_string())
    }
}

impl Target {
    pub(crate) async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        grant_roles(&test).await;
        let (folder, path) = store();
        set_store(&test, &path).await;
        let files = Arc::new(MemoryStore::new());
        let place = Place {
            url: test.url_with_password(),
            options: test.connect_options(),
            timeout: test.db().statement_timeout(),
            files: files.clone(),
            web: None,
            release: None,
        };
        let release = Arc::default();
        let starts: Arc<dyn AppSource> = Arc::new(Starts {
            place: place.clone(),
            release: Arc::clone(&release),
        });
        let hooks = MoveHooks {
            restore: Arc::new(AppRestore::new(
                starts.clone(),
                Arc::new(InProcessFinish::new(starts.clone())),
            )),
            discard: Arc::new(AppDiscard::new(starts)),
            ..MoveHooks::default()
        };
        let app = place.app("127.0.0.1:0", Some(Arc::new(hooks))).await;
        app.platform.settings.load().await.unwrap();
        let setup = app.platform.identity.instance();
        let code = setup.issue_token(false).await.unwrap().code().to_owned();
        let way = Way {
            http: Arc::default(),
            down: Arc::default(),
            dies_at_the_switch: Arc::default(),
            stands: Arc::default(),
            adjust: Arc::default(),
        };
        let routers = app.server_extensions().into_iter().map(|e| e.router);
        let http =
            wrapt_app::http::app_with_extensions(&app, HttpOptions::default(), routers.collect());
        *way.http.lock().unwrap() = Some(http.unwrap());
        Self {
            test,
            store: folder,
            files,
            code,
            way,
            release,
            _app: app,
        }
    }

    pub(crate) fn way(&self) -> &Way {
        &self.way
    }

    /// What the old server needs to reach this one.
    pub(crate) fn hooks(&self) -> Arc<MoveHooks> {
        let way = self.way.clone();
        let adjust = ExportAdjust(Arc::new(move |request: &mut ExportRequest<'_>| {
            let stand = way.stands.lock().unwrap().take();
            if let Some(stand) = stand {
                stand.reached.add_permits(1);
                let _ = tokio::task::block_in_place(|| stand.go_on.recv());
            }
            let adjust = way.adjust.lock().unwrap().take();
            if let Some(adjust) = adjust {
                adjust(request);
            }
        }));
        Arc::new(MoveHooks {
            transports: Arc::new(self.way.clone()),
            tuning: SourceTuning {
                restore_poll: Duration::from_millis(50),
                upload_retry: Retry {
                    attempts: 2,
                    backoff: Duration::from_millis(1),
                },
                resume_wait: Duration::from_millis(10),
                moved: moved_tuning(),
                export_adjust: Some(adjust),
                ..SourceTuning::default()
            },
            ..MoveHooks::default()
        })
    }

    /// Does `work` while the old server stands still and nothing is copied yet.
    pub(crate) async fn before_the_copy(&self, world: &World, work: impl AsyncFnOnce()) {
        let reached = Arc::new(Semaphore::new(0));
        let (go_on, waits) = std::sync::mpsc::channel();
        *self.way.stands.lock().unwrap() = Some(Stand {
            reached: reached.clone(),
            go_on: waits,
        });
        world.post("/admin/move:start", json!({})).await;
        let _ = reached.acquire().await.unwrap();
        work().await;
        go_on.send(()).unwrap();
    }

    pub(crate) async fn connect(&self, world: &World) {
        let link = format!("https://new.example/setup#token={}", self.code);
        let body = json!({"setup_link": link});
        world.post("/admin/move/target:connect", body).await;
    }

    pub(crate) fn into_parts(self) -> (TestDb, TempDir, Arc<MemoryStore>) {
        (self.test, self.store, self.files)
    }

    /// One value from the database, as its owner.
    pub(crate) async fn one<T>(&self, sql: &str) -> T
    where
        T: Send + Unpin + 'static,
        (T,): for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
    {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    /// The names in the folder of the plugins' programs.
    pub(crate) fn programs(&self) -> Vec<String> {
        let Ok(names) = std::fs::read_dir(self.store.path().join("programs")) else {
            return Vec::new();
        };
        let mut names: Vec<String> = names
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// The new server is back on, and nothing of the move stays there.
    pub(crate) async fn is_empty_again(&self, world: &World) {
        self.way.down.store(false, Ordering::SeqCst);
        world
            .until("the new server let go", async || {
                let state = "SELECT state FROM relocation.receive ORDER BY claimed_at DESC LIMIT 1";
                (self.one::<String>(state).await == "released").then_some(())
            })
            .await;
        assert_eq!(self.programs(), [""; 0]);
        let places = "SELECT count(*) FROM pg_namespace WHERE nspname IN ('counters', 'tallies')";
        assert_eq!(self.one::<i64>(places).await, 0);
        assert_eq!(self.logins().await, 0);
        let plugins = "SELECT count(*) FROM plugins.plugin WHERE tier = 'process'";
        assert_eq!(self.one::<i64>(plugins).await, 0);
    }

    /// How many logins of plugins this server has: its plugins have a mark of its database.
    pub(crate) async fn logins(&self) -> i64 {
        logins(&self.test).await
    }
}

fn moved_tuning() -> MovedTuning {
    MovedTuning {
        commit_base: Duration::from_millis(50),
        commit_max: Duration::from_millis(200),
        retention_tick: Duration::from_millis(100),
    }
}

/// How many logins of plugins exist for this database.
pub(crate) async fn logins(test: &TestDb) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM unnest(ARRAY['counters', 'tallies']) AS id \
         JOIN pg_roles ON rolname = 'wrapt_p_' \
           || left(encode(sha256(convert_to(current_database() || ':' || id, 'UTF8')), 'hex'), 8) \
           || '_' || id",
    )
    .fetch_one(test.admin())
    .await
    .unwrap()
}

/// Waits until the new server holds a verified copy or the move failed, which is as `state` says.
pub(crate) async fn reaches(world: &World, state: &str) -> Value {
    let view = world
        .until("the end of the copy", async || {
            let view = world.get("/admin/move").await;
            let over = ["ready", "failed"].map(Value::from);
            over.contains(&view["attempt"]["state"]).then_some(view)
        })
        .await;
    assert_eq!(view["attempt"]["state"], state, "{view}\n{}", world.log());
    view
}

/// Starts the move and waits until it is at `state`.
pub(crate) async fn start(world: &World, state: &str) -> Value {
    world.post("/admin/move:start", json!({})).await;
    reaches(world, state).await
}

/// Cancels the move. The plugin works again at once, whatever the new server does.
pub(crate) async fn cancel(world: &World, key: &str) {
    let before = world.value(key).await.expect("people read all the time");
    world.post("/admin/move:cancel", json!({})).await;
    world.running().await;
    world.add(key, 1).await;
    world.reaches(key, before + 1).await;
}

/// The switch: the new server commits, and what the old one does afterwards has started.
pub(crate) async fn switch(world: &World, target: &Target, keep_copy: bool) -> CancellationToken {
    world
        .post("/admin/move:switch", json!({"keep_fallback": keep_copy}))
        .await;
    let app = world.app();
    let platform = &app.platform;
    let retention = AppRetention::new(
        platform.db.clone(),
        platform.clock.clone(),
        platform.files.store.clone(),
        platform.files.inventory.clone(),
        platform.files.config.bucket_prefix.clone(),
        wrapt_config::Secret::new(app.migrator_url().expose().to_owned()),
        None,
    );
    let tasks = AppMovedTasks::new(
        Ok(Sealer::new(Key32::new(
            wrapt_relocation::config::DEV_SEAL_KEY,
        ))),
        Arc::new(target.way.clone()),
        moved_tuning(),
        Arc::new(retention),
    );
    let token = CancellationToken::new();
    tasks.spawn(platform.db.clone(), platform.clock.clone(), token.clone());
    world
        .until("the new server took over", async || {
            let mode = "SELECT mode FROM relocation.instance";
            (target.one::<String>(mode).await == "normal").then_some(())
        })
        .await;
    token
}

/// Starts the move and gives the refusal, which is about a plugin.
pub(crate) async fn refused(world: &World) -> String {
    refused_for(world, "plugins").await
}

pub(crate) async fn refused_for(world: &World, reason: &str) -> String {
    let (status, answer) = world
        .call(Method::POST, "/admin/move:start", json!({}))
        .await;
    assert_eq!(status, 409, "{answer}");
    assert_eq!(answer["reason"], reason, "{answer}");
    // Nothing stopped.
    let view = world.get("/admin/move").await;
    assert_eq!(view["mode"], "normal", "{view}");
    assert_eq!(view["attempt"]["state"], "draft", "{view}");
    answer["detail"].as_str().unwrap().to_owned()
}
