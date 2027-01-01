//! The plugin's own setting, and the one of Wrapt it reads.

use reqwest::Method;
use serde_json::json;

use crate::world::{Version, World};

const STEP: &str = "/admin/settings/counters.largest_step";

/// Whether the program refuses to add `amount`.
async fn too_much(world: &World, key: &str, amount: i64) -> bool {
    let path = format!("/counters/{key}:add");
    let (status, answer) = world
        .call(Method::POST, &path, json!({ "amount": amount }))
        .await;
    assert!(matches!(status, 202 | 422), "{status} {answer}");
    status == 422
}

async fn becomes(world: &World, what: &str, look: impl AsyncFn() -> bool) {
    world.until(what, async || look().await.then_some(())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_program_hears_of_its_settings_and_of_those_it_was_allowed_to_read() {
    let mut world = World::with_counters().await;
    let key = world.create("Cups of tea").await;

    // Wrapt shows it to administrators like its own, with the plugin's rule for the values.
    let setting = world.get(STEP).await;
    assert_eq!(setting["effective"], 1000, "{setting}");
    assert_eq!(setting["owner"], "counters", "{setting}");
    assert!(!too_much(&world, &key, 6).await);
    let (status, problem) = world
        .call(Method::PATCH, STEP, json!({"value": "six"}))
        .await;
    assert_eq!(status, 422, "{problem}");

    // A change reaches the running program.
    let (status, changed) = world.call(Method::PATCH, STEP, json!({"value": 5})).await;
    assert_eq!(status, 200, "{changed}");
    becomes(&world, "the new limit", async || {
        too_much(&world, &key, 6).await
    })
    .await;
    assert!(!too_much(&world, &key, 5).await);

    // A new program begins with it, and so does a new server.
    world.kill();
    world.running().await;
    assert!(too_much(&world, &key, 6).await);
    world.restart().await;
    world.running().await;
    assert!(too_much(&world, &key, 6).await);
    assert_eq!(world.get(STEP).await["effective"], 5);

    // A setting of Wrapt. The switch itself is only in Wrapt's own hands.
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_at) \
         VALUES ('projects.isolation', 'true', 1, now())",
    )
    .execute(world.test.admin())
    .await
    .unwrap();
    world.app().platform.settings.reload().await.unwrap();
    becomes(&world, "the setting of Wrapt", async || {
        let (status, _) = world
            .call(Method::POST, "/counters", json!({"name": "For everybody"}))
            .await;
        status == 422
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_administrator_sees_which_settings_of_others_are_read() {
    let mut world = World::new().await;
    world.publish(&[Version::default()]).await;
    let (status, plan) = world.plan("1.0.0").await;
    assert_eq!(status, 200, "{plan}");
    assert!(plan.to_string().contains("projects.isolation"), "{plan}");

    // One that this Wrapt does not have: better no plugin than one that guesses.
    world
        .publish(&[Version {
            number: "1.0.1",
            manifest: |m| m["uses"]["settings"] = json!(["projects.isolation", "teapots.size"]),
            ..Version::default()
        }])
        .await;
    let (status, answer) = world.install("1.0.1").await;
    assert!((400..600).contains(&status), "{answer}");
    assert!(answer.to_string().contains("teapots.size"), "{answer}");
}
