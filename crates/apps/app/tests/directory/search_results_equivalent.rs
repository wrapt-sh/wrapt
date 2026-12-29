//! The search surface of release R2 equals release R1's (plan DR5b task 6, ADR-0126 sections 9
//! and 12): people and companies are indexed by the Directory's provider instead of the CRM's,
//! and what every grant shape finds, and the documents behind it, must not change.
//!
//! One fictional world is built through the CRM's real code in one scratch database (companies
//! with domains, owners and deals; people with role titles, an own title, several and
//! mixed-case addresses and a second affiliation; one company restricted to an administrator and
//! a guest, one person and company of data class `crm.pii`). For every grant shape of DR5a's
//! matrix (a member and an administrator session, tokens with `crm:read`, `crm:write`, `crm:read`
//! without the class and with `analytics.pii`, `web:read` only, scoped agents and unscoped
//! principals limited to a `P-`, a `C-` and a `D-`, a member without classes, a guest on an ACL)
//! the test records what the search service (`query_page`), the REST route, the MCP tool
//! `search_query` and the CLI's `crm_search` calls (`crm board`, `crm company search`) return for
//! four queries, and the document rows the index holds for every entity. The expectation,
//! `search_results_equivalent.expected.json`, was recorded on release R1 (before the
//! Directory took over the people and company documents) and must pass unchanged on
//! release R2. Set `WRAPT_RECORD_SEARCH` to a directory to write the expectation files instead.
//!
//! The same world checks the provider's documents themselves (`documents()` of the provider the
//! platform holds for each `P`, `C` and `D` entity), recorded in
//! `search_documents_equivalent.expected.json`. Needs `WRAPT_TEST_DATABASE_URL`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_app::ProcessRole;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, LimitedEntity, Principal, PrincipalKind, ResourceLimit,
    Role, Scope, ScopeSet,
};
use wrapt_core::refs::Ref;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::CreateCompany;
use wrapt_http::HttpApp;
use wrapt_http::ratelimit::RateQuota;
use wrapt_identity::{CreatePat, GrantTarget};
use wrapt_search_api::SearchRequest;
use wrapt_testkit::TestDb;

use crate::support::mcp::{self, AgentCreds, AgentProfile};
use crate::support::{self, MAYA, TOM, TestApp, body_json, send};

const HOST: &str = "localhost:5173";
const SANDBOX_HOST: &str = "localhost:8081";

/// Every entity of the world, by key.
pub(crate) const KEYS: [&str; 10] = [
    "C-1", "C-2", "C-3", "P-1", "P-2", "P-3", "P-4", "P-5", "D-1", "D-2",
];

/// The queries every surface answers: a word in every name, an address (found only through the
/// class-gated document), a domain and a person's full name.
const QUERIES: [&str; 4] = [
    "zephyr",
    "zed1@zephyr.example",
    "zephyr-plain.example",
    "Zed Zephyr Four",
];

/// A guest the restricted entities name.
const GUEST: UserId = UserId::from_uuid(Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_d0a1));

#[derive(Clone)]
enum Cred {
    Session { cookie: String },
    Pat(String),
}

#[derive(Clone)]
enum McpCred {
    Pat(String),
    Agent(AgentCreds),
}

struct Shape {
    name: &'static str,
    principal: Principal,
    rest: Option<Cred>,
    mcp: Option<McpCred>,
}

