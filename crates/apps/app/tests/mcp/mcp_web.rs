//! The `web` MCP toolset through the assembled app and the in-process `ToolInvoker` (DT5b B9,
//! plan §2.2, PRD-06 §9, ADR-0012): the registry, scopes, each read tool on a small fixture with
//! the lane ClickHouse, the tools whose data does not exist yet, and outputs without raw ids.
//!
//! Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*`; the tests skip without them
//! (and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::analytics_world::{at, event as base_event, ms};
use support::{MAYA, TestApp, config, grant_platform_roles, load_fixture_people};
use uuid::Uuid;
use wrapt_analytics_ingest::rows::EventRow;
use wrapt_app::ProcessRole;
use wrapt_clickhouse::testing::TestClickHouse;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, PolicyKey, PolicyMode, Principal, PrincipalKind, Role,
    Scope, ScopeSet, WritePolicies,
};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::{Access, ToolError, Toolset};
use wrapt_testkit::TestDb;
use wrapt_web_api::{CreateGoal, GoalDefinition, PathDefinition};

const TOOLS: [&str; 7] = [
    "web.attribution",
    "web.company_visits",
    "web.describe",
    "web.funnel",
    "web.query",
    "web.realtime",
    "web.visitor_journey",
];
const PROPERTY: &str = "acme-web";

struct World {
    t: TestApp,
    ch: (TestClickHouse, wrapt_clickhouse::ClickHouse, String),
}

async fn world(name: &str) -> Option<World> {
    let ch = TestClickHouse::require(name)?;
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let clock = wrapt_testkit::manual_clock();
    clock.set(at("2026-10-27T10:00:00Z"));
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    ch.ensure_dict_user().await;
    let dbs = ch.databases(&[
        "analytics",
        "dim",
        "revenue_raw",
        "revenue_dict",
        "revenue_api",
        "experiments",
    ]);
    let handle = ch.handle(dbs.clone());
    let overrides = wrapt_app::Overrides {
        db: Some(support::app_pool(&test).await),
        clock: Some(dyn_clock),
        clickhouse: Some(handle.clone()),
        ..wrapt_app::Overrides::default()
    };
    let app = Box::pin(wrapt_app::build_with(cfg, ProcessRole::Server, overrides))
        .await
        .unwrap();
    for spec in &app.clickhouse_schemas {
        wrapt_clickhouse::migrate::run(&handle, spec, handle.databases(), &ch.lock())
            .await
            .unwrap();
    }
    let db = dbs.get("analytics").unwrap().to_owned();
    let t = TestApp { test, app, clock };
    let sync_cx = Ctx::system("mcp-web-test", t.clock.clone());
    t.app
        .jobs
        .sync(&t.app.platform.db, &sync_cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &sync_cx)
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let world = World {
        t,
        ch: (ch, handle, db),
    };
    let admin = world.cx(
        Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
        Actor::User { user_id: MAYA },
    );
    let body = serde_json::from_value(json!({
        "slug": PROPERTY, "name": "Fictional site", "kind": "web", "namespace": "acme",
        "hosts": [{"host": "www.acme.example"}],
    }))
    .unwrap();
    world.analytics().create(&admin, body).await.unwrap();
    Some(world)
}

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

impl World {
    fn cx(&self, principal: Principal, actor: Actor) -> Ctx {
        let clock: Arc<dyn Clock> = self.t.clock.clone();
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    fn pat(&self, list: &[&str]) -> Ctx {
        let principal =
            Principal::new(MAYA, Role::Member, PrincipalKind::Pat).with_scopes(scopes(list));
        self.cx(principal, Actor::User { user_id: MAYA })
    }

    fn pat_with(&self, list: &[&str], classes: &[DataClass]) -> Ctx {
        let principal = Principal::new(MAYA, Role::Member, PrincipalKind::Pat)
            .with_scopes(scopes(list))
            .with_data_classes(DataClassSet::from_iter(classes.iter().copied()));
        self.cx(principal, Actor::User { user_id: MAYA })
    }

    fn agent(&self, toolsets: &[&str], list: &[&str]) -> Ctx {
        self.agent_policy(toolsets, list, WritePolicies::new())
    }

    fn agent_policy(&self, toolsets: &[&str], list: &[&str], policies: WritePolicies) -> Ctx {
        let info = AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse().unwrap(),
            grant_id: GrantId::new(),
            provider: "codex".to_owned(),
        };
        let scope = AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_toolsets(toolsets.iter().copied())
        .with_policies(policies);
        let principal = Principal::new(MAYA, Role::Member, PrincipalKind::Agent)
            .with_scopes(scopes(list))
            .with_agent(scope);
        self.cx(
            principal,
            Actor::Agent {
                user_id: MAYA,
                agent: info,
            },
        )
    }

    async fn call(&self, cx: &Ctx, tool: &str, args: Value) -> Result<Value, ToolError> {
        self.t
            .app
            .platform
            .tools
            .call(cx, &tool.replace('.', "_"), args)
            .await
            .map(|out| out.value)
    }

    async fn names(&self, cx: &Ctx) -> Vec<String> {
        let mut names: Vec<String> = self
            .t
            .app
            .platform
            .tools
            .tools(cx)
            .await
            .into_iter()
            .map(|i| i.name)
            .filter(|n| n.starts_with("web."))
            .collect();
        names.sort();
        names
    }

    fn analytics(&self) -> wrapt_analytics::Service {
        wrapt_analytics::service(analytics_deps(self))
    }

    fn web_deps(&self) -> wrapt_web::WebDeps {
        let p = &self.t.app.platform;
        let analytics = Arc::new(self.analytics());
        wrapt_web::WebDeps {
            db: p.db.clone(),
            settings: p.settings.clone(),
            events: p.events.clone(),
            properties: analytics.clone(),
            query: analytics.clone(),
            catalog: analytics.clone(),
            catalog_reads: analytics,
            jobs: p.late_jobs.clone(),
            ..wrapt_app::modules::web::deps(p)
        }
    }

    fn web(&self) -> wrapt_web::Service {
        wrapt_web::service(self.web_deps())
    }

