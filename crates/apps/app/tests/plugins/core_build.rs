//! The build without the feature `bundled-plugins`: the core alone. What its database holds and
//! what it answers for our plugins, which are not in it. Needs `WRAPT_TEST_DATABASE_URL`, and
//! `WRAPT_TEST_CORE_ONLY=1` as every test of this build.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use serde_json::{Value, json};
use wrapt_app::ProcessRole;
use wrapt_http::ratelimit::RateQuota;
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
    // The database functions for plugins, and the tables behind them.
    "wrapt_api_v1",
    "wrapt_foundation_v1",
];

/// Who has a right on one of them: the role of each schema, the role that runs the migrations, and
/// the two groups behind the interface for plugins. Every schema role and every plugin's login is
/// in `wrapt_api_user`; `wrapt_foundation` gets a member when the Directory is a plugin.
fn roles_of_the_core() -> BTreeSet<String> {
    let mut roles: BTreeSet<String> = SCHEMAS.iter().map(|s| format!("harness_{s}")).collect();
    roles.extend(["harness_migrator", "wrapt_api_user", "wrapt_foundation"].map(str::to_owned));
    roles
}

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

    assert_eq!(granted_roles(&fresh).await, roles_of_the_core());

    // The database of the other tests of this build is the same one, and the fixture modules.
    let mut of_the_tests = schemas(&t.test).await;
    of_the_tests.retain(|s| !s.starts_with("fx_"));
    assert_eq!(
        of_the_tests, SCHEMAS,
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
        ("/api/v1/tasks/views", "Tasks"),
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
        "/api/v1/admin/instance/steps",
        "/api/v1/admin/instance/presets",
        "/api/v1/admin/instance/checklist",
        "/api/v1/onboarding",
        "/api/v1/loop-templates",
        "/api/v1/projects",
        "/api/v1/me/tokens",
        "/api/v1/threads/skills",
        "/api/v1/integrations/catalog",
        "/api/v1/integrations/connections",
        "/api/v1/admin/settings",
    ] {
        let res = send(&app, get_with(path, &cookie), None).await;
        assert_eq!(res.status(), 200, "{path}");
        let body = body_json(res).await;
        let mut found = Vec::new();
        names(&body, &mut |text| {
            let first = text.split([':', '.', '-', '_', '/']).next().unwrap_or(text);
            // "mail" is also the platform's own service, which sends the notifications.
            if text == "mail" {
                return;
            }
            if absent.iter().any(|a| a == first || a == text)
                || (known.contains(text) && !["shell", "threads", "loops"].contains(&text))
            {
                found.push(text.to_owned());
            }
        });
        assert!(found.is_empty(), "{path} names {found:?}");
    }

    // What the CLI asks a person to allow.
    let page = "/auth/cli/authorize?response_type=code\
        &redirect_uri=http%3A%2F%2F127.0.0.1%3A43111%2Fcallback&state=state-0123456789_abcdef-XYZ\
        &code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256";
    let page = support::body_text(send(&app, get_with(page, &cookie), None).await).await;
    assert!(
        page.contains("with your rights: threads, loops, inbox, "),
        "{page}"
    );
    for module in &absent {
        assert!(!page.contains(&format!(" {module},")), "{module}: {page}");
    }
}

/// A person is offered the connections the core uses: no plugin is there to read Google.
#[tokio::test]
async fn only_the_connections_of_the_core_are_offered() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let cookie = support::sign_in(&app, MAYA).await;
    let res = send(
        &app,
        get_with("/api/v1/integrations/catalog", &cookie),
        None,
    )
    .await;
    let catalog = body_json(res).await;
    let ids: BTreeSet<&str> = catalog
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        BTreeSet::from(["digitalocean", "github", "github_user"])
    );
}

/// A project cannot take the address of a plugin that may be installed later.
#[test]
fn the_addresses_of_absent_plugins_stay_reserved() {
    let absent = absent_modules();
    let mut seen = 0;
    for native in manifests().into_iter().filter_map(|m| m.native) {
        let Some(module) = native.legacy_module.filter(|_| native.web.is_some()) else {
            continue;
        };
        if !absent.contains(&module) {
            continue;
        }
        seen += 1;
        let refused = wrapt_projects_api::rules::check_slug(&module, "/slug");
        assert_eq!(refused.unwrap_err().code, "reserved_slug", "{module}");
    }
    assert!(seen > 0, "no plugin has screens");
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

/// The keys in `text` that belong to one of `prefixes`: `T-205` for `T`, but not `PC-3` for `C`.
fn keys_of(prefixes: &[String], text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for prefix in prefixes {
        let start = format!("{prefix}-");
        for (at, _) in text.match_indices(&start) {
            let number: String = text[at + start.len()..]
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            let begins = !text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '-');
            if begins && !number.is_empty() {
                found.push(format!("{start}{number}"));
            }
        }
    }
    found
}

