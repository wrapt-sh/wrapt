//! An answer of the plugin that does not arrive: the change was made, and it is not made again.

use reqwest::Method;
use serde_json::{Value, json};

use crate::between::{Between, Fate};
use crate::world::{Version, Who, World};

const COUNTERS: &str = "/api/v1/counters";

async fn with_somebody_between() -> (World, Between) {
    let between = Between::new();
    let mut world = World::new().await;
    world
        .publish(&[Version {
            script: Some(&between.script()),
            ..Version::default()
        }])
        .await;
    let (status, body) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{body}\n{}", world.log());
    world.running().await;
    (world, between)
}

/// Asks for a counter with the key `key`.
async fn ask(world: &World, key: &str) -> (u16, Value) {
    let body = json!({"name": "Cups of tea"});
    world
        .call_with_key(Who::Maya, Method::POST, "/counters", body, key)
        .await
}

async fn one_counter(world: &World) {
    let counters: i64 = world.one("SELECT count(*) FROM counters.counter").await;
    assert_eq!(counters, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn wrapt_asks_again_and_gets_the_first_result() {
    let (world, between) = with_somebody_between().await;
    between.next(1, COUNTERS, Fate::Lost);
    let (status, first) = ask(&world, "a-key").await;
    assert_eq!(between.seen(Fate::Lost), 1);
    assert_eq!(status, 201, "{first}");
    assert_eq!(first["key"], "CNT-1", "{first}");
    one_counter(&world).await;
    let (status, again) = ask(&world, "a-key").await;
    assert_eq!((status, &again), (201, &first));
    one_counter(&world).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_stops_after_its_change_does_not_make_it_twice() {
    let (world, between) = with_somebody_between().await;
    between.next(1, COUNTERS, Fate::Killed);
    let (status, first) = ask(&world, "a-key").await;
    assert_eq!(between.seen(Fate::Killed), 1);
    assert_eq!(status, 201, "{first}\n{}", world.log());
    assert_eq!(first["key"], "CNT-1", "{first}");
    one_counter(&world).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_person_who_repeats_a_request_later_gets_the_first_result() {
    let (world, between) = with_somebody_between().await;
    between.next(1000, COUNTERS, Fate::Lost);
    let (status, lost) = ask(&world, "a-key").await;
    assert_eq!(status, 503, "{lost}");
    one_counter(&world).await;
    between.next(0, COUNTERS, Fate::Lost);
    for _ in 0..2 {
        let (status, again) = ask(&world, "a-key").await;
        assert_eq!(status, 201, "{again}");
        assert_eq!(again["key"], "CNT-1", "{again}");
        one_counter(&world).await;
    }
    // The key belongs to this request only.
    let body = json!({"name": "Cups of coffee"});
    let (status, other) = world
        .call_with_key(Who::Maya, Method::POST, "/counters", body.clone(), "a-key")
        .await;
    assert_eq!(status, 422, "{other}");
    // And to this person.
    let (status, other) = world
        .call_with_key(Who::Tom, Method::POST, "/counters", body, "a-key")
        .await;
    assert_eq!(status, 201, "{other}");
    assert_eq!(other["key"], "CNT-2", "{other}");
}
