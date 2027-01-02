//! The instance moves to another server, and Tasks with it.

use std::sync::Arc;
use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};
use wrapt_identity::FIXTURE_PEOPLE;
use wrapt_tasks_api::{CONTRACT_VERSION, CreateTask, RemoteTasksService, TasksService as _};

use crate::target::{Target, reaches, switch};
use crate::update::{GUARDS, TIES};
use crate::world::{OFFICIAL, Version, Who, World, new_project};

/// How many types of task a project has. Tasks gives them to a new one when it hears of it.
fn types_of(project: uuid::Uuid) -> String {
    format!("SELECT count(*) FROM tasks.task_type WHERE project_id = '{project}'")
}

/// What is due when the copy is made: the work that Tasks does every hour, and the look for new
/// versions.
const IS_DUE: &str = "UPDATE jobs.schedule SET next_run_at = now() \
       WHERE kind IN ('tasks.due', 'plugins.check_updates'); \
     UPDATE plugins.marketplace SET checked_at = now() - interval '2 days'";
/// Which of both has run since.
const HAS_RUN: &str = "SELECT coalesce(string_agg(kind, ', ' ORDER BY kind), '') FROM jobs.schedule \
     WHERE kind IN ('tasks.due', 'plugins.check_updates') AND next_run_at > now()";
/// The marketplaces that were read lately.
const READ: &str = "SELECT count(*) FROM plugins.marketplace \
     WHERE checked_at > now() - interval '1 day'";

#[tokio::test(flavor = "multi_thread")]
async fn tasks_move_to_another_server_with_their_files_and_what_waits() {
    let mut world = World::with_plugin().await;
    let target = Target::like(&world).await;
    world.hooks = Some(target.hooks());
    world.restart().await;
    world.running().await;

    let tom = FIXTURE_PEOPLE[1].id.as_uuid();
    let key = world.task(Who::Maya, "Fix the login page").await;
    let part = json!({
        "title": "Draw the button", "parent": key, "assignee_id": tom, "project": "default",
    });
    let (status, part) = world.call(Method::POST, "/tasks", part).await;
    assert_eq!(status, 201, "{part}");
    assert_eq!(part["key"], "T-2");
    let file = world.attach(&key).await;
    let has_inbox_item = async |world: &World| {
        let (_, inbox) = world
            .call_as(Who::Tom, Method::GET, "/inbox/items", Value::Null)
            .await;
        inbox.to_string().contains("\"T-2\"").then_some(())
    };
    let heard = async || has_inbox_item(&world).await;
    world.until("the item in Tom's Inbox", heard).await;
    let found = async |world: &World| {
        let (_, found) = world
            .call_as(Who::Tom, Method::GET, "/search?q=login", Value::Null)
            .await;
        found.to_string().contains("\"T-1\"").then_some(())
    };
    world
        .until("the search", async || found(&world).await)
        .await;
    let (ties, guards) = (world.count(TIES).await, world.count(GUARDS).await);

    target.connect(&world).await;
    let project = target
        .before_the_copy(&world, async || {
            // Nobody can read a list now either.
            let refresh = format!("/marketplaces/{OFFICIAL}:refresh");
            let (status, refused) = world.call(Method::POST, &refresh, json!({})).await;
            assert_eq!(refused["reason"], "moving", "{status} {refused}");
            sqlx::raw_sql(IS_DUE)
                .execute(world.test.admin())
                .await
                .unwrap();
            // The old server looks every second, and leaves what is due to the new one.
            tokio::time::sleep(Duration::from_secs(3)).await;
            new_project(&world, 1).await
        })
        .await;
    reaches(&world, "ready").await;
    // The program ran on the new server and did nothing of its own there.
    assert_eq!(target.programs(), ["tasks"]);
    assert_eq!(target.one::<String>(HAS_RUN).await, "");
    assert_eq!(target.one::<i64>(READ).await, 0);
    assert_eq!(target.one::<i64>(&types_of(project)).await, 0);
    switch(&world, &target, true).await.cancel();

    world.arrive(target).await;
    world.running().await;
    assert_eq!(world.title(&key).await.unwrap(), "Fix the login page");
    world.has_file(&file).await;
    let part = world.get("/tasks/T-2").await;
    assert_eq!(part["parent"], key.as_str(), "{part}");
    assert_eq!(world.count(TIES).await, ties);
    assert_eq!(world.count(GUARDS).await, guards);
    world
        .until("what waited is done", async || {
            let done = world.one::<String>(HAS_RUN).await == "plugins.check_updates, tasks.due"
                && world.count(&types_of(project)).await > 0
                && world.count(READ).await == 2;
            done.then_some(())
        })
        .await;
    has_inbox_item(&world).await.expect("Tom's item");
    world
        .until("the search", async || found(&world).await)
        .await;

    // What a loop does when it makes a task.
    let carrier = world.app().platform.plugins.carrier(CONTRACT_VERSION);
    let wish = json!({
        "title": "Look at the error rate", "mode": "create", "project": "default",
    });
    let wish: CreateTask = serde_json::from_value(wish).unwrap();
    let made = RemoteTasksService::new(Arc::new(carrier))
        .create(&world.maya(), wish)
        .await
        .unwrap();
    assert_eq!(made.key, "T-3");
    let (token, all) = (world.token(None).await, json!({"project": "all"}));
    let searched = world.tool_with(&token, "tasks_search", all).await;
    assert!(searched.to_string().contains("T-3"), "{searched}");

    // The next version comes from where this one came from.
    let plugin = world.plugin().await;
    assert_eq!(plugin["marketplace"], OFFICIAL, "{plugin}");
    world
        .publish(&[Version {
            number: "0.2.0",
            ..Version::default()
        }])
        .await;
    let (status, updated) = world.update("0.2.0").await;
    assert_eq!(status, 200, "{updated}\n{}", world.log());
    world.running().await;
    assert_eq!(world.task(Who::Tom, "Tell everybody").await, "T-4");
}
