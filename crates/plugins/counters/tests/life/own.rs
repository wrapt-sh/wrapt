//! One of Wrapt's own plugins that comes as a package: it takes the place that a build without it
//! keeps for it, and a build that contains it refuses the package.
//!
//! The program of this test is the test binary itself, running [`a_plugin_named_tasks`].

use std::sync::Arc;

use reqwest::Method;
use serde_json::{Value, json};
use utoipa_axum::routes;
use wrapt_core::refs::Prefix;
use wrapt_graph::{ModuleGraph, PrefixSpec};
use wrapt_http::{ApiRouter, Json};
use wrapt_mcp_api::{Access, ToolOutput, ToolSpec, Toolset};

use crate::world::{MARKET, Version, World};

/// The tasks of this plugin: there are never any.
#[utoipa::path(get, path = "/api/v1/tasks", operation_id = "tasks_list", tag = "tasks",
    responses((status = 200, description = "The tasks", body = Object)))]
async fn list() -> Json<Value> {
    Json(json!({"items": []}))
}

/// The records it would keep, with the letter that our Tasks has.
const RECORDS: ModuleGraph = ModuleGraph {
    schema: wrapt_db::Schema::new("tasks"),
    module: "tasks",
    prefixes: &[PrefixSpec {
        prefix: Prefix::new("T"),
        module: "tasks",
        entity_type: "task",
        children: &[],
        autodetect: true,
        route: "/tasks/{key}",
        previous_owner: None,
    }],
    namespaces: &[],
    link_kinds: &[],
};

fn list_tool() -> ToolSpec {
    ToolSpec {
        name: "tasks.list",
        title: "List tasks",
        description: "tasks. Every task.",
        toolset: Toolset::Core,
        access: Access::Read,
        scopes: &["tasks:read"],
        data_classes: &[],
        external_channel: false,
        untrusted_output: false,
        input: || schemars::json_schema!({"type": "object", "properties": {}}),
        output: || schemars::json_schema!({"type": "object"}),
        always_load: false,
        expensive: false,
        run_scoped: false,
        handler: Arc::new(|_| Box::pin(async { Ok(ToolOutput::ok(json!({"items": []}))) })),
    }
}

/// Not a test: the program of a small plugin that is named like one of ours.
#[test]
#[ignore = "started by the test below"]
fn a_plugin_named_tasks() {
    let _ = wrapt_plugin_runtime::run(|plugin| {
        plugin
            .graph(RECORDS)
            .routes_with(|_| ApiRouter::new().routes(routes!(list)))
            .mcp_tool_with(|_| list_tool());
    });
}

pub(crate) fn manifest(m: &mut Value) {
    m["plugin"]["id"] = json!("tasks");
    m["plugin"]["name"] = json!("Tasks");
    m["process"]["paths"] = json!(["/api/v1/tasks"]);
    m["database"]["key_prefixes"] = json!(["T"]);
    m["permissions"] = json!({
        "scopes": ["tasks:read"],
        "mcp_tools": [{"name": "tasks.list", "access": "read"}],
    });
    m["uses"] = json!({});
}

/// What the registry says about the plugin: where it is from, its version and its state.
async fn row(world: &World) -> (String, String, String) {
    sqlx::query_as(
        "SELECT marketplace_id, installed_version, state FROM plugins.plugin WHERE id = 'tasks'",
    )
    .fetch_one(world.test.admin())
    .await
    .unwrap()
}

/// The scopes for tasks that a new token gets when nobody names any.
async fn usual_scopes(world: &World) -> Vec<String> {
    let token = world.token(None).await;
    let scopes = token.scopes.iter().map(ToString::to_string);
    scopes.filter(|s| s.starts_with("tasks:")).collect()
}

/// The database has nothing of the plugins that this build does not contain.
pub(crate) async fn has_room(world: &World) {
    assert!(
        world
            .is("SELECT NOT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'tasks')")
            .await,
        "the tests of the core build run with WRAPT_TEST_CORE_ONLY=1"
    );
}

