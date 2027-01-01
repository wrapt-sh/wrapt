//! Shared test support: a `TestDb`-backed [`App`] and the adapters that register the fixture
//! modules the way `src/modules/<m>.rs` registers real ones (plan D4): through plain
//! registration items, with no dependency from a fixture crate on `wrapt-app`.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod admin;
#[cfg(feature = "bundled-plugins")]
pub mod analytics_world;
pub mod build;
pub mod clock;
pub mod integrations;
pub mod login;
pub mod mcp;
pub mod people;
pub mod privacy;
#[cfg(feature = "bundled-plugins")]
pub mod r2_shape;
pub mod realtime;
pub mod search;
pub mod settings;
#[cfg(feature = "bundled-plugins")]
pub mod sources;
pub mod spec;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

use schemars::JsonSchema;
use serde::Serialize;
use sqlx::{AssertSqlSafe, Executor};
use wrapt_app::config::AppConfig;
use wrapt_app::{App, AppBuilder, OfficialMarketplace, Overrides, ProcessRole, build_with};
use wrapt_config::Loader;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::refs::{Prefix, keyseq};
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_core::{Actor, Ctx};
use wrapt_db::Schema;
use wrapt_events::{Emitter, EventSpec, ModuleEvents};
use wrapt_graph::{ChildSpec, LinkKindSpec, ModuleGraph, NamespaceSpec, PrefixSpec};
use wrapt_http::ratelimit::RateQuota;
use wrapt_identity::FIXTURE_PEOPLE;
use wrapt_testkit::{TestDb, manual_clock};

/// The official marketplaces of the servers that install a plugin of ours, by their database.
pub static OFFICIAL: Mutex<BTreeMap<String, OfficialMarketplace>> = Mutex::new(BTreeMap::new());

fn official(test: &TestDb) -> Option<OfficialMarketplace> {
    OFFICIAL.lock().unwrap().get(test.name()).cloned()
}

pub const WIDGETS: Schema = Schema::new("fx_widgets");
pub const GADGETS: Schema = Schema::new("fx_gadgets");
pub const WG: Prefix = Prefix::new("WG");
pub const GD: Prefix = Prefix::new("GD");

/// The fixture admin (`fixtures/people.json`, first person).
pub const MAYA: UserId = UserId::from_uuid(uuid::Uuid::from_u128(
    0x0192_f000_0000_7000_8000_0000_0000_d001,
));
/// The fixture member (`fixtures/people.json`, second person).
pub const TOM: UserId = UserId::from_uuid(uuid::Uuid::from_u128(
    0x0192_f000_0000_7000_8000_0000_0000_d002,
));

/// The repository's `config/` directory.
pub fn repo_config() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config")
}

/// The development configuration of the repository against `test`'s database. `settings` are
/// `WRAPT__...` overrides. Search and analytics answer 5 requests a second for one person, which a
/// test reaches on a fast machine, so the limit is out of the way: a test of the limit sets its own.
pub fn config(test: &TestDb, settings: &[(&str, &str)]) -> AppConfig {
    let mut env: HashMap<String, String> = HashMap::new();
    env.insert("WRAPT__DB__URL".to_owned(), test.url_with_password());
    // A plugin runs these tests too, and its package asks for the release that supports it. A
    // server that is no release counts as the version in `Cargo.toml`, which is older.
    if env!("CARGO_PKG_NAME").starts_with("wrapt-plugin-") {
        env.insert("WRAPT__RELEASE__VERSION".to_owned(), "0.2.0".to_owned());
    }
    for (k, v) in settings {
        env.insert((*k).to_owned(), (*v).to_owned());
    }
    let mut config = AppConfig::load(&Loader::new().dir(repo_config()).environment(env)).unwrap();
    config.http.rate_limits.expensive = RateQuota::new(1000, 1, 1000);
    config
}

