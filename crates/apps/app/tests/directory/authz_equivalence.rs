//! The authorization equivalence matrix of the `crm`/`directory` limit group (ADR-0126 section 9,
//! plan DR5a task 2). Release R1 must keep working when an operator rolls back from R2: a
//! database whose `P` and `C` prefixes and graph rows belong to `directory` (the flip of
//! `fixtures/r2_shape.sql`). Nothing a principal could see or write may change with the owner.
//!
//! One fictional world is built through the app's real code in one scratch database: companies
//! and people (one restricted to a guest and an admin, one of data class `crm.pii`), two deals,
//! a task that links every one of them, a comment on every one, and the search documents. For
//! every grant shape (an unscoped member and admin session, tokens with `crm:read`, `crm:write`,
//! `web:read` only, with and without personal-data classes, agents limited to one `P-`, `C-` or
//! `D-` entity, a guest listed on the restricted entities) the matrix records, per surface, the
//! set of entities the principal can see and the set it may write. The matrix is measured on the
//! database in release R1's shape (`P` and `C` owned by `crm`), the real R2 graph migration (DR5b)
//! is applied to the same database, the matrix is measured again, and the two must be equal; so
//! this test proves the real flip, not DR5a's simulation of it. Every surface uses the
//! code path the real caller uses:
//!
//! * `rest_crm`, `rest_refs`, `rest_comments`: the REST routes, through the assembled app, as a
//!   session cookie or a bearer token (the agent shapes have no REST access: an agent token
//!   only reaches the sandbox listener's `/mcp`);
//! * `mcp`: the MCP gateway (a token through the public listener, an agent through the sandbox
//!   listener) calling the CRM, links, comments and search tools;
//! * `cli`: the `wrapt` CLI's CRM commands are thin clients of the same MCP tools and one REST
//!   route (`apps/cli/src/crm.rs`), and the CLI has no in-process entry a `wrapt-app` test could
//!   call, so this surface sends exactly those requests: `crm_search` for `crm board` and
//!   `crm company search`, `crm_get_company` for `crm company show`, `links_list` for `links`,
//!   and `GET /api/v1/crm/export` for `crm export` (a token only);
//! * `graph`: `Graph::resolve`, `Graph::links` (backlinks of a task, links of an entity),
//!   `Graph::filter_visible` and a rolled-back `Graph::link` as the principal;
//! * `authz`: `wrapt_authz::can_see` and `decide(Write)` on the facts stored in `graph.entity`;
//! * `search`: the search service query as the principal;
//! * `realtime`: the subscription authorizer for the entity, links and activity topics and the
//!   collections, and the per-message rule (`can_see_content`) with the module the hub's registry
//!   assigns to the ref;
//! * `events`: the read rule of `events.activity` (`sql::push_activity_visible`), which every
//!   timeline and feed read applies.
//!
//! A surface that cannot express a shape records nothing for it (said where it happens). Needs
//! `WRAPT_TEST_DATABASE_URL`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_app::ProcessRole;
use wrapt_authz::{Action, Decision, Resource, Visibility, Visible, can_see, decide};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, LimitedEntity, Principal, PrincipalKind, ResourceLimit,
    Role, Scope, ScopeSet,
};
use wrapt_core::refs::Ref;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::CreateCompany;
use wrapt_db::Tx;
use wrapt_events::AclSnapshot;
use wrapt_graph::{Access, LinksQuery, NewLink, ResolveState};
use wrapt_http::HttpApp;
use wrapt_http::ratelimit::RateQuota;
use wrapt_identity::{CreatePat, GrantTarget};
use wrapt_realtime::acl::{VisInputs, can_see_content};
use wrapt_realtime::authorize::{
    AuthorizeMode, Decision as RtDecision, GraphAuthorizer, SubscriptionAuthorizer,
};
use wrapt_realtime::{CollectionSpec, RealtimeRegistry, Topic};
use wrapt_search_api::SearchRequest;
use wrapt_testkit::TestDb;

use crate::support::mcp::{self, AgentCreds, AgentProfile};
use crate::support::{self, MAYA, TOM, TestApp, body_json, send};

/// The module whose transaction writes links (a link write runs in any module's transaction).
const LINK_SCHEMA: wrapt_db::Schema = wrapt_db::Schema::new("tasks");

const HOST: &str = "localhost:5173";
const SANDBOX_HOST: &str = "localhost:8081";

/// Every entity of the world, by key. `T-1` is the task that links the others.
pub(super) const KEYS: [&str; 9] = [
    "C-1", "C-2", "C-3", "P-1", "P-2", "P-3", "D-1", "D-2", "T-1",
];

/// A guest the restricted entities name (a guest has no row in the fixture people; only the
/// in-process surfaces use this principal).
const GUEST: UserId = UserId::from_uuid(Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_d0a1));

/// What one surface lets one shape see and write, as keys of [`KEYS`] prefixed by what was
/// measured (`company:C-1`, `ref:P-2`, `links:T-1>C-1`, ...).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Seen {
    pub(super) visible: BTreeSet<String>,
    pub(super) writable: BTreeSet<String>,
}