/// Whether the administrator sees the plugin among the installed ones.
pub(crate) async fn is_listed(world: &World) -> bool {
    let plugins = world.get("/plugins").await;
    let plugins = plugins["items"].as_array().expect("a list");
    plugins
        .iter()
        .any(|p| p["id"] == "tasks" && p["state"] != "purged")
}

/// Wrapt knows the plugin and does not have it.
async fn is_absent(world: &World) {
    assert!(!is_listed(world).await);
    let said = "The plugin Tasks is not installed on this server";
    let (status, problem) = world.call(Method::GET, "/tasks", Value::Null).await;
    assert_eq!(status, 404, "{problem}");
    assert_eq!(problem["module_code"], "plugin_unavailable", "{problem}");
    assert_eq!(problem["detail"], said);
    let answer = world
        .tool(&world.token(None).await, "tasks_list")
        .await
        .to_string();
    assert!(answer.contains(said), "{answer}");
    assert!(usual_scopes(world).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_package_takes_the_place_that_a_build_without_the_plugin_keeps() {
    let mut world = World::new().await;
    world.id = "tasks";
    world.prefixes = vec!["T"];
    // The program waits until the test lets it start.
    let gate = world.store.path().join("gate");
    let script = format!(
        "until [ -e '{}' ]; do sleep 0.1; done; \
         exec '{}' --exact own::a_plugin_named_tasks --ignored --nocapture",
        gate.display(),
        std::env::current_exe().unwrap().display(),
    );
    let version = |number, script| Version {
        number,
        oldest: "0.1.0",
        script: Some(script),
        manifest,
        ..Version::default()
    };
    // The first one has the number that every new database writes down for the plugin of a build.
    world
        .publish(&[
            version("0.1.0", &script),
            version("0.2.0", "exit 1"),
            version("0.3.0", &script),
        ])
        .await;
    let ours = ("first-party".into(), "0.1.0".into(), "enabled".into());
    assert_eq!(row(&world).await, ours);

    // Not from a marketplace that an administrator added, whoever signs it.
    world.is_refused("0.1.0").await;
    world.trusts("first-party").await;
    let refresh = format!("/marketplaces/{MARKET}:refresh");
    let refreshed = world.post(&refresh, json!({})).await;
    assert_eq!(refreshed["trust"], "first-party", "{refreshed}");

    let (status, plan) = world.plan("0.1.0").await;
    if is_listed(&world).await {
        // This build has the plugin.
        assert_eq!(status, 409, "{plan}");
        assert_eq!(plan["module_code"], "first_party_managed", "{plan}");
        return;
    }
    assert_eq!(status, 200, "{plan}");
    has_room(&world).await;
    is_absent(&world).await;

    // What was planned from a marketplace of ours is not installed from another.
    world.trusts("verified").await;
    let install = json!({
        "marketplace": MARKET, "id": "tasks", "version": "0.1.0", "approve": plan["plan_digest"],
    });
    let (status, refused) = world.call(Method::POST, "/plugins:install", install).await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["module_code"], "first_party_managed", "{refused}");
    world.trusts("first-party").await;

    // The same when the marketplace becomes another during the installation.
    let other = async {
        world
            .until("the installation is under way", async || {
                world
                    .is("SELECT EXISTS (SELECT 1 FROM plugins.program WHERE plugin_id = 'tasks')")
                    .await
                    .then_some(())
            })
            .await;
        world.trusts("verified").await;
        std::fs::write(&gate, "").unwrap();
    };
    let ((status, refused), ()) = tokio::join!(world.install("0.1.0"), other);
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["module_code"], "first_party_managed", "{refused}");
    assert_eq!(row(&world).await, ours);
    world.trusts("first-party").await;

    // An installation that does not work leaves everything as it was.
    let (status, failed) = world.install("0.2.0").await;
    assert!(status >= 400, "{failed}");
    let changes: i64 = world.one("SELECT count(*) FROM plugins.program").await;
    assert_eq!(changes, 0, "{failed}");
    assert_eq!(row(&world).await, ours);
    is_absent(&world).await;

    let (status, installed) = world.install("0.1.0").await;
    assert_eq!(status, 200, "{installed}\n{}", world.log());
    let theirs = |version: &str, state: &str| (MARKET.into(), version.into(), state.into());
    assert_eq!(row(&world).await, theirs("0.1.0", "enabled"));
    works(&world).await;
    let bootstrap = world.get("/bootstrap").await;
    assert_eq!(bootstrap["plugins"][0]["name"], "Tasks", "{bootstrap}");

    // A tool that the plugin does not have is unknown, and not the plugin.
    let answer = world
        .tool(&world.token(None).await, "tasks_create")
        .await
        .to_string();
    assert!(answer.contains("unknown tool"), "{answer}");

    // Its name is still not free for a project.
    let (status, refused) = world
        .call(Method::PATCH, "/projects/default", json!({"slug": "tasks"}))
        .await;
    assert_eq!(status, 422, "{refused}");

    world.post("/plugins/tasks:disable", json!({})).await;
    let (status, off) = world.call(Method::GET, "/tasks", Value::Null).await;
    assert_eq!(
        (status, &off["detail"]),
        (404, &json!("This plugin is not enabled"))
    );
    world.post("/plugins/tasks:enable", json!({})).await;

    world.restart().await;
    works(&world).await;

    let (status, updated) = world.update("0.3.0").await;
    assert_eq!(status, 200, "{updated}\n{}", world.log());
    works(&world).await;

    // After a purge the place is kept again.
    world.post("/plugins/tasks:remove", json!({})).await;
    world
        .post("/plugins/tasks:purge", json!({"confirm": "tasks"}))
        .await;
    assert_eq!(row(&world).await, theirs("0.3.0", "purged"));
    is_absent(&world).await;
    let (status, again) = world.install("0.3.0").await;
    assert_eq!(status, 200, "{again}\n{}", world.log());
    works(&world).await;
}