/// A configuration whose development file lists `bootstrap_admins`.
pub fn config_with_bootstrap_admins(test: &TestDb, admins: &[&str]) -> AppConfig {
    let dir = tempfile::tempdir().unwrap();
    let default = std::fs::read_to_string(repo_config().join("default.toml")).unwrap();
    std::fs::write(dir.path().join("default.toml"), default).unwrap();
    let development = std::fs::read_to_string(repo_config().join("development.toml")).unwrap();
    let list = admins
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let development = development.replace(
        "bootstrap_admins = [\"maya@wrapt.example\"]",
        &format!("bootstrap_admins = [{list}]"),
    );
    std::fs::write(dir.path().join("development.toml"), development).unwrap();
    let env: HashMap<String, String> =
        HashMap::from([("WRAPT__DB__URL".to_owned(), test.url_with_password())]);
    AppConfig::load(&Loader::new().dir(dir.path()).environment(env)).unwrap()
}

/// A fresh temporary configuration directory holding copies of the repository's configuration
/// files named in `files` (`default`, `development`, `selfhost`), so a test never writes into the
/// repository's `config/`.
pub fn temp_config_dir(files: &[&str]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in files {
        let file = format!("{name}.toml");
        std::fs::copy(repo_config().join(&file), dir.path().join(&file)).unwrap();
    }
    dir
}

/// Loads the configuration in `dir` with `WRAPT__DB__URL` set to `db_url` and `settings` as
/// `WRAPT__...` (or `WRAPT_ENV`) overrides. Loading does not connect to the database.
pub fn config_from_dir(dir: &Path, db_url: &str, settings: &[(&str, &str)]) -> AppConfig {
    let mut env: HashMap<String, String> = HashMap::new();
    env.insert("WRAPT__DB__URL".to_owned(), db_url.to_owned());
    for (k, v) in settings {
        env.insert((*k).to_owned(), (*v).to_owned());
    }
    AppConfig::load(&Loader::new().dir(dir).environment(env)).unwrap()
}

/// A built app on its own migrated database.
pub struct TestApp {
    pub test: TestDb,
    pub app: App,
    pub clock: Arc<ManualClock>,
}

pub type Adapter = wrapt_app::Registration;

/// The application pool the composed app uses: the test database's own pool has four connections,
/// which a worker running every consumer, the publisher, the scheduler and the HTTP handlers
/// (and the search indexer, which holds a connection while its provider reads through another)
/// can exhaust under load. A real process has 20 to 30.
pub async fn app_pool(test: &TestDb) -> wrapt_db::Db {
    let pool = wrapt_db::Db::pool_options(12, std::time::Duration::from_secs(10))
        .connect_with(test.connect_options())
        .await
        .unwrap();
    wrapt_db::Db::from_pool(pool, test.db().statement_timeout())
}

/// The app once it has compared the contacts' copies with the Directory, as a process does right
/// after its start. A database the test left without its schema has nothing to compare.
async fn compared(t: TestApp) -> TestApp {
    #[cfg(feature = "bundled-plugins")]
    let _ = wrapt_app::modules::directory::openers::compare(&t.app.platform).await;
    t
}

/// Builds the app for `role` on `test` with the extra registrations.
pub async fn build_on(
    test: TestDb,
    config: AppConfig,
    role: ProcessRole,
    extra: Vec<Adapter>,
) -> TestApp {
    let db = app_pool(&test).await;
    // `config` is held by `build_on` and again by the nested future; box the nested one so a
    // growing `AppConfig` is not counted twice in every fixture that awaits `build_on`.
    Box::pin(build_on_with_db(test, config, role, extra, db)).await
}

/// As [`build_on`], with a pool sized for the process topology under test.
pub async fn build_on_with_db(
    test: TestDb,
    config: AppConfig,
    role: ProcessRole,
    extra: Vec<Adapter>,
    db: wrapt_db::Db,
) -> TestApp {
    build_on_with_db_and_join_port(test, config, role, extra, db, None).await
}

