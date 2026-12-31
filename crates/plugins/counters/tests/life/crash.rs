//! A program that ends without a word.

use serde_json::json;
use uuid::Uuid;

use crate::world::{ID, World};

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
        .one("SELECT count(*) FROM events.outbox WHERE event_type = 'counters.counter.changed'")
        .await;
    assert_eq!(events, JOBS);
    let counters: i64 = world
        .one("SELECT count(*) FROM counters.counter WHERE project_id IS NOT NULL")
        .await;
    assert_eq!(counters, 20);
}

/// A project and its event, as the projects service writes them. While projects are not kept
/// apart the service itself makes only one.
async fn new_project(world: &World, n: u32) -> Uuid {
    let id = Uuid::now_v7();
    project(world, n, id).await;
    announce(world, n, id).await;
    id
}

async fn project(world: &World, n: u32, id: Uuid) {
    sqlx::query(
        "INSERT INTO projects.project (id, slug, name, currency, created_by) \
         VALUES ($1, $2, $2, 'EUR', $3)",
    )
    .bind(id)
    .bind(format!("project-{n}"))
    .bind(wrapt_identity::FIXTURE_PEOPLE[0].id.as_uuid())
    .execute(world.test.admin())
    .await
    .unwrap();
}

async fn announce(world: &World, n: u32, id: Uuid) {
    let cx = wrapt_core::Ctx::system("test", world.app().platform.clock.clone());
    let mut tx = wrapt_db::Tx::begin(
        &world.app().platform.db,
        wrapt_db::Schema::new("projects"),
        &cx,
    )
    .await
    .unwrap();
    let slug = format!("project-{n}");
    let subject = wrapt_events::Subject {
        reference: format!("projects:{id}").parse().unwrap(),
        id,
        version: None,
    };
    let event = wrapt_events::EventDraft::new(
        "projects.project.created",
        subject,
        &json!({"project_id": id, "slug": slug, "currency": "EUR"}),
        wrapt_events::AclSnapshot::org(),
    )
    .unwrap();
    world
        .app()
        .platform
        .events
        .emit(&mut tx, event)
        .await
        .unwrap();
    tx.commit().await.unwrap();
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

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_cannot_start_says_why_and_is_tried_again() {
    let world = World::with_counters().await;
    let key = world.create("Cups of tea").await;
    world.running().await;
    let program = world
        .store
        .path()
        .join("programs")
        .join(ID)
        .join("1.0.0/bin/wrapt-plugin-counters");
    let good = std::fs::read(&program).unwrap();
    std::fs::write(&program, "#!/bin/sh\necho 'no such library' >&2\nexit 7\n").unwrap();
    world.kill();
    let problem = world
        .until("the administrator sees why", async || {
            let plugin = world.plugin().await;
            plugin["program"]["problem"].as_str().map(str::to_owned)
        })
        .await;
    assert!(problem.contains("no such library"), "{problem}");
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