/// `(shape, surface)` to what it sees.
type Matrix = BTreeMap<(String, &'static str), Seen>;

#[derive(Clone)]
pub(super) enum Cred {
    Session { cookie: String, csrf: String },
    Pat(String),
}

#[derive(Clone)]
pub(super) enum McpCred {
    Pat(String),
    Agent(AgentCreds),
}

/// One grant shape: the in-process principal and, when the surface exists for it, the REST and
/// MCP credentials.
pub(super) struct Shape {
    pub(super) name: &'static str,
    pub(super) principal: Principal,
    pub(super) rest: Option<Cred>,
    pub(super) mcp: Option<McpCred>,
}

pub(super) struct World {
    pub(super) t: TestApp,
    app: HttpApp,
    sandbox: HttpApp,
    pub(super) ids: BTreeMap<&'static str, Uuid>,
    search: wrapt_search::Search,
    authorizer: GraphAuthorizer,
    registry: Arc<RealtimeRegistry>,
    pub(super) shapes: Vec<Shape>,
}

fn body_of<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn scope_set(scopes: &[&str]) -> ScopeSet {
    scopes
        .iter()
        .map(|s| s.parse::<Scope>().unwrap())
        .collect::<ScopeSet>()
}

fn classes(list: &[DataClass]) -> DataClassSet {
    list.iter().copied().collect()
}

/// Every key of [`KEYS`] that appears as a whole word in `text`.
fn keys_in(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
        .filter(|w| KEYS.contains(w))
        .map(str::to_owned)
        .collect()
}

// Every write probe is classified by name. Allowed: the answers that mean the write checks let the
// caller through (a success, or the validation answer the probe's own input triggers). Refused:
// the answers of the checks that keep the caller out. Anything else (a 5xx, an unexpected code)
// is neither, and fails the test: it must never count as a write.
const REST_PATCH_ALLOWED: &[&str] = &["200"];
const REST_REFUSED: &[&str] = &["403", "404"];
// The probe omits `expected_version`, so the tool answers `validation_failed` once the caller got in.
const MCP_PROPOSE_ALLOWED: &[&str] = &["ok", "validation_failed"];
const MCP_COMMENT_ALLOWED: &[&str] = &["ok"];
const MCP_REFUSED: &[&str] = &["not_found", "forbidden", "rpc:-32601", "rpc:-32602"];

/// Whether the probe's `outcome` (an HTTP status or an MCP error code, `ok` for a success) is an
/// allowed write; false for a refusal; a panic naming the probe and the response otherwise.
fn write_allowed(
    probe: &str,
    outcome: &str,
    allowed: &[&str],
    refused: &[&str],
    response: &str,
) -> bool {
    if allowed.contains(&outcome) {
        true
    } else if refused.contains(&outcome) {
        false
    } else {
        panic!("write probe {probe} got the unexpected outcome {outcome}: {response}");
    }
}

fn tagged(tag: &str, keys: impl IntoIterator<Item = String>) -> impl Iterator<Item = String> {
    let tag = tag.to_owned();
    keys.into_iter().map(move |k| format!("{tag}:{k}"))
}

const GENERIC: [&str; 5] = [
    "links:read",
    "comments:read",
    "search:read",
    "inbox:read",
    "tasks:read",
];

impl World {
    pub(super) async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let mut cfg = support::config(
            &test,
            &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081")],
        );
        cfg.http.rate_limits.token = RateQuota::new(10_000, 1, 10_000);
        cfg.http.rate_limits.agent_write = RateQuota::new(10_000, 1, 10_000);
        cfg.http.rate_limits.agent = RateQuota::new(10_000, 1, 10_000);
        let t = support::build_on(test, cfg, ProcessRole::Server, vec![]).await;
        let system = Ctx::system("authz.equivalence", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &system)
            .await
            .unwrap();
        support::sync_jobs(&t).await;
        support::load_fixture_people(&t).await;
        let app = support::http_app(&t);
        let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
        // Both people hold the personal-data classes; a token or grant still has to carry them.
        let admin_cx = support::session_cx(&t, MAYA, Role::Admin, 60);
        for user in [MAYA, TOM] {
            for class in [DataClass::CrmPii, DataClass::AnalyticsPii] {
                t.app
                    .platform
                    .identity
                    .grant_data_class(&admin_cx, GrantTarget::User(user), class, "fixture", None)
                    .await
                    .unwrap();
            }
        }

        let registry = Arc::new(
            RealtimeRegistry::new(
                t.app.platform.graph.registry(),
                [
                    CollectionSpec::new("companies", "C".parse().unwrap()),
                    CollectionSpec::new("people", "P".parse().unwrap()),
                    CollectionSpec::new("deals", "D".parse().unwrap()),
                ],
            )
            .unwrap(),
        );
        let mut w = Self {
            search: wrapt_search::Search::new(wrapt_search::SearchDeps {
                db: t.app.platform.db.clone(),
                graph: t.app.platform.graph.clone(),
                projects: None,
            }),
            authorizer: GraphAuthorizer::new(
                t.app.platform.db.clone(),
                t.app.platform.graph.clone(),
                registry.clone(),
                t.app.platform.clock.clone(),
            ),
            registry,
            t,
            app,
            sandbox,
            ids: BTreeMap::new(),
            shapes: Vec::new(),
        };
        w.build(&system).await;
        w.shapes = w.make_shapes().await;
        w
    }

    /// The fictional world, through the CRM service, the REST routes and the graph.
    async fn build(&mut self, system: &Ctx) {
        let crm = wrapt_app::modules::crm::service(&self.t.app.platform);
        // C-1 plain with a deal, C-2 restricted with a deal, C-3 of data class crm.pii. Every
        // name carries "zephyr" so one search finds them all.
        let companies = [
            ("Zephyr Plain Works", "zephyr-plain.example", true),
            ("Zephyr Restricted Works", "zephyr-restricted.example", true),
            (
                "Zephyr Classified Works",
                "zephyr-classified.example",
                false,
            ),
        ];
        for (name, website, deal) in companies {
            let mut c = json!({"name": name, "website": website});
            if deal {
                c["deal"] = json!({});
            }
            let c: CreateCompany = body_of(c);
            crm.create_company(system, c).await.unwrap();
        }
        for (n, who) in [(1, "Plain"), (2, "Restricted"), (3, "Classified")] {
            let person = json!({"full_name": format!("Zed Zephyr {who}"),
                "emails": [{"email": format!("zed{n}@zephyr.example")}]});
            crm.add_contact(
                system,
                &format!("C-{n}"),
                body_of(json!({ "person": person })),
            )
            .await
            .unwrap();
        }
        let db = self.t.test.admin();
        // C-2, P-2 and D-2 are restricted to the admin and the guest; C-3 and P-3 carry the
        // personal-data class. The CRM's tables, the Directory's and the graph hold the same
        // facts, as the CRM's own writes leave them.
        let acl = vec![MAYA.as_uuid(), GUEST.as_uuid()];
        for (table, prefix) in [
            ("crm.company", "C"),
            ("crm.person", "P"),
            ("crm.deal", "D"),
            ("directory.organization", "C"),
            ("directory.person", "P"),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET visibility = 'restricted', acl_principals = $1 \
                 WHERE number = 2"
            )))
            .bind(&acl)
            .execute(db)
            .await
            .unwrap();
            sqlx::query(
                "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $1 \
                 WHERE prefix = $2 AND number = 2",
            )
            .bind(&acl)
            .bind(prefix)
            .execute(db)
            .await
            .unwrap();
        }
        for (table, prefix) in [
            ("crm.company", "C"),
            ("crm.person", "P"),
            ("directory.organization", "C"),
            ("directory.person", "P"),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET data_class = 'crm.pii' WHERE number = 3"
            )))
            .execute(db)
            .await
            .unwrap();
            sqlx::query(
                "UPDATE graph.entity SET data_class = 'crm.pii', data_classes = ARRAY['crm.pii'] \
                 WHERE prefix = $1 AND number = 3",
            )
            .bind(prefix)
            .execute(db)
            .await
            .unwrap();
        }

        wrapt_app::modules::directory::openers::compare(&self.t.app.platform)
            .await
            .unwrap();

        // A task, then a link from it to every CRM entity and a comment on every entity.
        let maya = self.browser(MAYA).await;
        let (s, b) = self
            .rest(
                &maya,
                "POST",
                "/api/v1/tasks",
                Some(json!({"title": "Zephyr follow-up"})),
            )
            .await;
        assert_eq!(s, 201, "{b}");
        for key in KEYS {
            let id: Uuid = sqlx::query_scalar(
                "SELECT id FROM graph.entity WHERE prefix || '-' || number::text = $1",
            )
            .bind(key)
            .fetch_one(db)
            .await
            .unwrap();
            self.ids.insert(key, id);
        }
        let platform = &self.t.app.platform;
        let mut tx = Tx::begin(&platform.db, LINK_SCHEMA, system).await.unwrap();
        for key in KEYS.iter().filter(|k| !k.starts_with('T')) {
            let created = platform
                .graph
                .link(
                    &mut tx,
                    Access::System,
                    NewLink {
                        from: self.ids["T-1"],
                        to: self.ids[key],
                        kind: "about".to_owned(),
                        source: wrapt_graph::LinkSource::System,
                        anchor: None,
                    },
                )
                .await
                .unwrap();
            assert!(created, "{key}");
        }
        tx.commit().await.unwrap();
        // (The CRM refuses comments on people, so their threads stay empty and the write probes
        // on them answer the same refusal before and after.)
        for key in KEYS.iter().filter(|k| !k.starts_with('P')) {
            let (s, b) = self
                .rest(
                    &maya,
                    "POST",
                    "/api/v1/comments",
                    Some(json!({"subject": key, "body_md": format!("Zephyr note on {key}")})),
                )
                .await;
            assert_eq!(s, 201, "{key}: {b}");
        }
        // The documents the indexer wrote, and the activity the consumers wrote.
        self.drain().await;
    }

    async fn drain(&self) {
        let report =
            wrapt_testkit::events::drain(&self.t.app.platform.events, &self.t.app.platform.db)
                .await
                .unwrap();
        assert!(report.blocked.is_empty(), "{report:?}");
    }

    async fn browser(&self, user: UserId) -> Cred {
        let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
        start.auth_time = Some(self.t.clock.now());
        let session = self
            .t
            .app
            .platform
            .identity
            .start_session(start)
            .await
            .unwrap();
        let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
        let csrf = support::authenticate(&self.t, &cookie)
            .await
            .csrf_token
            .unwrap();
        Cred::Session { cookie, csrf }
    }

    pub(super) async fn pat(&self, user: UserId, scopes: &[&str]) -> Cred {
        let token = self
            .t
            .app
            .platform
            .identity
            .tokens()
            .create(
                &support::session_cx(&self.t, user, Role::Member, 60),
                CreatePat {
                    name: "equivalence".to_owned(),
                    scopes: Some(scopes.iter().map(|s| s.parse().unwrap()).collect()),
                    expires_in_days: None,
                },
            )
            .await
            .unwrap()
            .token;
        Cred::Pat(token)
    }

    /// The grant shapes. Tom is a member and holds both personal-data classes, so a token's
    /// `dc:` scopes alone decide which class it carries.
    #[allow(clippy::too_many_lines)]
    async fn make_shapes(&self) -> Vec<Shape> {
        let pii_both = classes(&[DataClass::CrmPii, DataClass::AnalyticsPii]);
        let token_principal = |scopes: &[&str]| {
            let set = scope_set(scopes);
            Principal::new(TOM, Role::Member, PrincipalKind::Pat)
                .with_data_classes(pii_both.intersection(set.data_classes()))
                .with_scopes(set)
        };
        let mut shapes = Vec::new();

        // Sessions: no scopes, the user's own classes.
        let cookie = |c: Cred| Some(c);
        shapes.push(Shape {
            name: "member_session",
            principal: Principal::new(TOM, Role::Member, PrincipalKind::Session)
                .with_data_classes(pii_both),
            rest: cookie(self.browser(TOM).await),
            mcp: Some(McpCred::Pat(self.cli_pat(TOM).await)),
        });
        shapes.push(Shape {
            name: "admin_session",
            principal: Principal::new(MAYA, Role::Admin, PrincipalKind::Session)
                .with_data_classes(pii_both),
            rest: cookie(self.browser(MAYA).await),
            mcp: Some(McpCred::Pat(self.cli_pat(MAYA).await)),
        });
        // A member who holds no personal-data class (no REST route is shaped by it: it is the
        // same session as `member_session` for the CRM's routes; the in-process surfaces only).
        shapes.push(Shape {
            name: "member_no_classes",
            principal: Principal::new(TOM, Role::Member, PrincipalKind::Session),
            rest: None,
            mcp: None,
        });

        // Tokens.
        let read: Vec<&str> = [&["crm:read"][..], &GENERIC].concat();
        let write: Vec<&str> = [
            &["crm:read", "crm:write", "comments:write"][..],
            &GENERIC,
            &["dc:crm.pii"],
        ]
        .concat();
        for (name, scopes) in [
            ("pat_crm_read", [read.clone(), vec!["dc:crm.pii"]].concat()),
            ("pat_crm_write", write),
            ("pat_crm_read_no_class", read.clone()),
            (
                "pat_crm_read_pii_and_analytics",
                [read.clone(), vec!["dc:crm.pii", "dc:analytics.pii"]].concat(),
            ),
            (
                "pat_web_read_only",
                [&["web:read", "dc:crm.pii"][..], &GENERIC].concat(),
            ),
        ] {
            shapes.push(Shape {
                name,
                principal: token_principal(&scopes),
                rest: Some(self.pat(TOM, &scopes).await),
                mcp: match self.pat(TOM, &scopes).await {
                    Cred::Pat(t) => Some(McpCred::Pat(t)),
                    Cred::Session { .. } => None,
                },
            });
        }

        // Agents limited to one entity: stored entries use `module: "crm"` as they are stored
        // today. The scopes include the CRM write scope; classes come from the grant's `dc:`.
        for (name, key) in [
            ("agent_limit_person_p1", "P-1"),
            ("agent_limit_company_c1", "C-1"),
            ("agent_limit_deal_d1", "D-1"),
        ] {
            let limit = ResourceLimit::new([LimitedEntity {
                module: "crm".to_owned(),
                id: self.ids[key],
                reference: key.parse().unwrap(),
            }]);
            let scopes: Vec<&str> =
                [&["crm:read", "crm:write", "comments:write"][..], &GENERIC].concat();
            let creds = mcp::agent_with(
                &self.t,
                TOM,
                &format!("sbx-{name}"),
                AgentProfile {
                    toolsets: &["core", "crm", "crm-write", "comments"],
                    scopes: &scopes,
                    data_classes: &["crm.pii"],
                    resource_limit: Some(limit.clone()),
                    policies: json!({"*": {"mode": "direct"}}),
                },
            )
            .await;
            let expires = Timestamp::from_jiff(
                self.t
                    .clock
                    .now()
                    .as_jiff()
                    .checked_add(jiff::SignedDuration::from_secs(3600))
                    .unwrap(),
            );
            let agent = AgentScope::new(GrantId::new(), "TH-1".parse().unwrap(), expires)
                .with_resource_limit(limit);
            // The grant carries the class apart from its scopes; the principal's scope set holds it.
            let set = scope_set(&[&scopes[..], &["dc:crm.pii"]].concat());
            shapes.push(Shape {
                name,
                principal: Principal::new(TOM, Role::Member, PrincipalKind::Agent)
                    .with_data_classes(pii_both.intersection(set.data_classes()))
                    .with_scopes(set)
                    .with_agent(agent),
                // An agent token only reaches the sandbox listener's /mcp.
                rest: None,
                mcp: Some(McpCred::Agent(creds)),
            });
        }

        // The same limits on a principal that has no scopes. An agent always holds scopes, and
        // `directory` is no module a scope names, so the shapes above lose `P` and `C` before
        // the limit group can show; this principal reaches the limit alone (an in-process
        // principal only: a grant cannot be issued without scopes).
        for (name, key) in [
            ("unscoped_limit_person_p1", "P-1"),
            ("unscoped_limit_company_c1", "C-1"),
            ("unscoped_limit_deal_d1", "D-1"),
        ] {
            let limit = ResourceLimit::new([LimitedEntity {
                module: "crm".to_owned(),
                id: self.ids[key],
                reference: key.parse().unwrap(),
            }]);
            let expires = Timestamp::from_jiff(
                self.t
                    .clock
                    .now()
                    .as_jiff()
                    .checked_add(jiff::SignedDuration::from_secs(3600))
                    .unwrap(),
            );
            let agent = AgentScope::new(GrantId::new(), "TH-1".parse().unwrap(), expires)
                .with_resource_limit(limit);
            shapes.push(Shape {
                name,
                principal: Principal::new(TOM, Role::Member, PrincipalKind::Agent)
                    .with_data_classes(pii_both)
                    .with_agent(agent),
                rest: None,
                mcp: None,
            });
        }

        // A guest the restricted entities name; a guest holds no class and no scopes.
        shapes.push(Shape {
            name: "guest_listed_on_restricted",
            principal: Principal::new(GUEST, Role::Guest, PrincipalKind::Session),
            rest: None,
            mcp: None,
        });
        // As a sign-in gives them: with the plugins that are off.
        let off = self.t.app.platform.plugin_gate.sources_off();
        assert!(off.is_some(), "the contacts were compared");
        for shape in &mut shapes {
            shape.principal.sources_off.clone_from(&off);
        }
        shapes
    }

    /// The `cli` preset token a signed-in person would hold (what `wrapt login` stores).
    async fn cli_pat(&self, user: UserId) -> String {
        mcp::pat(&self.t, user).await
    }

    pub(super) fn cx(&self, p: &Principal) -> Ctx {
        let clock: Arc<dyn Clock> = self.t.clock.clone();
        Ctx::builder(Actor::User { user_id: p.user_id }, p.clone(), clock)
            .build()
            .unwrap()
    }

    // ------------------------------------------------------------------------------ REST

    pub(super) async fn rest(
        &self,
        cred: &Cred,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let (status, text) = self.rest_text(cred, method, uri, body).await;
        let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        (status, value)
    }

    async fn rest_text(
        &self,
        cred: &Cred,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (u16, String) {
        let mut b = Request::builder().method(method).uri(uri);
        match cred {
            Cred::Session { cookie, csrf } => {
                b = b.header(header::COOKIE, cookie);
                if method != "GET" {
                    b = b
                        .header(header::ORIGIN, support::APP_ORIGIN)
                        .header("x-csrf-token", csrf);
                }
            }
            Cred::Pat(token) => b = b.header(header::AUTHORIZATION, format!("Bearer {token}")),
        }
        let request = match body {
            Some(v) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&v).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let res = send(&self.app, request, None).await;
        let status = res.status().as_u16();
        (status, support::body_text(res).await)
    }

    async fn rest_crm(&self, cred: &Cred) -> Seen {
        let mut seen = Seen::default();
        for key in KEYS {
            let uri = match &key[..1] {
                "C" => format!("/api/v1/companies/{key}"),
                "P" => format!("/api/v1/people/{key}"),
                "D" => format!("/api/v1/deals/{key}"),
                _ => continue,
            };
            if self.rest(cred, "GET", &uri, None).await.0 == 200 {
                seen.visible.insert(format!("get:{key}"));
            }
        }
        for (list, tag) in [
            ("companies", "list-companies"),
            ("people", "list-people"),
            ("deals", "list-deals"),
        ] {
            let (s, text) = self
                .rest_text(cred, "GET", &format!("/api/v1/{list}?limit=100"), None)
                .await;
            if s == 200 {
                seen.visible.extend(tagged(tag, keys_in(&text)));
            }
        }
        for entity in ["companies", "contacts", "deals"] {
            let (s, text) = self
                .rest_text(
                    cred,
                    "GET",
                    &format!("/api/v1/crm/export?entity={entity}"),
                    None,
                )
                .await;
            if s == 200 {
                seen.visible.extend(tagged("export", keys_in(&text)));
            }
        }
        // Writable: the CRM's PATCH with an empty change set reaches the write checks (the
        // answer is a 2xx or a 4xx that is neither the not-found nor the forbidden of the
        // checks) and changes nothing.
        for key in KEYS {
            let uri = match &key[..1] {
                "C" => format!("/api/v1/companies/{key}"),
                "P" => format!("/api/v1/people/{key}"),
                "D" => format!("/api/v1/deals/{key}"),
                _ => continue,
            };
            let (s, text) = self.rest_text(cred, "PATCH", &uri, Some(json!({}))).await;
            if write_allowed(
                &format!("PATCH {uri}"),
                &s.to_string(),
                REST_PATCH_ALLOWED,
                REST_REFUSED,
                &text,
            ) {
                seen.writable.insert(format!("patch:{key}"));
            }
        }
        seen
    }

    pub(super) async fn rest_refs(&self, cred: &Cred) -> Seen {
        let mut seen = Seen::default();
        for key in KEYS {
            let (s, b) = self
                .rest(cred, "GET", &format!("/api/v1/refs/{key}"), None)
                .await;
            if s == 200 && b["state"] != "unavailable" {
                seen.visible
                    .insert(format!("ref:{key}={}", b["state"].as_str().unwrap_or("?")));
            }
            let (s, b) = self
                .rest(cred, "GET", &format!("/api/v1/refs/{key}/links"), None)
                .await;
            if s == 200 {
                seen.visible.insert(format!("links-page:{key}"));
                seen.visible.extend(
                    keys_in(&b.to_string())
                        .into_iter()
                        .filter(|k| k != key)
                        .map(|k| format!("link:{key}>{k}")),
                );
            }
        }
        seen
    }

    async fn rest_comments(&self, cred: &Cred) -> Seen {
        let mut seen = Seen::default();
        for key in KEYS {
            let (s, b) = self
                .rest(
                    cred,
                    "GET",
                    &format!("/api/v1/comments?subject={key}&limit=50"),
                    None,
                )
                .await;
            // Every subject has a comment, so a readable thread is never empty.
            if s == 200 && b["items"].as_array().is_some_and(|i| !i.is_empty()) {
                seen.visible.insert(format!("comments:{key}"));
            }
        }
        // Writable: posting a comment (the next measurement posts again; a thread's emptiness
        // is all the read side records).
        for key in KEYS {
            let (s, text) = self
                .rest_text(
                    cred,
                    "POST",
                    "/api/v1/comments",
                    Some(json!({"subject": key, "body_md": "Zephyr probe"})),
                )
                .await;
            if write_allowed(
                &format!("POST comment on {key}"),
                &s.to_string(),
                &["201"],
                REST_REFUSED,
                &text,
            ) {
                seen.writable.insert(format!("comment:{key}"));
            }
        }
        seen
    }

    // -------------------------------------------------------------------------------- MCP

    async fn tool(&self, cred: &McpCred, name: &str, args: Value) -> Value {
        let response = match cred {
            McpCred::Pat(token) => {
                send(&self.app, mcp::call(HOST, Some(token), name, args), None).await
            }
            McpCred::Agent(agent) => {
                let request = mcp::request(
                    SANDBOX_HOST,
                    Some(&agent.token),
                    Some(&agent.sandbox),
                    "tools/call",
                    Some(name),
                    json!({"name": name, "arguments": args}),
                );
                send(&self.sandbox, request, None).await
            }
        };
        assert_eq!(response.status(), StatusCode::OK, "{name}");
        body_json(response).await
    }

    /// The error code of a failed tool call; `None` when it succeeded.
    fn tool_error(body: &Value) -> Option<String> {
        if body["error"].is_object() {
            return Some(format!("rpc:{}", body["error"]["code"]));
        }
        if body["result"]["isError"] == true {
            let text = body["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or("{}");
            let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
            return Some(v["code"].as_str().unwrap_or("error").to_owned());
        }
        None
    }

    /// The CLI's CRM commands: the same MCP tools with the arguments `apps/cli/src/crm.rs`
    /// builds, and the export route (a token only: a session has no CLI).
    async fn cli(&self, shape: &Shape) -> Option<Seen> {
        let cred = shape.mcp.as_ref()?;
        let mut seen = Seen::default();
        // `wrapt crm board`, `wrapt crm company search`.
        for (tag, args) in [
            ("board", json!({"view": "board"})),
            ("company-search", json!({})),
        ] {
            let b = self.tool(cred, "crm_search", args).await;
            if Self::tool_error(&b).is_none() {
                seen.visible.extend(tagged(tag, keys_in(&b.to_string())));
            }
        }
        // `wrapt crm company show`.
        for key in KEYS.iter().filter(|k| k.starts_with('C')) {
            let b = self
                .tool(cred, "crm_get_company", json!({ "company": key }))
                .await;
            if Self::tool_error(&b).is_none() {
                seen.visible.insert(format!("show:{key}"));
            }
        }
        // `wrapt links`.
        for key in KEYS {
            let b = self.tool(cred, "links_list", json!({ "ref": key })).await;
            if Self::tool_error(&b).is_none() {
                seen.visible.insert(format!("links-page:{key}"));
                seen.visible.extend(
                    keys_in(&b.to_string())
                        .into_iter()
                        .filter(|k| k != key)
                        .map(|k| format!("link:{key}>{k}")),
                );
            }
        }
        // `wrapt crm export` (REST, bearer token).
        if let McpCred::Pat(token) = cred {
            for entity in ["companies", "contacts", "deals"] {
                let (s, text) = self
                    .rest_text(
                        &Cred::Pat(token.clone()),
                        "GET",
                        &format!("/api/v1/crm/export?entity={entity}"),
                        None,
                    )
                    .await;
                if s == 200 {
                    seen.visible.extend(tagged("export", keys_in(&text)));
                }
            }
        }
        Some(seen)
    }

    async fn mcp(&self, shape: &Shape) -> Option<Seen> {
        let cred = shape.mcp.as_ref()?;
        let mut seen = Seen::default();
        for kind in ["company", "person", "deal"] {
            let b = self
                .tool(cred, "crm_search", json!({"kind": kind, "limit": 100}))
                .await;
            if Self::tool_error(&b).is_none() {
                seen.visible.extend(tagged(
                    &format!("crm-search-{kind}"),
                    keys_in(&b.to_string()),
                ));
            }
        }
        for key in KEYS {
            let b = self
                .tool(cred, "crm_timeline", json!({ "company": key }))
                .await;
            if Self::tool_error(&b).is_none() {
                seen.visible.insert(format!("timeline:{key}"));
            }
            let b = self
                .tool(cred, "comments_list", json!({ "subject": key }))
                .await;
            if Self::tool_error(&b).is_none()
                && b["result"]["structuredContent"]["items"]
                    .as_array()
                    .is_some_and(|i| !i.is_empty())
            {
                seen.visible.insert(format!("comments:{key}"));
            }
        }
        let b = self
            .tool(cred, "search_query", json!({"q": "zephyr", "limit": 100}))
            .await;
        if Self::tool_error(&b).is_none() {
            seen.visible
                .extend(tagged("search", keys_in(&b.to_string())));
        }
        // Writable: the CRM write tool with an unchanged name (a no-op that reaches the write
        // checks) and a comment. The answer is the code, so a change of state does not matter.
        for key in KEYS.iter().filter(|k| !k.starts_with('T')) {
            let b = self
                .tool(
                    cred,
                    "crm_propose_field",
                    json!({"target": key, "field": "name", "value": "Zephyr probe",
                        "idempotency_key": format!("probe-{key}-{}", Uuid::now_v7())}),
                )
                .await;
            if write_allowed(
                &format!("MCP crm_propose_field on {key}"),
                &Self::tool_error(&b).unwrap_or_else(|| "ok".to_owned()),
                MCP_PROPOSE_ALLOWED,
                MCP_REFUSED,
                &b.to_string(),
            ) {
                seen.writable.insert(format!("propose:{key}"));
            }
        }
        for key in KEYS {
            let b = self
                .tool(
                    cred,
                    "comments_create",
                    json!({"subject": key, "body_md": "Zephyr probe",
                        "idempotency_key": format!("probe-c-{key}-{}", Uuid::now_v7())}),
                )
                .await;
            if write_allowed(
                &format!("MCP comments_create on {key}"),
                &Self::tool_error(&b).unwrap_or_else(|| "ok".to_owned()),
                MCP_COMMENT_ALLOWED,
                MCP_REFUSED,
                &b.to_string(),
            ) {
                seen.writable.insert(format!("comment:{key}"));
            }
        }
        Some(seen)
    }

    // ------------------------------------------------------------------------ in-process

    fn key_of(&self, id: Uuid) -> Option<&'static str> {
        self.ids.iter().find(|(_, v)| **v == id).map(|(k, _)| *k)
    }

    async fn graph(&self, p: &Principal) -> Seen {
        let graph = &self.t.app.platform.graph;
        let db = &self.t.app.platform.db;
        let cx = self.cx(p);
        let mut seen = Seen::default();
        let mut tx = Tx::begin(db, LINK_SCHEMA, &cx).await.unwrap();
        for key in KEYS {
            let r: Ref = key.parse().unwrap();
            let res = graph.resolve_one(&mut tx, p, &r).await.unwrap();
            if res.state != ResolveState::Unavailable {
                seen.visible
                    .insert(format!("resolve:{key}={:?}", res.state));
            }
        }
        let ids: Vec<Uuid> = self.ids.values().copied().collect();
        for id in graph.filter_visible(&mut tx, p, &ids).await.unwrap() {
            seen.visible
                .insert(format!("visible:{}", self.key_of(id).unwrap()));
        }
        // Links and backlinks of every entity (the task's links point at the CRM entities; the
        // CRM entities' backlinks point at the task).
        for key in KEYS {
            let q = LinksQuery {
                limit: 200,
                ..LinksQuery::default()
            };
            if let Ok(page) = graph.links(&mut tx, p, self.ids[key], &q).await {
                seen.visible.insert(format!("links-page:{key}"));
                for item in page.items {
                    seen.visible
                        .insert(format!("link:{key}>{}", item.other.canonical_ref));
                }
            }
        }
        tx.rollback().await.unwrap();
        // Writable: the link write's readability check, in a transaction that is rolled back.
        for key in KEYS.iter().filter(|k| !k.starts_with('T')) {
            let mut tx = Tx::begin(db, LINK_SCHEMA, &cx).await.unwrap();
            let linked = graph
                .link(
                    &mut tx,
                    Access::Viewer(p),
                    NewLink {
                        from: self.ids["T-1"],
                        to: self.ids[key],
                        kind: "relates_to".to_owned(),
                        source: wrapt_graph::LinkSource::User,
                        anchor: None,
                    },
                )
                .await;
            if linked.is_ok() {
                seen.writable.insert(format!("link:T-1>{key}"));
            }
            tx.rollback().await.unwrap();
        }
        seen
    }

    /// `can_see` and `decide(Write)` on the facts the graph stores for every entity.
    #[allow(clippy::type_complexity)]
    async fn authz(&self, p: &Principal) -> Seen {
        let rows: Vec<(Uuid, String, String, Vec<Uuid>, Option<String>)> = sqlx::query_as(
            "SELECT id, module, visibility, acl_principals, data_class FROM graph.entity",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap();
        let mut seen = Seen::default();
        for (id, module, visibility, acl, class) in rows {
            let Some(key) = self.key_of(id) else { continue };
            let resource = Resource {
                id,
                module: &module,
                visibility: Visibility::parse(&visibility).unwrap(),
                acl_principals: &acl,
                data_class: class.as_deref().and_then(|c| c.parse().ok()),
            };
            if can_see(p, &resource, Visible::Existence) {
                seen.visible.insert(format!("exists:{key}"));
            }
            if can_see(p, &resource, Visible::Content) {
                seen.visible.insert(format!("content:{key}"));
            }
            if decide(p, Action::Write, &resource) == Decision::Allow {
                seen.writable.insert(format!("write:{key}"));
            }
            if decide(p, Action::Comment, &resource) == Decision::Allow {
                seen.writable.insert(format!("comment:{key}"));
            }
        }
        seen
    }

    async fn search(&self, p: &Principal) -> Seen {
        let mut seen = Seen::default();
        let request = SearchRequest {
            q: "zephyr".to_owned(),
            kinds: None,
            facets: None,
            mode: wrapt_search_api::Mode::Lexical,
            group: wrapt_search_api::Group::None,
            limit: Some(100),
            cursor: None,
            project: None,
        };
        if let Ok(page) = self.search.query_page(&self.cx(p), request).await {
            for group in &page.results.groups {
                for hit in &group.items {
                    if KEYS.contains(&hit.reference.as_str()) {
                        seen.visible.insert(format!("hit:{}", hit.reference));
                    }
                }
            }
        }
        seen
    }

    #[allow(clippy::type_complexity)]
    async fn realtime(&self, p: &Principal) -> Seen {
        let mut seen = Seen::default();
        let mut topics: Vec<(String, String)> = Vec::new();
        for key in KEYS {
            for kind in ["entity", "links", "activity"] {
                topics.push((format!("{kind}:{key}"), format!("{kind}:{key}")));
            }
        }
        for collection in ["companies", "people", "deals"] {
            topics.push((
                format!("collection:{collection}"),
                format!("collection:{collection}"),
            ));
        }
        let batch: Vec<(String, Topic)> = topics
            .iter()
            .map(|(id, t)| (id.clone(), Topic::parse(t).unwrap()))
            .collect();
        let decisions = self
            .authorizer
            .authorize(p, &batch, AuthorizeMode::Subscribe)
            .await
            .unwrap();
        for ((name, _), d) in topics.iter().zip(decisions) {
            if matches!(d, RtDecision::Allow | RtDecision::AllowAs(_)) {
                seen.visible.insert(format!("subscribe:{name}"));
            }
        }
        // The per-message rule: the hub judges a `change` frame or an activity notice with the
        // entity's stored snapshot and the module its registry assigns to the ref.
        let rows: Vec<(Uuid, String, Vec<Uuid>, Option<String>, Vec<String>)> = sqlx::query_as(
            "SELECT id, visibility, acl_principals, data_class, data_classes FROM graph.entity",
        )
        .fetch_all(self.t.test.admin())
        .await
        .unwrap();
        for (id, visibility, principals, data_class, data_classes) in rows {
            let Some(key) = self.key_of(id) else { continue };
            let mut acl = if visibility == "restricted" {
                AclSnapshot::restricted(principals)
            } else {
                AclSnapshot::org()
            };
            acl.data_class = data_class;
            acl.data_classes = data_classes;
            let module = self.registry.module_str(&key.parse().unwrap());
            let mut inputs = VisInputs::new(acl, module);
            inputs.id = Some(id);
            if can_see_content(p, &inputs) {
                seen.visible.insert(format!("message:{key}"));
            }
        }
        seen
    }

    async fn events(&self, p: &Principal) -> Seen {
        let mut seen = Seen::default();
        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT DISTINCT a.subject_ref FROM events.activity a WHERE ",
        );
        wrapt_graph::sql::push_activity_visible(&mut qb, p, "a").unwrap();
        let rows: Vec<(String,)> = qb
            .build_query_as()
            .fetch_all(self.t.test.admin())
            .await
            .unwrap();
        for (subject,) in rows {
            if KEYS.contains(&subject.as_str()) {
                seen.visible.insert(format!("activity:{subject}"));
            }
        }
        seen
    }

    // -------------------------------------------------------------------------------- all

    async fn measure(&self) -> Matrix {
        let mut matrix = Matrix::new();
        for shape in &self.shapes {
            let p = &shape.principal;
            let mut put = |surface: &'static str, seen: Seen| {
                matrix.insert((shape.name.to_owned(), surface), seen);
            };
            // Reads first, then the write probes, on every surface that has both, so a probe of
            // one shape cannot change what the next shape reads (every subject has a comment
            // already, which is all the read side records).
            if let Some(cred) = &shape.rest {
                put("rest_crm", self.rest_crm(cred).await);
                put("rest_refs", self.rest_refs(cred).await);
                put("rest_comments", self.rest_comments(cred).await);
            }
            if let Some(seen) = self.mcp(shape).await {
                put("mcp", seen);
            }
            if let Some(seen) = self.cli(shape).await {
                put("cli", seen);
            }
            put("graph", self.graph(p).await);
            put("authz", self.authz(p).await);
            put("search", self.search(p).await);
            put("realtime", self.realtime(p).await);
            put("events", self.events(p).await);
        }
        matrix
    }
}

