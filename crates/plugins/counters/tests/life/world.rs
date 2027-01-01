//! A server with an empty plugin store, a marketplace on disk, an administrator (Maya) and a
//! member (Tom).

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection as _, PgConnection};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_app::config::AppConfig;
use wrapt_app::relocation::MoveHooks;
use wrapt_app::{App, Overrides, ProcessRole, build_with};
use wrapt_config::Loader;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_identity::{CreatePat, CreatedPat, FIXTURE_PEOPLE, SignInMethod, StartSession};
use wrapt_testkit::TestDb;

use crate::market::IndexOpts;
use crate::packages::store;
pub(crate) use crate::packages::{MARKET, Packages, Version};
use crate::plugin;
pub(crate) use crate::plugin::ID;
use crate::target::Target;

pub(crate) const ORIGIN: &str = "http://localhost:5173";
/// The page of the web app.
pub(crate) const PAGE: &str = "<!doctype html><title>Wrapt</title>";
/// The roles of a plugin belong to the whole database server, so these tests take turns.
const TURN: i64 = 0x0043_4f55_4e54;

/// How long something that happens a moment later may take on a busy computer.
const PATIENCE: Duration = Duration::from_secs(90);

pub(crate) struct World {
    shop: Packages,
    pub store: TempDir,
    pub test: TestDb,
    pub(crate) files: Arc<wrapt_files::store::memory::MemoryStore>,
    /// How this server reaches the one it moves to.
    pub(crate) hooks: Option<Arc<MoveHooks>>,
    server: Option<Server>,
    apart: Apart,
    _turn: PgConnection,
}

impl Deref for World {
    type Target = Packages;
    fn deref(&self) -> &Packages {
        &self.shop
    }
}

impl DerefMut for World {
    fn deref_mut(&mut self) -> &mut Packages {
        &mut self.shop
    }
}

/// Does a statement wait because a test holds a row?
pub(crate) const WAITS: &str = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
    WHERE datname = current_database() AND wait_event_type = 'Lock')";

/// The name of a server's connections in the database.
const SERVER: &str = "the server of a test";

/// What a server runs on that ends like one whose computer goes off.
#[derive(Default)]
struct Apart(Option<tokio::runtime::Runtime>);

impl Drop for Apart {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_background();
        }
    }
}

pub(crate) struct Server {
    pub app: Arc<App>,
    stop: CancellationToken,
    done: tokio::task::JoinHandle<Result<(), String>>,
    pub base: String,
    people: [SignedIn; 2],
}

/// A person's session in the browser.
#[derive(Default)]
struct SignedIn {
    cookie: String,
    csrf: String,
}

/// Who makes a request.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Who {
    /// The administrator.
    Maya,
    /// A member.
    Tom,
}

impl Server {
    /// `None` when nobody answers.
    pub(crate) async fn request(
        &self,
        who: Who,
        method: Method,
        path: &str,
        body: &Value,
        key: &str,
    ) -> Option<(u16, Value)> {
        self.request_at(who, method, path, body, key, "*").await
    }

    /// A request about the version `at` of a record.
    pub(crate) async fn request_at(
        &self,
        who: Who,
        method: Method,
        path: &str,
        body: &Value,
        key: &str,
        at: &str,
    ) -> Option<(u16, Value)> {
        assert!(!self.done.is_finished(), "the server stopped");
        let person = &self.people[who as usize];
        let mut request = reqwest::Client::new()
            .request(method.clone(), format!("{}{path}", self.base))
            .header("cookie", &person.cookie);
        if method != Method::GET {
            request = request
                .header("origin", ORIGIN)
                .header("x-csrf-token", &person.csrf)
                .header("idempotency-key", key)
                .header("if-match", at)
                .json(body);
        }
        let answer = request.send().await.ok()?;
        let status = answer.status().as_u16();
        Some((status, answer.json().await.unwrap_or(Value::Null)))
    }

    /// The person's session, as the browser sends it.
    pub(crate) fn cookie(&self, who: Who) -> &str {
        &self.people[who as usize].cookie
    }

    pub(crate) async fn stop(self) {
        self.stop.cancel();
        self.done.await.unwrap().unwrap();
        // The last holder of the pools.
        assert!(Arc::into_inner(self.app).is_some());
    }
}

