//! The test server of plan D17: a migrated database, real `Identity` (development users, PATs,
//! agent grants), a graph whose modules carry real `MODULES` names, KR7's stack on both
//! listeners, the gateway router and one test-only REST route. Requests are driven with
//! `tower::ServiceExt::oneshot`; there is no TCP. Everything here uses fictional values.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, OnceLock};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, header};
use axum::routing::get;
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Executor, query};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::auth::{Authenticator, Listener};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{DataClass, Principal, PrincipalKind, ResourceLimit, Role};
use wrapt_core::query::QueryRequest;
use wrapt_core::refs::{HumanKey, Prefix, keyseq};
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_db::{Db, Schema, Tx};
use wrapt_graph::{
    Access, Acl, Graph, GraphRegistry, LinkKindSpec, LinkSource, ModuleGraph, NewEntity, NewLink,
    PrefixSpec, Visibility,
};
use wrapt_http::query::{Field, FieldRegistry, FieldType, QueryResult, RunInputs, run};
use wrapt_http::{ApiError, HttpApp, HttpConfig, HttpContext, RouteTable, layers};
use wrapt_identity::{
    Binding, CreatePat, FIXTURE_PEOPLE, GrantTarget, Identity, IdentityConfig, IdentityDeps,
    NewAgentGrant, RuntimeEnv, TracingSink,
};
use wrapt_mcp::{McpAuditSink, McpConfig, PlatformDeps, ToolRegistry, router};
use wrapt_mcp_api::ToolSpec;
use wrapt_testkit::{TestDb, ctx_for, manual_clock, system_ctx};

use super::{RecordingAudit, body_json, envelope_2026, loose, send};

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

/// `tasks` on `fx_widgets` with prefix `WG` and `notes` on `fx_gadgets` with prefix `GD`: real
/// `MODULES` names, so scoped tokens can read them. `fx_blocks` is directed (`WG` to `WG`/`GD`);
/// the platform kinds (`relates_to` is symmetric) come with every registry.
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

// ---- the test-only REST route (plan D17) ----

#[derive(Clone)]
struct RestState {
    db: Db,
    graph: Graph,
}

fn tasks_fields() -> &'static FieldRegistry {
    static REGISTRY: OnceLock<FieldRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        FieldRegistry::builder("tasks", "fx_widgets.widget", "w")
            .id_column("w.id")
            .number_column("w.number")
            .field(Field::new("title", FieldType::Text, "w.title").sortable())
            .build()
            .unwrap()
    })
}

/// `GET /api/v1/fx-tasks`: the `fx_widgets.widget` rows the caller may read, through KR7's query
/// compiler under the module name `tasks`.
async fn fx_tasks(
    State(st): State<RestState>,
    ctx: wrapt_http::Ctx,
) -> Result<axum::Json<Value>, ApiError> {
    let cx = &ctx.0;
    let mut tx = Tx::begin(&st.db, WIDGETS, cx).await?;
    let result = run(
        &mut tx,
        &st.graph,
        tasks_fields(),
        &QueryRequest::default(),
        &RunInputs {
            principal: cx.principal(),
            me: cx.principal().user_id,
            now: cx.now(),
        },
        "w.id, w.number",
        |row| {
            use sqlx::Row;
            Ok((
                row.try_get::<Uuid, _>("id")?,
                row.try_get::<i64, _>("number")?,
            ))
        },
    )
    .await;
    tx.rollback().await?;
    match result? {
        QueryResult::Page(p) => Ok(axum::Json(json!({
            "items": p.items.iter().map(|(id, n)| json!({"id": id, "key": format!("WG-{n}")})).collect::<Vec<_>>()
        }))),
        QueryResult::Grouped(_) => unreachable!("no grouping is requested"),
    }
}

fn rest_router(db: Db, graph: Graph) -> Router {
    Router::new()
        .route("/api/v1/fx-tasks", get(fx_tasks))
        .with_state(RestState { db, graph })
}

// ---- the world ----

/// A seeded entity.
#[derive(Debug, Clone)]
pub struct Entity {
    pub id: Uuid,
    pub key: String,
}

/// What a test grant carries.
#[derive(Debug, Clone)]
pub struct GrantSpec {
    pub scopes: Vec<&'static str>,
    pub toolsets: Vec<&'static str>,
    pub classes: Vec<DataClass>,
    pub limit: Option<ResourceLimit>,
    pub policies: Value,
    pub ttl_secs: i64,
    pub project: Option<Uuid>,
}