pub(crate) struct World {
    pub(crate) t: TestApp,
    app: HttpApp,
    sandbox: HttpApp,
    pub(crate) ids: BTreeMap<&'static str, Uuid>,
    search: wrapt_search::Search,
    shapes: Vec<Shape>,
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

/// The hits of a search answer, in rank order: every object that has a `ref`, a `kind` and a
/// `title`, reduced to what a person sees.
fn hits_of(v: &Value, out: &mut Vec<Value>) {
    match v {
        Value::Object(map) => {
            if map.contains_key("ref") && map.contains_key("kind") && map.contains_key("title") {
                out.push(json!({
                    "ref": map["ref"], "kind": map["kind"], "title": map["title"],
                    "subtitle": map.get("subtitle").cloned().unwrap_or(Value::Null),
                }));
            } else {
                for child in map.values() {
                    hits_of(child, out);
                }
            }
        }
        Value::Array(items) => {
            for child in items {
                hits_of(child, out);
            }
        }
        _ => {}
    }
}

fn hits(v: &Value) -> Value {
    let mut out = Vec::new();
    hits_of(v, &mut out);
    Value::Array(out)
}

const GENERIC: [&str; 5] = [
    "links:read",
    "comments:read",
    "search:read",
    "inbox:read",
    "tasks:read",
];

impl World {
    pub(crate) async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let mut cfg = support::config(
            &test,
            &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081")],
        );
        cfg.http.rate_limits.token = RateQuota::new(10_000, 1, 10_000);
        cfg.http.rate_limits.agent_write = RateQuota::new(10_000, 1, 10_000);
        cfg.http.rate_limits.agent = RateQuota::new(10_000, 1, 10_000);
        // Search is an expensive route; a token that asks for many queries must not be throttled.
        cfg.http.rate_limits.expensive = RateQuota::new(10_000, 1, 10_000);
        let t = support::build_on(test, cfg, ProcessRole::Server, vec![]).await;
        let system = Ctx::system("search.equivalence", t.clock.clone());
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
        let mut w = Self {
            search: wrapt_search::Search::new(wrapt_search::SearchDeps {
                db: t.app.platform.db.clone(),
                graph: t.app.platform.graph.clone(),
                projects: None,
            }),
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

    /// The fictional world, through the CRM service.
    async fn build(&mut self, system: &Ctx) {
        let crm = wrapt_app::modules::crm::service(&self.t.app.platform);
        // C-1 plain with a deal, an owner and a second domain; C-2 restricted with a deal; C-3 of
        // data class crm.pii without a deal. Every name carries "zephyr".
        let companies = [
            (
                "Zephyr Plain Works",
                "zephyr-plain.example",
                vec!["plain-alt.example"],
                true,
                Some(MAYA),
            ),
            (
                "Zephyr Restricted Works",
                "zephyr-restricted.example",
                vec![],
                true,
                None,
            ),
            (
                "Zephyr Classified Works",
                "zephyr-classified.example",
                vec![],
                false,
                Some(TOM),
            ),
        ];
        for (name, website, domains, deal, owner) in companies {
            let mut c = json!({"name": name, "website": website, "domains": domains});
            if deal {
                c["deal"] = json!({});
            }
            if let Some(owner) = owner {
                c["owner_id"] = json!(owner.as_uuid());
            }
            let c: CreateCompany = body_of(c);
            crm.create_company(system, c).await.unwrap();
        }
        // P-1 (role title, an own title that the role wins over, later a second, primary
        // affiliation), P-2 (own title only), P-3 (no title).
        for (n, who, title) in [
            (1, "Plain", Some("VP Zephyr")),
            (2, "Restricted", None),
            (3, "Classified", None),
        ] {
            let person = json!({"full_name": format!("Zed Zephyr {who}"),
                "emails": [{"email": format!("zed{n}@zephyr.example")}]});
            let mut input = json!({ "person": person });
            if let Some(title) = title {
                input["title"] = json!(title);
            }
            crm.add_contact(system, &format!("C-{n}"), body_of(input))
                .await
                .unwrap();
        }
        // P-4: two addresses, one with capitals, an affiliation that is the primary contact.
        crm.add_contact(
            system,
            "C-1",
            body_of(json!({"person": {"full_name": "Zed Zephyr Four",
                "emails": [{"email": "Zed.Four@Zephyr.example"}, {"email": "zed4b@zephyr.example"}]},
                "title": "Head of Zephyr", "is_primary_contact": true})),
        )
        .await
        .unwrap();
        // P-5: no company.
        crm.create_person(
            system,
            body_of(json!({"full_name": "Zed Zephyr Solo",
                "emails": [{"email": "solo@zephyr.example"}]})),
        )
        .await
        .unwrap();
        // P-1 also works at C-2, as its primary contact, so that is the company its subtitle names.
        crm.add_contact(
            system,
            "C-2",
            body_of(json!({"person": "P-1", "title": "Advisor", "is_primary_contact": true})),
        )
        .await
        .unwrap();

        let db = self.t.test.admin();
        // Own titles (the role of an affiliation wins over them).
        sqlx::query("UPDATE crm.person SET title = 'Own title' WHERE number IN (1, 2)")
            .execute(db)
            .await
            .unwrap();
        // C-2, P-2 and D-2 are restricted to the administrator and the guest; C-3 and P-3 carry
        // the personal-data class. The CRM's tables, the Directory's copy (a row exists only
        // from release R1 on a database the Directory mirrored into) and the graph hold the
        // same facts.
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
        self.drain().await;
    }

    pub(crate) async fn drain(&self) {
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
        // The session must authenticate (it creates the user's CSRF token).
        support::authenticate(&self.t, &cookie).await;
        Cred::Session { cookie }
    }

    async fn pat(&self, user: UserId, scopes: &[&str]) -> Cred {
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

    /// The grant shapes of DR5a's matrix (`authz_equivalence.rs`).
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
        shapes.push(Shape {
            name: "member_session",
            principal: Principal::new(TOM, Role::Member, PrincipalKind::Session)
                .with_data_classes(pii_both),
            rest: Some(self.browser(TOM).await),
            mcp: Some(McpCred::Pat(mcp::pat(&self.t, TOM).await)),
        });
        shapes.push(Shape {
            name: "admin_session",
            principal: Principal::new(MAYA, Role::Admin, PrincipalKind::Session)
                .with_data_classes(pii_both),
            rest: Some(self.browser(MAYA).await),
            mcp: Some(McpCred::Pat(mcp::pat(&self.t, MAYA).await)),
        });
        shapes.push(Shape {
            name: "member_no_classes",
            principal: Principal::new(TOM, Role::Member, PrincipalKind::Session),
            rest: None,
            mcp: None,
        });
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
            let token = match self.pat(TOM, &scopes).await {
                Cred::Pat(t) => t,
                Cred::Session { .. } => unreachable!(),
            };
            shapes.push(Shape {
                name,
                principal: token_principal(&scopes),
                rest: Some(Cred::Pat(token.clone())),
                mcp: Some(McpCred::Pat(token)),
            });
        }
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
            let agent = AgentScope::new(GrantId::new(), "TH-1".parse().unwrap(), self.expiry())
                .with_resource_limit(limit);
            let set = scope_set(&[&scopes[..], &["dc:crm.pii"]].concat());
            shapes.push(Shape {
                name,
                principal: Principal::new(TOM, Role::Member, PrincipalKind::Agent)
                    .with_data_classes(pii_both.intersection(set.data_classes()))
                    .with_scopes(set)
                    .with_agent(agent),
                rest: None,
                mcp: Some(McpCred::Agent(creds)),
            });
        }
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
            let agent = AgentScope::new(GrantId::new(), "TH-1".parse().unwrap(), self.expiry())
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
        shapes.push(Shape {
            name: "guest_listed_on_restricted",
            principal: Principal::new(GUEST, Role::Guest, PrincipalKind::Session),
            rest: None,
            mcp: None,
        });
        shapes
    }