/// As [`build_on_with_db`], with the join port of laptop servers (OV4d2) set to `join_port`
/// instead of the pairing port: a test runs the machine end on an ephemeral loopback port.
pub async fn build_on_with_db_and_join_port(
    test: TestDb,
    config: AppConfig,
    role: ProcessRole,
    extra: Vec<Adapter>,
    db: wrapt_db::Db,
    join_port: Option<u16>,
) -> TestApp {
    let clock = manual_clock();
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    // Configuration growth must not inline the whole composition future into every fixture.
    let app = Box::pin(build_with(
        config,
        role,
        Overrides {
            db: Some(db),
            ddl: None,
            clock: Some(dyn_clock),
            extra,
            pairing_join_port: join_port,
            official_marketplace: official(&test),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    Box::pin(compared(TestApp { test, app, clock })).await
}

/// As [`build_on_with_db`], with an in-memory object store (`hns-test` bucket) so Files is
/// available (the Meetings plugin purge deletes objects through it).
pub async fn build_on_with_db_and_memory_files(
    test: TestDb,
    config: AppConfig,
    role: ProcessRole,
    extra: Vec<Adapter>,
    db: wrapt_db::Db,
) -> TestApp {
    let store = Arc::new(wrapt_files::store::memory::MemoryStore::new());
    build_on_with_db_and_store(test, config, role, extra, db, store).await
}

/// As [`build_on_with_db_and_memory_files`], on a store the test keeps a handle to (it PUTs the
/// bytes to the presigned `memory://` URLs).
pub async fn build_on_with_db_and_store(
    test: TestDb,
    config: AppConfig,
    role: ProcessRole,
    extra: Vec<Adapter>,
    db: wrapt_db::Db,
    store: Arc<wrapt_files::store::memory::MemoryStore>,
) -> TestApp {
    let clock = manual_clock();
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let app = Box::pin(build_with(
        config,
        role,
        Overrides {
            db: Some(db),
            ddl: None,
            clock: Some(dyn_clock),
            files: Some((store, wrapt_files::FilesConfig::new("hns-test"))),
            extra,
            official_marketplace: official(&test),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    Box::pin(compared(TestApp { test, app, clock })).await
}

/// Builds the server-role app on `test` with the files store and configuration injected. The
/// app runs on the **system clock**: presigned URLs are signed at the app's time and a real
/// store refuses a signature dated in the past (`t.clock` stays a manual clock for the helpers
/// that need one).
pub async fn build_with_files(
    test: TestDb,
    config: AppConfig,
    files: Option<(Arc<dyn wrapt_files::ObjectStore>, wrapt_files::FilesConfig)>,
) -> TestApp {
    let clock = manual_clock();
    let app = Box::pin(build_with(
        config,
        ProcessRole::Server,
        Overrides {
            // The same 12-connection pool as `build_on`: with the worker serving, the LISTEN
            // connections (realtime, jobs, settings) stay checked out of the 4-connection test pool.
            db: Some(app_pool(&test).await),
            files,
            official_marketplace: official(&test),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    Box::pin(compared(TestApp { test, app, clock })).await
}

/// Rebuilds the server app on `t`'s database, once the service accounts it must list exist (the
/// console fixture's pattern): `adjust` edits the configuration (`[sandbox] egress_accounts`,
/// `[console] gateway_accounts`) before the build. The former app is dropped; its database, clock
/// and rows stay.
pub async fn rebuild_with(
    t: TestApp,
    settings: &[(&str, &str)],
    extra: Vec<Adapter>,
    adjust: impl FnOnce(&mut AppConfig),
) -> TestApp {
    let TestApp { test, app, clock } = t;
    drop(app);
    let mut cfg = config(&test, settings);
    adjust(&mut cfg);
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let app = Box::pin(build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(app_pool(&test).await),
            clock: Some(dyn_clock),
            extra,
            official_marketplace: official(&test),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    Box::pin(compared(TestApp { test, app, clock })).await
}

/// A server-role app on a fresh database with the development configuration, the fixture
/// modules in `extra`, and the grants `wrapt-server migrate` would add.
pub async fn app_with(extra: Vec<Adapter>) -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let config = config(&test, &[]);
    build_on(test, config, ProcessRole::Server, extra).await
}

/// As [`app_with`] without extra registrations, before the app has compared the contacts' copies
/// with the Directory.
#[allow(dead_code)]
pub async fn app_not_compared() -> TestApp {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let clock = manual_clock();
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let overrides = Overrides {
        db: Some(app_pool(&test).await),
        clock: Some(dyn_clock),
        ..Overrides::default()
    };
    let app = Box::pin(build_with(
        config(&test, &[]),
        ProcessRole::Server,
        overrides,
    ))
    .await
    .unwrap();
    TestApp { test, app, clock }
}

/// Issues the platform-role grants of `wrapt_app::migrate` on the test database, as the
/// superuser (the test template is migrated by `run_all`, not by `wrapt-server migrate`).
pub async fn grant_platform_roles(test: &TestDb) {
    for statement in wrapt_app::migrate::platform_grant_statements() {
        sqlx::raw_sql(AssertSqlSafe(statement))
            .execute(test.admin())
            .await
            .unwrap();
    }
}

/// Creates the key sequences of the fixture prefixes and grants their usage, as
/// `cargo xtask new-prefix` would write them, as `harness_migrator`.
pub async fn create_fixture_sequences(test: &TestDb) {
    let mut conn = test.admin().acquire().await.unwrap();
    let mut statements = vec![
        "BEGIN".to_owned(),
        "SET LOCAL ROLE harness_migrator".to_owned(),
    ];
    for (prefix, role) in [(WG, "harness_fx_widgets"), (GD, "harness_fx_gadgets")] {
        statements.push(keyseq::create_sequence_sql(prefix));
        statements.push(keyseq::grant_usage_sql(prefix, role).unwrap());
    }
    statements.push("COMMIT".to_owned());
    for s in statements {
        (&mut *conn).execute(AssertSqlSafe(s)).await.unwrap();
    }
}

/// An adapter in the shape of `src/modules/<m>.rs`.
pub fn widgets() -> Adapter {
    Box::new(register_widgets)
}

pub fn gadgets() -> Adapter {
    Box::new(register_gadgets)
}

// ---------------------------------------------------------------- the fixture "module items"
// What a real module crate would export; kept here because the fixture crates only own their
// migrations and queries.

pub fn widgets_graph() -> ModuleGraph {
    ModuleGraph {
        schema: WIDGETS,
        module: "widgets",
        prefixes: &[PrefixSpec {
            prefix: WG,
            module: "widgets",
            entity_type: "widget",
            children: &[ChildSpec {
                kind: "part",
                route: "/widgets/{key}/parts/{number}",
            }],
            autodetect: true,
            route: "/widgets/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[LinkKindSpec {
            kind: "fx_blocks",
            label: "blocks",
            inverse_label: "blocked by",
            symmetric: false,
            allowed_from: Some(&["WG"]),
            allowed_to: Some(&["WG"]),
        }],
    }
}

pub fn gadgets_graph() -> ModuleGraph {
    ModuleGraph {
        schema: GADGETS,
        module: "gadgets",
        prefixes: &[PrefixSpec {
            prefix: GD,
            module: "gadgets",
            entity_type: "gadget",
            children: &[],
            autodetect: false,
            route: "/gadgets/{key}",
            previous_owner: None,
        }],
        namespaces: &[NamespaceSpec {
            namespace: "gx",
            entity_type: "gadget_account",
            route: "/gadgets/accounts/{id}",
        }],
        link_kinds: &[],
    }
}

#[derive(Serialize, JsonSchema)]
pub struct WidgetCreated {
    pub title: String,
}

#[derive(Serialize, JsonSchema)]
pub struct GadgetUpdated {
    pub title: String,
}

pub const WIDGET_CREATED: &str = "widgets.widget.created";
pub const GADGET_UPDATED: &str = "gadgets.gadget.updated";

pub fn widgets_events() -> ModuleEvents {
    ModuleEvents {
        schema: WIDGETS,
        module: "widgets",
        emitter: Emitter::Module,
        events: vec![EventSpec::new(WIDGET_CREATED).version::<WidgetCreated>(1)],
        describer: None,
    }
}

pub fn gadgets_events() -> ModuleEvents {
    ModuleEvents {
        schema: GADGETS,
        module: "gadgets",
        emitter: Emitter::Module,
        events: vec![EventSpec::new(GADGET_UPDATED).version::<GadgetUpdated>(1)],
        describer: None,
    }
}

// ---------------------------------------------------------------- the adapters

/// A registry source that lists no rows: the fixtures keep their entities out of the consistency
/// job, but the build requires a source for every module that registers prefixes (plan D9).
pub struct EmptySource(pub &'static str);

impl wrapt_graph::RegistrySource for EmptySource {
    fn module(&self) -> &str {
        self.0
    }

    fn registry_rows(
        &self,
        _since: Option<Timestamp>,
    ) -> futures_core::stream::BoxStream<'_, Result<wrapt_graph::EntityMeta, wrapt_graph::GraphError>>
    {
        Box::pin(futures_util::stream::empty())
    }
}

pub fn register_widgets(app: &mut AppBuilder) {
    app.module("widgets", WIDGETS)
        .migrations(wrapt_fixture_widgets::migrator_spec())
        .graph(widgets_graph())
        .events(widgets_events())
        .registry_source(Arc::new(EmptySource("widgets")));
}

pub fn register_gadgets(app: &mut AppBuilder) {
    app.module("gadgets", GADGETS)
        .migrations(wrapt_fixture_gadgets::migrator_spec())
        .graph(gadgets_graph())
        .events(gadgets_events())
        .registry_source(Arc::new(EmptySource("gadgets")));
}

// ---------------------------------------------------------------- contexts

/// A session context for `user` whose sign-in is `age_secs` old at the app clock.
pub fn session_cx(t: &TestApp, user: UserId, role: Role, age_secs: i64) -> Ctx {
    let at = Timestamp::from_jiff(
        t.clock
            .now()
            .as_jiff()
            .checked_sub(jiff::SignedDuration::from_secs(age_secs))
            .unwrap(),
    );
    let principal = Principal::new(user, role, PrincipalKind::Session).with_auth_time(at);
    let clock: Arc<dyn Clock> = t.clock.clone();
    Ctx::builder(Actor::User { user_id: user }, principal, clock)
        .build()
        .unwrap()
}

/// A pooled Claude account of the instance: a bucket with a live, fictional credential and no
/// pooling acceptance. OS5b-1 refuses a Claude Code thread to a person with no account at all; with
/// this one a thread is created and queues (`pooled_acceptance_required`), as threads did before
/// for want of a seat. The credential is never opened, so its bytes are placeholders.
#[allow(dead_code)]
pub async fn claude_account(t: &TestApp) {
    // Once per database: a second call finds the bucket and adds nothing.
    sqlx::query(
        "WITH b AS (
             INSERT INTO threads.capacity_bucket (id, label, provider, sharing, created_by)
             SELECT $1, 'fictional-claude-pool', 'anthropic', 'pooled',
                    (SELECT id FROM identity.\"user\" ORDER BY created_at LIMIT 1)
             WHERE NOT EXISTS (SELECT 1 FROM threads.capacity_bucket
                               WHERE label = 'fictional-claude-pool')
             RETURNING id, created_by)
         INSERT INTO threads.pool_credential
             (id, bucket_id, credential_type, ciphertext, nonce, key_id, fingerprint, created_by)
         SELECT $2, b.id, 'claude_oauth_token', '\\x00', '\\x00', 'fictional', 'none', b.created_by
         FROM b",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(uuid::Uuid::now_v7())
    .execute(t.test.admin())
    .await
    .unwrap();
}

/// Takes [`claude_account`] away again, for a test whose checks count sealed credentials (the
/// move's key check): no lease ever held it, since pooling was never accepted.
#[allow(dead_code)]
pub async fn remove_claude_account(t: &TestApp) {
    for sql in [
        "DELETE FROM threads.pool_credential WHERE bucket_id IN
             (SELECT id FROM threads.capacity_bucket WHERE label = 'fictional-claude-pool')",
        "DELETE FROM threads.capacity_bucket WHERE label = 'fictional-claude-pool'",
    ] {
        sqlx::query(sql).execute(t.test.admin()).await.unwrap();
    }
}

/// Writes the queue rows the startup reconcile (`wrapt migrate`) writes. Seeds that enqueue
/// jobs (the shell's email consumer, the CRM signal deliveries) need them.
#[allow(dead_code)]
pub async fn sync_jobs(t: &TestApp) {
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
}

/// Loads the fixture people (Maya the admin, Tom the member) with their passwords.
pub async fn load_fixture_people(t: &TestApp) {
    t.app
        .platform
        .identity
        .load_fixture_people(&FIXTURE_PEOPLE)
        .await
        .unwrap();
}

/// Gates `user` again, the way an invite redemption leaves a member or admin (ADR-0109):
/// clears `onboarded_at` and drops the cached credentials, so the next request sees a pending
/// person. Dev-seeded users are created onboarded; this is the one way tests make a pending one.
#[allow(dead_code)]
pub async fn pending_user(t: &TestApp, user: UserId) {
    sqlx::query("UPDATE identity.\"user\" SET onboarded_at = NULL WHERE id = $1")
        .bind(user.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.identity.evict_cached_user(user);
}

/// Sets the instance policy of a first-run step straight in the table (OS6e). A fresh database
/// has every step `optional`; tests of the required gate set `google` and `granola` first.
#[allow(dead_code)]
pub async fn set_step_policy(t: &TestApp, step: &str, policy: &str) {
    sqlx::query(
        "INSERT INTO shell.onboarding_step_policy (step_id, policy, updated_at) \
         VALUES ($1, $2, now()) \
         ON CONFLICT (step_id) DO UPDATE SET policy = EXCLUDED.policy, updated_at = now()",
    )
    .bind(step)
    .bind(policy)
    .execute(t.test.admin())
    .await
    .unwrap();
}

/// An instance whose admin requires Google and Granola.
#[allow(dead_code)]
pub async fn require_google_and_granola(t: &TestApp) {
    set_step_policy(t, "google", "required").await;
    set_step_policy(t, "granola", "required").await;
}

// ---------------------------------------------------------------- HTTP

use std::net::SocketAddr;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, header};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tower::ServiceExt as _;
use wrapt_app::http::{HttpOptions, Readiness};
use wrapt_core::auth::{Authenticated, Authenticator, Credentials, Listener};
use wrapt_http::HttpApp;

/// The origin the development configuration serves the SPA from.
pub const APP_ORIGIN: &str = "http://localhost:5173";

/// The assembled HTTP app of `t`, with the startup checks marked as passed.
pub fn http_app(t: &TestApp) -> HttpApp {
    let (app, _) = http_app_with_readiness(t, true);
    app
}

/// The assembled HTTP app and the readiness flag it reads; `ready` is the flag's initial value.
pub fn http_app_with_readiness(t: &TestApp, ready: bool) -> (HttpApp, Readiness) {
    register_sign_in_identity(t);
    let readiness = Readiness::new();
    if ready {
        readiness.set_ready();
    }
    let app = wrapt_app::http::app(
        &t.app,
        HttpOptions {
            readiness: readiness.clone(),
            ..HttpOptions::default()
        },
    )
    .unwrap();
    (app, readiness)
}

/// The assembled HTTP app of `t` with the routers of its server extensions merged, and their
/// tasks (not started: run them with [`wrapt_app::supervise::supervise`]).
pub fn http_app_with_extensions(t: &TestApp) -> (HttpApp, Vec<wrapt_app::supervise::Task>) {
    register_sign_in_identity(t);
    let readiness = Readiness::new();
    readiness.set_ready();
    let (mut routers, mut tasks) = (Vec::new(), Vec::new());
    for extension in t.app.server_extensions() {
        routers.push(extension.router);
        tasks.extend(extension.tasks);
    }
    let app = wrapt_app::http::app_with_extensions(
        &t.app,
        HttpOptions {
            readiness,
            ..HttpOptions::default()
        },
        routers,
    )
    .unwrap();
    (app, tasks)
}

/// Sends `req` through `app` in process; a client address is attached when `ip` is given.
pub async fn send(app: &HttpApp, mut req: Request<Body>, ip: Option<&str>) -> Response<Body> {
    if let Some(ip) = ip {
        let addr: SocketAddr = format!("{ip}:50000").parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(addr));
    }
    app.clone().oneshot(req).await.unwrap()
}

pub async fn body_text(res: Response<Body>) -> String {
    let bytes = http_body_util::BodyExt::collect(res.into_body())
        .await
        .unwrap()
        .to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}

pub async fn body_json(res: Response<Body>) -> Value {
    let text = body_text(res).await;
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

pub fn header_of<'a>(res: &'a Response<Body>, name: &str) -> &'a str {
    res.headers()
        .get(name)
        .unwrap_or_else(|| panic!("no {name} header"))
        .to_str()
        .unwrap()
}

/// `GET path`.
pub fn get(path: &str) -> Request<Body> {
    Request::builder().uri(path).body(Body::empty()).unwrap()
}

/// `GET path` with the session cookie `cookie` (`name=value`).
pub fn get_with(path: &str, cookie: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header(header::COOKIE, cookie)
        .body(Body::empty())
        .unwrap()
}

/// The password sign-in post of a fixture person, from the SPA's origin.
pub fn password_sign_in(email: &str, password: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/auth/password/sign-in")
        .header(header::ORIGIN, APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            serde_json::json!({"email": email, "password": password}).to_string(),
        ))
        .unwrap()
}

/// The `name=value` pair of the session cookie a sign-in response sets.
pub fn session_cookie(res: &Response<Body>) -> String {
    let set = res
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|v| v.to_str().unwrap().to_owned())
        .find(|c| c.starts_with("wrapt_session=") || c.starts_with("__Host-wrapt_session="))
        .expect("a session cookie");
    set.split(';').next().unwrap().to_owned()
}

thread_local! {
    /// The identity of the app most recently turned into an `HttpApp` on this test's thread, and
    /// whether the fixture people are already loaded into it. `sign_in` loads them on first use,
    /// as the removed development sign-in seeded its users lazily.
    static SIGN_IN_IDENTITY: std::cell::RefCell<Option<(wrapt_identity::Identity, bool)>> =
        const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// The clock of that app, for the `auth_time` of a session `sign_in` starts in process.
    static SIGN_IN_CLOCK: std::cell::RefCell<Option<Arc<ManualClock>>> =
        const { std::cell::RefCell::new(None) };
}

fn register_sign_in_identity(t: &TestApp) {
    SIGN_IN_CLOCK.with(|slot| *slot.borrow_mut() = Some(t.clock.clone()));
    let identity = t.app.platform.identity.clone();
    SIGN_IN_IDENTITY.with(|slot| *slot.borrow_mut() = Some((identity, false)));
}

/// Loads the fixture people into the app `sign_in` signs in to, once.
async fn ensure_fixture_people() {
    let pending = SIGN_IN_IDENTITY.with(|slot| match slot.borrow_mut().as_mut() {
        Some((identity, loaded)) if !*loaded => {
            *loaded = true;
            Some(identity.clone())
        }
        _ => None,
    });
    if let Some(identity) = pending {
        identity.load_fixture_people(&FIXTURE_PEOPLE).await.unwrap();
    }
}

/// Signs the fixture person `user` in with their committed password through
/// `POST /auth/password/sign-in` and returns the cookie pair. When the instance has password
/// sign-in switched off (the endpoint answers 404) it starts the same session in process, as a
/// password sign-in would, so tests of that setting keep a signed-in person.
pub async fn sign_in(app: &HttpApp, user: UserId) -> String {
    ensure_fixture_people().await;
    let person = FIXTURE_PEOPLE
        .iter()
        .find(|p| p.id == user)
        .expect("sign_in needs a fixture person");
    let res = send(app, password_sign_in(&person.email, &person.password), None).await;
    if res.status() == 404 {
        let identity = SIGN_IN_IDENTITY
            .with(|slot| slot.borrow().as_ref().map(|(identity, _)| identity.clone()))
            .expect("sign_in needs an app built through http_app");
        let mut start =
            wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Password);
        start.auth_time = SIGN_IN_CLOCK.with(|slot| slot.borrow().as_ref().map(|c| c.now()));
        let session = identity.start_session(start).await.unwrap();
        return session.set_cookie.split(';').next().unwrap().to_owned();
    }
    assert_eq!(res.status(), 200, "the password sign-in answers 200");
    session_cookie(&res)
}

/// What the app knows about the session behind `cookie` (its CSRF token, for unsafe requests).
pub async fn authenticate(t: &TestApp, cookie: &str) -> Authenticated {
    try_authenticate(t, cookie).await.unwrap()
}

/// Whether the session behind `cookie` still authenticates.
pub async fn try_authenticate(
    t: &TestApp,
    cookie: &str,
) -> Result<Authenticated, wrapt_core::auth::AuthError> {
    let value = cookie.split_once('=').unwrap().1.to_owned();
    Authenticator::authenticate(
        &t.app.platform.identity,
        &Credentials {
            listener: Listener::Public,
            session: Some(value),
            authorization: None,
            client_ip: None,
            sandbox: None,
        },
    )
    .await
}

/// A response read over TCP.
#[derive(Debug)]
pub struct Raw {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Raw {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }
}

/// One HTTP/1.1 request over a fresh connection (`Connection: close`).
pub async fn raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Raw {
    raw_with_host(addr, "localhost", method, path, headers, body).await
}

/// [`raw`] with the `Host` header given.
pub async fn raw_with_host(
    addr: SocketAddr,
    host: &str,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Raw {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        request.push_str(&format!("{k}: {v}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let chunked = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked"));
    let body = if chunked {
        dechunk(rest)
    } else {
        rest.to_owned()
    };
    Raw {
        status,
        headers,
        body,
    }
}

fn dechunk(mut rest: &str) -> String {
    let mut out = String::new();
    while let Some((size, tail)) = rest.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 {
            break;
        }
        out.push_str(&tail[..n]);
        rest = tail[n..].trim_start_matches("\r\n");
    }
    out
}

/// Serves `app` on `127.0.0.1:0` as `wrapt_app::http::serve` does; stop it by cancelling the
/// token and awaiting the handle.
pub async fn serve_tcp(
    app: HttpApp,
) -> (
    SocketAddr,
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<Result<(), String>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = tokio_util::sync::CancellationToken::new();
    let handle = tokio::spawn(wrapt_app::http::serve(listener, app, token.clone()));
    (addr, token, handle)
}

/// An adapter that mounts the widgets fixture's HTTP API through `routes_with`, as a module's
/// adapter mounts its `routes(deps)`.
pub fn widgets_http() -> Adapter {
    Box::new(|app: &mut AppBuilder| {
        app.routes_with(|p: &wrapt_app::Platform| {
            let state = wrapt_fixture_widgets::http::WidgetsHttp::new(
                p.db.clone(),
                p.graph.clone(),
                p.clock.clone(),
            );
            wrapt_fixture_widgets::http::api().with_state(state)
        });
    })
}
