//! Installing the example and using everything it brings.

use reqwest::Method;
use serde_json::{Value, json};
use wrapt_identity::{CreatePat, FIXTURE_PEOPLE};

use crate::world::{ID, MARKET, Version, Who, World, new_project};

#[tokio::test(flavor = "multi_thread")]
async fn it_is_installed_after_approval_and_everything_it_brings_works() {
    let mut world = World::new().await;
    world.publish(&[Version::default()]).await;

    // Without approval nothing happens.
    let (status, refused) = world
        .call(
            Method::POST,
            "/plugins:install",
            json!({"marketplace": MARKET, "id": ID, "version": "1.0.0"}),
        )
        .await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["module_code"], "permission_review_required");
    assert!(!world.store.path().join("programs").join(ID).exists());
    // And only an administrator can approve.
    let (status, plan) = world.plan("1.0.0").await;
    assert_eq!(status, 200, "{plan}");
    let (status, _) = world
        .call_as(
            Who::Tom,
            Method::POST,
            "/plugins:install",
            json!({
                "marketplace": MARKET, "id": ID, "version": "1.0.0",
                "approve": plan["plan_digest"],
            }),
        )
        .await;
    assert_eq!(status, 403);

    let (status, installed) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{installed}\n{}", world.log());
    world.running().await;
    let plugin = world.plugin().await;
    assert_eq!(plugin["state"], "enabled", "{plugin}");
    assert_eq!(plugin["program"]["version"], "1.0.0", "{plugin}");
    assert!(world.is("SELECT EXISTS (SELECT 1 FROM audit.entry WHERE action LIKE 'plugins.%' AND actor_user_id IS NOT NULL)").await);

    // Its routes. The same request twice is one counter.
    let body = json!({"name": "Cups of tea"});
    let mut keys = Vec::new();
    for _ in 0..2 {
        let (status, counter) = world
            .call_with_key(
                Who::Maya,
                Method::POST,
                "/counters",
                body.clone(),
                "one-key",
            )
            .await;
        assert_eq!(status, 201, "{counter}");
        keys.push(counter["key"].as_str().unwrap().to_owned());
    }
    assert_eq!(keys[0], keys[1]);
    let key = &keys[0];
    assert!(key.starts_with("CNT-"), "{key}");
    let rows: i64 = world.one("SELECT count(*) FROM counters.counter").await;
    assert_eq!(rows, 1);
    // Its own checks answer like Wrapt's.
    let (status, problem) = world
        .call(Method::POST, "/counters", json!({"name": ""}))
        .await;
    assert_eq!(status, 422, "{problem}");
    let (status, problem) = world
        .call(Method::POST, "/counters/CNT-999:add", json!({"amount": 1}))
        .await;
    assert_eq!(status, 404, "{problem}");

    // A job that adds, for the person who asked.
    world.add(key, 3).await;
    world.add(key, 4).await;
    world.reaches(key, 7).await;
    let made_by: uuid::Uuid = world
        .one("SELECT DISTINCT made_by FROM counters.change")
        .await;
    assert_eq!(made_by, FIXTURE_PEOPLE[0].id.as_uuid());

    // The counter is one of Wrapt's records.
    let title: String = world
        .one("SELECT title FROM graph.entity WHERE module = 'counters'")
        .await;
    assert_eq!(title, "Cups of tea");

    // The event it publishes.
    let events: i64 = world
        .one("SELECT count(*) FROM events.outbox WHERE type = 'counters.counter.changed'")
        .await;
    assert_eq!(events, 2);
    // The plugin writes the lines in the counter's history itself.
    let lines = format!(
        "SELECT string_agg(summary, '; ' ORDER BY occurred_at) FROM events.activity \
         WHERE subject_ref = '{key}' AND kind = 'added' HAVING count(*) = 2"
    );
    let lines = world
        .until("the history", async || {
            sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(lines.clone()))
                .fetch_optional(world.test.admin())
                .await
                .unwrap()
        })
        .await;
    // The two jobs may run in either order.
    for amount in [3, 4] {
        assert!(
            lines.contains(&format!("Added {amount} to [[{key}]]")),
            "{lines}"
        );
    }
    assert!(lines.ends_with("which is now 7"), "{lines}");

    // The event it reads: a new project gets a counter.
    let project = new_project(&world, 1).await;
    world
        .until("the project's counter", async || {
            world
                .is(&format!(
                    "SELECT EXISTS (SELECT 1 FROM counters.counter \
                     WHERE project_id = '{project}' AND name = 'Count of project-1')"
                ))
                .await
                .then_some(())
        })
        .await;

    agent_tool(&world, key).await;

    // What it prints is there for the administrator, and for nobody else.
    let path = format!("/plugins/{ID}/log");
    assert!(world.get(&path).await["lines"].is_array());
    let (status, _) = world
        .call_as(Who::Tom, Method::GET, &path, Value::Null)
        .await;
    assert_eq!(status, 403);
}