/// The roles of a real server, and what its setup lets the migrator do.
pub(crate) async fn grant_roles(test: &TestDb) {
    let mut statements = wrapt_app::migrate::platform_grant_statements();
    statements.push(format!(
        "GRANT CREATE ON DATABASE \"{}\" TO harness_migrator; \
         GRANT CREATE ON SCHEMA public TO harness_migrator",
        test.name()
    ));
    // Modules that only the tests of the server itself have.
    statements.push("DROP SCHEMA IF EXISTS fx_widgets, fx_gadgets CASCADE".to_owned());
    for statement in statements {
        sqlx::raw_sql(AssertSqlSafe(statement))
            .execute(test.admin())
            .await
            .unwrap();
    }
}

/// Where the server keeps its plugins. They may come from a marketplace on its own disk.
pub(crate) async fn set_store(test: &TestDb, path: &Path) {
    for (key, value) in [
        ("plugins.allow_local_sources", json!(true)),
        ("plugins.store_dir", json!(path)),
    ] {
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
             VALUES ($1, $2, 1, $3, now())",
        )
        .bind(key)
        .bind(value)
        .bind(json!({"type": "user", "user_id": FIXTURE_PEOPLE[0].id}))
        .execute(test.admin())
        .await
        .unwrap();
    }
}

/// What a server runs on.
#[derive(Clone)]
pub(crate) struct Place {
    pub url: String,
    pub options: PgConnectOptions,
    pub timeout: Duration,
    pub files: Arc<wrapt_files::store::memory::MemoryStore>,
    pub web: Option<PathBuf>,
    /// The version of Wrapt, when it is not the one of this build.
    pub release: Option<&'static str>,
}