fn diff(before: &Matrix, after: &Matrix) -> Vec<String> {
    let mut out = Vec::new();
    for (key, a) in before {
        let b = after.get(key).cloned().unwrap_or_default();
        if *a == b {
            continue;
        }
        let mut lines = vec![format!("{} / {}", key.0, key.1)];
        for (what, x, y) in [
            ("visible", &a.visible, &b.visible),
            ("writable", &a.writable, &b.writable),
        ] {
            let lost: Vec<_> = x.difference(y).cloned().collect();
            let gained: Vec<_> = y.difference(x).cloned().collect();
            if !lost.is_empty() {
                lines.push(format!(
                    "    {what} lost after the flip:   {}",
                    lost.join(" ")
                ));
            }
            if !gained.is_empty() {
                lines.push(format!(
                    "    {what} gained after the flip: {}",
                    gained.join(" ")
                ));
            }
        }
        out.push(lines.join("\n"));
    }
    out
}

fn cell<'a>(m: &'a Matrix, shape: &str, surface: &'static str) -> &'a Seen {
    m.get(&(shape.to_owned(), surface))
        .unwrap_or_else(|| panic!("no measurement for {shape} / {surface}"))
}

/// The crm-owned measurement is not trivial: scoped shapes see some entities and not others.
fn assert_meaningful(m: &Matrix) {
    let has = |shape, surface, token: &str| cell(m, shape, surface).visible.contains(token);
    // A session sees the plain company, the person and the deal; the member does not see the
    // restricted ones, the admin and the guest do.
    assert!(has("member_session", "graph", "visible:C-1"));
    assert!(!has("member_session", "graph", "visible:C-2"));
    assert!(has("admin_session", "graph", "visible:C-2"));
    assert!(has("guest_listed_on_restricted", "graph", "visible:C-2"));
    assert!(!has("guest_listed_on_restricted", "graph", "visible:C-1"));
    // The token with the CRM scope reads the plain entities and the class-gated ones only with
    // the class.
    assert!(has("pat_crm_read", "graph", "visible:C-1"));
    assert!(has("pat_crm_read", "graph", "visible:C-3"));
    assert!(!has("pat_crm_read_no_class", "graph", "visible:C-3"));
    assert!(has("pat_crm_read_no_class", "graph", "visible:C-1"));
    assert!(has("pat_crm_read", "authz", "content:P-1"));
    // Reading is not writing: a read token cannot write, a write token can.
    assert!(cell(m, "pat_crm_read", "authz").writable.is_empty());
    assert!(
        cell(m, "pat_crm_write", "authz")
            .writable
            .contains("write:C-1")
    );
    // A token without the CRM module sees no `P`, `C` or `D` at all, on every surface.
    for surface in [
        "rest_crm",
        "rest_refs",
        "rest_comments",
        "mcp",
        "cli",
        "graph",
        "authz",
        "search",
        "realtime",
        "events",
    ] {
        let seen = cell(m, "pat_web_read_only", surface);
        assert!(
            seen.visible
                .iter()
                .chain(&seen.writable)
                .all(|t| !t.contains("C-") && !t.contains("P-") && !t.contains("D-")),
            "web:read sees CRM entities on {surface}: {seen:?}"
        );
    }
    // A limit on one entity: among the CRM's modules only that entity (graph and authz).
    for (shape, only) in [
        ("agent_limit_person_p1", "P-1"),
        ("agent_limit_company_c1", "C-1"),
        ("agent_limit_deal_d1", "D-1"),
    ] {
        for surface in ["graph", "authz"] {
            let crm_seen: BTreeSet<String> = cell(m, shape, surface)
                .visible
                .iter()
                .filter(|t| t.contains("C-") || t.contains("P-") || t.contains("D-"))
                .filter(|t| !t.starts_with("link"))
                .filter_map(|t| keys_in(t).into_iter().next())
                .collect();
            assert_eq!(
                crm_seen,
                BTreeSet::from([only.to_owned()]),
                "{shape} / {surface}"
            );
        }
    }
    // The link write reaches the entities a token with the Tasks and CRM read scopes can read.
    assert!(
        cell(m, "pat_crm_read", "graph")
            .writable
            .contains("link:T-1>C-1")
    );
    assert!(
        !cell(m, "pat_web_read_only", "graph")
            .writable
            .contains("link:T-1>C-1")
    );
    // Without scopes, a limit on one entity leaves that entity of the CRM's three prefixes.
    for (shape, only) in [
        ("unscoped_limit_person_p1", "P-1"),
        ("unscoped_limit_company_c1", "C-1"),
        ("unscoped_limit_deal_d1", "D-1"),
    ] {
        let crm_seen: BTreeSet<String> = cell(m, shape, "authz")
            .visible
            .iter()
            .filter(|t| t.starts_with("content:"))
            .filter_map(|t| keys_in(t).into_iter().next())
            .filter(|k| !k.starts_with('T'))
            .collect();
        assert_eq!(crm_seen, BTreeSet::from([only.to_owned()]), "{shape}");
    }
    // Every surface of a shape that has it shows something for a session.
    for surface in [
        "rest_crm",
        "rest_refs",
        "rest_comments",
        "mcp",
        "cli",
        "search",
        "realtime",
        "events",
    ] {
        assert!(
            cell(m, "member_session", surface)
                .visible
                .iter()
                .any(|t| t.contains("C-1")),
            "the member sees C-1 on {surface}"
        );
    }
}

#[tokio::test]
async fn authz_equivalence() {
    let w = World::new().await;
    // The world is built by the code under test on a database the real R2 migrations produced:
    // `P` and `C` belong to `directory`. The "before" state is release R1's: the same database put
    // back with `r2_shape::unflip` (owner `crm` on the prefixes and on every row). The "after"
    // state is the real flip: the graph migration of R2 run on it, not the fixture's simulation.
    support::r2_shape::unflip(&w.t.test).await;
    let before = w.measure().await;
    assert_meaningful(&before);

    sqlx::raw_sql(sqlx::AssertSqlSafe(crate::flip::migration(
        "crates/platform/graph/migrations/20261208100000_people_organizations_owned_by_directory.sql",
    )))
    .execute(w.t.test.admin())
    .await
    .unwrap();
    // The registry the app holds is the code's, not a database row: a flipped database is what a
    // rolled-back release starts on. Nothing is restarted.
    let after = w.measure().await;
    let differences = diff(&before, &after);
    assert!(
        differences.is_empty(),
        "{} of {} (shape, surface) pairs differ after `P` and `C` move to `directory`:\n{}",
        differences.len(),
        before.len(),
        differences.join("\n")
    );
}
