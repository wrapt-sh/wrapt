//! Who sees a contact, on every surface at once (ADR-0126 section 9): the same five
//! organizations through references, links, comments, the panel, the MCP gateway, search, live
//! updates, the activity feed and the rule of files, for each kind of reader, while plugins are
//! off in the workspace or in the project. Needs `WRAPT_TEST_DATABASE_URL`. Fictional data only.
//!
//! | Record | Known to |
//! |---|---|
//! | A | the CRM |
//! | B | Web Analytics, under `analytics.pii` |
//! | AB | both, Web's part under `analytics.pii` |
//! | AB' | both, Web's part under `crm.pii` |
//! | Z | nobody any more |

use std::collections::{BTreeMap, BTreeSet};

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_app::ProcessRole;
use wrapt_authz::Visible;
use wrapt_core::auth::{Authenticator, Authorization, Credentials, Listener};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{
    AgentScope, DataClassSet, LimitedEntity, Principal, PrincipalKind, ResourceLimit, Role,
};
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_db::Tx;
use wrapt_graph::{Access, NewLink, ResolveState};
use wrapt_http::ratelimit::RateQuota;
use wrapt_plugins_api::PluginState;
use wrapt_realtime::acl::{VisInputs, can_see_inputs};
use wrapt_search_api::SearchRequest;
use wrapt_testkit::TestDb;

use crate::merge::{force_state, prepare};
use crate::peek::{Peek, peek_for};
use crate::support::sources::{Admin, isolate};
use crate::support::{self, MAYA, TOM, body_json, mcp, send};

const HOST: &str = "localhost:5173";
const NAMES: [&str; 5] = ["A", "B", "AB", "AB'", "Z"];
const TASKS: wrapt_db::Schema = wrapt_db::Schema::new("tasks");

/// How a reader comes in.
enum Way {
    Cookie(String),
    Token(String),
    /// A principal of the process, made from Maya's own: a service plugin or an agent, whose
    /// credentials reach fewer surfaces.
    Inside(fn(Principal, Uuid) -> Principal),
}

struct Reader {
    name: &'static str,
    way: Way,
    /// The cells of the five records with every plugin on, the CRM off, Web off, and both off:
    /// `C` content, `R` "no access", `-` it does not exist.
    cells: [&'static str; 4],
}

struct Surfaces {
    p: Peek,
    /// `(key, id)` in the order of [`NAMES`].
    records: Vec<(String, Uuid)>,
    task: Uuid,
    search: wrapt_search::Search,
}

fn service_plugin(p: Principal, _: Uuid) -> Principal {
    Principal {
        kind: PrincipalKind::ServiceAccount,
        role: Role::Member,
        ..p
    }
    .with_plugin("acme-notes")
    .with_scopes(scopes(&["directory:read", "search:read"]))
}

fn agent_of_a(p: Principal, a: Uuid) -> Principal {
    let limit = ResourceLimit::new([LimitedEntity {
        module: "crm".to_owned(),
        id: a,
        reference: "C-1".parse().unwrap(),
    }]);
    let until = "2036-12-07T10:00:00Z".parse().unwrap();
    Principal {
        kind: PrincipalKind::Agent,
        role: Role::Member,
        ..p
    }
    .with_scopes(scopes(&["crm:read", "search:read", "dc:crm.pii"]))
    .with_agent(
        AgentScope::new(GrantId::new(), "TH-1".parse().unwrap(), until).with_resource_limit(limit),
    )
}

fn scopes(all: &[&str]) -> wrapt_core::principal::ScopeSet {
    all.iter().map(|s| s.parse().unwrap()).collect()
}

/// The names of the records whose cell is one of `wanted`.
fn cells_of(cells: &str, wanted: &str) -> BTreeSet<&'static str> {
    let of = NAMES.into_iter().zip(cells.chars());
    of.filter(|(_, cell)| wanted.contains(*cell))
        .map(|(name, _)| name)
        .collect()
}