/// `counters.list`, as a person's agent calls it.
async fn agent_tool(world: &World, key: &str) {
    let app = world.app();
    let maya = FIXTURE_PEOPLE[0].id;
    let principal = wrapt_core::principal::Principal::new(
        maya,
        wrapt_core::principal::Role::Admin,
        wrapt_core::principal::PrincipalKind::Session,
    )
    .with_auth_time(app.platform.clock.now());
    let cx = wrapt_core::Ctx::builder(
        wrapt_core::Actor::User { user_id: maya },
        principal,
        app.platform.clock.clone(),
    )
    .build()
    .unwrap();
    let token = app
        .platform
        .identity
        .tokens()
        .create(
            &cx,
            CreatePat {
                name: "agent".to_owned(),
                // A token names the plugins it is for.
                scopes: Some(vec!["counters:read".parse().unwrap()]),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token;
    let ask = async |method: &str, name: Option<&str>, mut params: Value| {
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {}
        });
        let mut request = reqwest::Client::new()
            .post(world.url("/mcp"))
            .bearer_auth(&token)
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2026-07-28")
            .header("mcp-method", method)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
        if let Some(name) = name {
            request = request.header("mcp-name", name);
        }
        request.send().await.unwrap().json::<Value>().await.unwrap()
    };
    let answer = ask(
        "tools/call",
        Some("counters_list"),
        json!({"name": "counters_list", "arguments": {}}),
    )
    .await;
    // What a plugin says is marked as somebody else's words.
    let said = &answer["result"]["structuredContent"];
    assert_eq!(said["trust"], "untrusted", "{answer}");
    let said: Value = serde_json::from_str(said["text"].as_str().unwrap()).unwrap();
    let items = &said["items"];
    assert_eq!(items[0]["key"], *key, "{answer}");
    assert_eq!(items[0]["value"], 7, "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn switched_off_it_answers_nothing_and_does_its_upkeep() {
    let world = World::with_counters().await;
    let key = world.create("Cups of tea").await;
    world.running().await;
    world
        .post(&format!("/plugins/{ID}:disable"), json!({}))
        .await;
    let (status, problem) = world.call(Method::GET, "/counters", Value::Null).await;
    assert_eq!(status, 404, "{problem}");
    assert_eq!(problem["module_code"], "plugin_unavailable", "{problem}");
    world
        .until("the program stops", async || {
            world.pids().is_empty().then_some(())
        })
        .await;

    // The yearly tidying up is due: the program comes for it and goes again.
    sqlx::query(
        "INSERT INTO counters.processed_event (consumer, event_id, processed_at) \
         VALUES ('old', gen_random_uuid(), now() - interval '100 days')",
    )
    .execute(world.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE jobs.schedule SET next_run_at = now() WHERE kind = 'counters.tidy'")
        .execute(world.test.admin())
        .await
        .unwrap();
    world
        .until("the old rows go", async || {
            world
                .is("SELECT NOT EXISTS (SELECT 1 FROM counters.processed_event WHERE consumer = 'old')")
                .await
                .then_some(())
        })
        .await;
    world
        .until("the program stops again", async || {
            world.pids().is_empty().then_some(())
        })
        .await;

    world
        .post(&format!("/plugins/{ID}:enable"), json!({}))
        .await;
    world.running().await;
    assert_eq!(world.value(&key).await, Some(0));
}