    /// Pageviews: v1 /pricing then /docs/intro, v2 /pricing, v3 /docs/api (yesterday), and two
    /// visitors on /pricing in the last five minutes, then the sessions.
    async fn fixture(&self) {
        let rows: Vec<EventRow> = [
            (1, "2026-10-26T10:00:00Z", "v1", "/pricing"),
            (2, "2026-10-26T10:02:00Z", "v1", "/docs/intro"),
            (3, "2026-10-26T11:00:00Z", "v2", "/pricing"),
            (4, "2026-10-26T12:00:00Z", "v3", "/docs/api"),
            (5, "2026-10-27T09:57:00Z", "v4", "/pricing"),
            (6, "2026-10-27T09:58:00Z", "v5", "/pricing"),
        ]
        .into_iter()
        .map(|(n, when, visitor, path)| {
            let mut e = base_event(n, 1, 1, when, 1);
            e.namespace = "acme".into();
            e.anonymous_id = visitor.into();
            e.person_id = Uuid::nil();
            e.path = path.into();
            e.session_id = format!("{:08x}-0000-7000-8000-{:012x}", ms(when) >> 16, n);
            e
        })
        .collect();
        let (_, handle, db) = &self.ch;
        let client = handle.insert_client().with_database(db);
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        for e in &rows {
            insert.write(e).await.unwrap();
        }
        insert.end().await.unwrap();
        let p = &self.t.app.platform;
        let source = wrapt_web::session_rules_source(p.db.clone());
        let cx = Ctx::system("mcp-web-test", self.t.clock.clone());
        let deps = wrapt_analytics::AnalyticsDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            clickhouse: Some(handle.clone()),
            archive: None,
            jobs: p.late_jobs.clone(),
        };
        wrapt_analytics::run_sessions_with(&deps, source.as_ref(), &cx)
            .await
            .unwrap();
    }
}

/// Raw ids no output may carry: `*_id` members and UUID values.
fn assert_no_raw_ids(value: &Value, path: &str) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                assert!(
                    key != "query_id" && !key.ends_with("_id"),
                    "raw id member `{path}/{key}`"
                );
                assert_no_raw_ids(inner, &format!("{path}/{key}"));
            }
        }
        Value::String(text) => assert!(
            text.parse::<uuid::Uuid>().is_err(),
            "uuid value at `{path}`"
        ),
        Value::Array(items) => {
            for (n, inner) in items.iter().enumerate() {
                assert_no_raw_ids(inner, &format!("{path}/{n}"));
            }
        }
        _ => {}
    }
}