impl Surfaces {
    async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let mut cfg = support::config(&test, &[]);
        for quota in [
            &mut cfg.http.rate_limits.token,
            &mut cfg.http.rate_limits.session,
        ] {
            *quota = RateQuota::new(10_000, 1, 10_000);
        }
        let t = support::build_on(test, cfg, ProcessRole::Server, vec![]).await;
        let p = peek_for(prepare(t).await).await;
        let w = &p.w;
        let mut records = Vec::new();
        for (name, of_web) in [
            ("one", None),
            ("two", Some("analytics.pii")),
            ("three", Some("analytics.pii")),
            ("four", Some("crm.pii")),
            ("five", None),
        ] {
            let domain = format!("quillon-{name}.example");
            let record = w.company(&format!("Quillon {name}"), &domain).await;
            if of_web.is_some() {
                p.states(record.1, "web-analytics", of_web).await;
            }
            records.push(record);
        }
        let search = wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: w.t.app.platform.db.clone(),
            graph: w.t.app.platform.graph.clone(),
            projects: None,
        });
        let mut s = Self {
            p,
            records,
            task: Uuid::nil(),
            search,
        };
        s.fill().await;
        isolate(&s.p.w.t).await;
        s
    }

    /// A task that links every record, a comment on each, their documents and activity; then the
    /// CRM lets go of B and Z.
    async fn fill(&mut self) {
        let w = &self.p.w;
        let platform = &w.t.app.platform;
        let maya = Admin::new(&w.t).await;
        let body = json!({"title": "Follow-up"});
        let (s, task) = maya.call("POST", "/api/v1/tasks", Some(body), None).await;
        assert_eq!(s, 201, "{task}");
        assert_eq!(task["key"], "T-1");
        self.task =
            sqlx::query_scalar("SELECT id FROM graph.entity WHERE prefix = 'T' AND number = 1")
                .fetch_one(w.t.test.admin())
                .await
                .unwrap();
        for (key, id) in &self.records {
            let mut tx = Tx::begin(&platform.db, TASKS, &w.cx).await.unwrap();
            let link = NewLink {
                from: self.task,
                to: *id,
                kind: "about".to_owned(),
                source: wrapt_graph::LinkSource::System,
                anchor: None,
            };
            assert!(
                platform
                    .graph
                    .link(&mut tx, Access::System, link)
                    .await
                    .unwrap()
            );
            tx.commit().await.unwrap();
            let body = json!({"subject": key, "body_md": "A word"});
            let (s, b) = maya
                .call("POST", "/api/v1/comments", Some(body), None)
                .await;
            assert_eq!(s, 201, "{key}: {b}");
        }
        w.drain().await;
        self.p.copied().await;
        let [_, b, .., z] = &self.records[..] else {
            unreachable!()
        };
        self.p.known_only_to(b.1, Some("web-analytics")).await;
        self.p.known_only_to(z.1, None).await;
        wrapt_app::modules::directory::openers::compare(platform)
            .await
            .unwrap();
        self.p.reindex().await;
    }

    async fn readers(&self) -> Vec<Reader> {
        let http = support::http_app(&self.p.w.t);
        let token = async |more: &[&str]| {
            let all = ["links:read", "comments:read", "search:read", "tasks:read"];
            Way::Token(
                self.p
                    .token(MAYA, Role::Admin, &[&all[..], more].concat())
                    .await,
            )
        };
        let reader = |name, way, cells| Reader { name, way, cells };
        let (crm, web) = ("dc:crm.pii", "dc:analytics.pii");
        let maya = Way::Cookie(support::sign_in(&http, MAYA).await);
        let tom = Way::Cookie(support::sign_in(&http, TOM).await);
        vec![
            reader(
                "an administrator with both classes",
                maya,
                ["CCCCC", "-CCCC", "C-CCC", "----C"],
            ),
            reader(
                "a member with both classes",
                tom,
                ["CCCC-", "-CCC-", "C-CC-", "-----"],
            ),
            reader(
                "a member without classes",
                Way::Inside(|p, _| {
                    Principal {
                        role: Role::Member,
                        ..p
                    }
                    .with_data_classes(DataClassSet::default())
                }),
                ["CRCC-", "-RRR-", "C-CC-", "-----"],
            ),
            reader(
                "a token of the CRM",
                token(&["crm:read", crm, web]).await,
                ["C-CC-", "-----", "C-CC-", "-----"],
            ),
            reader(
                "a token of Web",
                token(&["web:read"]).await,
                ["-RRR-", "-RRR-", "-----", "-----"],
            ),
            reader(
                "a token of Web with analytics.pii",
                token(&["web:read", web]).await,
                ["-CCR-", "-CCR-", "-----", "-----"],
            ),
            reader(
                "a token of Web with crm.pii",
                token(&["web:read", crm]).await,
                ["-RRC-", "-RRC-", "-----", "-----"],
            ),
            reader(
                "a token of another plugin",
                token(&[crm, web]).await,
                ["-----"; 4],
            ),
            reader(
                "a service plugin",
                Way::Inside(service_plugin),
                ["CRCC-", "-RRR-", "C-CC-", "-----"],
            ),
            reader(
                "an agent limited to A",
                Way::Inside(agent_of_a),
                ["C----", "-----", "C----", "-----"],
            ),
        ]
    }

    /// The principal a request of `reader` gets now.
    async fn principal(&self, way: &Way, maya: &Way) -> Principal {
        let (session, authorization) = match way {
            Way::Cookie(c) => (Some(c.split_once('=').unwrap().1.to_owned()), None),
            Way::Token(t) => (None, Some(Authorization::parse(&format!("Bearer {t}")))),
            Way::Inside(make) => {
                let p = Box::pin(self.principal(maya, maya)).await;
                return make(p, self.records[0].1);
            }
        };
        let credentials = Credentials {
            listener: Listener::Public,
            session,
            authorization,
            client_ip: None,
            sandbox: None,
        };
        let identity = &self.p.w.t.app.platform.identity;
        let done = Authenticator::authenticate(identity, &credentials).await;
        (*done.unwrap().principal).clone()
    }

    async fn get(&self, way: &Way, uri: &str) -> (u16, Value) {
        let request = Request::builder().uri(uri);
        let request = match way {
            Way::Cookie(cookie) => request.header(header::COOKIE, cookie),
            Way::Token(token) => request.header(header::AUTHORIZATION, format!("Bearer {token}")),
            Way::Inside(_) => unreachable!(),
        };
        let response = send(&self.p.app, request.body(Body::empty()).unwrap(), None).await;
        (response.status().as_u16(), body_json(response).await)
    }

    /// The records in `keys`, by name.
    fn named<'k>(&self, keys: impl IntoIterator<Item = &'k str>) -> BTreeSet<&'static str> {
        let keys: BTreeSet<&str> = keys.into_iter().collect();
        let all = NAMES.into_iter().zip(&self.records);
        all.filter(|(_, (key, _))| keys.contains(key.as_str()))
            .map(|(name, _)| name)
            .collect()
    }

    fn named_ids(&self, ids: &[Uuid]) -> BTreeSet<&'static str> {
        let all = NAMES.into_iter().zip(&self.records);
        all.filter(|(_, (_, id))| ids.contains(id))
            .map(|(name, _)| name)
            .collect()
    }

    /// What `reader` gets over HTTP: per surface the records it shows, and whether only those it
    /// opens count or also those it merely names.
    async fn over_http(&self, way: &Way) -> BTreeMap<&'static str, String> {
        let mut out = BTreeMap::new();
        let states = |body: &Value| -> String {
            let cell = |state: &Value| match state.as_str().unwrap() {
                "active" => 'C',
                "restricted" => 'R',
                "unavailable" => '-',
                other => panic!("{other}"),
            };
            body.as_array()
                .unwrap()
                .iter()
                .map(|r| cell(&r["state"]))
                .collect()
        };
        let (mut refs, mut panel, mut comments) = (Vec::new(), String::new(), String::new());
        for (key, _) in &self.records {
            let (s, body) = self.get(way, &format!("/api/v1/refs/{key}")).await;
            assert_eq!(s, 200, "{body}");
            refs.push(body);
            let (s, body) = self.get(way, &format!("/api/v1/directory/{key}")).await;
            assert!(s == 200 || s == 404, "{key}: {s} {body}");
            panel.push(if s == 200 { 'C' } else { '-' });
            let uri = format!("/api/v1/comments?subject={key}&limit=50");
            let (s, body) = self.get(way, &uri).await;
            let read = s == 200 && body["items"].as_array().is_some_and(|i| i.len() == 1);
            assert!(read || s == 404 || s == 403, "{key}: {s} {body}");
            comments.push(if read { 'C' } else { '-' });
        }
        out.insert("references", states(&Value::Array(refs)));
        out.insert("the panel", panel);
        out.insert("comments", comments);

        let (s, body) = self.get(way, "/api/v1/refs/T-1/links").await;
        assert_eq!(s, 200, "{body}");
        let text = body.to_string();
        let linked = self.records.iter().map(|(key, _)| {
            let shown = text.contains(&format!("\"{key}\""));
            if shown { 'C' } else { '-' }
        });
        out.insert("links of a task", linked.collect());
        if let Way::Token(token) = way {
            let keys: Vec<&String> = self.records.iter().map(|(key, _)| key).collect();
            let call = mcp::call(HOST, Some(token), "wrapt_get", json!({ "refs": keys }));
            let body = body_json(send(&self.p.app, call, None).await).await;
            out.insert(
                "the MCP gateway",
                states(&body["result"]["structuredContent"]["items"]),
            );
        }
        out
    }

    /// What the services show `p` inside the process.
    async fn inside(&self, p: &Principal) -> BTreeMap<&'static str, String> {
        let t = &self.p.w.t;
        let platform = &t.app.platform;
        let clock: std::sync::Arc<dyn Clock> = t.clock.clone();
        let cx = Ctx::builder(Actor::User { user_id: p.user_id }, p.clone(), clock)
            .build()
            .unwrap();
        let line = |seen: &BTreeSet<&str>| -> String {
            let cell = |name| if seen.contains(name) { 'C' } else { '-' };
            NAMES.iter().map(cell).collect()
        };
        let mut out = BTreeMap::new();

        let mut tx = Tx::begin(&platform.db, TASKS, &cx).await.unwrap();
        let mut refs = String::new();
        for (key, _) in &self.records {
            let r = key.parse().unwrap();
            let found = platform.graph.resolve_one(&mut tx, p, &r).await.unwrap();
            refs.push(match found.state {
                ResolveState::Active => 'C',
                ResolveState::Restricted => 'R',
                ResolveState::Unavailable => '-',
                other => panic!("{other:?}"),
            });
        }
        out.insert("the graph", refs);
        let ids: Vec<Uuid> = self.records.iter().map(|(_, id)| *id).collect();
        let system = Principal::system();
        let stored = platform.graph.entity_acl(&mut tx, &system, &ids).await;
        let stored = stored.unwrap();
        tx.rollback().await.unwrap();

        let mut heard = String::new();
        for id in &ids {
            let frame = VisInputs::new(stored[id].snapshot(), "directory").with_id(*id);
            let sees = |level| can_see_inputs(p, &frame, level);
            heard.push(match (sees(Visible::Existence), sees(Visible::Content)) {
                (_, true) => 'C',
                (true, false) => 'R',
                (false, false) => '-',
            });
        }
        out.insert("live updates", heard);

        let request = SearchRequest {
            q: "quillon".to_owned(),
            kinds: None,
            facets: None,
            mode: wrapt_search_api::Mode::Lexical,
            group: wrapt_search_api::Group::None,
            limit: Some(100),
            cursor: None,
            project: None,
        };
        let page = self.search.query_page(&cx, request).await.unwrap();
        let hits: Vec<String> = page
            .results
            .groups
            .iter()
            .flat_map(|g| g.items.iter().map(|h| h.reference.clone()))
            .collect();
        let found = self.named(hits.iter().map(String::as_str));
        out.insert("search", line(&found));

        let mut qb = QueryBuilder::<Postgres>::new("SELECT f.id FROM unnest(");
        qb.push_bind(ids.clone());
        qb.push("::uuid[]) AS f(id) WHERE ");
        wrapt_graph::sql::push_readable(&mut qb, p, "f.id").unwrap();
        let files: Vec<Uuid> = qb
            .build_query_scalar()
            .fetch_all(t.test.admin())
            .await
            .unwrap();
        out.insert("the rule of files", line(&self.named_ids(&files)));

        let mut qb = QueryBuilder::<Postgres>::new(
            "SELECT DISTINCT a.subject_id FROM events.activity a WHERE a.subject_id = any(",
        );
        qb.push_bind(ids);
        qb.push("::uuid[]) AND ");
        wrapt_graph::sql::push_activity_visible(&mut qb, p, "a").unwrap();
        let told: Vec<Uuid> = qb
            .build_query_scalar()
            .fetch_all(t.test.admin())
            .await
            .unwrap();
        out.insert("activity", line(&self.named_ids(&told)));
        out
    }

    /// Compares every surface with the cells of column `at`; `off` says which that is.
    async fn check(&self, readers: &[Reader], at: usize, off: &str) {
        let mut wrong = Vec::new();
        for reader in readers {
            let cells = reader.cells[at];
            let p = self.principal(&reader.way, &readers[0].way).await;
            let mut seen = Box::pin(self.inside(&p)).await;
            if !matches!(reader.way, Way::Inside(_)) {
                seen.extend(Box::pin(self.over_http(&reader.way)).await);
            }
            for (surface, got) in seen {
                // A surface that shows no "no access" leaves the record out.
                let names_it = got.contains('R')
                    || matches!(
                        surface,
                        "references" | "the graph" | "the MCP gateway" | "live updates"
                    );
                let same = if names_it {
                    got == cells
                } else {
                    cells_of(&got, "C") == cells_of(cells, "C")
                };
                if !same {
                    wrong.push(format!(
                        "{} / {surface}: {got} instead of {cells}",
                        reader.name
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{off}:\n{}", wrong.join("\n"));
    }

    async fn switch(&self, module: &str, on: bool) {
        let verb = if on { "enable" } else { "disable" };
        let maya = Admin::new(&self.p.w.t).await;
        let uri = format!("/api/v1/projects/default/modules/{module}:{verb}");
        let (s, body) = maya.call("POST", &uri, None, None).await;
        assert_eq!(s, 200, "{body}");
        self.p.w.t.app.platform.identity.evict_cached_all();
    }
}

impl Peek {
    /// Leaves the organization `id` to `plugin` alone, or to nobody.
    async fn known_only_to(&self, id: Uuid, plugin: Option<&str>) {
        for sql in [
            "DELETE FROM directory.identifier_assertion a USING directory.identifier i \
             WHERE i.id = a.identifier_id AND i.entity_id = $1 \
               AND a.source_plugin IS DISTINCT FROM $2",
            "UPDATE directory.organization SET sources = array_remove(ARRAY[$2], NULL) \
             WHERE id = $1",
        ] {
            sqlx::query(sql)
                .bind(id)
                .bind(plugin)
                .execute(self.w.t.test.admin())
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn every_surface_shows_a_contact_through_the_plugins_that_know_it() {
    use PluginState::{Disabled, Enabled};
    let s = Box::pin(Surfaces::new()).await;
    let readers = s.readers().await;
    let t = &s.p.w.t;
    s.check(&readers, 0, "everything on").await;

    force_state(t, "crm", Disabled).await;
    s.check(&readers, 1, "the CRM off in the workspace").await;
    force_state(t, "web-analytics", Disabled).await;
    s.check(&readers, 3, "both off in the workspace").await;
    force_state(t, "crm", Enabled).await;
    s.check(&readers, 2, "Web off in the workspace").await;
    force_state(t, "web-analytics", Enabled).await;

    s.switch("crm", false).await;
    s.check(&readers, 1, "the CRM off in the project").await;
    s.switch("web", false).await;
    s.check(&readers, 3, "both off in the project").await;
    s.switch("crm", true).await;
    s.check(&readers, 2, "Web off in the project").await;
    s.switch("web", true).await;
    s.check(&readers, 0, "everything on again").await;
}
