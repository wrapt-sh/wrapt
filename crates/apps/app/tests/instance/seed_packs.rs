//! Seed packs (OS7c T4, ADR-0121 D3): `POST /api/v1/admin/seed-packs:apply` through the composed
//! HTTP app. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;

use axum::body::Body;
use axum::http::{Request, header};
use serde_json::{Value, json};
use support::spec::Spec;
use support::{
    APP_ORIGIN, MAYA, TOM, TestApp, authenticate, body_json, build_on, config,
    grant_platform_roles, http_app, load_fixture_people, send,
};
use uuid::Uuid;
use wrapt_app::ProcessRole;
use wrapt_projects_api::DEFAULT_PROJECT_ID;
use wrapt_settings::GuardedWrite;
use wrapt_testkit::TestDb;

const PATH: &str = "/api/v1/admin/seed-packs:apply";

struct Browser {
    cookie: String,
    csrf: String,
}

struct World {
    t: TestApp,
    app: wrapt_http::HttpApp,
    spec: Spec,
    maya: Browser,
    tom: Option<Browser>,
}

async fn browser(t: &TestApp, user: wrapt_core::id::UserId) -> Browser {
    use wrapt_core::time::Clock;
    let mut start = wrapt_identity::StartSession::new(user, wrapt_identity::SignInMethod::Dev);
    start.auth_time = Some(t.clock.now());
    let session = t.app.platform.identity.start_session(start).await.unwrap();
    let cookie = session.set_cookie.split(';').next().unwrap().to_owned();
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    Browser { cookie, csrf }
}

/// An app with Maya (admin) and, unless `only_admin`, Tom (member).
async fn world(only_admin: bool) -> World {
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    if only_admin {
        t.app
            .platform
            .identity
            .seed_users(&[wrapt_identity::FIXTURE_PEOPLE[0].seed()])
            .await
            .unwrap();
    } else {
        load_fixture_people(&t).await;
    }
    // The prefix table is filled by startup in the real app.
    let system = wrapt_core::Ctx::system("seed_packs.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &system)
        .await
        .unwrap();
    let app = http_app(&t);
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = browser(&t, MAYA).await;
    let tom = if only_admin {
        None
    } else {
        Some(browser(&t, TOM).await)
    };
    World {
        t,
        app,
        spec,
        maya,
        tom,
    }
}

impl World {
    async fn call(
        &self,
        who: &Browser,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &who.cookie);
        if method != "GET" {
            b = b
                .header(header::ORIGIN, APP_ORIGIN)
                .header("x-csrf-token", &who.csrf)
                .header("idempotency-key", Uuid::now_v7().to_string());
        }
        let request = match body {
            Some(value) => b
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(serde_json::to_vec(&value).unwrap())),
            None => b.body(Body::empty()),
        }
        .unwrap();
        let response = send(&self.app, request, None).await;
        let status = response.status().as_u16();
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body = body_json(response).await;
        if PATH == uri {
            self.spec.check("POST", PATH, status, &kind, &body);
        }
        (status, body)
    }

    async fn apply(&self, body: Value) -> (u16, Value) {
        self.call(&self.maya, "POST", PATH, Some(body)).await
    }

    /// (metrics, insights, dashboards, cards): the rows the packs write.
    async fn rows(&self) -> (i64, i64, i64, i64) {
        let n = |sql: &'static str| async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(self.t.test.admin())
                .await
                .unwrap()
        };
        (
            n("SELECT count(*) FROM analytics.metric").await,
            n("SELECT count(*) FROM product.saved_insight").await,
            n("SELECT count(*) FROM product.dashboard").await,
            n("SELECT count(*) FROM product.dashboard_card").await,
        )
    }

    async fn project_of(&self, table: &str) -> Vec<Option<Uuid>> {
        sqlx::query_scalar::<_, Option<Uuid>>(sqlx::AssertSqlSafe(format!(
            "SELECT DISTINCT project_id FROM product.{table}"
        )))
        .fetch_all(self.t.test.admin())
        .await
        .unwrap()
    }

    /// Switches project isolation on and creates the second project `halcyon`.
    async fn isolate(&self) {
        let platform = &self.t.app.platform;
        let cx = wrapt_core::Ctx::system("test", platform.clock.clone());
        platform
            .settings
            .write_guarded(
                &cx,
                GuardedWrite::for_key("projects.isolation").unwrap(),
                json!(true),
            )
            .await
            .unwrap();
        platform.identity.evict_cached_all();
        let (status, body) = self
            .call(
                &self.maya,
                "POST",
                "/api/v1/projects",
                Some(json!({"slug": "halcyon", "name": "Halcyon"})),
            )
            .await;
        assert_eq!(status, 201, "{body}");
    }
}