/// People, agents and the list of plugins have it.
async fn works(world: &World) {
    world
        .until("the program runs", async || {
            (world.plugin().await["program"]["state"] == "running").then_some(())
        })
        .await;
    assert_eq!(world.get("/tasks").await, json!({"items": []}));
    let token = world.token(None).await;
    let answer = world.tool(&token, "tasks_list").await;
    let said = answer["result"]["structuredContent"]["text"].as_str();
    assert_eq!(said, Some("{\"items\":[]}"), "{answer}");
    assert_eq!(usual_scopes(world).await, ["tasks:read", "tasks:write"]);
    assert_eq!(world.plugin().await["state"], "enabled");
    assert!(is_listed(world).await);
}

impl World {
    /// What the server thinks of the marketplace. Only a release of Wrapt itself can bring one that
    /// may have our own plugins.
    pub(crate) async fn trusts(&self, trust: &str) {
        sqlx::query("UPDATE plugins.marketplace SET trust = $2 WHERE id = $1")
            .bind(MARKET)
            .bind(trust)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    async fn is_refused(&self, version: &str) {
        let (status, refused) = self.plan(version).await;
        assert_eq!(status, 409, "{refused}");
        assert_eq!(refused["module_code"], "first_party_managed", "{refused}");
    }
}

/// The paths that are kept for a plugin of ours are for no other plugin.
#[tokio::test(flavor = "multi_thread")]
async fn no_other_plugin_gets_the_paths_of_ours() {
    let mut world = World::new().await;
    world
        .publish(&[Version {
            manifest: |m| m["process"]["paths"] = json!(["/api/v1/counters", "/api/v1/tasks"]),
            ..Version::default()
        }])
        .await;
    let (status, refused) = world.plan("1.0.0").await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["module_code"], "path_taken", "{refused}");
}