#[tokio::test]
async fn the_registry_lists_seven_read_tools_with_the_web_read_scope() {
    let Some(w) = Box::pin(world("mcp_web_registry")).await else {
        return;
    };
    let cx = w.pat(&["web:read"]);
    assert_eq!(w.names(&cx).await, TOOLS);
    for info in
        w.t.app
            .platform
            .tools
            .tools(&cx)
            .await
            .iter()
            .filter(|i| i.name.starts_with("web."))
    {
        assert_eq!(info.toolset, Toolset::Web, "{}", info.name);
        assert_eq!(info.access, Access::Read, "{}", info.name);
        assert!(info.untrusted_output, "{}", info.name);
    }
    // Without the module scope nothing shows, and a call is the same not_found as a missing tool.
    let other = w.pat(&["tasks:read"]);
    assert!(w.names(&other).await.is_empty());
    let hidden = w
        .call(&other, "web.query", json!({"property": PROPERTY}))
        .await
        .unwrap_err();
    assert_eq!(hidden.code, ErrorCode::NotFound);
    // An agent needs the toolset as well as the scope.
    assert_eq!(w.names(&w.agent(&["web"], &["web:read"])).await, TOOLS);
    assert!(
        w.names(&w.agent(&["product"], &["web:read"]))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn query_gives_the_overview_numbers_and_a_session_breakdown() {
    let Some(w) = Box::pin(world("mcp_web_query")).await else {
        return;
    };
    w.fixture().await;
    let cx = w.agent(&["web"], &["web:read"]);
    let out = w
        .call(
            &cx,
            "web.query",
            json!({"property": PROPERTY, "range": "7d"}),
        )
        .await
        .unwrap();
    assert_eq!(out["property"], PROPERTY);
    assert_eq!(out["tiles"]["visitors"]["value"], 5, "{out}");
    // v1 has two sessions in the fixture (one per event).
    assert_eq!(out["tiles"]["sessions"]["value"], 6);
    assert_eq!(out["pages"][0]["path"], "/pricing");
    assert_no_raw_ids(&out, "");
    // A custom range and filters as the REST endpoint takes them.
    let out = w
        .call(
            &cx,
            "web.query",
            json!({"property": PROPERTY, "from": "2026-10-26", "to": "2026-10-26",
                   "compare": "none", "filters": ["country:eq:ZZ"]}),
        )
        .await
        .unwrap();
    assert_eq!(out["tiles"]["visitors"]["value"], 3, "{out}");
    assert!(out["compare"].is_null());
    // A breakdown of sessions by one dimension.
    let out = w
        .call(
            &cx,
            "web.query",
            json!({"property": PROPERTY, "range": "7d", "sessions_by": "page"}),
        )
        .await
        .unwrap();
    let rows = out["sessions"]["rows"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["value"] == "/pricing"), "{out}");
    assert_eq!(out["sessions"]["dimension"], "page");
    // Bad input is a validation error naming the field.
    let bad = w
        .call(
            &cx,
            "web.query",
            json!({"property": PROPERTY, "range": "1y"}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad.code, ErrorCode::ValidationFailed);
    let missing = w
        .call(&cx, "web.query", json!({"property": "nope"}))
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn realtime_answers_now_and_the_top_page_and_hides_ids_without_the_pii_class() {
    let Some(w) = Box::pin(world("mcp_web_realtime")).await else {
        return;
    };
    w.fixture().await;
    let cx = w.pat(&["web:read"]);
    let out = w
        .call(&cx, "web.realtime", json!({"property": PROPERTY}))
        .await
        .unwrap();
    assert_eq!(out["now"], 2, "{out}");
    assert_eq!(out["top_page"]["path"], "/pricing");
    assert!(!out["events"].as_array().unwrap().is_empty());
    assert_no_raw_ids(&out, "");
    // The same call with the class is allowed (ids appear only here).
    let pii = w.pat_with(&["web:read"], &[DataClass::AnalyticsPii]);
    let out = w
        .call(&pii, "web.realtime", json!({"property": PROPERTY}))
        .await
        .unwrap();
    assert_eq!(out["now"], 2);
}

#[tokio::test]
async fn funnel_counts_visitors_through_event_steps_with_path_filters() {
    let Some(w) = Box::pin(world("mcp_web_funnel")).await else {
        return;
    };
    w.fixture().await;
    let cx = w.pat(&["web:read"]);
    let out = w
        .call(
            &cx,
            "web.funnel",
            json!({"property": PROPERTY, "range": "7d", "window": "1d", "steps": [
                {"event": "$pageview", "path": "/pricing"},
                {"event": "$pageview", "path": "/docs", "starts_with": true},
            ]}),
        )
        .await
        .unwrap();
    let steps = &out["results"][0]["steps"];
    assert_eq!(steps[0]["count"], 4, "{out}");
    assert_eq!(steps[1]["count"], 1, "{out}");
    assert_no_raw_ids(&out, "");
    let bad = w
        .call(
            &cx,
            "web.funnel",
            json!({"property": PROPERTY, "range": "7d", "window": "1d",
                   "steps": [{"event": "$pageview"}]}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad.code, ErrorCode::ValidationFailed);
}

/// Review M4 (WEB-FR-31): `/pricing` on the website, then `signup_completed` from an app
/// property of the same namespace is one conversion.
#[tokio::test]
async fn funnel_spans_a_website_property_and_an_app_property_of_one_namespace() {
    let Some(w) = Box::pin(world("mcp_web_funnel_app")).await else {
        return;
    };
    let admin = w.cx(
        Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
        Actor::User { user_id: MAYA },
    );
    let body = serde_json::from_value(json!({
        "slug": "acme-app", "name": "Fictional app", "kind": "app", "namespace": "acme",
    }))
    .unwrap();
    let app_property = w.analytics().create(&admin, body).await.unwrap();
    let rows: Vec<EventRow> = [
        (1, 1, "$pageview", "2026-10-26T10:00:00Z", "v1"),
        (
            2,
            app_property.property.id,
            "signup_completed",
            "2026-10-26T10:05:00Z",
            "v1",
        ),
        (3, 1, "$pageview", "2026-10-26T11:00:00Z", "v2"),
        (
            4,
            app_property.property.id,
            "signup_completed",
            "2026-10-26T11:05:00Z",
            "v3",
        ),
    ]
    .into_iter()
    .map(|(n, property, name, when, visitor)| {
        let mut e = base_event(n, property, 1, when, 1);
        e.namespace = "acme".into();
        e.event = name.into();
        e.anonymous_id = visitor.into();
        e.person_id = Uuid::nil();
        e.path = "/pricing".into();
        e
    })
    .collect();
    let (_, handle, db) = &w.ch;
    let client = handle.insert_client().with_database(db);
    let mut insert = client.insert::<EventRow>("events").await.unwrap();
    for e in &rows {
        insert.write(e).await.unwrap();
    }
    insert.end().await.unwrap();
    let out = w
        .call(
            &w.pat(&["web:read"]),
            "web.funnel",
            json!({"property": PROPERTY, "range": "7d", "window": "1d", "steps": [
                {"event": "$pageview", "path": "/pricing"},
                {"event": "signup_completed"},
            ]}),
        )
        .await
        .unwrap();
    let steps = &out["results"][0]["steps"];
    assert_eq!(steps[0]["count"], 2, "{out}");
    assert_eq!(
        steps[1]["count"], 1,
        "v1 converted in the app; v3 never entered: {out}"
    );
}

#[tokio::test]
async fn describe_lists_properties_goals_with_metrics_events_and_virtual_events() {
    let Some(w) = Box::pin(world("mcp_web_describe")).await else {
        return;
    };
    w.fixture().await;
    let service = w.web();
    let member = {
        let principal = Principal::new(MAYA, Role::Member, PrincipalKind::Session);
        w.cx(principal, Actor::User { user_id: MAYA })
    };
    service
        .create_goal(
            &member,
            PROPERTY,
            CreateGoal {
                slug: "viewed_pricing".into(),
                name: "Viewed pricing".into(),
                description: "Looked at the plans".into(),
                kind: wrapt_web_api::GoalKind::Path,
                definition: GoalDefinition::Path(PathDefinition {
                    pattern: "/pricing".into(),
                }),
            },
        )
        .await
        .unwrap();
    let report = wrapt_web::sync_goal_metrics(&w.web_deps(), w.t.clock.clone(), None)
        .await
        .unwrap();
    assert_eq!(report.created, 2);
    let cx = w.pat(&["web:read"]);
    let props = w
        .call(&cx, "web.describe", json!({"kind": "properties"}))
        .await
        .unwrap();
    assert_eq!(props["items"][0]["slug"], PROPERTY);
    // The metrics are the catalog's: a token without `product:read` sees the goal, not them.
    let narrow = w
        .call(
            &cx,
            "web.describe",
            json!({"kind": "goals", "property": PROPERTY}),
        )
        .await
        .unwrap();
    assert_eq!(narrow["items"][0]["metrics"], json!([]), "{narrow}");
    let cx = w.pat(&["web:read", "product:read"]);
    let goals = w
        .call(
            &cx,
            "web.describe",
            json!({"kind": "goals", "property": PROPERTY}),
        )
        .await
        .unwrap();
    let goal = &goals["items"][0];
    assert_eq!(goal["slug"], "viewed_pricing");
    assert_eq!(goal["metrics"].as_array().unwrap().len(), 2, "{goals}");
    assert!(
        goal["metrics"][0]["key"]
            .as_str()
            .unwrap()
            .starts_with("MET-")
    );
    assert_no_raw_ids(&goals, "");
    let events = w
        .call(
            &cx,
            "web.describe",
            json!({"kind": "events", "property": PROPERTY}),
        )
        .await
        .unwrap();
    assert!(
        events["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["name"] == "$pageview" && e["count_7d"].as_u64().unwrap() >= 6),
        "{events}"
    );
    assert_no_raw_ids(&events, "");
    let virtuals = w
        .call(
            &cx,
            "web.describe",
            json!({"kind": "virtual_events", "property": PROPERTY}),
        )
        .await
        .unwrap();
    assert_eq!(virtuals["items"], json!([]));
    let bad = w
        .call(&cx, "web.describe", json!({"kind": "goals"}))
        .await
        .unwrap_err();
    assert_eq!(bad.code, ErrorCode::ValidationFailed);
}

fn analytics_deps(w: &World) -> wrapt_analytics::AnalyticsDeps {
    let p = &w.t.app.platform;
    wrapt_analytics::AnalyticsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        clickhouse: Some(w.ch.1.clone()),
        archive: None,
        jobs: p.late_jobs.clone(),
    }
}

// -- DT5c task 13: company visits, visitor journeys and attribution ------------------------------

const KESTREL_DOMAIN: &str = "kestrel-robotics.example";
const ANA: u128 = 0x11;
const LEE: u128 = 0x13;
const ZED: u128 = 0x15;

struct Crm {
    kestrel: String,
    larkspur: String,
}

impl World {
    async fn exec(&self, sql: &str) {
        let dim = self.ch.1.databases().get("dim").unwrap().to_owned();
        self.ch
            .1
            .execute(&sql.replace("{a}", &self.ch.2).replace("{d}", &dim))
            .await
            .unwrap();
    }

    async fn person(&self, n: u128, email: &str, name: &str) {
        let domain = email.split_once('@').unwrap().1;
        sqlx::query(
            "INSERT INTO analytics.person (person_id, namespace, user_id, email, name, email_domain, \
             first_seen, seq, created_at, updated_at) VALUES ($1, 'acme', $2, $3, $4, $5, \
             '2026-10-01T00:00:00Z', nextval('analytics.identity_seq'), now(), now())",
        )
        .bind(support::analytics_world::uuid(n))
        .bind(format!("user-{n}"))
        .bind(email)
        .bind(name)
        .bind(domain)
        .execute(self.t.test.admin())
        .await
        .unwrap();
        self.exec(&format!(
            "INSERT INTO {{a}}.persons (namespace, person_id, user_id, properties, email_domain, \
             email_sha256, email_hmac, first_seen, version, is_deleted) VALUES ('acme', '{}', \
             'user-{n}', '{{}}', '{domain}', repeat('0', 64), repeat('0', 64), \
             fromUnixTimestamp64Milli({}), 1, 0)",
            support::analytics_world::uuid(n),
            ms("2026-10-01T00:00:00Z")
        ))
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn session(
        &self,
        property: u16,
        key: &str,
        person: u128,
        start: &str,
        channel: &str,
        company: Option<&str>,
    ) {
        let (cid, csrc) = company.map_or(("NULL".to_owned(), ""), |c| {
            (format!("'{c}'"), "identified")
        });
        self.exec(&format!(
            "INSERT INTO {{a}}.sessions (property_id, namespace, session_key, key_date, person_id, \
             anonymous_id, id_mode, start, `end`, pageviews, entry_path, utm_source, utm_medium, \
             utm_campaign, channel, goals, consent_analytics, company_id, company_source, version, \
             is_deleted) \
             SELECT {property}, 'acme', '{key}', toDate(fromUnixTimestamp64Milli({s}, 'UTC')), '{}', \
             'anon', 'cookie', fromUnixTimestamp64Milli({s}, 'UTC'), \
             fromUnixTimestamp64Milli({e}, 'UTC'), 2, '/landing', '', '', '', '{channel}', \
             ['signed_up'], 'granted', {cid}, '{csrc}', 1, 0",
            support::analytics_world::uuid(person),
            s = ms(start),
            e = ms(start) + 600_000,
        ))
        .await;
    }

    /// Kestrel Robotics (open) and Larkspur Bank (restricted to Tom, so not readable for Maya's
    /// tokens); Ana, Lee and Zed visit; Ana and Zed sign up (`signup_completed`).
    async fn companies_fixture(&self) -> Crm {
        let p = &self.t.app.platform;
        let crm = wrapt_app::modules::crm::service(p);
        let admin = self.cx(
            Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
            Actor::User { user_id: MAYA },
        );
        let mut made = Vec::new();
        for (name, website) in [
            ("Kestrel Robotics", KESTREL_DOMAIN),
            ("Larkspur Bank", "larkspur-bank.example"),
        ] {
            let body = serde_json::from_value(json!({"name": name, "website": website})).unwrap();
            let c = crm.create_company(&admin, body).await.unwrap();
            made.push((c.id.as_uuid(), c.key, name, website));
        }
        sqlx::query(
            "UPDATE crm.company SET visibility = 'restricted', acl_principals = ARRAY[$1::uuid] WHERE id = $2",
        )
        .bind(support::TOM.as_uuid())
        .bind(made[1].0)
        .execute(self.t.test.admin())
        .await
        .unwrap();
        for (id, key, name, domain) in &made {
            self.exec(&format!(
                "INSERT INTO {{d}}.company_domains (domain, company_id, company_key, version, is_deleted) \
                 VALUES ('{domain}', '{id}', '{key}', 1, 0)"
            ))
            .await;
            self.exec(&format!(
                "INSERT INTO {{d}}.crm_companies (company_id, company_key, name, status, relationship, version, is_deleted) \
                 VALUES ('{id}', '{key}', '{name}', 'active', 'prospect', 1, 0)"
            ))
            .await;
        }
        self.person(ANA, "ana@kestrel-robotics.example", "Ana Reyes")
            .await;
        self.person(LEE, "lee@larkspur-bank.example", "Lee Mbeki")
            .await;
        self.person(ZED, "zed@unknown-biz.example", "Zed Quill")
            .await;
        for dict in [
            "{a}.person_overrides_dict",
            "{a}.person_domain_dict",
            "{a}.person_account_dict",
            "{d}.account_company_dict",
            "{d}.company_domains_dict",
            "{d}.company_redirects_dict",
        ] {
            self.exec(&format!("SYSTEM RELOAD DICTIONARY {dict}")).await;
        }
        let property: i16 =
            sqlx::query_scalar("SELECT id FROM analytics.property WHERE slug = 'acme-web'")
                .fetch_one(self.t.test.admin())
                .await
                .unwrap();
        let property = u16::try_from(property).unwrap();
        let mut rows = Vec::new();
        for (n, person, when, name, path, session) in [
            (
                1,
                ANA,
                "2026-10-20T10:00:00Z",
                "$pageview",
                "/pricing",
                "sa",
            ),
            (
                2,
                ANA,
                "2026-10-20T10:05:00Z",
                "$pageview",
                "/docs/intro",
                "sa",
            ),
            (
                3,
                ANA,
                "2026-10-20T10:20:00Z",
                "signup_completed",
                "/thanks",
                "sa",
            ),
            (
                4,
                LEE,
                "2026-10-21T12:00:00Z",
                "$pageview",
                "/pricing",
                "sl",
            ),
            (5, ZED, "2026-10-22T13:00:00Z", "$pageview", "/blog", "sz"),
            (
                6,
                ZED,
                "2026-10-22T13:30:00Z",
                "signup_completed",
                "/thanks",
                "sz",
            ),
        ] {
            let mut e = base_event(n, property, person, when, 1);
            e.namespace = "acme".into();
            e.event = name.into();
            e.path = path.into();
            e.session_id = session.into();
            rows.push(e);
        }
        let (_, handle, db) = &self.ch;
        let client = handle.insert_client().with_database(db);
        let mut insert = client.insert::<EventRow>("events").await.unwrap();
        for e in &rows {
            insert.write(e).await.unwrap();
        }
        insert.end().await.unwrap();
        let kestrel = made[0].0.to_string();
        let larkspur = made[1].0.to_string();
        self.session(
            property,
            "sa",
            ANA,
            "2026-10-20T10:00:00Z",
            "Paid Search",
            Some(&kestrel),
        )
        .await;
        self.session(
            property,
            "sl",
            LEE,
            "2026-10-21T12:00:00Z",
            "Referral",
            Some(&larkspur),
        )
        .await;
        self.session(
            property,
            "sz",
            ZED,
            "2026-10-22T13:00:00Z",
            "Organic Search",
            None,
        )
        .await;
        // The goal `signed_up` counts `signup_completed`.
        let goal = serde_json::from_value(json!({
            "slug": "signed_up", "name": "Signed up", "description": "Finished the sign-up",
            "kind": "event", "definition": {"event": "signup_completed"}
        }))
        .unwrap();
        self.web()
            .create_goal(&admin, PROPERTY, goal)
            .await
            .unwrap();
        Crm {
            kestrel: made[0].1.clone(),
            larkspur: made[1].1.clone(),
        }
    }

    /// A Maya agent with the web toolset, the given scopes and, optionally, the PII class.
    fn agent_with(&self, list: &[&str], pii: bool) -> Ctx {
        let info = AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse().unwrap(),
            grant_id: GrantId::new(),
            provider: "codex".to_owned(),
        };
        let scope = AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_toolsets(["web"]);
        let classes: DataClassSet = if pii {
            [DataClass::AnalyticsPii].into_iter().collect()
        } else {
            DataClassSet::new()
        };
        let principal = Principal::new(MAYA, Role::Member, PrincipalKind::Agent)
            .with_scopes(scopes(list))
            .with_data_classes(classes)
            .with_agent(scope);
        self.cx(
            principal,
            Actor::Agent {
                user_id: MAYA,
                agent: info,
            },
        )
    }
}

fn row_keys(out: &Value) -> Vec<String> {
    out["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            r["crm_ref"]
                .as_str()
                .or_else(|| r["domain"].as_str())
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn company_visits_lists_readable_companies_and_hides_restricted_ones() {
    let Some(w) = Box::pin(world("mcp_web_company_visits")).await else {
        return;
    };
    let crm = w.companies_fixture().await;
    let cx = w.agent_with(&["web:read", "crm:read"], false);
    let out = w
        .call(
            &cx,
            "web.company_visits",
            json!({"property": PROPERTY, "range": "30d"}),
        )
        .await
        .unwrap();
    assert_eq!(
        row_keys(&out),
        [crm.kestrel.clone(), "unknown-biz.example".into()],
        "{out}"
    );
    assert_eq!(out["hidden_count"], 1, "{out}");
    assert_eq!(out["rows"][0]["company"]["name"], "Kestrel Robotics");
    assert_eq!(out["rows"][0]["people"], 1);
    assert!(out["rows"][0].get("buying_signal").is_some());
    assert!(out["rows"][1]["company"].is_null());
    // No raw ids, and the restricted company leaves no trace.
    assert_no_raw_ids(&out, "");
    let text = out.to_string();
    assert!(
        !text.contains("Larkspur") && !text.contains(&crm.larkspur),
        "{text}"
    );
    // Filters and the property default (one web property).
    let out = w
        .call(
            &cx,
            "web.company_visits",
            json!({"range": "30d", "crm": "out"}),
        )
        .await
        .unwrap();
    assert_eq!(row_keys(&out), ["unknown-biz.example"], "{out}");
    let out = w
        .call(
            &cx,
            "web.company_visits",
            json!({"property": PROPERTY, "company": crm.kestrel, "range": "30d"}),
        )
        .await
        .unwrap();
    assert_eq!(row_keys(&out), std::slice::from_ref(&crm.kestrel));
    let out = w
        .call(
            &cx,
            "web.company_visits",
            json!({"property": PROPERTY, "range": "365d", "limit": 1}),
        )
        .await
        .unwrap();
    assert_eq!(
        out["rows"].as_array().unwrap().len(),
        1,
        "a long range and a limit: {out}"
    );
    // A token without crm:read gets no CRM company, only the unknown domain.
    let blind = w.agent_with(&["web:read"], false);
    let out = w
        .call(
            &blind,
            "web.company_visits",
            json!({"property": PROPERTY, "range": "30d"}),
        )
        .await
        .unwrap();
    assert_eq!(row_keys(&out), ["unknown-biz.example"], "{out}");
    assert_eq!(out["hidden_count"], 2);
    // Scope and validation refusals.
    let other = w.pat(&["tasks:read"]);
    let hidden = w
        .call(&other, "web.company_visits", json!({"property": PROPERTY}))
        .await
        .unwrap_err();
    assert_eq!(hidden.code, ErrorCode::NotFound);
    let bad = w
        .call(
            &cx,
            "web.company_visits",
            json!({"property": PROPERTY, "crm": "maybe"}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad.code, ErrorCode::ValidationFailed);
    let missing = w
        .call(
            &cx,
            "web.company_visits",
            json!({"property": "missing-web"}),
        )
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn the_property_default_ignores_app_properties() {
    let Some(w) = Box::pin(world("mcp_web_default_property")).await else {
        return;
    };
    let admin = w.cx(
        Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
        Actor::User { user_id: MAYA },
    );
    let body = serde_json::from_value(json!({
        "slug": "acme-app", "name": "Fictional app", "kind": "app", "namespace": "acme",
    }))
    .unwrap();
    w.analytics().create(&admin, body).await.unwrap();
    w.companies_fixture().await;
    let cx = w.agent_with(&["web:read", "crm:read"], false);
    // One website and one app: the website is the only web property, so it is the default.
    let out = w
        .call(&cx, "web.company_visits", json!({"range": "30d"}))
        .await
        .unwrap();
    assert_eq!(out["property"], PROPERTY, "{out}");
}

#[tokio::test]
async fn visitor_journey_needs_the_pii_class_and_hides_restricted_companies() {
    let Some(w) = Box::pin(world("mcp_web_visitor_journey")).await else {
        return;
    };
    let crm = w.companies_fixture().await;
    let plain = w.agent_with(&["web:read", "crm:read"], false);
    for args in [
        json!({"property": PROPERTY, "email": "ana@kestrel-robotics.example"}),
        json!({"property": PROPERTY, "company": crm.kestrel}),
    ] {
        let refused = w
            .call(&plain, "web.visitor_journey", args)
            .await
            .unwrap_err();
        assert_eq!(refused.code, ErrorCode::Forbidden);
        assert!(
            refused
                .hint
                .as_deref()
                .unwrap_or("")
                .contains("analytics.pii"),
            "{refused:?}"
        );
    }
    let cx = w.agent_with(&["web:read", "crm:read"], true);
    // A person by email: the card, the touches and the sessions with the company.
    let out = w
        .call(
            &cx,
            "web.visitor_journey",
            json!({"property": PROPERTY, "email": "Ana@Kestrel-Robotics.example"}),
        )
        .await
        .unwrap();
    assert_eq!(out["person"]["name"], "Ana Reyes", "{out}");
    assert_eq!(out["sessions"][0]["session_key"], "sa");
    assert_eq!(out["sessions"][0]["company"]["name"], "Kestrel Robotics");
    assert_eq!(out["sessions"][0]["goals"], json!(["signed_up"]));
    assert!(
        !out.to_string().contains("\"id\""),
        "company ids stay out: {out}"
    );
    // The restricted company is redacted in a session.
    let out = w
        .call(
            &cx,
            "web.visitor_journey",
            json!({"property": PROPERTY, "email": "lee@larkspur-bank.example"}),
        )
        .await
        .unwrap();
    assert_eq!(out["sessions"][0]["company_hidden"], true, "{out}");
    assert!(out["sessions"][0]["company"].is_null());
    assert!(!out.to_string().contains("Larkspur"), "{out}");
    // A company: its people and sessions; the restricted one is not found.
    let out = w
        .call(
            &cx,
            "web.visitor_journey",
            json!({"property": PROPERTY, "company": crm.kestrel}),
        )
        .await
        .unwrap();
    assert_eq!(
        out["company"]["company"]["name"], "Kestrel Robotics",
        "{out}"
    );
    assert_eq!(out["people"][0]["email"], "ana@kestrel-robotics.example");
    assert_eq!(out["sessions"][0]["session_key"], "sa");
    let gone = w
        .call(
            &cx,
            "web.visitor_journey",
            json!({"property": PROPERTY, "company": crm.larkspur}),
        )
        .await
        .unwrap_err();
    assert_eq!(gone.code, ErrorCode::NotFound);
    // Unknown person, both or neither selector.
    let nobody = w
        .call(
            &cx,
            "web.visitor_journey",
            json!({"property": PROPERTY, "email": "nobody@kestrel-robotics.example"}),
        )
        .await
        .unwrap_err();
    assert_eq!(nobody.code, ErrorCode::NotFound);
    for args in [
        json!({"property": PROPERTY}),
        json!({"property": PROPERTY, "email": "a@b.example", "company": "C-1"}),
    ] {
        let bad = w.call(&cx, "web.visitor_journey", args).await.unwrap_err();
        assert_eq!(bad.code, ErrorCode::ValidationFailed);
    }
}

#[tokio::test]
async fn attribution_credits_conversions_of_a_goal_or_an_event_by_touch() {
    let Some(w) = Box::pin(world("mcp_web_attribution")).await else {
        return;
    };
    w.companies_fixture().await;
    let cx = w.agent_with(&["web:read"], false);
    let rows = |out: &Value| -> Vec<(String, u64)> {
        out["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["value"].as_str().unwrap().to_owned(),
                    r["conversions"].as_u64().unwrap(),
                )
            })
            .collect()
    };
    // The goal resolves to its event match; the default model is last non-direct, by channel.
    let out = w
        .call(
            &cx,
            "web.attribution",
            json!({"property": PROPERTY, "conversion": "signed_up", "range": "30d"}),
        )
        .await
        .unwrap();
    assert_eq!(out["total"], 2, "{out}");
    let mut got = rows(&out);
    got.sort();
    assert_eq!(
        got,
        [
            ("Organic Search".to_owned(), 1),
            ("Paid Search".to_owned(), 1)
        ],
        "{out}"
    );
    assert_eq!(out["conversion"]["goal"], "signed_up");
    assert_eq!(out["conversion"]["event"], "signup_completed");
    assert_eq!(out["model"], "last_non_direct");
    assert_no_raw_ids(&out, "");
    // An event name works too, with another model and dimension.
    let out = w
        .call(
            &cx,
            "web.attribution",
            json!({"property": PROPERTY, "conversion": "signup_completed", "model": "first",
                   "dimension": "source", "range": "30d", "lookback_days": 30}),
        )
        .await
        .unwrap();
    assert_eq!(out["total"], 2, "{out}");
    assert!(out["conversion"].get("goal").is_none());
    // A narrow range holds one conversion.
    let out = w
        .call(
            &cx,
            "web.attribution",
            json!({"property": PROPERTY, "conversion": "signed_up", "from": "2026-10-22", "to": "2026-10-22"}),
        )
        .await
        .unwrap();
    assert_eq!(rows(&out), [("Organic Search".to_owned(), 1)], "{out}");
    // Refusals.
    for args in [
        json!({"property": PROPERTY}),
        json!({"property": PROPERTY, "conversion": "signed_up", "model": "median"}),
        json!({"property": PROPERTY, "conversion": "signed_up", "dimension": "city"}),
        json!({"property": PROPERTY, "conversion": "signed_up", "lookback_days": 400}),
    ] {
        let bad = w.call(&cx, "web.attribution", args).await.unwrap_err();
        assert_eq!(bad.code, ErrorCode::ValidationFailed);
    }
    let other = w.pat(&["tasks:read"]);
    let hidden = w
        .call(
            &other,
            "web.attribution",
            json!({"property": PROPERTY, "conversion": "signed_up"}),
        )
        .await
        .unwrap_err();
    assert_eq!(hidden.code, ErrorCode::NotFound);
}

fn direct() -> WritePolicies {
    WritePolicies::new().with(
        PolicyKey::Scope("web:write".parse().unwrap()),
        PolicyMode::Direct,
    )
}

fn define(slug: &str) -> Value {
    json!({"property": PROPERTY, "slug": slug, "name": "Viewed pricing",
           "description": "Looked at the plans", "kind": "path", "idempotency_key": "k-1",
           "definition": {"pattern": "/pricing"}})
}

#[tokio::test]
async fn define_goal_is_a_write_tool_of_the_web_write_toolset_and_needs_its_scope() {
    let Some(w) = Box::pin(world("mcp_web_define_registry")).await else {
        return;
    };
    let read = w.pat(&["web:read"]);
    assert!(!w.names(&read).await.contains(&"web.define_goal".to_owned()));
    let both = w.pat(&["web:read", "web:write"]);
    let tools = w.t.app.platform.tools.tools(&both).await;
    let info = tools.iter().find(|i| i.name == "web.define_goal").unwrap();
    assert_eq!(info.toolset, Toolset::WebWrite);
    assert_eq!(info.access, Access::Write);
    // `web:read` alone is refused as if the tool did not exist.
    let refused = w
        .call(&read, "web.define_goal", define("g"))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ErrorCode::NotFound);
    // An agent needs the toolset too.
    assert!(
        !w.names(&w.agent(&["web"], &["web:read", "web:write"]))
            .await
            .contains(&"web.define_goal".to_owned())
    );
}

#[tokio::test]
async fn define_goal_applies_under_a_direct_policy_with_the_agent_attribution_and_is_idempotent() {
    let Some(w) = Box::pin(world("mcp_web_define_direct")).await else {
        return;
    };
    let cx = w.agent_policy(&["web-write"], &["web:read", "web:write"], direct());
    let out = w
        .call(&cx, "web.define_goal", define("viewed_pricing"))
        .await
        .unwrap();
    assert_eq!(out["status"], "applied", "{out}");
    assert_eq!(out["goal"]["slug"], "viewed_pricing");
    let via: (serde_json::Value, serde_json::Value) = sqlx::query_as(
        "SELECT created_via, updated_via FROM web.goal WHERE slug = 'viewed_pricing'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(via.0["type"], "agent", "{via:?}");
    assert_eq!(via.1["type"], "agent");
    // The same key and arguments replay the first result; a fresh key sees an unchanged goal.
    let replay = w
        .call(&cx, "web.define_goal", define("viewed_pricing"))
        .await
        .unwrap();
    assert_eq!(replay, out);
    let mut fresh = define("viewed_pricing");
    fresh["idempotency_key"] = json!("k-fresh");
    let again = w.call(&cx, "web.define_goal", fresh).await.unwrap();
    assert_eq!(again["status"], "unchanged", "{again}");
    assert_eq!(again["goal"]["version"], out["goal"]["version"]);
    let count: (i64,) = sqlx::query_as("SELECT count(*) FROM web.goal")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count.0, 1);
    // A changed definition updates by slug.
    let mut changed = define("viewed_pricing");
    changed["idempotency_key"] = json!("k-changed");
    changed["definition"] = json!({"pattern": "/plans"});
    let out = w.call(&cx, "web.define_goal", changed).await.unwrap();
    assert_eq!(out["status"], "applied");
    assert_eq!(out["goal"]["version"], 2);
    // The sync creates the two metrics, owned by the goal's creator, made by the system.
    let report = wrapt_web::sync_goal_metrics(&w.web_deps(), w.t.clock.clone(), None)
        .await
        .unwrap();
    assert_eq!(report.created, 2);
    let system = Ctx::system("mcp-web-test", w.t.clock.clone());
    let keys: Vec<(String,)> = sqlx::query_as("SELECT metric_key FROM web.goal_metric")
        .fetch_all(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(keys.len(), 2);
    for (key,) in keys {
        let view = wrapt_analytics_api::CatalogService::get(&w.analytics(), &system, &key)
            .await
            .unwrap();
        assert_eq!(view.owner_id, Some(MAYA.as_uuid()));
        let versions = wrapt_analytics_api::CatalogService::versions(&w.analytics(), &system, &key)
            .await
            .unwrap();
        assert_eq!(
            versions[0].created_by,
            Some(wrapt_core::principal::SYSTEM_USER_ID.as_uuid())
        );
    }
    // Bad input is a validation error; REST-style agent writes stay refused.
    let mut bad = define("bad slug");
    bad["slug"] = json!("Bad Slug");
    let err = w.call(&cx, "web.define_goal", bad).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::ValidationFailed);
    let rest = w
        .web()
        .archive_goal(&cx, PROPERTY, "viewed_pricing", None)
        .await
        .unwrap_err();
    assert!(
        matches!(rest, wrapt_web_api::WebError::AgentWriteUnavailable),
        "{rest:?}"
    );
}

#[tokio::test]
async fn define_goal_under_other_policies_is_refused_recorded_or_denied() {
    let Some(w) = Box::pin(world("mcp_web_define_policy")).await else {
        return;
    };
    let scope = || PolicyKey::Scope("web:write".parse().unwrap());
    let wr = &w;
    let call = |p: WritePolicies| {
        let cx = wr.agent_policy(&["web-write"], &["web:read", "web:write"], p);
        async move {
            wr.call(&cx, "web.define_goal", define("viewed_pricing"))
                .await
        }
    };
    for mode in [
        PolicyMode::Review,
        PolicyMode::DirectAbove {
            min_confidence: wrapt_authz::Confidence::from_thousandths(800).unwrap(),
        },
    ] {
        let err = call(WritePolicies::new().with(scope(), mode))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Forbidden);
        assert!(err.message.contains("review_required"), "{err}");
        assert!(
            err.hint.as_deref().unwrap().contains("Web analytics"),
            "{err}"
        );
    }
    // No policy at all is the ADR default, review.
    let err = call(WritePolicies::new()).await.unwrap_err();
    assert!(err.message.contains("review_required"));
    let err = call(WritePolicies::new().with(scope(), PolicyMode::Deny))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
    assert!(!err.message.contains("review_required"));
    let out = call(WritePolicies::new().with(scope(), PolicyMode::RecordOnly))
        .await
        .unwrap();
    assert_eq!(out["status"], "recorded");
    let count: (i64,) = sqlx::query_as("SELECT count(*) FROM web.goal")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count.0, 0, "nothing was written");
}

/// Review M1: the ledger replays a lost response without overwriting a person's later edit,
/// refuses a reused key with other arguments and lets a fresh key write.
#[tokio::test]
async fn define_goal_replays_by_key_even_after_a_person_edits_the_goal() {
    let Some(w) = Box::pin(world("mcp_web_define_ledger")).await else {
        return;
    };
    let cx = w.agent_policy(&["web-write"], &["web:read", "web:write"], direct());
    let first = w
        .call(&cx, "web.define_goal", define("viewed_pricing"))
        .await
        .unwrap();
    assert_eq!(first["status"], "applied", "{first}");
    // A person renames the goal; the agent never saw the first response and retries.
    let admin = w.cx(
        Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
        Actor::User { user_id: MAYA },
    );
    let patch = wrapt_web_api::UpdateGoal {
        name: Some("Renamed by a person".into()),
        ..wrapt_web_api::UpdateGoal::default()
    };
    w.web()
        .update_goal(&admin, PROPERTY, "viewed_pricing", patch, None)
        .await
        .unwrap();
    let retry = w
        .call(&cx, "web.define_goal", define("viewed_pricing"))
        .await
        .unwrap();
    assert_eq!(retry, first, "the retry returns the first response");
    let row: (String, i64) = sqlx::query_as("SELECT name, version FROM web.goal")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        row,
        ("Renamed by a person".to_owned(), 2),
        "the edit survives"
    );
    // The same key with other arguments writes nothing.
    let mut other = define("viewed_pricing");
    other["definition"] = json!({"pattern": "/plans"});
    let err = w.call(&cx, "web.define_goal", other).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::IdempotencyKeyReused, "{err}");
    let row: (String, i64, Value) =
        sqlx::query_as("SELECT name, version, definition FROM web.goal")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!((row.1, row.2["pattern"].as_str()), (2, Some("/pricing")));
    // A fresh key is a new request: it writes.
    let mut fresh = define("viewed_pricing");
    fresh["idempotency_key"] = json!("k-2");
    fresh["definition"] = json!({"pattern": "/plans"});
    let out = w.call(&cx, "web.define_goal", fresh).await.unwrap();
    assert_eq!(out["status"], "applied", "{out}");
    assert_eq!(out["goal"]["version"], 3);
}

/// Links a fictional entity (`prefix`, number, module, entity type) to the metric `key`.
async fn link_to_metric(w: &World, key: &str, entity: (&str, i32, &str, &str), title: &str) {
    // The experiments module is not built yet: its prefix is a row of the test database.
    sqlx::query(
        "INSERT INTO graph.prefix (prefix, module, entity_type, autodetect) VALUES ($1,$2,$3,false)
         ON CONFLICT DO NOTHING",
    )
    .bind(entity.0)
    .bind(entity.2)
    .bind(entity.3)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO graph.entity (id,prefix,number,module,entity_type,title,visibility)
         VALUES ($1,$2,$3,$4,$5,$6,'restricted')",
    )
    .bind(id)
    .bind(entity.0)
    .bind(entity.1)
    .bind(entity.2)
    .bind(entity.3)
    .bind(title)
    .execute(w.t.test.admin())
    .await
    .unwrap();
    let n: i64 = key.trim_start_matches("MET-").parse().unwrap();
    sqlx::query(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via)
         SELECT $1, $2, e.id, 'about', 'user', $3, '{}'::jsonb
           FROM graph.entity e WHERE e.prefix = 'MET' AND e.number = $4",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(MAYA.as_uuid())
    .bind(n)
    .execute(w.t.test.admin())
    .await
    .unwrap();
}

