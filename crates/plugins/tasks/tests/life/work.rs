//! Tasks at work: after the installation, for everybody, and again when a program has ended.

use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest as _};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use wrapt_identity::FIXTURE_PEOPLE;

use crate::plugin::{ID, VERSION};
use crate::world::{ORIGIN, Version, Who, World};

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_plugins_installs_tasks_and_everybody_works_with_it() {
    let mut world = World::new().await;
    // Before, the server says what is missing.
    let (status, missing) = world.call(Method::GET, "/tasks", Value::Null).await;
    assert_eq!(status, 404, "{missing}");
    assert_eq!(missing["module_code"], "plugin_unavailable", "{missing}");

    world.publish(&[Version::default()]).await;
    let (status, installed) = world.install(VERSION).await;
    assert_eq!(status, 200, "{installed}\n{}", world.log());
    world.running().await;
    // The place that was kept for a built-in Tasks is its place now.
    let plugin = world.plugin().await;
    assert_eq!(plugin["state"], "enabled", "{plugin}");
    assert_eq!(plugin["tier"], "process", "{plugin}");

    let tom = FIXTURE_PEOPLE[1].id.as_uuid();
    let key = world.task(Who::Maya, "Fix the login page").await;
    assert_eq!(key, "T-1");
    let (status, task) = world
        .call(
            Method::PATCH,
            &format!("/tasks/{key}"),
            json!({"assignee_id": tom}),
        )
        .await;
    assert_eq!(status, 200, "{task}");

    // Tom hears of it, and finds it.
    world
        .until("the item in Tom's Inbox", async || {
            let (_, inbox) = world
                .call_as(Who::Tom, Method::GET, "/inbox/items", Value::Null)
                .await;
            inbox.to_string().contains("\"T-1\"").then_some(())
        })
        .await;
    world
        .until("the search", async || {
            let (_, found) = world
                .call_as(Who::Tom, Method::GET, "/search?q=login", Value::Null)
                .await;
            found.to_string().contains("\"T-1\"").then_some(())
        })
        .await;

    // His agent sees the same.
    let token = world.token(None).await;
    let searched = world.tool(&token, "tasks_search").await;
    let items = &searched["result"]["structuredContent"]["items"];
    assert_eq!(items[0]["key"], key, "{searched}");

    // The first setup of the server goes on afterwards: what was installed stays on.
    sqlx::query(
        "UPDATE identity.instance SET setup_completed_at = NULL, setup_completed_by = NULL",
    )
    .execute(world.test.admin())
    .await
    .unwrap();
    let applied = world
        .post("/admin/instance/presets/company:apply", json!({}))
        .await;
    assert_eq!(world.plugin().await["state"], "enabled", "{applied}");
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// The next thing the server says.
async fn heard(socket: &mut Socket, said: &[Value]) -> Value {
    loop {
        let next = tokio::time::timeout(Duration::from_secs(30), socket.next()).await;
        let next = next.unwrap_or_else(|_| panic!("nothing more came: {said:?}"));
        if let Message::Text(text) = next.unwrap().unwrap() {
            return serde_json::from_str(&text).unwrap();
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_reaches_the_browsers_at_once() {
    let world = World::with_plugin().await;
    let key = world.task(Who::Maya, "Write the changelog").await;
    let address = world.url("/api/v1/ws").replace("http://", "ws://");
    let mut request = address.into_client_request().unwrap();
    let headers = request.headers_mut();
    headers.insert("origin", ORIGIN.parse().unwrap());
    let cookie = world.server().cookie(Who::Tom).parse().unwrap();
    headers.insert("cookie", cookie);
    let (mut socket, _) = tokio_tungstenite::connect_async(request).await.unwrap();
    let hello = json!({"t": "hello", "client": "test/1", "subs": [
        {"id": "one", "topic": format!("entity:{key}")},
        {"id": "all", "topic": "collection:tasks"},
    ]});
    let hello = Message::Text(hello.to_string().into());
    socket.send(hello).await.unwrap();
    let mut said: Vec<Value> = Vec::new();
    while !said.iter().any(|f| f["t"] == "welcome") {
        said.push(heard(&mut socket, &said).await);
    }
    let refused = said.iter().find(|f| f.to_string().contains("error"));
    assert_eq!(refused, None);

    let change = json!({"title": "Write the changelog of May"});
    let (status, _) = world
        .call(Method::PATCH, &format!("/tasks/{key}"), change)
        .await;
    assert_eq!(status, 200);
    let of = |said: &[Value], id: &str| {
        said.iter().any(|f| {
            let text = f.to_string();
            text.contains(&key) && text.contains(&format!("\"{id}\""))
        })
    };
    while !(of(&said, "one") && of(&said, "all")) {
        said.push(heard(&mut socket, &said).await);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tasks_go_on_after_a_restart_and_after_the_program_has_ended() {
    let mut world = World::with_plugin().await;
    let first = world.task(Who::Maya, "Plan the release").await;

    world.restart().await;
    world.running().await;
    assert_eq!(world.title(&first).await.unwrap(), "Plan the release");
    let second = world.task(Who::Tom, "Write the notes").await;
    assert_eq!(second, "T-2");

    let gone = world.kill();
    // Meanwhile the rest of Wrapt works, and a link to a task keeps its title.
    assert_eq!(world.state_of(&first).await, "active");
    world.get("/bootstrap").await;
    let now = world
        .until("another program runs", async || {
            world.pid().filter(|pid| *pid != gone)
        })
        .await;
    assert_ne!(now, gone);
    world.running().await;
    assert_eq!(world.title(&second).await.unwrap(), "Write the notes");
    assert_eq!(world.task(Who::Maya, "Tell everybody").await, "T-3");
    assert_eq!(world.plugin().await["id"], ID);
}