impl Place {
    /// A server's application, as a start of the program makes it.
    pub(crate) async fn app(&self, listen: &str, hooks: Option<Arc<MoveHooks>>) -> App {
        let mut env = HashMap::from([
            ("WRAPT__DB__URL".to_owned(), self.url.clone()),
            ("WRAPT__SERVER__LISTEN".to_owned(), listen.to_owned()),
        ]);
        if let Some(web) = &self.web {
            env.insert(
                "WRAPT__WEB__DIR".to_owned(),
                web.to_str().unwrap().to_owned(),
            );
        }
        if let Some(release) = self.release {
            env.insert("WRAPT__RELEASE__VERSION".to_owned(), release.to_owned());
        }
        if let Ok(tools) = std::env::var("WRAPT_TEST_PG_BIN") {
            env.insert("WRAPT__RELOCATION__PG_BIN_DIR".to_owned(), tools);
        }
        let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config");
        let mut config = AppConfig::load(&Loader::new().dir(config).environment(env)).unwrap();
        // The keys of an instance that moved here.
        wrapt_app::relocation::startup::prepare(&mut config)
            .await
            .unwrap();
        // The rights of a real server: its role, not the owner of the database.
        let pool = wrapt_db::Db::pool_options(20, Duration::from_secs(20))
            .after_connect(|conn, _| {
                Box::pin(async move {
                    sqlx::raw_sql("SET SESSION AUTHORIZATION harness_app")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_lazy_with(self.options.clone().application_name(SERVER));
        Box::pin(build_with(
            config,
            ProcessRole::Server,
            Overrides {
                db: Some(wrapt_db::Db::from_pool(pool, self.timeout)),
                files: Some((
                    self.files.clone(),
                    wrapt_files::FilesConfig::new("wrapt-test"),
                )),
                move_hooks: hooks,
                ..Overrides::default()
            },
        ))
        .await
        .unwrap()
    }
}

impl World {
    /// A server with the marketplace, which has nothing in it yet.
    pub(crate) async fn new() -> Self {
        Self::with_hooks(None).await
    }

    pub(crate) async fn with_hooks(hooks: Option<Arc<MoveHooks>>) -> Self {
        let test = TestDb::new().await.expect("a test database");
        let mut turn = PgConnection::connect_with(&test.connect_options().database("postgres"))
            .await
            .unwrap();
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(TURN)
            .execute(&mut turn)
            .await
            .unwrap();
        grant_roles(&test).await;
        let (store, store_path) = store();
        let mut world = Self {
            shop: Packages::new(),
            store,
            test,
            files: Arc::new(wrapt_files::store::memory::MemoryStore::new()),
            hooks,
            server: None,
            apart: Apart::default(),
            _turn: turn,
        };
        set_store(&world.test, &store_path).await;
        world.server = Some(world.serve(true).await);
        world
    }

    /// A web app of one page.
    fn web_app(&self) -> PathBuf {
        let dir = self.packages.path().join("app");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), PAGE).unwrap();
        let policy = json!({"content_security_policy": {"default-src": ["'self'"]}});
        std::fs::write(dir.join("security-headers.json"), policy.to_string()).unwrap();
        dir
    }

    /// What a server of this world runs on.
    fn place(&self) -> Place {
        Place {
            url: self.test.url_with_password(),
            options: self.test.connect_options(),
            timeout: self.test.db().statement_timeout(),
            files: self.files.clone(),
            web: Some(self.web_app()),
            release: None,
        }
    }

    /// The instance moved to `target`: what ran here stops, and this is the new server now.
    pub(crate) async fn arrive(&mut self, target: Target) {
        self.server.take().unwrap().stop().await;
        let (test, store, files) = target.into_parts();
        self.test = test;
        self.store = store;
        self.files = files;
        self.server = Some(self.serve(false).await);
    }

    /// Starts a server, as `wrapt-server serve --with-worker` does.
    pub(crate) async fn serve(&self, first: bool) -> Server {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = free.local_addr().unwrap().to_string();
        drop(free);
        let app = Arc::new(self.place().app(&address, self.hooks.clone()).await);
        if first {
            let cx = wrapt_core::Ctx::system("test", app.platform.clock.clone());
            let db = self.test.db();
            app.jobs
                .sync(db, &cx, wrapt_jobs::Generation(1))
                .await
                .unwrap();
            app.platform.graph.sync_registry(db, &cx).await.unwrap();
            app.platform
                .identity
                .load_fixture_people(&FIXTURE_PEOPLE)
                .await
                .unwrap();
        }
        let stop = CancellationToken::new();
        let done = tokio::spawn({
            let (app, stop) = (app.clone(), stop.clone());
            async move {
                Box::pin(wrapt_app::cli::serve(&app, true, stop))
                    .await
                    .inspect_err(|e| eprintln!("the server stopped: {e:?}"))
            }
        });
        let mut server = Server {
            app,
            stop,
            done,
            base: format!("http://{address}/api/v1"),
            people: Default::default(),
        };
        for who in [Who::Maya, Who::Tom] {
            let platform = &server.app.platform;
            let mut start =
                StartSession::new(FIXTURE_PEOPLE[who as usize].id, SignInMethod::Password);
            // Signed in just now, as privacy work asks for.
            start.auth_time = Some(platform.clock.now());
            let session = match platform.identity.start_session(start).await {
                Ok(session) => session,
                // Wrapt forgot him.
                Err(_) if who == Who::Tom => continue,
                Err(e) => panic!("{e:?}"),
            };
            server.people[who as usize].cookie =
                session.set_cookie.split(';').next().unwrap().to_owned();
            let me = self
                .until("the server answers", async || {
                    let (status, body) = server
                        .request(who, Method::GET, "/bootstrap", &Value::Null, "")
                        .await?;
                    (status == 200).then_some(body)
                })
                .await;
            server.people[who as usize].csrf =
                me["csrf_token"].as_str().expect("a CSRF token").to_owned();
        }
        server
    }

    /// Stops the server and starts it again on the same database and store.
    pub(crate) async fn restart(&mut self) {
        self.server.take().unwrap().stop().await;
        self.server = Some(self.serve(false).await);
    }

    /// Starts the server again so that [`crash`](Self::crash) can end it.
    pub(crate) async fn restart_apart(&mut self) {
        self.server.take().unwrap().stop().await;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let server = {
            let _inside = runtime.enter();
            self.serve(false).await
        };
        self.server = Some(server);
        self.apart = Apart(Some(runtime));
    }

    /// The server ends without a word, whatever it was doing.
    pub(crate) async fn crash(&mut self) {
        self.apart = Apart::default();
        self.server = None;
        // With a process its connections end. A statement that runs goes on in the database.
        let gone = format!(
            "SELECT count(pg_terminate_backend(pid)) = 0 FROM pg_stat_activity \
             WHERE datname = current_database() AND application_name = '{SERVER}' \
               AND state <> 'active'"
        );
        self.until("the connections end", async || {
            self.is(&gone).await.then_some(())
        })
        .await;
    }

    /// The next server starts.
    pub(crate) async fn start(&mut self) {
        assert!(self.server.is_none());
        self.server = Some(self.serve(false).await);
    }

    /// Stops the server and does `work` with the application of a command on the same computer.
    pub(crate) async fn command(&mut self, work: impl AsyncFnOnce(&App)) {
        work(&self.stop().await.app("127.0.0.1:0", None).await).await;
        self.start().await;
    }

    /// Stops the server, and gives what commands on the same computer run on.
    pub(crate) async fn stop(&mut self) -> Place {
        self.server.take().unwrap().stop().await;
        self.place()
    }

    /// Stops the server and lets `next` take its place.
    pub(crate) async fn hand_over_to(&mut self, next: Server) {
        self.server.take().unwrap().stop().await;
        self.server = Some(next);
    }

    /// The address of `path` outside the REST routes.
    pub(crate) fn url(&self, path: &str) -> String {
        let base = &self.server.as_ref().unwrap().base;
        format!("{}{path}", base.trim_end_matches("/api/v1"))
    }

    pub(crate) fn server(&self) -> &Server {
        self.server.as_ref().unwrap()
    }

    pub(crate) fn app(&self) -> &App {
        &self.server.as_ref().unwrap().app
    }

    /// A request as the administrator.
    pub(crate) async fn call(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        self.call_as(Who::Maya, method, path, body).await
    }

    pub(crate) async fn call_as(
        &self,
        who: Who,
        method: Method,
        path: &str,
        body: Value,
    ) -> (u16, Value) {
        let key = uuid::Uuid::now_v7().to_string();
        self.call_with_key(who, method, path, body, &key).await
    }

    pub(crate) async fn call_with_key(
        &self,
        who: Who,
        method: Method,
        path: &str,
        body: Value,
        key: &str,
    ) -> (u16, Value) {
        let server = self.server.as_ref().unwrap();
        server
            .request(who, method, path, &body, key)
            .await
            .expect("the server answers")
    }

    pub(crate) async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call(Method::GET, path, Value::Null).await;
        assert_eq!(status, 200, "GET {path}: {body}");
        body
    }

    pub(crate) async fn post(&self, path: &str, body: Value) -> Value {
        let (status, answer) = self.call(Method::POST, path, body).await;
        assert!(
            (200..300).contains(&status),
            "POST {path}: {status} {answer}\n{}",
            self.log()
        );
        answer
    }

    /// Asks Wrapt to forget Tom, and does not wait for it.
    pub(crate) async fn forget_tom(&self) {
        let tom = &FIXTURE_PEOPLE[1];
        let request = json!({
            "request_type": "erasure", "erase_mode": "pseudonymize", "subject_kind": "staff",
            "identifiers": {"user_ids": [tom.id], "emails": [tom.email]},
        });
        let request = self.post("/admin/privacy/requests", request).await;
        let request = request["id"].as_str().unwrap();
        let verify = format!("/admin/privacy/requests/{request}:verify");
        self.post(&verify, json!({})).await;
    }

    /// Waits for something that happens a moment later.
    pub(crate) async fn until<T>(&self, what: &str, look: impl AsyncFn() -> Option<T>) -> T {
        let started = std::time::Instant::now();
        loop {
            if let Some(found) = look().await {
                return found;
            }
            if started.elapsed() > PATIENCE {
                panic!("not in time: {what}. The plugin's log:\n{}", self.log());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    // ------------------------------------------------------------ agents

    /// The administrator, who has just signed in.
    pub(crate) fn maya(&self) -> wrapt_core::Ctx {
        let clock = self.app().platform.clock.clone();
        let maya = FIXTURE_PEOPLE[0].id;
        let principal =
            Principal::new(maya, Role::Admin, PrincipalKind::Session).with_auth_time(clock.now());
        let actor = wrapt_core::Actor::User { user_id: maya };
        wrapt_core::Ctx::builder(actor, principal, clock)
            .build()
            .unwrap()
    }

    /// A new token of the administrator, with the usual scopes unless `scopes` names others.
    pub(crate) async fn token(&self, scopes: Option<&[&str]>) -> CreatedPat {
        let platform = &self.app().platform;
        let cx = self.maya();
        let new = CreatePat {
            name: "agent".to_owned(),
            scopes: scopes.map(|names| names.iter().map(|s| s.parse().unwrap()).collect()),
            expires_in_days: None,
        };
        platform.identity.tokens().create(&cx, new).await.unwrap()
    }

    /// Calls the agent tool `name` without arguments, as a person's agent does.
    pub(crate) async fn tool(&self, token: &CreatedPat, name: &str) -> Value {
        let params = json!({
            "name": name,
            "arguments": {},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {}
            },
        });
        reqwest::Client::new()
            .post(self.url("/mcp"))
            .bearer_auth(&token.token)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", "tools/call")
            .header("mcp-name", name)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// Adds entries to the index, signs it and lets the server read it again.
    pub(crate) async fn publish(&mut self, versions: &[Version<'_>]) {
        for version in versions {
            let entry = self.pack(version);
            self.entries.push(entry);
        }
        self.publish_index(&IndexOpts::signed(MARKET, &self.market.key));
        self.read_index().await;
    }

    /// Replaces what the index says.
    pub(crate) async fn publish_entries(&mut self, entries: Vec<Value>) {
        self.entries = entries;
        self.publish_index(&IndexOpts::signed(MARKET, &self.market.key));
        self.read_index().await;
    }

    async fn read_index(&self) {
        let known = self.get("/marketplaces").await;
        let known = known.to_string().contains(MARKET);
        if known {
            self.post(&format!("/marketplaces/{MARKET}:refresh"), json!({}))
                .await;
        } else {
            self.post(
                "/marketplaces",
                json!({
                    "url": self.market.market_url(),
                    "approved_fingerprints": [self.market.key.fingerprint],
                }),
            )
            .await;
            if plugin::FIRST_PARTY {
                self.trusts("first-party").await;
                self.post(&format!("/marketplaces/{MARKET}:refresh"), json!({}))
                    .await;
            }
        }
    }

    /// What the server thinks of the marketplace. Only a release of Wrapt itself can bring one that
    /// may have our own plugins.
    pub(crate) async fn trusts(&self, trust: &str) {
        sqlx::query("UPDATE plugins.marketplace SET trust = $2 WHERE id = $1")
            .bind(MARKET)
            .bind(trust)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    // ------------------------------------------------------------ the plugin

    pub(crate) async fn plan(&self, version: &str) -> (u16, Value) {
        self.plan_of(self.id, version).await
    }

    async fn plan_of(&self, id: &str, version: &str) -> (u16, Value) {
        self.call(
            Method::POST,
            "/plugins:plan",
            json!({"marketplace": MARKET, "id": id, "version": version}),
        )
        .await
    }

    /// Installs a version with what its plan asks for approved.
    pub(crate) async fn install(&self, version: &str) -> (u16, Value) {
        self.install_of(self.id, version).await
    }

    pub(crate) async fn install_of(&self, id: &str, version: &str) -> (u16, Value) {
        let (status, plan) = self.plan_of(id, version).await;
        assert_eq!(status, 200, "{plan}");
        self.call(
            Method::POST,
            "/plugins:install",
            json!({
                "marketplace": MARKET, "id": id, "version": version,
                "approve": plan["plan_digest"],
            }),
        )
        .await
    }

    /// Installs the plugin as it is in the repository.
    pub(crate) async fn with_plugin() -> Self {
        Self::with_plugin_and(None).await
    }

    pub(crate) async fn with_plugin_and(hooks: Option<Arc<MoveHooks>>) -> Self {
        let mut world = Self::with_hooks(hooks).await;
        world.publish(&[Version::default()]).await;
        let (status, body) = world.install(plugin::VERSION).await;
        assert_eq!(status, 200, "{body}\n{}", world.log());
        world
    }

    pub(crate) async fn update(&self, version: &str) -> (u16, Value) {
        let (status, plan) = self.plan(version).await;
        assert_eq!(status, 200, "{plan}");
        self.call(
            Method::POST,
            &format!("/plugins/{}:upgrade", self.id),
            json!({"version": version, "approve": plan["plan_digest"]}),
        )
        .await
    }

    pub(crate) async fn plugin(&self) -> Value {
        self.get(&format!("/plugins/{}", self.id)).await
    }

    /// Waits until the program runs again and gives its process id. Just after a crash the server
    /// may not know of it yet, so there must be a process too.
    pub(crate) async fn running(&self) -> u32 {
        self.until("the program runs", async || {
            let plugin = self.plugin().await;
            (plugin["program"]["state"] == "running").then(|| self.pid())?
        })
        .await
    }

    /// The process id of the plugin's program.
    pub(crate) fn pid(&self) -> Option<u32> {
        let pids = self.pids();
        assert!(pids.len() < 2, "more than one program: {pids:?}");
        pids.first().copied()
    }

    /// Every program of the plugin that this test's servers started.
    pub(crate) fn pids(&self) -> Vec<u32> {
        let mine = std::process::id().to_string();
        let out = std::process::Command::new("pgrep")
            .args(["-P", &mine, "-f", plugin::PROGRAM])
            .output()
            .unwrap();
        let out = String::from_utf8(out.stdout).unwrap();
        out.lines().map(|line| line.parse().unwrap()).collect()
    }

    /// Ends the program without a word, as a crash does.
    pub(crate) fn kill(&self) -> u32 {
        let pid = self.pid().expect("a running program");
        let done = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status()
            .unwrap();
        assert!(done.success());
        pid
    }

    /// Lets the lease of what the ended program was working on run out. A real one takes two
    /// minutes.
    pub(crate) async fn leases_run_out(&self) {
        sqlx::query(
            "UPDATE jobs.job SET lease_until = now() - interval '1 second' \
             WHERE state = 'running' AND starts_with(kind, $1 || '.')",
        )
        .bind(ID)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// Whether `sql` gives true.
    pub(crate) async fn is(&self, sql: &str) -> bool {
        self.one(sql).await
    }

    pub(crate) fn log(&self) -> String {
        std::fs::read_to_string(
            self.store
                .path()
                .join("programs")
                .join(self.id)
                .join("program.log"),
        )
        .unwrap_or_default()
    }

    /// The names of the archives the store keeps of the plugin.
    pub(crate) fn archives(&self) -> Vec<String> {
        let folder = self.store.path().join("programs").join(self.id);
        let names = std::fs::read_dir(folder).unwrap();
        let mut names: Vec<String> = names
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".zip"))
            .collect();
        names.sort();
        names
    }
    /// One value from the database, as its owner.
    pub(crate) async fn one<T>(&self, sql: &str) -> T
    where
        T: Send + Unpin + 'static,
        (T,): for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
    {
        sqlx::query_scalar(AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }
}

/// A project and its event, as the projects service writes them. While projects are not kept
/// apart the service itself makes only one.
pub(crate) async fn new_project(world: &World, n: u32) -> Uuid {
    let id = Uuid::now_v7();
    project(world, n, id).await;
    announce(world, n, id).await;
    id
}

/// A project without its event.
pub(crate) async fn project(world: &World, n: u32, id: Uuid) {
    sqlx::query(
        "INSERT INTO projects.project (id, slug, name, currency) VALUES ($1, $2, $2, 'EUR')",
    )
    .bind(id)
    .bind(format!("project-{n}"))
    .execute(world.test.admin())
    .await
    .unwrap();
}

/// The event of a project.
pub(crate) async fn announce(world: &World, n: u32, id: Uuid) {
    let cx = wrapt_core::Ctx::system("test", world.app().platform.clock.clone());
    let mut tx = wrapt_db::Tx::begin(
        &world.app().platform.db,
        wrapt_db::Schema::new("projects"),
        &cx,
    )
    .await
    .unwrap();
    let slug = format!("project-{n}");
    let subject = wrapt_events::Subject {
        reference: format!("projects:{id}").parse().unwrap(),
        id,
        version: None,
    };
    let event = wrapt_events::EventDraft::new(
        "projects.project.created",
        subject,
        &json!({"project_id": id, "slug": slug, "currency": "EUR"}),
        wrapt_events::AclSnapshot::org(),
    )
    .unwrap();
    world
        .app()
        .platform
        .events
        .emit(&mut tx, event)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}
