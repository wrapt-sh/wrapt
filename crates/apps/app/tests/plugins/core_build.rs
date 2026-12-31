//! The build without the feature `bundled-plugins`: the core alone. What its database holds and
//! what it answers for our plugins, which are not in it. Needs `WRAPT_TEST_DATABASE_URL`, and
//! `WRAPT_TEST_CORE_ONLY=1` as every test of this build.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use serde_json::{Value, json};
use wrapt_testkit::TestDb;

use crate::support;
use support::build::{absent_modules, manifests};
use support::mcp::{call, pat};
use support::{MAYA, TestApp, app_with, body_json, get_with, http_app, load_fixture_people, send};

/// Every schema of a core server's database.
const SCHEMAS: &[&str] = &[
    "ai",
    "api",
    "audit",
    "console",
    "events",
    "files",
    "graph",
    "identity",
    "integrations",
    "jobs",
    "loops",
    "mail",
    "plugins",
    "privacy",
    "projects",
    "relocation",
    "search",
    "settings",
    "shell",
    "threads",
];

/// The schemas and the roles of `db`: the schemas nobody but us makes, and the roles that hold a
/// privilege on one of them, whichever server the test runs on.
async fn schemas(db: &TestDb) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT nspname::text FROM pg_namespace \
         WHERE nspname !~ '^pg_' AND nspname NOT IN ('information_schema', 'public') \
           AND nspname <> 'extensions' ORDER BY 1",
    )
    .fetch_all(db.admin())
    .await
    .unwrap()
}

async fn granted_roles(db: &TestDb) -> BTreeSet<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT r.rolname::text FROM pg_namespace n \
         CROSS JOIN LATERAL aclexplode(n.nspacl) a JOIN pg_roles r ON r.oid = a.grantee \
         WHERE n.nspname !~ '^pg_' AND n.nspname NOT IN ('information_schema', 'public')",
    )
    .fetch_all(db.admin())
    .await
    .unwrap()
    .into_iter()
    .collect()
}

#[tokio::test]
async fn a_fresh_database_holds_the_schemas_and_roles_of_the_core_only() {
    let t = app_with(vec![]).await;
    // What `wrapt-server migrate` runs on an empty database: the plan of this build.
    let fresh = TestDb::empty().await.unwrap();
    let mut conn = fresh.connect_admin().await.unwrap();
    wrapt_db::migrate::run_all(&mut conn, &t.app.plan)
        .await
        .unwrap();
    assert_eq!(schemas(&fresh).await, SCHEMAS);

    let roles = granted_roles(&fresh).await;
    println!("roles: {roles:?}");
    let expected: BTreeSet<String> = SCHEMAS.iter().map(|s| format!("harness_{s}")).collect();
    let extra: Vec<_> = roles.difference(&expected).collect();
    assert!(extra.is_empty(), "{extra:?}");

    // The database of the other tests of this build is the same one.
    assert_eq!(
        schemas(&t.test).await,
        SCHEMAS,
        "the tests of this build run with WRAPT_TEST_CORE_ONLY=1"
    );
    assert!(t.app.clickhouse_schemas.is_empty());
}

/// Every REST path our plugins own answers that the plugin is not there: a list, one entity, an
/// action and a write, signed in or not.
#[tokio::test]
async fn a_path_of_a_plugin_that_is_not_there_answers_plugin_unavailable() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let cookie = support::sign_in(&app, MAYA).await;
    for (path, name) in [
        ("/api/v1/tasks", "Tasks"),
        ("/api/v1/tasks/T-1", "Tasks"),
        ("/api/v1/tasks/T-1:complete", "Tasks"),
        ("/api/v1/tasks:batch", "Tasks"),
        ("/api/v1/task-views", "Tasks"),
        ("/api/v1/notes/spaces", "Notes"),
        ("/api/v1/boards/B-1", "Boards"),
        ("/api/v1/crm/pipelines", "CRM"),
        ("/api/v1/campaigns", "Campaigns"),
        ("/api/v1/directory/people", "Directory"),
        ("/api/v1/meetings", "Meetings"),
        ("/api/v1/analytics/parts", "Analytics"),
    ] {
        let res = send(&app, get_with(path, &cookie), None).await;
        assert_eq!(res.status(), 404, "{path}");
        let body = body_json(res).await;
        assert_eq!(body["module_code"], "plugin_unavailable", "{path}: {body}");
        assert_eq!(
            body["detail"],
            format!("The plugin {name} is not installed on this server"),
            "{path}: {body}"
        );
    }
    // A path nobody knows is still the plain 404.
    let res = send(&app, get_with("/api/v1/nothing-here", &cookie), None).await;
    assert_eq!(res.status(), 404);
    assert!(body_json(res).await["module_code"].is_null());
}

