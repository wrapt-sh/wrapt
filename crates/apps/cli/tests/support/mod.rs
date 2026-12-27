//! The in-process server of plan D17 for the CLI tests: a migrated database, real `Identity`
//! (development sign-in, PATs), a graph whose modules carry real `MODULES` names, KR7's stack,
//! identity's router, the gateway router and a few test REST routes, served over real TCP on
//! `127.0.0.1:0`. The API origin is `http://127.0.0.1:<port>`, the browser (public) origin
//! `http://localhost:<port>`. Everything here uses fictional values.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod tools;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::Json;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Executor, query};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use uuid::Uuid;
use wrapt_cli::{Env, Io, TokenStore};
use wrapt_core::actor::Actor;
use wrapt_core::auth::{Authenticator, Listener};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::refs::{Prefix, keyseq};
use wrapt_core::time::{Clock, ManualClock, SystemClock};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_db::{Schema, Tx};
use wrapt_graph::{
    Access, Acl, Graph, GraphRegistry, LinkKindSpec, LinkSource, ModuleGraph, NewEntity, NewLink,
    PrefixSpec,
};
use wrapt_http::ratelimit::RateQuota;
use wrapt_http::{ApiError, HttpConfig, HttpContext, RouteTable, layers};
use wrapt_identity::{
    CreatePat, FIXTURE_PEOPLE, Identity, IdentityConfig, IdentityDeps, RuntimeEnv, TracingSink,
};
use wrapt_mcp::{McpConfig, PlatformDeps, ToolRegistry, platform_tools, router};
use wrapt_mcp_api::{Access as ToolAccess, ToolError, ToolSpec, Toolset};
use wrapt_testkit::TestDb;

pub const WIDGETS: Schema = Schema::new("fx_widgets");
pub const GADGETS: Schema = Schema::new("fx_gadgets");
pub const WG: Prefix = Prefix::new("WG");
pub const GD: Prefix = Prefix::new("GD");
/// The fixture admin (`fixtures/people.json`, first person).
pub const MAYA: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_d001));
/// The fixture member (`fixtures/people.json`, second person).
pub const TOM: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_d002));

/// A seeded entity.
#[derive(Debug, Clone)]
pub struct Entity {
    pub id: Uuid,
    pub key: String,
}

/// A PAT and its id.
#[derive(Debug, Clone)]
pub struct Pat {
    pub id: Uuid,
    pub token: String,
}

/// What a test may change about the server.
#[derive(Default)]
pub struct Options {
    /// Replaces the per-token rate limit (a quota of one request makes the second a 429).
    pub token_quota: Option<RateQuota>,
}

pub struct TestServer {
    pub addr: SocketAddr,
    pub test: TestDb,
    pub identity: Identity,
    pub graph: Graph,
    manual: Arc<ManualClock>,
    stop: Option<oneshot::Sender<()>>,
    handle: Option<tokio::task::JoinHandle<()>>,
}

pub fn graph_registry() -> GraphRegistry {
    GraphRegistry::builder()
        .module(ModuleGraph {
            schema: WIDGETS,
            module: "tasks",
            prefixes: &[PrefixSpec {
                prefix: WG,
                module: "tasks",
                entity_type: "widget",
                children: &[],
                autodetect: true,
                route: "/tasks/{key}",
                previous_owner: None,
            }],
            namespaces: &[],
            link_kinds: &[LinkKindSpec {
                kind: "fx_blocks",
                label: "blocks",
                inverse_label: "blocked by",
                symmetric: false,
                allowed_from: Some(&["WG"]),
                allowed_to: Some(&["WG", "GD"]),
            }],
        })
        .module(ModuleGraph {
            schema: GADGETS,
            module: "notes",
            prefixes: &[PrefixSpec {
                prefix: GD,
                module: "notes",
                entity_type: "gadget",
                children: &[],
                autodetect: false,
                route: "/notes/{key}",
                previous_owner: None,
            }],
            namespaces: &[],
            link_kinds: &[],
        })
        .build()
        .unwrap()
}

