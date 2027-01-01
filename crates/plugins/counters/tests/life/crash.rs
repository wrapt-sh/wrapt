//! A program that ends without a word.

use serde_json::json;
use uuid::Uuid;

use crate::world::{ID, World, announce, new_project, project};

#[tokio::test(flavor = "multi_thread")]
async fn it_comes_back_and_no_job_or_event_is_lost_or_done_twice() {
    let world = World::with_counters().await;
    let key = world.create("Cups of tea").await;
    let first = world.running().await;

    const JOBS: i64 = 60;
    for _ in 0..JOBS {
        world.add(&key, 1).await;
    }
    // While it works on them, 20 projects appear.
    let mut projects = Vec::new();
    for n in 0..20 {
        projects.push(new_project(&world, n).await);
    }
    let mut last = first;
    for _ in 0..3 {
        let killed = world.kill();
        assert_eq!(killed, last);
        last = world
            .until("the program comes back", async || {
                world.pid().filter(|pid| *pid != killed)
            })
            .await;
        world.running().await;
        world.leases_run_out().await;
    }
    world.reaches(&key, JOBS).await;
    world
        .until("every project has its counter", async || {
            world
                .is("SELECT count(*) = 20 FROM counters.counter WHERE project_id IS NOT NULL")
                .await
                .then_some(())
        })
        .await;
    // Nothing comes a second time.
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    assert_eq!(world.value(&key).await, Some(JOBS));
    let changes: i64 = world.one("SELECT count(*) FROM counters.change").await;
    assert_eq!(changes, JOBS);
    let events: i64 = world
        .one("SELECT count(*) FROM events.outbox WHERE type = 'counters.counter.changed'")
        .await;
    assert_eq!(events, JOBS);
    let counters: i64 = world
        .one("SELECT count(*) FROM counters.counter WHERE project_id IS NOT NULL")
        .await;
    assert_eq!(counters, 20);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_event_that_was_set_aside_is_tried_again_by_the_plugin() {
    let world = World::with_counters().await;
    world.running().await;
    // The event of a project that is not there.
    let id = Uuid::now_v7();
    announce(&world, 1, id).await;
    let letters = "/admin/events/dead-letters?consumer=counters.new_projects";
    let letter = world
        .until("the event is set aside", async || {
            let page = world.get(letters).await;
            page["items"][0]["id"].as_str().map(str::to_owned)
        })
        .await;
    let retry = format!("/admin/events/dead-letters/{letter}:retry");
    let again = world.post(&retry, json!({})).await;
    assert_eq!(again["resolved"], false, "{again}");

    project(&world, 1, id).await;
    let again = world.post(&retry, json!({})).await;
    assert_eq!(again["resolved"], true, "{again}");
    let counters: i64 = world
        .one("SELECT count(*) FROM counters.counter WHERE name = 'Count of project-1'")
        .await;
    assert_eq!(counters, 1);
    // It is settled: there is nothing to try a third time.
    let (status, _) = world.call(reqwest::Method::POST, &retry, json!({})).await;
    assert_eq!(status, 409);
    let tried: i64 = world
        .one("SELECT count(*) FROM audit.entry WHERE action = 'events.dead_letter.retried'")
        .await;
    assert_eq!(tried, 2);

    // The place of a consumer in the feed is the server's to move, as for its own.
    let consumers = world.get("/admin/events/consumers").await;
    let ours = consumers["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "counters.new_projects")
        .unwrap()
        .clone();
    assert_eq!(ours["registered"], true, "{ours}");
    let replayed = world
        .post(
            "/admin/events/consumers/counters.new_projects:replay",
            json!({}),
        )
        .await;
    assert_eq!(replayed["still_parked"], 0, "{replayed}");
}

fn program_of(world: &World) -> std::path::PathBuf {
    let folder = world.store.path().join("programs").join(ID);
    folder.join("1.0.0/bin/wrapt-plugin-counters")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_starts_without_the_program_and_knows_what_it_offers() {
    let mut world = World::with_counters().await;
    let key = world.create("Cups of tea").await;
    world.running().await;
    let program = program_of(&world);
    let good = std::fs::read(&program).unwrap();
    // It starts and never answers.
    std::fs::write(&program, "#!/bin/sh\nexec sleep 600\n").unwrap();
    let begun = std::time::Instant::now();
    world.restart().await;

    // The rest of Wrapt works at once, and what the plugin said at its installation is still known.
    let register = world.get("/admin/privacy/registry").await;
    assert!(begun.elapsed().as_secs() < 30, "{:?}", begun.elapsed());
    assert!(
        register.to_string().contains("counters.change"),
        "{register}"
    );
    let plugin = world.plugin().await;
    assert_eq!(plugin["state"], "enabled", "{plugin}");
    assert_eq!(plugin["program"]["state"], "starting", "{plugin}");
    let (status, answer) = world
        .call(reqwest::Method::GET, "/counters", json!({}))
        .await;
    assert_eq!(status, 503, "{answer}");

    std::fs::write(&program, good).unwrap();
    world.restart().await;
    world.running().await;
    assert_eq!(world.value(&key).await, Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_cannot_start_says_why_and_is_tried_again() {
    let world = World::with_counters().await;
    let key = world.create("Cups of tea").await;
    world.running().await;
    let program = program_of(&world);
    let good = std::fs::read(&program).unwrap();
    std::fs::write(&program, "#!/bin/sh\necho 'no such library' >&2\nexit 7\n").unwrap();
    world.kill();
    world
        .until("the administrator sees why", async || {
            let plugin = world.plugin().await;
            let problem = plugin["program"]["problem"].as_str()?;
            problem.contains("no such library").then_some(())
        })
        .await;
    std::fs::write(&program, good).unwrap();
    world.running().await;
    assert_eq!(world.value(&key).await, Some(0));
}

#[tokio::test(flavor = "multi_thread")]
async fn two_servers_on_one_database_run_one_program() {
    let mut world = World::with_counters().await;
    let key = world.create("Cups of tea").await;
    let first = world.running().await;
    let second = world.serve(false).await;
    // Long enough for the second one to try.
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert_eq!(world.pids(), [first]);
    world.add(&key, 1).await;
    world.reaches(&key, 1).await;

    // The first one goes, as in an update of Wrapt: the second one starts the program.
    world.hand_over_to(second).await;
    let next = world.running().await;
    assert_ne!(next, first);
    world.add(&key, 1).await;
    world.reaches(&key, 2).await;
}
