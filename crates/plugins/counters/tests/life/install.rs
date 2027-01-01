//! Installing the example and using everything it brings.

use reqwest::Method;
use serde_json::{Value, json};
use wrapt_identity::FIXTURE_PEOPLE;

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
    // The answer already knows the program.
    let program = json!({"state": "running", "version": "1.0.0"});
    assert_eq!(installed["plugin"]["program"], program, "{installed}");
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
    // The two jobs run at the same time, so either may be the first.
    for part in ["Added 3 to", "Added 4 to", "which is now 7"] {
        assert!(lines.contains(part), "{lines}");
    }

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
    // A token names the plugins it is for.
    let token = world.token(Some(&["counters:read"])).await;
    let answer = world.tool(&token, "counters_list").await;
    // What a plugin says is marked as somebody else's words.
    let said = &answer["result"]["structuredContent"];
    assert_eq!(said["trust"], "untrusted", "{answer}");
    let said: Value = serde_json::from_str(said["text"].as_str().unwrap()).unwrap();
    let items = &said["items"];
    assert_eq!(items[0]["key"], *key, "{answer}");
    assert_eq!(items[0]["value"], 7, "{answer}");

    // A plugin of ours marks that itself, for as long as its marketplace is one of ours.
    world.trusts("first-party").await;
    let ours = world.tool(&token, "counters_list").await;
    assert_eq!(ours["result"]["structuredContent"], said, "{ours}");
    world.trusts("verified").await;
    assert_eq!(world.tool(&token, "counters_list").await, answer);
}

#[tokio::test(flavor = "multi_thread")]
async fn switched_off_it_answers_nothing_and_does_its_upkeep() {
    let world = World::with_plugin().await;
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

/// A project where the plugin is switched off is as good as not there, for its members too.
#[tokio::test(flavor = "multi_thread")]
async fn where_the_plugin_is_off_nobody_sees_makes_or_changes_a_counter() {
    let world = World::with_plugin().await;
    let platform = &world.app().platform;
    let isolation = wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap();
    let cx = world.maya();
    let set = platform.settings.write_guarded(&cx, isolation, json!(true));
    set.await.unwrap();
    platform.identity.evict_cached_all();
    let mut projects = Vec::new();
    for slug in ["halcyon", "saltmarsh"] {
        let project = json!({"name": slug, "slug": slug});
        let project = world.post("/projects", project).await;
        let counter = json!({"name": slug, "project_id": project["id"]});
        let counter = world.post("/counters", counter).await;
        let key = counter["key"].as_str().unwrap().to_owned();
        projects.push((project["id"].clone(), key));
    }
    // Whether the counter is in the list, and the answers to a new one and to a change.
    let tried = async |(project, key): &(Value, String)| {
        let listed = world.value(key).await.is_some();
        let new = json!({"name": "Another", "project_id": project});
        let (made, _) = world.call(Method::POST, "/counters", new).await;
        let add = format!("/counters/{key}:add");
        let (added, _) = world.call(Method::POST, &add, json!({"amount": 1})).await;
        (listed, made, added)
    };
    let works = (true, 201, 202);
    assert_eq!(tried(&projects[0]).await, works);

    let module = format!("/projects/halcyon/modules/{ID}");
    world.post(&format!("{module}:disable"), json!({})).await;
    // The server hears of it a moment later, as with its own modules.
    world
        .until("the plugin is off there", async || {
            (tried(&projects[0]).await == (false, 403, 404)).then_some(())
        })
        .await;
    assert_eq!(tried(&projects[1]).await, works, "the other project");

    world.post(&format!("{module}:enable"), json!({})).await;
    world
        .until("the plugin is on again", async || {
            (tried(&projects[0]).await == works).then_some(())
        })
        .await;
}