fn section<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["sections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["section"] == name)
        .unwrap_or_else(|| panic!("no section {name} in {body}"))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect()
}

fn pointers(body: &Value) -> Vec<String> {
    body["errors"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|e| e["pointer"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

const PACK_YAML: &str = "format: 1\nname: acme-starter\ndescription: A fictional starter pack.\n";

const ACME_METRICS: &str = "\
slug: acme_signups
name: Acme signups
description: Fictional signups.
source: product
namespace: acme
type: unique
unit: account
event: workspace_created
grain: week
";

const ACME_INSIGHTS: &str = "\
- name: Acme funnel
  kind: funnel
  namespace: acme
  query:
    kind: funnel
    steps:
      - { event: signed_up }
      - { event: workspace_created }
    window: 30d
    unit: account
    order: ordered
    range: { last: 30d }
    namespace: acme
";

const ACME_DASHBOARDS: &str = "\
- slug: acme-overview
  name: Acme overview
  description: Fictional overview.
  namespace: acme
  cards:
    - { metric: acme_signups, namespace: acme }
    - { insight: Acme funnel }
";

fn files(entries: &[(&str, &str)]) -> Value {
    let map: BTreeMap<&str, &str> = entries.iter().copied().collect();
    json!({ "files": map })
}

fn acme() -> Vec<(&'static str, &'static str)> {
    vec![
        ("pack.yaml", PACK_YAML),
        ("analytics/metrics.yaml", ACME_METRICS),
        ("product/insights.yaml", ACME_INSIGHTS),
        ("product/dashboards.yaml", ACME_DASHBOARDS),
    ]
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn the_demo_pack_applies_for_an_instance_with_only_its_administrator_and_a_second_apply_changes_nothing()
 {
    let w = world(true).await;
    let (status, body) = w.apply(json!({"builtin": "demo"})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["pack"], "demo");
    let expected = wrapt_analytics::initial_definitions().unwrap();
    let metrics = section(&body, "metrics");
    assert_eq!(strings(&metrics["created"]).len(), expected.len(), "{body}");
    assert!(strings(&metrics["existing"]).is_empty());
    assert_eq!(strings(&section(&body, "insights")["created"]).len(), 2);
    assert_eq!(
        strings(&section(&body, "dashboards")["created"]),
        ["product-health"]
    );
    let rows = w.rows().await;
    assert_eq!(usize::try_from(rows.0).unwrap(), expected.len());
    assert_eq!((rows.1, rows.2, rows.3), (2, 1, 6));
    let owners: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT u.handle FROM analytics.metric m JOIN identity.\"user\" u ON u.id = m.owner_id",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(owners, ["@maya"]);

    let (status, again) = w.apply(json!({"builtin": "demo"})).await;
    assert_eq!(status, 200, "{again}");
    for name in ["metrics", "insights", "dashboards"] {
        let s = section(&again, name);
        assert!(strings(&s["created"]).is_empty(), "{name}: {again}");
        assert!(s.get("skipped").is_none());
    }
    assert_eq!(
        strings(&section(&again, "metrics")["existing"]).len(),
        expected.len()
    );
    assert_eq!(w.rows().await, rows, "a second apply changes nothing");
}

#[tokio::test]
async fn a_pack_from_files_in_the_acme_namespace_round_trips_and_its_cards_resolve() {
    let w = world(false).await;
    let (status, body) = w.apply(files(&acme())).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["pack"], "acme-starter");
    assert_eq!(strings(&section(&body, "metrics")["created"]).len(), 1);
    assert_eq!(strings(&section(&body, "insights")["created"]).len(), 1);
    assert_eq!(
        strings(&section(&body, "dashboards")["created"]),
        ["acme-overview"]
    );
    let (status, dash) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/product/dashboards/acme-overview",
            None,
        )
        .await;
    assert_eq!(status, 200, "{dash}");
    let cards = dash["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 2, "{dash}");
    assert_eq!(cards[0]["kind"], "metric");
    assert!(cards[0]["metric_key"].as_str().unwrap().starts_with("MET-"));
    assert_eq!(cards[1]["kind"], "insight");
    assert_eq!(dash["namespace"], "acme");
    let before = w.rows().await;
    let (status, again) = w.apply(files(&acme())).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(
        strings(&section(&again, "dashboards")["existing"]),
        ["acme-overview"]
    );
    assert_eq!(w.rows().await, before);
}

#[tokio::test]
async fn with_isolation_on_the_pack_lands_in_the_named_project_and_defaults_to_the_first() {
    let w = world(false).await;
    w.isolate().await;
    let halcyon: Uuid =
        sqlx::query_scalar("SELECT id FROM projects.project WHERE slug = 'halcyon'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    // A named project that does not exist is refused and nothing is written.
    let (status, body) = w
        .apply(json!({"builtin": "demo", "project": "nowhere"}))
        .await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(w.rows().await, (0, 0, 0, 0));

    let (status, body) = w
        .apply(json!({"builtin": "demo", "project": "halcyon"}))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(strings(&section(&body, "insights")["created"]).len(), 2);
    assert_eq!(w.project_of("dashboard").await, [Some(halcyon)]);
    assert_eq!(w.project_of("saved_insight").await, [Some(halcyon)]);

    // No project named: a workspace administrator gets the first project, never project.required.
    let (status, body) = w.apply(json!({"builtin": "demo"})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        strings(&section(&body, "metrics")["created"]).len(),
        0,
        "the catalog is shared by the workspace: its metrics exist"
    );
    assert_eq!(
        strings(&section(&body, "insights")["created"]).len(),
        2,
        "the insights are the first project's own: {body}"
    );
    // A dashboard's slug is unique in the workspace (its graph key), so the one in halcyon counts.
    assert_eq!(
        strings(&section(&body, "dashboards")["existing"]),
        ["product-health"]
    );
    let mut insights = w.project_of("saved_insight").await;
    insights.sort();
    let mut expected = vec![Some(halcyon), Some(DEFAULT_PROJECT_ID)];
    expected.sort();
    assert_eq!(insights, expected);
    assert_eq!(w.project_of("dashboard").await, [Some(halcyon)]);
    let (_, list) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/product/dashboards?project=halcyon",
            None,
        )
        .await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1, "{list}");
    // The second project's insights are its own (identity includes the project).
    let (status, again) = w
        .apply(json!({"builtin": "demo", "project": "halcyon"}))
        .await;
    assert_eq!(status, 200, "{again}");
    assert!(strings(&section(&again, "insights")["created"]).is_empty());
}

#[tokio::test]
async fn an_instance_seeded_by_an_earlier_version_is_left_unchanged_and_gets_its_own_namespace() {
    let w = world(false).await;
    let (status, funnel) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/product/insights",
            Some(
                json!({"name": "Activation funnel", "kind": "funnel", "namespace": "toucan",
                "query": {"kind": "funnel", "steps": [{"event": "signed_up"}, {"event": "x"}],
                    "window": "30d", "unit": "account", "order": "ordered",
                    "range": {"last": "30d"}, "namespace": "toucan"}}),
            ),
        )
        .await;
    assert_eq!(status, 201, "{funnel}");
    let (status, dash) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/product/dashboards",
            Some(
                json!({"slug": "product-health", "name": "Old health", "namespace": "toucan",
                "cards": [{"kind": "insight", "insight_id": funnel["id"]}]}),
            ),
        )
        .await;
    assert_eq!(status, 201, "{dash}");
    let (status, body) = w.apply(json!({"builtin": "demo"})).await;
    assert_eq!(status, 200, "{body}");
    let dashboards = section(&body, "dashboards");
    assert!(strings(&dashboards["created"]).is_empty(), "{body}");
    assert_eq!(strings(&dashboards["existing"]), ["product-health"]);
    assert_eq!(strings(&section(&body, "insights")["created"]).len(), 2);
    let (name, namespace): (String, String) = sqlx::query_as(
        "SELECT name, namespace FROM product.dashboard WHERE slug = 'product-health'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        (name.as_str(), namespace.as_str()),
        ("Old health", "toucan")
    );
    let (_, _, dashboards, cards) = w.rows().await;
    assert_eq!((dashboards, cards), (1, 1), "no card was appended");
}

