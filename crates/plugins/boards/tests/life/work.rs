//! Boards at work: after the installation, for everybody, and again when a program has ended.

use reqwest::Method;
use serde_json::{Value, json};
use wrapt_boards_api::MAX_TEXT_CHARS;
use wrapt_identity::FIXTURE_PEOPLE;

use crate::pages::{SOON, page};
use crate::plugin::VERSION;
use crate::world::{Version, Who, World};
use crate::{stickies, stickies_of, sticky};

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_plugins_installs_boards_and_everybody_works_with_it() {
    let mut world = World::new().await;
    // Before, the server says what is missing.
    for path in ["/boards", "/board-folders"] {
        let (status, missing) = world.call(Method::GET, path, Value::Null).await;
        assert_eq!(status, 404, "{missing}");
        assert_eq!(missing["module_code"], "plugin_unavailable", "{missing}");
    }

    world.publish(&[Version::default()]).await;
    let (status, installed) = world.install(VERSION).await;
    assert_eq!(status, 200, "{installed}\n{}", world.log());
    world.running().await;
    // The place that was kept for a built-in Boards is its place now.
    let plugin = world.plugin().await;
    assert_eq!(plugin["state"], "enabled", "{plugin}");
    assert_eq!(plugin["tier"], "process", "{plugin}");

    let (key, _) = world.board(Who::Maya, "Plan the login page").await;
    assert_eq!(key, "B-1");
    let folder = json!({"name": "Spring"});
    let (status, folder) = world.call(Method::POST, "/board-folders", folder).await;
    assert_eq!(status, 201, "{folder}");

    // Tom hears that the board is shared with him, and finds it.
    let tom = FIXTURE_PEOPLE[1].id.as_uuid();
    let member = json!({"principal": tom, "role": "editor"});
    let (status, members) = world
        .call(Method::POST, &format!("/boards/{key}/members"), member)
        .await;
    assert!(status < 300, "{members}");
    world
        .until("the item in Tom's Inbox", async || {
            let (_, inbox) = world
                .call_as(Who::Tom, Method::GET, "/inbox/items", Value::Null)
                .await;
            inbox.to_string().contains("\"B-1\"").then_some(())
        })
        .await;
    world
        .until("the search", async || {
            let (_, found) = world
                .call_as(Who::Tom, Method::GET, "/search?q=login", Value::Null)
                .await;
            found.to_string().contains("\"B-1\"").then_some(())
        })
        .await;

    // Her agent sees the same.
    let token = world.token(None).await;
    let listed = world.tool(&token, "boards_list").await;
    let items = &listed["result"]["structuredContent"]["items"];
    assert_eq!(items[0]["key"], key, "{listed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn boards_go_on_after_a_restart_and_after_the_program_has_ended() {
    let mut world = World::with_plugin().await;
    let (first, _) = world.board(Who::Maya, "Plan the release").await;

    world.restart().await;
    world.running().await;
    assert_eq!(world.title(&first).await.unwrap(), "Plan the release");
    let (second, _) = world.board(Who::Tom, "Write the notes").await;
    assert_eq!(second, "B-2");

    let gone = world.kill();
    // Meanwhile the rest of Wrapt works, and a link to a board keeps its title.
    assert_eq!(world.state_of(&first).await, "active");
    world.get("/bootstrap").await;
    world
        .until("another program runs", async || {
            world.pid().filter(|pid| *pid != gone)
        })
        .await;
    world.running().await;
    assert_eq!(world.title(&second).await.unwrap(), "Write the notes");
    assert_eq!(world.board(Who::Maya, "Tell everybody").await.0, "B-3");
}

/// Wrapt takes at most 10 MB from a program.
#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_is_too_large_to_be_shown_says_so_and_can_be_restored() {
    let world = World::with_plugin().await;
    let (key, board) = world.board(Who::Maya, "Everything of last year").await;
    let mut maya = page(&world, Who::Maya, board).await;
    let long = "x".repeat(MAX_TEXT_CHARS);
    let notes = 11 * 1024 * 1024 / MAX_TEXT_CHARS;
    for some in vec![long.as_str(); notes].chunks(100) {
        stickies_of(&mut maya, Who::Maya, some).await;
        maya.await_saved().await;
    }
    let versions = format!("/boards/{key}/versions");
    let version = world.post(&versions, json!({"label": "Large"})).await;
    let version = format!("{versions}/{}", version["id"].as_str().unwrap());
    let (status, answer) = world.call(Method::GET, &version, Value::Null).await;
    assert_eq!(status, 413, "{}", answer["detail"]);
    let sentence = "This is larger than 10 MB, so Wrapt cannot show it.";
    assert_eq!(answer["detail"], sentence);

    sticky(&mut maya, "honey").await;
    maya.await_saved().await;
    world.post(&format!("{version}:restore"), json!({})).await;
    maya.until(SOON, |p| stickies(p).len() == notes).await;
}