    fn expiry(&self) -> Timestamp {
        Timestamp::from_jiff(
            self.t
                .clock
                .now()
                .as_jiff()
                .checked_add(jiff::SignedDuration::from_secs(3600))
                .unwrap(),
        )
    }

    fn cx(&self, p: &Principal) -> Ctx {
        let clock: Arc<dyn Clock> = self.t.clock.clone();
        Ctx::builder(Actor::User { user_id: p.user_id }, p.clone(), clock)
            .build()
            .unwrap()
    }

    async fn rest_text(&self, cred: &Cred, uri: &str) -> (u16, String) {
        let mut b = Request::builder().method("GET").uri(uri);
        match cred {
            Cred::Session { cookie, .. } => b = b.header(header::COOKIE, cookie),
            Cred::Pat(token) => b = b.header(header::AUTHORIZATION, format!("Bearer {token}")),
        }
        let res = send(&self.app, b.body(Body::empty()).unwrap(), None).await;
        let status = res.status().as_u16();
        (status, support::body_text(res).await)
    }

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

    fn tool_failed(body: &Value) -> bool {
        body["error"].is_object() || body["result"]["isError"] == true
    }

    /// What the search service finds for `q` as `p`.
    async fn query_page(&self, p: &Principal, q: &str) -> Value {
        let request = SearchRequest {
            q: q.to_owned(),
            kinds: None,
            facets: None,
            mode: wrapt_search_api::Mode::Lexical,
            group: wrapt_search_api::Group::None,
            limit: Some(100),
            cursor: None,
            project: None,
        };
        // As a sign-in gives it: with the plugins that are off now.
        let mut p = p.clone();
        p.sources_off = self.t.app.platform.plugin_gate.sources_off();
        match self.search.query_page(&self.cx(&p), request).await {
            Ok(page) => {
                let body = serde_json::to_value(&page.results).unwrap();
                hits(&body)
            }
            Err(error) => json!({ "error": error.to_string() }),
        }
    }