/// What a tool of the core says about itself has examples of the core: an agent on this server
/// would look for a task `T-205` that cannot be there.
#[tokio::test]
async fn the_tools_of_the_core_give_no_key_of_a_plugin_as_an_example() {
    let theirs: Vec<String> = manifests()
        .into_iter()
        .filter(|m| !m.plugin.core)
        .filter_map(|m| m.native)
        .flat_map(|native| native.key_prefixes)
        .collect();
    assert!(theirs.contains(&"T".to_owned()), "{theirs:?}");
    let sample = keys_of(&theirs, "T-205, PC-3 and TH-14: see (N-7).");
    assert_eq!(
        BTreeSet::from_iter(sample),
        ["N-7", "T-205"].map(String::from).into()
    );

    let r = wrapt_app::plugin_registrations::static_registrations()
        .await
        .unwrap();
    assert!(r.tool_texts.len() > 20, "{}", r.tool_texts.len());
    let found: Vec<(String, Vec<String>)> = r
        .tool_texts
        .iter()
        .map(|(name, text)| (name.clone(), keys_of(&theirs, text)))
        .filter(|(_, keys)| !keys.is_empty())
        .collect();
    assert!(found.is_empty(), "{found:#?}");
}

/// A process over the core has no job, schedule, setting, event, consumer, search provider,
/// review handler, Inbox type or key prefix of an absent plugin. Only what it listens to can name
/// one that may be installed.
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
        // Loops learns what became of a task that it suggested: Tasks can be installed later.
        let later = match consumer.as_str() {
            "loops.feedback" => wrapt_loops::SUGGESTION_EVENTS.map(str::to_owned).to_vec(),
            _ => Vec::new(),
        };
        assert_eq!(theirs(types), later, "what {consumer} listens to");
    }
    assert_eq!(theirs(r.search_modules), nothing, "search providers");
    assert_eq!(theirs(r.review_kinds), nothing, "review handlers");
    let prefixes: Vec<String> = r.key_prefixes.into_iter().map(|(p, _)| p).collect();
    assert_eq!(prefixes, ["L", "PC", "TH"]);
}

/// The operations (`GET /api/v1/tasks/{key}`) of an OpenAPI document.
fn operations(document: &Value) -> BTreeSet<(String, String)> {
    document["paths"]
        .as_object()
        .unwrap()
        .iter()
        .flat_map(|(path, item)| {
            item.as_object()
                .unwrap()
                .keys()
                .filter(|m| ["get", "post", "put", "patch", "delete"].contains(&m.as_str()))
                .map(|m| (m.to_uppercase(), path.clone()))
        })
        .collect()
}

/// Every operation that the server with all our plugins has and this one does not have is known
/// as the operation of a plugin (`rest` in `wiring.toml`): none is a plain 404. A new route of a
/// plugin under a path that nobody listed fails here.
#[tokio::test]
async fn every_operation_the_core_lacks_answers_plugin_unavailable() {
    let test = TestDb::new().await.unwrap();
    support::grant_platform_roles(&test).await;
    let mut config = support::config(&test, &[]);
    config.http.rate_limits.session = RateQuota::new(10_000, 1, 10_000);
    config.http.rate_limits.expensive = RateQuota::new(10_000, 1, 10_000);
    let t = support::build_on(test, config, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let ours =
        operations(&serde_json::to_value(wrapt_app::http::document(&t.app).unwrap()).unwrap());
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../server/openapi.json");
    let all = operations(&serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap());
    assert!(ours.is_subset(&all), "{:?}", ours.difference(&all));
    let theirs: Vec<_> = all.difference(&ours).collect();
    assert!(theirs.len() > 200, "{}", theirs.len());

    let a = crate::core_only_start::api(t).await;
    let mut wrong = Vec::new();
    for (verb, template) in theirs {
        let uri: String = template
            .split('{')
            .enumerate()
            .map(|(i, part)| match part.split_once('}') {
                Some((_, rest)) if i > 0 => format!("x1{rest}"),
                _ => part.to_owned(),
            })
            .collect();
        let body = (verb != "GET").then(|| json!({}));
        let (status, _, body) = a.call(Some(&a.maya), verb, &uri, body.as_ref()).await;
        if status != 404 || body["module_code"] != "plugin_unavailable" {
            wrong.push(format!("{verb} {uri}: {status} {}", body["code"]));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