impl GrantSpec {
    /// A grant with `scopes`, the core toolset, no classes, no limit and the default policies.
    pub fn new(scopes: &[&'static str]) -> Self {
        Self {
            scopes: scopes.to_vec(),
            toolsets: vec!["core"],
            classes: Vec::new(),
            limit: None,
            policies: json!({"*": {"mode": "review"}}),
            ttl_secs: 2 * 3_600,
            project: None,
        }
    }

    pub fn toolsets(mut self, toolsets: &[&'static str]) -> Self {
        self.toolsets = toolsets.to_vec();
        self
    }

    pub fn classes(mut self, classes: &[DataClass]) -> Self {
        self.classes = classes.to_vec();
        self
    }

    pub fn limit(mut self, limit: ResourceLimit) -> Self {
        self.limit = Some(limit);
        self
    }

    pub fn policies(mut self, policies: Value) -> Self {
        self.policies = policies;
        self
    }

    /// Binds the grant to a project (the user must be a member when isolation is on).
    pub fn project(mut self, project: Uuid) -> Self {
        self.project = Some(project);
        self
    }

    pub fn ttl(mut self, secs: i64) -> Self {
        self.ttl_secs = secs;
        self
    }
}

/// A minted agent token and what the sandbox listener needs with it.
#[derive(Debug, Clone)]
pub struct AgentCreds {
    pub token: String,
    pub sandbox: String,
    pub grant_id: GrantId,
    pub expires_at: Timestamp,
}

pub struct World {
    pub test: TestDb,
    pub identity: Identity,
    pub graph: Graph,
    pub clock: Arc<ManualClock>,
    pub audit: Arc<RecordingAudit>,
    pub public: HttpApp,
    pub sandbox: HttpApp,
    sandboxes: std::sync::atomic::AtomicU32,
}

impl World {
    /// The world with the three platform tools only.
    pub async fn new() -> World {
        Self::with_tools(Vec::new()).await
    }

    /// The world with the platform tools and `extra` (fixture tools).
    pub async fn with_tools(extra: Vec<ToolSpec>) -> World {
        Self::build(extra, None).await
    }

    /// As [`with_tools`](Self::with_tools), with the registry lookup of projects behind
    /// `wrapt.whoami` and the `project` argument check.
    pub async fn with_projects(
        extra: Vec<ToolSpec>,
        info: Arc<dyn wrapt_mcp::ProjectsInfo>,
    ) -> World {
        Self::build(extra, Some(info)).await
    }

    async fn build(extra: Vec<ToolSpec>, info: Option<Arc<dyn wrapt_mcp::ProjectsInfo>>) -> World {
        let test = TestDb::new().await.unwrap();
        create_sequences(&test).await;
        let clock = manual_clock();
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: dyn_clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            IdentityConfig::new("http://localhost:5173".parse().unwrap()),
            &RuntimeEnv {
                env_name: "development".to_owned(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        identity.load_fixture_people(&FIXTURE_PEOPLE).await.unwrap();
        let graph = Graph::new(graph_registry());
        graph
            .sync_registry(test.db(), &system_ctx(clock.clone()))
            .await
            .unwrap();

        let deps = PlatformDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            identity: identity.clone(),
        };
        let registry = Arc::new(
            ToolRegistry::builder()
                .tools(wrapt_mcp::platform_tools_with(&deps, info.clone()))
                .tools(extra)
                .build()
                .expect("the registry is valid"),
        );
        let audit = Arc::new(RecordingAudit::default());
        let make = |listener: Listener| -> HttpApp {
            let sink: Arc<dyn McpAuditSink> = audit.clone();
            let mut config = McpConfig::builder().audit(sink);
            if let Some(info) = &info {
                config = config.projects(info.clone());
            }
            let mcp = router(registry.clone(), config.build());
            let app = mcp.merge(rest_router(test.db().clone(), graph.clone()));
            let mut config = HttpConfig::new(super::ORIGIN);
            config.listener = listener;
            config.rate_limits.session = loose();
            config.rate_limits.token = loose();
            config.rate_limits.agent = loose();
            config.rate_limits.agent_write = loose();
            config.rate_limits.agent_daily_writes = 1_000_000;
            let auth: Arc<dyn Authenticator> = Arc::new(identity.clone());
            let cx = Arc::new(
                HttpContext::new(config, auth, dyn_clock.clone())
                    .with_idempotency(test.db().clone(), None)
                    .panic_on_late_render(true),
            );
            layers::apply(app, &RouteTable::new(), cx)
        };
        let public = make(Listener::Public);
        let sandbox = make(Listener::Sandbox);
        let world = World {
            test,
            identity,
            graph,
            clock,
            audit,
            public,
            sandbox,
            sandboxes: std::sync::atomic::AtomicU32::new(0),
        };
        // Tom holds the `revenue` class (the agent's grant narrows it further).
        world
            .identity
            .grant_data_class(
                &world.session_cx(MAYA, Role::Admin),
                GrantTarget::User(TOM),
                DataClass::Revenue,
                "fixture",
                None,
            )
            .await
            .unwrap();
        world
    }

    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    pub fn advance(&self, secs: i64) {
        self.clock.advance(jiff::SignedDuration::from_secs(secs));
    }

    /// A session context with a sign-in a minute old (passes step-up).
    pub fn session_cx(&self, user: UserId, role: Role) -> Ctx {
        let at = Timestamp::from_jiff(
            self.clock
                .now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(60))
                .unwrap(),
        );
        let principal = Principal::new(user, role, PrincipalKind::Session).with_auth_time(at);
        ctx_for(principal, self.clock.clone())
    }

    // ---- credentials ----

    /// A PAT for Tom: `None` is the `cli` preset.
    pub async fn pat(&self, scopes: Option<&[&str]>) -> String {
        self.identity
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
            .unwrap()
            .token
    }

    /// Issues a grant for Tom (as Tom, on an identity transaction) and mints its token (as the
    /// system), bound to a sandbox of its own.
    pub async fn grant(&self, spec: GrantSpec) -> AgentCreds {
        let n = self
            .sandboxes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let sandbox = format!("sb-fictional-{n}");
        let cx = self.session_cx(TOM, Role::Member);
        let expires_at = Timestamp::from_jiff(
            self.now()
                .as_jiff()
                .checked_add(jiff::SignedDuration::from_secs(spec.ttl_secs))
                .unwrap(),
        );
        let mut tx = Tx::begin(self.test.db(), wrapt_identity::SCHEMA, &cx)
            .await
            .unwrap();
        let grant = self
            .identity
            .agent_grants()
            .issue(
                &mut tx,
                &cx,
                NewAgentGrant {
                    tools: None,
                    on_behalf_of: TOM,
                    subject: "TH-1".parse().unwrap(),
                    scopes: spec.scopes.iter().map(|s| s.parse().unwrap()).collect(),
                    data_classes: spec.classes,
                    resource_limit: spec.limit,
                    toolsets: spec.toolsets.iter().map(|t| (*t).to_owned()).collect(),
                    policies: spec.policies,
                    binding: Binding::Sandbox,
                    sandbox_id: Some(sandbox.clone()),
                    expires_at,
                    project_id: spec.project,
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let token = self
            .identity
            .agent_grants()
            .mint_token(&system_ctx(self.clock.clone()), grant.id)
            .await
            .unwrap();
        AgentCreds {
            token: token.token,
            sandbox,
            grant_id: grant.id,
            expires_at: grant.expires_at,
        }
    }

    // ---- seeding ----

    fn writer_ctx(&self) -> Ctx {
        let clock: Arc<dyn Clock> = self.clock.clone();
        Ctx::builder(
            Actor::User { user_id: MAYA },
            Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
            clock,
        )
        .build()
        .unwrap()
    }

    /// An org-visible ACL.
    pub fn org() -> Acl {
        Acl::org()
    }

    /// An ACL visible only to `principals`.
    pub fn only(principals: &[UserId]) -> Acl {
        Acl {
            visibility: Visibility::Restricted,
            principals: principals.iter().map(UserId::as_uuid).collect(),
            data_class: None,
        }
    }

    /// An org-visible ACL with a data class.
    pub fn class(class: DataClass) -> Acl {
        Acl {
            visibility: Visibility::Org,
            principals: Vec::new(),
            data_class: Some(class),
        }
    }

    /// A widget (`WG-n`): the graph entity and its `fx_widgets.widget` row with the same id and
    /// number, in one transaction.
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
        let now = self.now();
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
        .bind(acl.data_class.map(DataClass::as_str))
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        Entity {
            id,
            key: key.to_string(),
        }
    }

    /// Gadgets (`GD-n`, module `notes`), registered in one transaction, in input order.
    pub async fn gadgets(&self, titles: &[String], acl: Acl) -> Vec<Entity> {
        let mut tx = Tx::begin(self.test.db(), GADGETS, &self.writer_ctx())
            .await
            .unwrap();
        let mut out = Vec::new();
        for title in titles {
            let id = Uuid::now_v7();
            let key: HumanKey = self
                .graph
                .register_entity(
                    &mut tx,
                    NewEntity {
                        id,
                        prefix: GD,
                        title: title.clone(),
                        chip_state: None,
                        acl: acl.clone(),
                    },
                )
                .await
                .unwrap();
            out.push(Entity {
                id,
                key: key.to_string(),
            });
        }
        tx.commit().await.unwrap();
        out
    }

    pub async fn gadget(&self, title: &str, acl: Acl) -> Entity {
        self.gadgets(&[title.to_owned()], acl).await.pop().unwrap()
    }

    /// Links `from` to `to` with `kind` as the system (no read check), in one transaction.
    pub async fn links(&self, pairs: &[(&Entity, &Entity)], kind: &str) {
        let mut tx = Tx::begin(self.test.db(), WIDGETS, &self.writer_ctx())
            .await
            .unwrap();
        for (from, to) in pairs {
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
        }
        tx.commit().await.unwrap();
    }

    pub async fn link(&self, from: &Entity, to: &Entity, kind: &str) {
        self.links(&[(from, to)], kind).await;
    }

    /// An alias row (`alias` resolves to `entity`).
    pub async fn alias(&self, alias: &str, entity: &Entity) {
        query("INSERT INTO graph.alias (alias, entity_id, reason) VALUES ($1, $2, 'imported')")
            .bind(alias)
            .bind(entity.id)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    /// A limit on module `tasks` listing `entities`.
    pub fn tasks_limit(entities: &[&Entity]) -> ResourceLimit {
        ResourceLimit::new(
            entities
                .iter()
                .map(|e| wrapt_core::principal::LimitedEntity {
                    module: "tasks".to_owned(),
                    id: e.id,
                    reference: e.key.parse().unwrap(),
                }),
        )
    }

    // ---- requests ----

    /// `tools/call` on the public listener with a PAT: (status, body).
    pub async fn pat_call(&self, token: &str, tool: &str, args: Value) -> (u16, Value) {
        self.call(&self.public, Some(token), None, tool, args).await
    }

    /// `tools/call` on the sandbox listener with an agent token and its sandbox id.
    pub async fn agent_call(&self, who: &AgentCreds, tool: &str, args: Value) -> (u16, Value) {
        self.call(
            &self.sandbox,
            Some(&who.token),
            Some(&who.sandbox),
            tool,
            args,
        )
        .await
    }

    pub async fn call(
        &self,
        app: &HttpApp,
        token: Option<&str>,
        sandbox: Option<&str>,
        tool: &str,
        args: Value,
    ) -> (u16, Value) {
        let mut req = envelope_2026(
            token,
            1,
            "tools/call",
            Some(tool),
            json!({"name": tool, "arguments": args}),
        );
        if let Some(sandbox) = sandbox {
            req.headers_mut()
                .insert("x-workplace-sandbox", sandbox.parse().unwrap());
        }
        let res = send(app, req).await;
        let status = res.status().as_u16();
        (status, body_json(res).await)
    }

    /// `tools/list` on the sandbox listener for an agent: the `result` object.
    pub async fn agent_list(&self, who: &AgentCreds) -> Value {
        let mut req = envelope_2026(Some(&who.token), 1, "tools/list", None, json!({}));
        req.headers_mut()
            .insert("x-workplace-sandbox", who.sandbox.parse().unwrap());
        let res = send(&self.sandbox, req).await;
        assert_eq!(res.status().as_u16(), 200);
        let mut v = body_json(res).await;
        v.get_mut("result").unwrap().take()
    }

    /// `tools/list` on the public listener for a PAT: the `result` object.
    pub async fn pat_list(&self, token: &str) -> Value {
        let res = send(
            &self.public,
            envelope_2026(Some(token), 1, "tools/list", None, json!({})),
        )
        .await;
        assert_eq!(res.status().as_u16(), 200);
        let mut v = body_json(res).await;
        v.get_mut("result").unwrap().take()
    }

    /// `GET /api/v1/fx-tasks` with an agent token on the sandbox listener: (status, body).
    pub async fn agent_rest_tasks(&self, who: &AgentCreds) -> (u16, Value) {
        self.rest_tasks(&self.sandbox, &who.token, Some(&who.sandbox))
            .await
    }

    pub async fn rest_tasks(
        &self,
        app: &HttpApp,
        token: &str,
        sandbox: Option<&str>,
    ) -> (u16, Value) {
        let mut b = Request::builder()
            .method("GET")
            .uri("/api/v1/fx-tasks")
            .header(header::HOST, "localhost")
            .header(header::ACCEPT, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        if let Some(sandbox) = sandbox {
            b = b.header("x-workplace-sandbox", sandbox);
        }
        let res = send(app, b.body(Body::empty()).unwrap()).await;
        let status = res.status().as_u16();
        (status, body_json(res).await)
    }
}

/// The `structuredContent` of a tool result that succeeded.
pub fn ok_content(body: &Value) -> &Value {
    assert!(
        body["result"]["isError"] != true && body["result"]["structuredContent"].is_object(),
        "expected a successful tool result, got {body}"
    );
    &body["result"]["structuredContent"]
}

/// The error code of a failed tool result.
pub fn error_code(body: &Value) -> &str {
    assert_eq!(
        body["result"]["isError"], true,
        "expected a tool error: {body}"
    );
    body["result"]["structuredContent"]["code"]
        .as_str()
        .unwrap()
}