#[tokio::test]
async fn invalid_requests_and_packs_create_nothing_and_name_the_field() {
    let w = world(false).await;
    let big = "#".repeat(256 * 1024 + 1);
    let pack = |extra: Vec<(&str, &str)>| {
        let mut v = vec![("pack.yaml", PACK_YAML)];
        v.extend(extra);
        files(&v)
    };
    let many: BTreeMap<String, String> = (0..65)
        .map(|i| (format!("extra{i}.yaml"), String::new()))
        .collect();
    let cases: Vec<(&str, Value, u16, &str, &str)> = vec![
        (
            "unknown file",
            pack(vec![("extra.yaml", "a: 1")]),
            422,
            "/files/extra.yaml",
            "unknown_file",
        ),
        (
            "dot-dot path",
            pack(vec![("../etc/analytics.yaml", "a: 1")]),
            422,
            "/files/..~1etc~1analytics.yaml",
            "invalid_path",
        ),
        (
            "missing pack.yaml",
            files(&[("analytics/metrics.yaml", ACME_METRICS)]),
            422,
            "/files/pack.yaml",
            "missing_file",
        ),
        (
            "unknown key in pack.yaml",
            files(&[("pack.yaml", "format: 1\nname: acme\ncolor: red\n")]),
            422,
            "/files/pack.yaml",
            "invalid_file",
        ),
        (
            "unknown format",
            files(&[("pack.yaml", "format: 2\nname: acme\n")]),
            422,
            "/files/pack.yaml/format",
            "unsupported_format",
        ),
        (
            "bad metric spec",
            pack(vec![(
                "analytics/metrics.yaml",
                "slug: ok_one\nname: Ok\nsource: product\nnamespace: acme\ntype: unique\nunit: account\nevent: a\nbogus: 1\n",
            )]),
            422,
            "/files/analytics~1metrics.yaml/0",
            "invalid_metric",
        ),
        (
            "a card names a missing metric",
            pack(vec![
                ("analytics/metrics.yaml", ACME_METRICS),
                (
                    "product/dashboards.yaml",
                    "- slug: d\n  name: D\n  namespace: acme\n  cards:\n    - { metric: acme_signups, namespace: acme }\n    - { metric: nope, namespace: acme }\n",
                ),
            ]),
            422,
            "/files/product~1dashboards.yaml/0/cards/1",
            "unknown_reference",
        ),
        (
            "a card names a missing insight",
            pack(vec![(
                "product/dashboards.yaml",
                "- slug: d\n  name: D\n  namespace: acme\n  cards:\n    - { insight: Nope }\n",
            )]),
            422,
            "/files/product~1dashboards.yaml/0/cards/0",
            "unknown_reference",
        ),
        (
            "over-size file",
            pack(vec![("analytics/metrics.yaml", big.as_str())]),
            413,
            "/files/analytics~1metrics.yaml",
            "file_too_large",
        ),
        (
            "too many files",
            json!({"files": many}),
            413,
            "/files",
            "too_many_files",
        ),
        (
            "unknown built-in",
            json!({"builtin": "nope"}),
            422,
            "/builtin",
            "unknown_pack",
        ),
        (
            "built-in and files together",
            json!({"builtin": "demo", "files": {"pack.yaml": PACK_YAML}}),
            422,
            "/files",
            "invalid_request",
        ),
        ("neither", json!({}), 422, "/builtin", "invalid_request"),
    ];
    for (name, body, status, pointer, code) in cases {
        let (got, reply) = w.apply(body).await;
        assert_eq!(got, status, "{name}: {reply}");
        assert!(
            pointers(&reply).contains(&pointer.to_owned()),
            "{name}: {reply}"
        );
        let found = reply["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["pointer"] == pointer && e["code"] == code);
        assert!(found, "{name}: {reply}");
        assert_eq!(w.rows().await, (0, 0, 0, 0), "{name} wrote something");
    }
    // An unknown body key is a malformed request.
    let (status, _) = w.apply(json!({"builtin": "demo", "extra": 1})).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn a_failure_in_the_owning_service_reports_what_was_created_and_a_repeat_creates_the_rest() {
    let w = world(false).await;
    // The second metric parses but has no event: the catalog refuses it.
    let broken = format!(
        "{ACME_METRICS}---\nslug: acme_broken\nname: Broken\nsource: product\nnamespace: acme\ntype: unique\nunit: account\ngrain: week\n"
    );
    let first = vec![
        ("pack.yaml", PACK_YAML),
        ("analytics/metrics.yaml", broken.as_str()),
        ("product/insights.yaml", ACME_INSIGHTS),
    ];
    let (status, body) = w.apply(files(&first)).await;
    assert_eq!(status, 422, "{body}");
    assert!(
        pointers(&body)
            .iter()
            .any(|p| p.starts_with("/files/analytics~1metrics.yaml/1")),
        "{body}"
    );
    let metrics = section(&body, "metrics");
    assert_eq!(strings(&metrics["created"]).len(), 1, "{body}");
    assert_eq!(
        w.rows().await,
        (1, 0, 0, 0),
        "the insights were not reached"
    );

    // Fixed: the second metric has its event, the repeat creates only the rest.
    let fixed = format!(
        "{ACME_METRICS}---\nslug: acme_fixed\nname: Fixed\nsource: product\nnamespace: acme\ntype: unique\nunit: account\nevent: workspace_created\ngrain: week\n"
    );
    let second = vec![
        ("pack.yaml", PACK_YAML),
        ("analytics/metrics.yaml", fixed.as_str()),
        ("product/insights.yaml", ACME_INSIGHTS),
    ];
    let (status, body) = w.apply(files(&second)).await;
    assert_eq!(status, 200, "{body}");
    let metrics = section(&body, "metrics");
    assert_eq!(strings(&metrics["created"]).len(), 1);
    assert_eq!(strings(&metrics["existing"]).len(), 1);
    assert_eq!(w.rows().await, (2, 1, 0, 0));
}

#[tokio::test]
async fn only_an_administrator_applies_a_pack() {
    let w = world(false).await;
    let anonymous = Request::builder()
        .method("POST")
        .uri(PATH)
        .header(header::CONTENT_TYPE, "application/json")
        .header("idempotency-key", Uuid::now_v7().to_string())
        .body(Body::from(r#"{"builtin":"demo"}"#))
        .unwrap();
    let response = send(&w.app, anonymous, None).await;
    assert_eq!(response.status().as_u16(), 401);
    let (status, body) = w
        .call(
            w.tom.as_ref().unwrap(),
            "POST",
            PATH,
            Some(json!({"builtin": "demo"})),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(w.rows().await, (0, 0, 0, 0));
    // The apply is audited like other admin writes.
    let (status, _) = w.apply(json!({"builtin": "demo"})).await;
    assert_eq!(status, 200);
    let audited: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit.entry WHERE action = 'seed_pack.applied'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(audited, 1);
}

#[tokio::test]
async fn a_section_of_a_module_that_is_not_enabled_is_skipped_not_an_error() {
    let w = world(false).await;
    sqlx::query("UPDATE plugins.plugin SET state = 'disabled' WHERE id = 'product-analytics'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.t.app
        .platform
        .plugin_gate
        .refresh(&w.t.app.platform.plugins)
        .await
        .unwrap();
    let (status, body) = w.apply(files(&acme())).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(strings(&section(&body, "metrics")["created"]).len(), 1);
    for name in ["insights", "dashboards"] {
        let s = section(&body, name);
        assert!(strings(&s["created"]).is_empty(), "{body}");
        assert!(
            s["skipped"].as_str().is_some_and(|r| !r.is_empty()),
            "{body}"
        );
    }
}

/// The lookup of an existing metric follows the catalog's pages; with more than
/// 100 metrics matching the slug as a substring a repeat apply still finds every one.
#[tokio::test]
async fn an_existing_metric_beyond_the_first_page_of_matches_is_found() {
    let w = world(true).await;
    let mut metrics = String::new();
    for n in 0..101 {
        metrics.push_str(&format!(
            "---\nslug: acme_v_{n:03}\nname: Visitors {n}\nsource: product\nnamespace: acme\ntype: unique\nunit: account\nevent: workspace_created\ngrain: week\n"
        ));
    }
    // Created last (the catalog lists by number), the base slug is a substring of all the others.
    metrics.push_str(
        "---\nslug: acme_v\nname: Visitors\nsource: product\nnamespace: acme\ntype: unique\nunit: account\nevent: workspace_created\ngrain: week\n",
    );
    let pack = vec![
        ("pack.yaml", PACK_YAML),
        ("analytics/metrics.yaml", metrics.as_str()),
    ];
    let (status, body) = w.apply(files(&pack)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(strings(&section(&body, "metrics")["created"]).len(), 102);
    let (status, again) = w.apply(files(&pack)).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(strings(&section(&again, "metrics")["existing"]).len(), 102);
    assert!(strings(&section(&again, "metrics")["created"]).is_empty());
}

/// Overlapping applies of one pack into one project are serialized, so each
/// insight is created once and no request fails on the other's rows.
#[tokio::test]
async fn overlapping_applies_create_each_insight_once() {
    let w = world(true).await;
    let a = w.apply(files(&acme()));
    let b = w.apply(files(&acme()));
    let c = w.apply(files(&acme()));
    let d = w.apply(files(&acme()));
    let results = tokio::join!(a, b, c, d);
    for (status, body) in [&results.0, &results.1, &results.2, &results.3] {
        assert_eq!(*status, 200, "{body}");
    }
    assert_eq!(w.rows().await, (1, 1, 1, 2));
}

// ------------------------------------------------------------------------------ CRM sections

const PARTNERS_PIPELINE: &str = "\
- slug: partners
  name: Partners
  lost_reasons: [No budget, Not a fit]
  stages:
    - { key: intro, name: Intro, kind: open }
    - { key: active, name: Active, kind: open, win_probability_pct: 60 }
    - { key: won, name: Won, kind: won }
    - { key: lost, name: Lost, kind: lost }
";

const REGION_FIELD: &str = "\
- entity: company
  key: region
  label: Region
  type: text
";

/// A company's own pipeline and flag, each replacing the neutral row of a fresh instance.
const OWN_PIPELINES: &str = "\
- slug: partner-deals
  name: Partner deals
  replaces: sales
  lost_reasons: [No budget]
  counted_field: { entity: company, key: seats }
  stages:
    - { key: inbound, name: Inbound, kind: open }
    - { key: won, name: Won, kind: won }
    - { key: lost, name: Lost, kind: lost }
";

const OWN_FIELDS: &str = "\
- entity: company
  key: key_account
  label: Key account
  type: checkbox
  replaces: existing_customer
";

async fn crm_slugs(w: &World) -> Vec<String> {
    sqlx::query_scalar("SELECT slug FROM crm.pipeline ORDER BY slug")
        .fetch_all(w.t.test.admin())
        .await
        .unwrap()
}

async fn crm_flags(w: &World) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT key, label FROM crm.custom_field_def \
         WHERE entity_type = 'company' AND type = 'checkbox' ORDER BY key",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap()
}

fn with_crm(pipelines: &str, fields: &str) -> Value {
    files(&[
        ("pack.yaml", PACK_YAML),
        ("crm/pipelines.yaml", pipelines),
        ("crm/fields.yaml", fields),
    ])
}

#[tokio::test]
async fn crm_sections_create_then_report_existing_and_never_edit() {
    let w = world(false).await;
    let (status, body) = w.apply(with_crm(PARTNERS_PIPELINE, REGION_FIELD)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        strings(&section(&body, "pipelines")["created"]),
        ["partners"]
    );
    assert_eq!(
        strings(&section(&body, "fields")["created"]),
        ["company/region"]
    );
    assert_eq!(crm_slugs(&w).await, ["partners", "sales"]);
    let stages: Vec<(String, i64, String, i32)> = sqlx::query_as(
        "SELECT s.key, s.position, s.kind, s.win_probability_pct FROM crm.stage s \
         JOIN crm.pipeline p ON p.id = s.pipeline_id WHERE p.slug = 'partners' ORDER BY s.position",
    )
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(stages.len(), 4);
    assert_eq!(stages[1], ("active".to_owned(), 1, "open".to_owned(), 60));
    assert_eq!((stages[2].2.as_str(), stages[2].3), ("won", 100));
    assert_eq!((stages[3].2.as_str(), stages[3].3), ("lost", 0));
    let (status, got) = w.call(&w.maya, "GET", "/api/v1/crm/pipelines", None).await;
    assert_eq!(status, 200, "{got}");
    let (status, got) = w
        .call(&w.maya, "GET", "/api/v1/crm/fields?entity=company", None)
        .await;
    assert_eq!(status, 200, "{got}");
    assert!(got.to_string().contains("\"region\""), "{got}");

    // A repeat with other names changes nothing and reports what exists.
    let renamed = PARTNERS_PIPELINE.replace("name: Partners", "name: Renamed");
    let relabelled = REGION_FIELD.replace("label: Region", "label: Zone");
    let before: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT to_jsonb(x) FROM crm.pipeline x ORDER BY x.slug")
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    let (status, again) = w.apply(with_crm(&renamed, &relabelled)).await;
    assert_eq!(status, 200, "{again}");
    assert!(strings(&section(&again, "pipelines")["created"]).is_empty());
    assert_eq!(
        strings(&section(&again, "pipelines")["existing"]),
        ["partners"]
    );
    assert_eq!(
        strings(&section(&again, "fields")["existing"]),
        ["company/region"]
    );
    let after: Vec<serde_json::Value> =
        sqlx::query_scalar("SELECT to_jsonb(x) FROM crm.pipeline x ORDER BY x.slug")
            .fetch_all(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(before, after, "an existing pipeline is never edited");
    let label: String = sqlx::query_scalar(
        "SELECT label FROM crm.custom_field_def WHERE entity_type = 'company' AND key = 'region'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(label, "Region");
}

#[tokio::test]
async fn a_member_cannot_apply_crm_sections_and_nothing_is_written() {
    let w = world(false).await;
    let (status, body) = w
        .call(
            w.tom.as_ref().unwrap(),
            "POST",
            PATH,
            Some(with_crm(PARTNERS_PIPELINE, REGION_FIELD)),
        )
        .await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(crm_slugs(&w).await, ["sales"]);
}

#[tokio::test]
async fn crm_sections_of_a_module_that_is_not_enabled_are_skipped() {
    let w = world(false).await;
    sqlx::query("UPDATE plugins.plugin SET state = 'disabled' WHERE id = 'crm'")
        .execute(w.t.test.admin())
        .await
        .unwrap();
    w.t.app
        .platform
        .plugin_gate
        .refresh(&w.t.app.platform.plugins)
        .await
        .unwrap();
    let (status, body) = w.apply(with_crm(PARTNERS_PIPELINE, REGION_FIELD)).await;
    assert_eq!(status, 200, "{body}");
    for name in ["pipelines", "fields"] {
        let s = section(&body, name);
        assert!(strings(&s["created"]).is_empty(), "{body}");
        assert!(
            s["skipped"].as_str().is_some_and(|r| !r.is_empty()),
            "{body}"
        );
    }
    assert_eq!(crm_slugs(&w).await, ["sales"]);
}

#[tokio::test]
async fn replaces_on_a_pristine_fresh_instance_leaves_only_the_companys_pipeline_and_flag() {
    let w = world(false).await;
    let (status, body) = w.apply(with_crm(OWN_PIPELINES, OWN_FIELDS)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        strings(&section(&body, "pipelines")["created"]),
        ["partner-deals"]
    );
    assert_eq!(crm_slugs(&w).await, ["partner-deals"]);
    assert_eq!(
        crm_flags(&w).await,
        [("key_account".to_owned(), "Key account".to_owned())]
    );
    // The renamed row keeps its stages and its id.
    let stages: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.stage")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(stages, 6);

    let (status, list) = w.call(&w.maya, "GET", "/api/v1/crm/pipelines", None).await;
    assert_eq!(status, 200, "{list}");
    let first = list
        .get("items")
        .unwrap_or(&list)
        .as_array()
        .unwrap()
        .first()
        .unwrap()
        .clone();
    assert_eq!(first["slug"], "partner-deals", "{list}");
    // The default pipeline of a new deal is the company's.
    let (status, created) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/companies",
            Some(json!({"name": "Kestrel Robotics", "deal": {}})),
        )
        .await;
    assert_eq!(status, 201, "{created}");
    let slug: String = sqlx::query_scalar(
        "SELECT p.slug FROM crm.deal d JOIN crm.pipeline p ON p.id = d.pipeline_id",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(slug, "partner-deals");
    // The profile row reads the field's own label.
    let (status, fields) = w
        .call(&w.maya, "GET", "/api/v1/crm/fields?entity=company", None)
        .await;
    assert_eq!(status, 200, "{fields}");
    assert!(fields.to_string().contains("Key account"), "{fields}");

    // A repeat changes nothing.
    let (status, again) = w.apply(with_crm(OWN_PIPELINES, OWN_FIELDS)).await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(
        strings(&section(&again, "pipelines")["existing"]),
        ["partner-deals"]
    );
    assert_eq!(crm_slugs(&w).await, ["partner-deals"]);
}

#[tokio::test]
async fn replaces_on_a_used_instance_creates_beside_the_existing_rows() {
    let w = world(false).await;
    let (status, created) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/companies",
            Some(json!({"name": "Kestrel Robotics"})),
        )
        .await;
    assert_eq!(status, 201, "{created}");
    let (status, body) = w.apply(with_crm(OWN_PIPELINES, OWN_FIELDS)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(crm_slugs(&w).await, ["partner-deals", "sales"]);
    assert_eq!(
        crm_flags(&w).await,
        [
            (
                "existing_customer".to_owned(),
                "Existing customer".to_owned()
            ),
            ("key_account".to_owned(), "Key account".to_owned()),
        ]
    );
}

#[tokio::test]
async fn invalid_crm_files_are_refused_before_the_first_write_with_pointers() {
    let w = world(false).await;
    let pipelines = "crm/pipelines.yaml";
    let fields = "crm/fields.yaml";
    let ptr_p = "/files/crm~1pipelines.yaml";
    let ptr_f = "/files/crm~1fields.yaml";
    let cases: Vec<(&str, &str, String, &str, String)> = vec![
        (
            "unknown key",
            pipelines,
            PARTNERS_PIPELINE.replace("name: Partners", "name: Partners\n  color: red"),
            "invalid_file",
            ptr_p.to_owned(),
        ),
        (
            "duplicate slug",
            pipelines,
            format!("{PARTNERS_PIPELINE}{PARTNERS_PIPELINE}"),
            "duplicate",
            format!("{ptr_p}/1"),
        ),
        (
            "a stage kind outside open, won and lost",
            pipelines,
            PARTNERS_PIPELINE.replace(
                "kind: open }\n    - { key: active",
                "kind: paused }\n    - { key: active",
            ),
            "invalid_file",
            ptr_p.to_owned(),
        ),
        (
            "no lost stage",
            pipelines,
            PARTNERS_PIPELINE.replace("kind: lost", "kind: open"),
            "invalid_pipeline",
            format!("{ptr_p}/0/stages"),
        ),
        (
            "duplicate field",
            fields,
            format!("{REGION_FIELD}{REGION_FIELD}"),
            "duplicate",
            format!("{ptr_f}/1"),
        ),
        (
            "a field type outside the known set",
            fields,
            REGION_FIELD.replace("type: text", "type: telepathy"),
            "invalid_field",
            format!("{ptr_f}/0/type"),
        ),
        (
            "an unknown field key",
            fields,
            REGION_FIELD.replace("label: Region", "label: Region\n  color: red"),
            "invalid_file",
            ptr_f.to_owned(),
        ),
    ];
    for (name, file, text, code, pointer) in cases {
        let (status, reply) = w
            .apply(files(&[("pack.yaml", PACK_YAML), (file, text.as_str())]))
            .await;
        assert_eq!(status, 422, "{name}: {reply}");
        let found = reply["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["pointer"] == pointer.as_str() && e["code"] == code);
        assert!(found, "{name}: {reply}");
        assert_eq!(crm_slugs(&w).await, ["sales"], "{name} wrote something");
    }
}

/// Major: the target project is resolved against the module the pack's sections need, so a
/// CRM-only pack lands in a project whose Product Analytics is switched off.
#[tokio::test]
async fn a_crm_only_pack_applies_to_a_project_where_product_analytics_is_off() {
    let w = world(false).await;
    w.isolate().await;
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/projects/halcyon/modules/product:disable",
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.t.app.platform.identity.evict_cached_all();
    let (status, body) = w
        .apply({
            let mut v = with_crm(PARTNERS_PIPELINE, REGION_FIELD);
            v["project"] = json!("halcyon");
            v
        })
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        strings(&section(&body, "pipelines")["created"]),
        ["partners"]
    );
    assert_eq!(crm_slugs(&w).await, ["partners", "sales"]);
    // A pack with a Product Analytics section still stops where that module is off.
    let (status, body) = w
        .apply(json!({"builtin": "demo", "project": "halcyon"}))
        .await;
    assert_eq!(status, 404, "{body}");
}