    /// Every surface of every shape, for every query.
    async fn results(&self) -> Value {
        let mut out = serde_json::Map::new();
        for shape in &self.shapes {
            let mut seen = serde_json::Map::new();
            let mut query_page = serde_json::Map::new();
            for q in QUERIES {
                query_page.insert(q.to_owned(), self.query_page(&shape.principal, q).await);
            }
            seen.insert("query_page".to_owned(), Value::Object(query_page));
            if let Some(cred) = &shape.rest {
                let mut rest = serde_json::Map::new();
                for q in QUERIES {
                    let uri = format!(
                        "/api/v1/search?q={}&mode=lexical&group=none&limit=100",
                        q.replace(' ', "%20").replace('@', "%40")
                    );
                    let (status, text) = self.rest_text(cred, &uri).await;
                    assert_ne!(status, 429, "{} / {q}: throttled", shape.name);
                    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    rest.insert(q.to_owned(), json!({"status": status, "hits": hits(&body)}));
                }
                seen.insert("rest".to_owned(), Value::Object(rest));
            }
            if let Some(cred) = &shape.mcp {
                let mut tool = serde_json::Map::new();
                for q in QUERIES {
                    let b = self
                        .tool(cred, "search_query", json!({"q": q, "limit": 100}))
                        .await;
                    tool.insert(
                        q.to_owned(),
                        if Self::tool_failed(&b) {
                            json!({"failed": true})
                        } else {
                            hits(&b)
                        },
                    );
                }
                seen.insert("mcp_search_query".to_owned(), Value::Object(tool));
                // `wrapt crm board`, `wrapt crm company search`.
                let mut cli = serde_json::Map::new();
                for (tag, args) in [
                    ("board", json!({"view": "board"})),
                    ("company_search", json!({})),
                ] {
                    let b = self.tool(cred, "crm_search", args).await;
                    cli.insert(
                        tag.to_owned(),
                        if Self::tool_failed(&b) {
                            json!({"failed": true})
                        } else {
                            json!(keys_in(&b.to_string()))
                        },
                    );
                }
                seen.insert("cli".to_owned(), Value::Object(cli));
            }
            out.insert(shape.name.to_owned(), Value::Object(seen));
        }
        Value::Object(out)
    }

    /// The document rows of every entity of the world, without their module and hash (the
    /// owner of the rows is what changes with the flip) and without ids and times.
    pub(crate) async fn index_rows(&self) -> Value {
        let rows = sqlx::query(
            "SELECT ref, kind, part, title, subtitle, body, keywords, keyword_text, facets, \
                    lang::text AS lang, visibility, acl_principals::text[] AS acl_principals, \
                    data_classes, affinity::text[] AS affinity, source_version \
             FROM search.document WHERE ref = ANY($1) ORDER BY ref, part, title, keyword_text",
        )
        .bind(KEYS.iter().map(|k| (*k).to_owned()).collect::<Vec<_>>())
        .fetch_all(self.t.test.admin())
        .await
        .unwrap();
        Value::Array(
            rows.iter()
                .map(|r| {
                    json!({
                        "ref": r.get::<String, _>("ref"),
                        "kind": r.get::<String, _>("kind"),
                        "part": r.get::<String, _>("part"),
                        "title": r.get::<String, _>("title"),
                        "subtitle": r.get::<Option<String>, _>("subtitle"),
                        "body": r.get::<String, _>("body"),
                        "keywords": r.get::<Vec<String>, _>("keywords"),
                        "keyword_text": r.get::<String, _>("keyword_text"),
                        "facets": r.get::<Value, _>("facets"),
                        "lang": r.get::<String, _>("lang"),
                        "visibility": r.get::<String, _>("visibility"),
                        "acl_principals": r.get::<Vec<String>, _>("acl_principals"),
                        "data_classes": r.get::<Vec<String>, _>("data_classes"),
                        "affinity": r.get::<Vec<String>, _>("affinity"),
                        "source_version": r.get::<i64, _>("source_version"),
                    })
                })
                .collect(),
        )
    }

    /// The references each grant shape finds for `q` through the search service.
    pub(crate) async fn found_by_shapes(&self, q: &str) -> BTreeMap<&'static str, Vec<String>> {
        let mut out = BTreeMap::new();
        for shape in &self.shapes {
            let found = self.query_page(&shape.principal, q).await;
            let refs = found
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|h| h["ref"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            out.insert(shape.name, refs);
        }
        out
    }

    /// What the search finds for `q` for the administrator's session: `ref`, `kind`, `title` and
    /// `subtitle` of every hit.
    pub(crate) async fn admin_hits(&self, q: &str) -> Value {
        let shape = self
            .shapes
            .iter()
            .find(|s| s.name == "admin_session")
            .unwrap();
        self.query_page(&shape.principal, q).await
    }

