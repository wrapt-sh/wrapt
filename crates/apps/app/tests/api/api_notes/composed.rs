//! Notes in the composed app (plan I1, WK2a): the reference resolver that chips and `/r/N-n`
//! use, and the realtime feed on `collection:notes` and `entity:N-n`, each reader seeing only
//! what the page's ACL lets them see.

use std::time::Duration;

use serde_json::{Value, json};
use wrapt_app::http::{HttpOptions, Readiness};
use wrapt_app::realtime::ServerRealtime;

use crate::api_notes::client::{ANN, Browser, SPACES, show};
use crate::api_notes::edits::Leading;
use crate::support::{self, realtime::Ws};

const RESOLVE: &str = "/api/v1/refs:resolve";
const REF: &str = "/api/v1/refs/{ref}";
const NOTE: &str = "/api/v1/notes/{key}";

async fn resolve(l: &Leading, who: &Browser, key: &str) -> Value {
    let reply = l
        .api
        .call(
            who,
            "GET",
            RESOLVE,
            &format!("{RESOLVE}?refs={key}"),
            &[],
            None,
        )
        .await;
    assert_eq!(reply.status, 200, "{}", show(&reply));
    reply.body["items"][0].clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_refs_supply_the_chip_and_the_r_route_and_hide_restricted_pages() {
    let l = Leading::new().await;
    let api = &l.api;
    let space = api.space("Product").await;
    let page = api
        .new_page(&api.tom, &space, "Launch plan", "# Plan\n\ntext")
        .await;
    let key = page.body["key"].as_str().unwrap().to_owned();

    // A reader gets the chip: the title, the module and the page's route.
    let chip = resolve(&l, &api.ann, &key).await;
    assert_eq!(chip["ref"], key.as_str(), "{chip}");
    assert_eq!(chip["module"], "notes");
    assert_eq!(chip["entity_type"], "note");
    assert_eq!(chip["title"], "Launch plan");
    assert_eq!(chip["url"], format!("/notes/{key}"));
    // `/r/N-n` chooses its route from this answer.
    let route = api
        .call(
            &api.ann,
            "GET",
            REF,
            &format!("/api/v1/refs/{key}"),
            &[],
            None,
        )
        .await;
    assert_eq!(route.status, 200, "{}", show(&route));
    assert_eq!(route.body["url"], format!("/notes/{key}"));
    assert_eq!(route.body["id"], page.body["id"]);

    // A page of a restricted space looks the same as an unknown ref to a non-member.
    let restricted = api
        .call(
            &api.maya,
            "POST",
            SPACES,
            SPACES,
            &[],
            Some(json!({"name": "Private", "kind": "restricted"})),
        )
        .await;
    assert_eq!(restricted.status, 201, "{}", show(&restricted));
    let restricted = restricted.body["id"].as_str().unwrap().to_owned();
    let secret = api
        .new_page(&api.maya, &restricted, "Salary bands", "# Bands")
        .await;
    let secret_key = secret.body["key"].as_str().unwrap().to_owned();
    let seen = resolve(&l, &api.maya, &secret_key).await;
    assert_eq!(seen["title"], "Salary bands", "{seen}");
    let hidden = resolve(&l, &api.tom, &secret_key).await;
    assert_eq!(hidden["state"], "unavailable", "{hidden}");
    assert!(
        hidden["title"].is_null() && hidden["url"].is_null(),
        "{hidden}"
    );
    let unknown = resolve(&l, &api.tom, "N-9999").await;
    assert_eq!(unknown["state"], "unavailable");
    assert_eq!(hidden["title"], unknown["title"]);
    let route = api
        .call(
            &api.tom,
            "GET",
            REF,
            &format!("/api/v1/refs/{secret_key}"),
            &[],
            None,
        )
        .await;
    assert_eq!(route.status, 200, "{}", show(&route));
    assert_eq!(route.body["state"], "unavailable", "{}", show(&route));
    assert!(route.body["url"].is_null() && route.body["id"].is_null());
}

/// Reads frames until one satisfies `want`; returns every frame read, the wanted one last.
async fn collect_until(ws: &mut Ws, want: impl Fn(&Value) -> bool) -> Vec<Value> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "the wanted frame did not arrive: {seen:?}");
        let frame = ws.next(left).await.expect("the socket stays open");
        let done = want(&frame);
        seen.push(frame);
        if done {
            return seen;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_changes_reach_subscribers_of_the_collection_and_the_entity_and_only_readers() {
    let l = Leading::new().await;
    let api = &l.api;
    let space = api.space("Product").await;
    let watched = api
        .new_page(&api.tom, &space, "Watched", "# Watched\n\nalpha")
        .await;
    let watched_key = watched.body["key"].as_str().unwrap().to_owned();
    api.drain_events().await;

    let realtime = ServerRealtime::new(&api.t.app).unwrap();
    realtime.start();
    let ready = Readiness::new();
    ready.set_ready();
    let app = wrapt_app::http::app(
        &api.t.app,
        HttpOptions {
            readiness: ready,
            realtime: Some(realtime.handle().clone()),
            ..HttpOptions::default()
        },
    )
    .unwrap();
    let (addr, stop, server) = support::serve_tcp(app).await;
    support::realtime::wait_ready(addr).await;
    let entity = format!("entity:{watched_key}");
    let mut ws = Ws::connect(addr, Some(support::APP_ORIGIN), Some(&api.tom.cookie))
        .await
        .unwrap();
    let welcome = ws
        .hello(&[("all", "collection:notes"), ("one", entity.as_str())])
        .await;
    assert_eq!(welcome["t"], "welcome", "{welcome}");
    // Maya makes a restricted space and adds Ann before her socket opens.
    let restricted = api
        .call(
            &api.maya,
            "POST",
            SPACES,
            SPACES,
            &[],
            Some(json!({"name": "Private", "kind": "restricted"})),
        )
        .await;
    assert_eq!(restricted.status, 201, "{}", show(&restricted));
    let restricted = restricted.body["id"].as_str().unwrap().to_owned();
    // Ann is a member of the restricted space: she hears what Tom must not.
    let added = api.add_member(&api.maya, &restricted, ANN, "viewer").await;
    assert_eq!(added.status, 201, "{}", show(&added));
    let mut member = Ws::connect(addr, Some(support::APP_ORIGIN), Some(&api.ann.cookie))
        .await
        .unwrap();
    let welcome = member.hello(&[("all", "collection:notes")]).await;
    assert_eq!(welcome["t"], "welcome", "{welcome}");

    // Created: the collection hears it.
    let created = api
        .new_page(&api.tom, &space, "Second", "# Second\n\nbeta")
        .await;
    let key = created.body["key"].as_str().unwrap().to_owned();
    api.drain_events().await;
    let change = ws
        .until(Duration::from_secs(10), |f| {
            f["t"] == "change" && f["ref"] == key.as_str()
        })
        .await;
    assert_eq!(change["subs"], json!(["all"]), "{change}");
    assert_eq!(change["op"], "created");

    // Renamed.
    let renamed = api
        .call(
            &api.tom,
            "PATCH",
            NOTE,
            &format!("/api/v1/notes/{key}"),
            &[],
            Some(json!({"title": "Second, renamed", "expected_version": created.body["version"]})),
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", show(&renamed));
    api.drain_events().await;
    let change = ws
        .until(Duration::from_secs(10), |f| {
            f["t"] == "change"
                && f["ref"] == key.as_str()
                && f["version"] == renamed.body["version"]
        })
        .await;
    assert_eq!(change["op"], "updated", "{change}");

    // Edited: the watched page's subscribers on the entity and the collection both hear it.
    let edited = l
        .edit(
            &api.tom,
            &watched_key,
            json!({"ops": [{"op": "str_replace", "old": "alpha", "new": "gamma"}]}),
            "rt-1",
        )
        .await;
    assert_eq!(edited.status, 200, "{}", show(&edited));
    api.drain_events().await;
    let change = ws
        .until(Duration::from_secs(10), |f| {
            f["t"] == "change"
                && f["ref"] == watched_key.as_str()
                && f["subs"].as_array().is_some_and(|s| s.len() == 2)
        })
        .await;
    let subs: Vec<&str> = change["subs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    assert!(subs.contains(&"all") && subs.contains(&"one"), "{change}");

    // A page of a restricted space Tom is not in: created, renamed, edited. Nothing about it
    // reaches him, though a later change of a page she reads does.
    let secret = api
        .new_page(&api.maya, &restricted, "Salary bands", "# Bands\n\nlow")
        .await;
    let secret_key = secret.body["key"].as_str().unwrap().to_owned();
    let secret_renamed = api
        .call(
            &api.maya,
            "PATCH",
            NOTE,
            &format!("/api/v1/notes/{secret_key}"),
            &[],
            Some(json!({"title": "Pay bands", "expected_version": secret.body["version"]})),
        )
        .await;
    assert_eq!(secret_renamed.status, 200, "{}", show(&secret_renamed));
    let edited = l
        .edit(
            &api.maya,
            &secret_key,
            json!({"ops": [{"op": "str_replace", "old": "low", "new": "high"}]}),
            "rt-2",
        )
        .await;
    assert_eq!(edited.status, 200, "{}", show(&edited));
    let again = l
        .edit(
            &api.tom,
            &key,
            json!({"ops": [{"op": "str_replace", "old": "beta", "new": "delta"}]}),
            "rt-3",
        )
        .await;
    assert_eq!(again.status, 200, "{}", show(&again));
    api.drain_events().await;
    let seen = collect_until(&mut ws, |f| f["t"] == "change" && f["ref"] == key.as_str()).await;
    assert!(
        seen.iter().all(|f| f["ref"] != secret_key.as_str()),
        "{seen:?}"
    );
    // A member of the restricted space hears the same changes.
    let heard = member
        .until(Duration::from_secs(10), |f| {
            f["t"] == "change" && f["ref"] == secret_key.as_str()
        })
        .await;
    assert_eq!(heard["subs"], json!(["all"]), "{heard}");

    member.stream.close(None).await.unwrap();
    ws.stream.close(None).await.unwrap();
    stop.cancel();
    server.await.unwrap().unwrap();
    realtime.shutdown().await;
}