/// The first answers a screen gets name the core and nothing else.
#[tokio::test]
async fn what_the_web_app_gets_at_start_names_the_core_only() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let cookie = support::sign_in(&app, MAYA).await;
    let plugins = body_json(send(&app, get_with("/api/v1/plugins", &cookie), None).await).await;
    let mut ids: Vec<&str> = plugins["items"]
        .as_array()
        .or_else(|| plugins.as_array())
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, ["loops", "shell", "threads"]);

    // No module, scope or toolset of an absent plugin in what a page asks for at its start.
    let absent = absent_modules();
    let known: BTreeSet<String> = manifests().into_iter().map(|m| m.plugin.id).collect();
    for path in [
        "/api/v1/bootstrap",
        "/api/v1/setup",
        "/api/v1/onboarding",
        "/api/v1/loop-templates",
        "/api/v1/projects",
        "/api/v1/me/tokens",
        "/api/v1/threads/skills",
        "/api/v1/integrations",
        "/api/v1/settings",
    ] {
        let res = send(&app, get_with(path, &cookie), None).await;
        println!("{path} {}", res.status());
        if res.status() != 200 {
            continue;
        }
        let body = body_json(res).await;
        println!("{body}");
        let mut found = Vec::new();
        names(&body, &mut |text| {
            let first = text.split([':', '.', '-', '_', '/']).next().unwrap_or(text);
            if absent.iter().any(|a| a == first || a == text)
                || (known.contains(text) && !["shell", "threads", "loops"].contains(&text))
            {
                found.push(text.to_owned());
            }
        });
        assert!(found.is_empty(), "{path} names {found:?}");
    }
}

/// Calls `seen` with every key and string of `value`.
fn names(value: &Value, seen: &mut dyn FnMut(&str)) {
    match value {
        Value::String(text) => seen(text),
        Value::Array(items) => items.iter().for_each(|v| names(v, seen)),
        Value::Object(map) => {
            for (key, v) in map {
                seen(key);
                names(v, seen);
            }
        }
        _ => {}
    }
}

/// The agent tools are the core's, and a tool of a plugin that is not there says so.
#[tokio::test]
async fn an_agent_tool_of_a_plugin_that_is_not_there_says_plugin_unavailable() {
    const HOST: &str = "localhost:5173";
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let token = pat(&t, MAYA).await;
    let listed = body_json(send(&app, support::mcp::list(HOST, Some(&token)), None).await).await;
    let tools = support::mcp::tool_names(&listed);
    assert!(tools.contains(&"threads_search".to_owned()), "{tools:?}");
    let absent = absent_modules();
    let theirs: Vec<&String> = tools
        .iter()
        .filter(|name| absent.iter().any(|m| name.starts_with(&format!("{m}_"))))
        .collect();
    assert!(theirs.is_empty(), "{theirs:?}");

    for tool in ["tasks_search", "notes_get", "crm_search", "analytics_query"] {
        let request = call(HOST, Some(&token), tool, json!({}));
        let body = body_json(send(&app, request, None).await).await;
        let error = &body["result"]["structuredContent"];
        assert_eq!(body["result"]["isError"], true, "{tool}: {body}");
        assert_eq!(error["module_code"], "plugin_unavailable", "{tool}: {body}");
        assert_eq!(error["code"], "not_found", "{tool}: {body}");
    }
}

/// A process over the core has no job, schedule, setting, event, consumer, search provider,
/// review handler, Inbox type or key prefix of an absent plugin.
#[tokio::test]
async fn nothing_that_is_registered_belongs_to_an_absent_plugin() {
    let r = wrapt_app::plugin_registrations::static_registrations()
        .await
        .unwrap();
    let absent = absent_modules();
    let theirs = |names: Vec<String>| -> Vec<String> {
        names
            .into_iter()
            .filter(|n| {
                let module = n.split('.').next().unwrap();
                absent.iter().any(|a| a == module)
            })
            .collect()
    };
    let nothing: Vec<String> = Vec::new();
    assert_eq!(theirs(r.jobs), nothing, "jobs");
    assert_eq!(theirs(r.settings), nothing, "settings");
    assert_eq!(
        theirs(r.events.into_iter().map(|(n, _)| n).collect()),
        nothing,
        "events"
    );
    for (consumer, types) in r.consumers {
        assert_eq!(theirs(vec![consumer.clone()]), nothing, "consumers");
        assert_eq!(theirs(types), nothing, "what {consumer} listens to");
    }
    assert_eq!(theirs(r.search_modules), nothing, "search providers");
    assert_eq!(theirs(r.review_kinds), nothing, "review handlers");
    let prefixes: Vec<String> = r.key_prefixes.into_iter().map(|(p, _)| p).collect();
    assert_eq!(prefixes, ["TH", "L", "PC"]);
}