async fn create_sequences(test: &TestDb) {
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

// ---- fixture tools that fail with one code each ----

fn empty_schema() -> schemars::Schema {
    schemars::json_schema!({"type": "object", "additionalProperties": false})
}

fn failing_tool(name: &'static str, code: ErrorCode) -> ToolSpec {
    ToolSpec {
        name,
        title: "Fixture failure",
        description: "fixture, failure. A fictional tool that always fails with one code.",
        toolset: Toolset::Tasks,
        access: ToolAccess::Read,
        scopes: &["tasks:read"],
        data_classes: &[],
        external_channel: false,
        untrusted_output: false,
        input: empty_schema,
        output: empty_schema,
        always_load: false,
        expensive: false,
        run_scoped: false,
        handler: Arc::new(move |_call| {
            Box::pin(async move { Err(ToolError::new(code, "fixture failure")) })
        }),
    }
}

fn fixture_tools() -> Vec<ToolSpec> {
    vec![
        failing_tool("tasks.fixture_deny", ErrorCode::Forbidden),
        failing_tool("tasks.fixture_conflict", ErrorCode::Conflict),
        failing_tool("tasks.fixture_missing", ErrorCode::NotFound),
        failing_tool("tasks.fixture_throttled", ErrorCode::RateLimited),
        failing_tool("tasks.fixture_internal", ErrorCode::Internal),
    ]
}

// ---- the test REST routes behind `wrapt api` ----

/// Whether the request carried an `Authorization` header (it does not need to be signed in).
async fn echo(headers: HeaderMap) -> Json<Value> {
    Json(json!({
        "authorization": headers.contains_key(header::AUTHORIZATION),
        "idempotency_key": headers
            .get("idempotency-key")
            .and_then(|v| v.to_str().ok()),
        "x_test": headers.get("x-test").and_then(|v| v.to_str().ok()),
    }))
}

async fn items(_ctx: wrapt_http::Ctx) -> Json<Value> {
    Json(json!({"items": [
        {"key": "FX-1", "title": "First fictional item"},
        {"key": "FX-2", "title": "Second fictional item"}
    ]}))
}

async fn create_item(_ctx: wrapt_http::Ctx, Json(body): Json<Value>) -> Response {
    (
        StatusCode::CREATED,
        Json(json!({"id": "FX-3", "echo": body})),
    )
        .into_response()
}

async fn forbidden(_ctx: wrapt_http::Ctx) -> Result<Json<Value>, ApiError> {
    Err(ApiError::from_code(ErrorCode::Forbidden))
}

async fn conflict(_ctx: wrapt_http::Ctx) -> Result<Json<Value>, ApiError> {
    Err(ApiError::from_code(ErrorCode::Conflict))
}

async fn empty(_ctx: wrapt_http::Ctx) -> StatusCode {
    StatusCode::NO_CONTENT
}

fn rest_router() -> Router {
    Router::new()
        .route("/api/v1/fx/echo", get(echo).post(echo))
        .route("/api/v1/fx/items", get(items).post(create_item))
        .route("/api/v1/fx/forbidden", get(forbidden))
        .route("/api/v1/fx/conflict", post(conflict))
        .route("/api/v1/fx/empty", axum::routing::delete(empty))
}

impl TestServer {
    pub async fn start() -> Self {
        Self::start_with(Options::default()).await
    }

    pub async fn start_with(options: Options) -> Self {
        let test = TestDb::new().await.unwrap();
        create_sequences(&test).await;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let public = format!("http://localhost:{}", addr.port());

        // Real time, frozen at the start: cookies and token expiries are relative to now.
        let manual = Arc::new(ManualClock::new(SystemClock.now()));
        let clock: Arc<dyn Clock> = manual.clone();
        let mut identity_config = IdentityConfig::new(public.parse().unwrap());
        identity_config.password.enabled = true;
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            identity_config,
            &RuntimeEnv {
                env_name: "development".to_owned(),
                listen_addrs: vec![addr],
                in_container: false,
            },
        )
        .unwrap();
        identity.load_fixture_people(&FIXTURE_PEOPLE).await.unwrap();
        let graph = Graph::new(graph_registry());
        graph
            .sync_registry(test.db(), &wrapt_testkit::system_ctx(manual.clone()))
            .await
            .unwrap();

        let deps = PlatformDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            identity: identity.clone(),
        };
        let registry = Arc::new(
            ToolRegistry::builder()
                .tools(platform_tools(&deps))
                .tools(fixture_tools())
                .build()
                .expect("the registry is valid"),
        );
        let app = router(registry, McpConfig::builder().build())
            .merge(identity.router())
            .merge(rest_router());
        let mut config = HttpConfig::new(&public);
        config.listener = Listener::Public;
        // Loose limits except what a test asks for.
        let loose = RateQuota::new(1_000_000, 1, 1_000_000);
        config.rate_limits.session = loose;
        config.rate_limits.token = options.token_quota.unwrap_or(loose);
        config.rate_limits.anonymous_auth = loose;
        let auth: Arc<dyn Authenticator> = Arc::new(identity.clone());
        let cx = HttpContext::new(config, auth, clock)
            .with_session_cookie(identity.session_cookie_name())
            .with_idempotency(test.db().clone(), None);
        let app = layers::apply(app, &RouteTable::new(), Arc::new(cx));

        let (stop, stopped) = oneshot::channel::<()>();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = stopped.await;
            })
            .await;
        });
        let server = Self {
            addr,
            test,
            identity,
            graph,
            manual,
            stop: Some(stop),
            handle: Some(handle),
        };
        server
            .identity
            .grant_data_class(
                &server.session_cx(MAYA, Role::Admin),
                wrapt_identity::GrantTarget::User(TOM),
                wrapt_core::principal::DataClass::Revenue,
                "fixture",
                None,
            )
            .await
            .unwrap();
        server
    }

    /// The API address the CLI is given.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    /// The browser's address: identity's public origin.
    pub fn public_origin(&self) -> String {
        format!("http://localhost:{}", self.addr.port())
    }

    pub fn clock(&self) -> Arc<ManualClock> {
        self.manual.clone()
    }

    /// A session context with a sign-in a minute old.
    pub fn session_cx(&self, user: UserId, role: Role) -> Ctx {
        let at = wrapt_core::time::Timestamp::from_jiff(
            self.manual
                .now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(60))
                .unwrap(),
        );
        let principal = Principal::new(user, role, PrincipalKind::Session).with_auth_time(at);
        wrapt_testkit::ctx_for(principal, self.clock())
    }

    /// A PAT for Tom: `None` is the `cli` preset.
    pub async fn pat(&self, scopes: Option<&[&str]>) -> Pat {
        let created = self
            .identity
            .tokens()
            .create(
                &self.session_cx(TOM, Role::Member),
                CreatePat {
                    name: "fixture".to_owned(),
                    scopes: scopes.map(|s| s.iter().map(|s| s.parse().unwrap()).collect()),
                    expires_in_days: None,
                },
            )
            .await
            .unwrap();
        Pat {
            id: created.id,
            token: created.token,
        }
    }

    pub async fn revoke(&self, pat: &Pat) {
        self.identity
            .tokens()
            .revoke_mine(&self.session_cx(TOM, Role::Member), pat.id)
            .await
            .unwrap();
    }

    fn writer_ctx(&self) -> Ctx {
        Ctx::builder(
            Actor::User { user_id: MAYA },
            Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
            self.clock(),
        )
        .build()
        .unwrap()
    }

    /// A widget (`WG-n`): the graph entity and its `fx_widgets.widget` row.
    pub async fn widget(&self, title: &str, acl: Acl) -> Entity {
        let id = Uuid::now_v7();
        let mut tx = Tx::begin(self.test.db(), WIDGETS, &self.writer_ctx())
            .await
            .unwrap();
        let key = self
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: WG,
                    title: title.to_owned(),
                    chip_state: None,
                    acl: acl.clone(),
                },
            )
            .await
            .unwrap();
        let now = self.manual.now();
        query(
            "INSERT INTO fx_widgets.widget
                (id, title, created_at, updated_at, number, visibility, acl_principals, data_class)
             VALUES ($1, $2, $3, $3, $4, $5, $6, $7)",
        )
        .bind(id)
        .bind(title)
        .bind(now)
        .bind(i64::try_from(key.number()).unwrap())
        .bind(acl.visibility.as_str())
        .bind(&acl.principals)
        .bind(acl.data_class.map(wrapt_core::principal::DataClass::as_str))
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        Entity {
            id,
            key: key.to_string(),
        }
    }

    /// A gadget (`GD-n`, module `notes`).
    pub async fn gadget(&self, title: &str, acl: Acl) -> Entity {
        let id = Uuid::now_v7();
        let mut tx = Tx::begin(self.test.db(), GADGETS, &self.writer_ctx())
            .await
            .unwrap();
        let key = self
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: GD,
                    title: title.to_owned(),
                    chip_state: None,
                    acl,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        Entity {
            id,
            key: key.to_string(),
        }
    }

    pub async fn link(&self, from: &Entity, to: &Entity, kind: &str) {
        let mut tx = Tx::begin(self.test.db(), WIDGETS, &self.writer_ctx())
            .await
            .unwrap();
        self.graph
            .link(
                &mut tx,
                Access::System,
                NewLink {
                    from: from.id,
                    to: to.id,
                    kind: kind.to_owned(),
                    source: LinkSource::User,
                    anchor: None,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    pub fn org() -> Acl {
        Acl::org()
    }

    /// Stops the server.
    pub async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

// ---- running the CLI ----

/// What a command printed and returned.
#[derive(Debug)]
pub struct Out {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
}

impl Out {
    /// Stdout as JSON.
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {:?}", self.stdout))
    }

    /// Stderr as JSON.
    pub fn error(&self) -> Value {
        serde_json::from_str(self.stderr.trim())
            .unwrap_or_else(|e| panic!("stderr is not JSON ({e}): {:?}", self.stderr))
    }
}

/// An environment pointing at `server` with `token`.
pub fn env_for(server: &TestServer, token: Option<&str>) -> Env {
    let env = Env::empty().with_var("WRAPT_URL", &server.url());
    match token {
        Some(token) => env.with_var("WRAPT_TOKEN", token),
        None => env,
    }
}

/// Runs `wrapt <args>` in the process.
pub async fn run(args: &[&str], env: Env, store: &dyn TokenStore) -> Out {
    let (io, captured) = Io::capture();
    let argv: Vec<&str> = std::iter::once("harness")
        .chain(args.iter().copied())
        .collect();
    let code = wrapt_cli::run_code(argv, env, io, store).await;
    Out {
        code,
        stdout: captured.stdout(),
        stderr: captured.stderr(),
    }
}
