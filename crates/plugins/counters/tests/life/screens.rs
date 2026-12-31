//! The screens of a plugin: what the app is told at its start, their files, and their addresses.

use reqwest::Method;
use serde_json::{Value, json};

use crate::world::{PAGE, Version, World};

/// The status, the time a browser may keep it, and the text.
async fn file(world: &World, path: &str) -> (u16, String, String) {
    let answer = reqwest::get(world.url(path)).await.unwrap();
    let kept = answer.headers()["cache-control"].to_str().unwrap();
    let kept = kept.to_owned();
    (answer.status().as_u16(), kept, answer.text().await.unwrap())
}

/// Moves the only project to another address.
async fn move_project(world: &World, from: &str, to: &str) -> (u16, Value) {
    let path = format!("/projects/{from}");
    world.call(Method::PATCH, &path, json!({"slug": to})).await
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_gets_the_screens_of_plugins_that_are_on() {
    let mut world = World::with_counters().await;
    let entry = |version: &str| format!("/plugins/counters/{version}/entry-{version}.js");

    let plugins = world.get("/bootstrap").await["plugins"].clone();
    assert_eq!(plugins[0]["id"], "counters", "{plugins}");
    assert_eq!(plugins[0]["name"], "Counters");
    assert_eq!(plugins[0]["version"], "1.0.0");
    let web = &plugins[0]["web"];
    assert_eq!(web["entry"], entry("1.0.0"));
    assert_eq!(web["modules"][0]["basePath"], "/tally");
    assert_eq!(web["modules"][0]["nav"]["order"], 45);

    let (status, kept, text) = file(&world, &entry("1.0.0")).await;
    assert_eq!((status, text.as_str()), (200, "export default {};\n"));
    assert_eq!(kept, "public, max-age=31536000, immutable");
    // Only the screens: not the program, the migrations or the log.
    for path in [
        "/plugins/counters/1.0.0/gone.js",
        "/plugins/counters/1.0.0/bin/wrapt-plugin-counters",
        "/plugins/counters/1.0.0/%2e%2e/wrapt-plugin.json",
        "/plugins/counters/1.0.0/..%2f..%2fprogram.log",
        "/plugins/other/1.0.0/entry-1.0.0.js",
    ] {
        let (status, kept, _) = file(&world, path).await;
        assert_eq!((status, kept.as_str()), (404, "no-store"), "{path}");
    }
    let (_, _, page) = file(&world, "/plugins/counters/panels/main").await;
    assert_eq!(page, PAGE);

    // A page that is still open after an update may ask for more files of the version before.
    world
        .publish(&[
            Version {
                number: "1.1.0",
                ..Version::default()
            },
            Version {
                number: "1.2.0",
                ..Version::default()
            },
        ])
        .await;
    let (status, body) = world.update("1.1.0").await;
    assert_eq!(status, 200, "{body}");
    let plugins = world.get("/bootstrap").await["plugins"].clone();
    assert_eq!(plugins[0]["web"]["entry"], entry("1.1.0"), "{plugins}");
    assert_eq!(file(&world, &entry("1.0.0")).await.0, 200);
    assert_eq!(file(&world, &entry("1.1.0")).await.0, 200);
    let store = world.store.path().join("programs/counters");
    assert!(!store.join("1.0.0/bin").exists());

    let (status, body) = world.update("1.2.0").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(file(&world, &entry("1.0.0")).await.0, 404);
    assert_eq!(file(&world, &entry("1.1.0")).await.0, 200);

    // A new server knows it too. A plugin that is off adds nothing to the app.
    world.restart().await;
    let plugins = world.get("/bootstrap").await["plugins"].clone();
    assert_eq!(plugins[0]["web"]["entry"], entry("1.2.0"), "{plugins}");
    world.post("/plugins/counters:disable", json!({})).await;
    assert_eq!(world.get("/bootstrap").await["plugins"], json!([]));

    world.post("/plugins/counters:remove", json!({})).await;
    world
        .until("the screens of the version before go", async || {
            (!store.join("1.1.0").exists()).then_some(())
        })
        .await;
    assert!(store.join("1.2.0/bin").is_dir());
}

#[tokio::test(flavor = "multi_thread")]
async fn no_project_has_the_address_of_a_plugin() {
    let mut world = World::new().await;
    world.publish(&[Version::default()]).await;

    // Its id, and the path that its pages begin with.
    let mut now = "default";
    for address in ["counters", "tally"] {
        let (status, body) = move_project(&world, now, address).await;
        assert_eq!(status, 200, "{body}");
        now = address;
        let (status, refused) = world.plan("1.0.0").await;
        assert_eq!(status, 422, "{refused}");
        let text = refused.to_string();
        assert!(text.contains("address_taken"), "{text}");
        assert!(
            text.contains(&format!("has the address /{address}")),
            "{text}"
        );
    }
    let (status, body) = move_project(&world, now, "halcyon").await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{body}");

    for address in ["counters", "tally"] {
        let (status, body) = move_project(&world, "halcyon", address).await;
        assert_eq!(status, 422, "{body}");
        assert!(body.to_string().contains("reserved_slug"), "{body}");
    }
}