/// DT5b review M5: a thread or a note that links to a goal metric is no experiment usage, so the
/// goal stays editable under the `direct` policy.
#[tokio::test]
async fn define_goal_ignores_links_from_threads_and_notes() {
    let Some(w) = Box::pin(world("mcp_web_define_unrelated")).await else {
        return;
    };
    let cx = w.agent_policy(&["web-write"], &["web:read", "web:write"], direct());
    w.call(&cx, "web.define_goal", define("viewed_pricing"))
        .await
        .unwrap();
    wrapt_web::sync_goal_metrics(&w.web_deps(), w.t.clock.clone(), None)
        .await
        .unwrap();
    let (key,): (String,) =
        sqlx::query_as("SELECT metric_key FROM web.goal_metric WHERE unit = 'session'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    link_to_metric(
        &w,
        &key,
        ("TH", 1, "threads", "thread"),
        "Fictional pricing chat",
    )
    .await;
    link_to_metric(
        &w,
        &key,
        ("N", 1, "notes", "note"),
        "Fictional pricing notes",
    )
    .await;
    let mut changed = define("viewed_pricing");
    changed["idempotency_key"] = json!("k-changed");
    changed["definition"] = json!({"pattern": "/plans"});
    let out = w.call(&cx, "web.define_goal", changed).await.unwrap();
    assert_eq!(out["status"], "applied", "{out}");
    let (version,): (i64,) = sqlx::query_as("SELECT version FROM web.goal")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(version, 2);
}

