//! A plugin while the instance moves to another server.

use reqwest::Method;
use serde_json::json;
use uuid::Uuid;
use wrapt_identity::FIXTURE_PEOPLE;

use crate::world::{Who, World, new_project};

/// An attempt that can freeze the instance.
async fn attempt(world: &World) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO relocation.attempt (id, state, created_at, updated_at) \
         VALUES ($1, 'draft', now(), now())",
    )
    .bind(id)
    .execute(world.test.admin())
    .await
    .unwrap();
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn while_the_instance_is_copied_a_plugin_is_still() {
    let world = World::with_counters().await;
    let key = world.create("Cups of tea").await;
    world.add(&key, 7).await;
    world.reaches(&key, 7).await;
    let tom = &FIXTURE_PEOPLE[1];
    let laps = json!({"name": "Tom's laps"});
    let (status, _) = world
        .call_as(Who::Tom, Method::POST, "/counters", laps)
        .await;
    assert_eq!(status, 201);

    // Somebody asked to forget Tom a moment before.
    let request = json!({
        "request_type": "erasure", "erase_mode": "pseudonymize", "subject_kind": "staff",
        "identifiers": {"user_ids": [tom.id], "emails": [tom.email]},
    });
    let request = world.post("/admin/privacy/requests", request).await;
    let request = request["id"].as_str().unwrap();
    world
        .post(
            &format!("/admin/privacy/requests/{request}:verify"),
            json!({}),
        )
        .await;
    let id = attempt(&world).await;
    let freezer = world.app().freezer();
    freezer.freeze(id).await.unwrap();

    // The plugin did its part of that, and does nothing else now.
    let of_tom = format!(
        "SELECT EXISTS (SELECT 1 FROM counters.counter WHERE created_by = '{}')",
        tom.id
    );
    assert!(!world.is(&of_tom).await);
    let plugin = world.plugin().await;
    assert_eq!(plugin["program"]["state"], "paused", "{plugin}");
    assert_eq!(world.value(&key).await, Some(7), "people still read");
    let (status, refused) = world
        .call(Method::POST, "/counters", json!({"name": "Cups of coffee"}))
        .await;
    assert!((400..600).contains(&status), "{refused}");

    // A job and an event wait, also when the program has to start again.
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
    new_project(&world, 1).await;
    let before = world.kill();
    let after = world
        .until("the program is back", async || {
            let plugin = world.plugin().await;
            let pid = world.pid().filter(|pid| *pid != before);
            pid.filter(|_| plugin["program"]["state"] == "paused")
        })
        .await;
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let counters = "SELECT count(*) FROM counters.counter";
    assert_eq!(world.one::<i64>(counters).await, 2);
    let old = "SELECT EXISTS (SELECT 1 FROM counters.processed_event WHERE consumer = 'old')";
    assert!(world.is(old).await);

    // The move is off: the same program goes on at once.
    freezer.unfreeze(id).await.unwrap();
    world
        .until("the event is taken", async || {
            (world.one::<i64>(counters).await == 3).then_some(())
        })
        .await;
    world
        .until("the old rows go", async || {
            (!world.is(old).await).then_some(())
        })
        .await;
    assert_eq!(world.running().await, after);
    world.add(&key, 1).await;
    world.reaches(&key, 8).await;
}