    /// The module the index assigns to the documents of `key`.
    pub(crate) async fn index_modules(&self, key: &str) -> Vec<String> {
        sqlx::query_scalar("SELECT DISTINCT module FROM search.document WHERE ref = $1")
            .bind(key)
            .fetch_all(self.t.test.admin())
            .await
            .unwrap()
    }

    /// What the provider the platform holds for each entity returns now.
    async fn provider_documents(&self) -> Value {
        let system = Ctx::system("search.documents", self.t.clock.clone());
        let mut out = serde_json::Map::new();
        for key in KEYS {
            let reference: Ref = key.parse().unwrap();
            let provider = self
                .t
                .app
                .platform
                .search_providers
                .for_ref(&reference)
                .unwrap_or_else(|| panic!("no search provider for {key}"));
            let docs = provider.documents(&system, self.ids[key]).await.unwrap();
            out.insert(
                key.to_owned(),
                docs.map_or(Value::Null, |d| {
                    json!({
                        "reference": d.reference.to_string(),
                        "kind": d.kind,
                        "source_version": d.source_version,
                        "docs": d.docs.iter().map(|doc| json!({
                            "part": doc.part.as_str(),
                            "title": doc.title,
                            "subtitle": doc.subtitle,
                            "body": doc.body,
                            "keywords": doc.keywords,
                            "facets": doc.facets,
                            "lang": doc.lang_hint.map(wrapt_search_api::Lang::config),
                            "visibility": doc.acl.visibility.as_str(),
                            "principals": doc.acl.principals.iter().map(ToString::to_string).collect::<Vec<_>>(),
                            "data_classes": doc.acl.data_classes.iter().map(|c| c.as_str()).collect::<Vec<_>>(),
                            "affinity": doc.affinity.iter().map(ToString::to_string).collect::<Vec<_>>(),
                        })).collect::<Vec<_>>(),
                    })
                }),
            );
        }
        Value::Object(out)
    }
}

/// Writes `value` to `<dir>/<name>` when `WRAPT_RECORD_SEARCH` names a directory.
fn record(name: &str, value: &Value) -> bool {
    let Ok(dir) = std::env::var("WRAPT_RECORD_SEARCH") else {
        return false;
    };
    std::fs::write(
        std::path::Path::new(&dir).join(name),
        serde_json::to_string_pretty(value).unwrap() + "\n",
    )
    .unwrap();
    true
}

/// A first line that says which grant shape and surface differs, instead of one huge diff.
fn assert_same(what: &str, got: &Value, want: &Value) {
    let (Some(g), Some(w)) = (got.as_object(), want.as_object()) else {
        assert_eq!(got, want, "{what}");
        return;
    };
    for key in w.keys().chain(g.keys()) {
        assert_same(
            &format!("{what} / {key}"),
            g.get(key).unwrap_or(&Value::Null),
            w.get(key).unwrap_or(&Value::Null),
        );
    }
}

/// What every grant shape finds through every search surface, and the document rows behind it,
/// equal release R1's, whichever provider indexes the people and the companies.
#[tokio::test]
async fn search_results_equivalent() {
    let w = World::new().await;
    let got = json!({"index": w.index_rows().await, "results": w.results().await});
    if record("search_results_equivalent.expected.json", &got) {
        return;
    }
    let want: Value =
        serde_json::from_str(include_str!("search_results_equivalent.expected.json")).unwrap();
    // The world has something to find: a member finds the plain company and its people.
    let member = &want["results"]["member_session"]["query_page"]["zephyr"];
    assert!(
        member.as_array().is_some_and(|a| a.len() >= 5),
        "the recorded world is trivial: {member}"
    );
    assert_same("index", &got["index"], &want["index"]);
    assert_same("results", &got["results"], &want["results"]);
    // The index belongs to the module that owns the entities now: the Directory for people and
    // companies, the CRM for deals.
    for key in KEYS {
        let want_module = if key.starts_with('D') {
            "crm"
        } else {
            "directory"
        };
        assert_eq!(w.index_modules(key).await, [want_module], "{key}");
    }
}

/// The provider's own documents for every person, company and deal equal the CRM's.
#[tokio::test]
async fn search_documents_equal_the_crms() {
    let w = World::new().await;
    let got = w.provider_documents().await;
    if record("search_documents_equivalent.expected.json", &got) {
        return;
    }
    let want: Value =
        serde_json::from_str(include_str!("search_documents_equivalent.expected.json")).unwrap();
    assert_same("documents", &got, &want);
}