#[tokio::test]
async fn define_goal_is_refused_for_review_when_an_experiment_uses_a_metric_of_the_goal() {
    let Some(w) = Box::pin(world("mcp_web_define_usage")).await else {
        return;
    };
    let cx = w.agent_policy(&["web-write"], &["web:read", "web:write"], direct());
    w.call(&cx, "web.define_goal", define("viewed_pricing"))
        .await
        .unwrap();
    wrapt_web::sync_goal_metrics(&w.web_deps(), w.t.clock.clone(), None)
        .await
        .unwrap();
    let (key,): (String,) =
        sqlx::query_as("SELECT metric_key FROM web.goal_metric WHERE unit = 'session'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    link_to_metric(
        &w,
        &key,
        ("AB", 1, "experiments", "experiment"),
        "Fictional pricing experiment",
    )
    .await;
    let mut changed = define("viewed_pricing");
    changed["idempotency_key"] = json!("k-changed");
    changed["definition"] = json!({"pattern": "/plans"});
    let err = w.call(&cx, "web.define_goal", changed).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden);
    assert!(err.message.contains("review_required"), "{err}");
    assert!(err.hint.as_deref().unwrap().contains("Web analytics"));
    let (version, pattern): (i64, serde_json::Value) =
        sqlx::query_as("SELECT version, definition FROM web.goal")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(version, 1);
    assert_eq!(pattern["pattern"], "/pricing", "unchanged");
}
