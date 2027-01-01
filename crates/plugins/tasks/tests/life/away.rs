//! Tasks switched off, removed and purged: what it still answers for, and what is left.

use std::time::Duration;

use reqwest::Method;
use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_identity::FIXTURE_PEOPLE;
use wrapt_jobs::JobDraft;

use crate::plugin::{ID, VERSION};
use crate::world::{Who, World};

const REQUESTS: &str = "/admin/privacy/requests";

/// Asks for what is stored about Tom, or for its erasure, and waits for the end.
async fn privacy(world: &World, mut request: Value) -> String {
    let tom = &FIXTURE_PEOPLE[1];
    request["subject_kind"] = json!("staff");
    request["identifiers"] = json!({"user_ids": [tom.id], "emails": [tom.email]});
    let made = world.post(REQUESTS, request).await;
    let path = format!("{REQUESTS}/{}", made["id"].as_str().unwrap());
    world.post(&format!("{path}:verify"), json!({})).await;
    world
        .until("the request is complete", async || {
            let detail = world.get(&path).await;
            let status = detail["request"]["status"].as_str()?;
            assert_ne!(status, "failed", "{detail}\n{}", world.log());
            (status == "completed").then_some(())
        })
        .await;
    path
}

/// Asks for a picture to be attached to a task.
async fn attach(world: &World, key: &str) -> (u16, Value) {
    let wish = json!({
        "filename": "logo.png", "content_type": "image/png", "size": 150,
        "purpose": "attachment", "owner_ref": key,
    });
    world.call(Method::POST, "/files/uploads", wish).await
}

async fn switched(world: &World, how: &str) {
    world.post(&format!("/plugins/{ID}:{how}"), json!({})).await;
    world
        .until("the program stops", async || {
            world.pids().is_empty().then_some(())
        })
        .await;
}

/// Purges. Files waits with the bytes of an upload that never ended until nobody can send them any
/// more, and the purge waits for Files; here that time is over at once.
async fn purge(world: &World) -> Value {
    let path = format!("/plugins/{ID}:purge");
    for _ in 0..3 {
        let (status, answer) = world
            .call(Method::POST, &path, json!({"confirm": ID}))
            .await;
        if status == 200 {
            return answer;
        }
        let waits = answer.to_string().contains("files are still being deleted");
        assert!(waits, "{answer}\n{}", world.log());
        sqlx::query("UPDATE files.cleanup SET not_before = now() - interval '1 minute'")
            .execute(world.test.admin())
            .await
            .unwrap();
        let app = world.app();
        let cx = Ctx::system("test", app.platform.clock.clone());
        let mut tx = Tx::begin(&app.platform.db, wrapt_files::SCHEMA, &cx)
            .await
            .unwrap();
        let sweep = JobDraft::new("files.sweep", &json!({}));
        app.jobs.enqueue(&mut tx, sweep).await.unwrap();
        tx.commit().await.unwrap();
        world
            .until("the bytes are gone", async || {
                let none = "SELECT NOT EXISTS (SELECT 1 FROM files.cleanup)";
                world.is(none).await.then_some(())
            })
            .await;
    }
    panic!("the purge does not end: {}", world.plugin().await);
}

#[tokio::test(flavor = "multi_thread")]
async fn while_tasks_is_off_it_answers_for_people_and_its_keys_say_that_it_is_not_there() {
    let world = World::with_plugin().await;
    let key = world.task(Who::Tom, "Tom's plan for the release").await;
    switched(&world, "disable").await;
    let (status, off) = world.call(Method::GET, "/tasks", Value::Null).await;
    assert_eq!(status, 404, "{off}");
    assert_eq!(off["module_code"], "plugin_unavailable", "{off}");
    assert_eq!(world.state_of(&key).await, "unavailable");

    let request = privacy(&world, json!({"request_type": "access"})).await;
    let export = world.get(&format!("{request}/export")).await.to_string();
    assert!(export.contains("Tom's plan for the release"), "{export}");

    world
        .post(&format!("/plugins/{ID}:enable"), json!({}))
        .await;
    world.running().await;
    assert!(world.title(&key).await.is_some());
    assert_eq!(world.state_of(&key).await, "active");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_tasks_forgets_a_person_and_a_purge_leaves_nothing() {
    let mut world = World::with_plugin().await;
    // Somebody else's task speaks of Tom.
    let email = &FIXTURE_PEOPLE[1].email;
    let title = format!("Ask {email} about the release");
    let key = world.task(Who::Maya, &title).await;
    let (status, _) = attach(&world, &key).await;
    assert_eq!(status, 201);
    world
        .until("the search knows the task", async || {
            let known = "SELECT EXISTS (SELECT 1 FROM search.document WHERE module = 'tasks')";
            world.is(known).await.then_some(())
        })
        .await;
    switched(&world, "remove").await;
    world.restart().await;
    assert_eq!(world.plugin().await["state"], "maintenance");

    let named = format!(
        "SELECT (SELECT count(*) FROM tasks.task WHERE title LIKE '%{email}%') \
              + (SELECT count(*) FROM graph.entity WHERE title LIKE '%{email}%')"
    );
    assert_eq!(world.count(&named).await, 2);
    privacy(
        &world,
        json!({"request_type": "erasure", "erase_mode": "pseudonymize"}),
    )
    .await;
    assert_eq!(world.count(&named).await, 0);
    let kept = "SELECT count(*) FROM tasks.task WHERE title LIKE 'Ask % about the release'";
    assert_eq!(world.count(kept).await, 1);

    assert_eq!(purge(&world).await["state"], "purged");
    for (what, sql) in [
        (
            "the schema",
            "SELECT count(*) FROM pg_namespace WHERE nspname = 'tasks'",
        ),
        (
            "jobs",
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'tasks.%'",
        ),
        (
            "schedules",
            "SELECT count(*) FROM jobs.schedule WHERE kind LIKE 'tasks.%'",
        ),
        (
            "places in the feed",
            "SELECT count(*) FROM events.consumer WHERE name LIKE 'tasks.%'",
        ),
        (
            "what the search finds",
            "SELECT count(*) FROM search.document WHERE module = 'tasks'",
        ),
        (
            "a title",
            "SELECT count(*) FROM graph.entity WHERE module = 'tasks' AND title <> ''",
        ),
        (
            "what an event says",
            "SELECT count(*) FROM events.outbox \
             WHERE type LIKE 'tasks.%' AND payload <> '{}'::jsonb",
        ),
        (
            "Inbox items",
            "SELECT count(*) FROM shell.inbox_item WHERE type_id LIKE 'tasks.%'",
        ),
    ] {
        assert_eq!(world.count(sql).await, 0, "{what} is still there");
    }
    assert_eq!(world.count(FILES).await, 0, "a file is still there");
    assert_eq!(world.state_of(&key).await, "unavailable");

    // Installed again it starts empty, and no key is given out a second time.
    let (status, installed) = world.install(VERSION).await;
    assert_eq!(status, 200, "{installed}\n{}", world.log());
    world.running().await;
    assert_ne!(world.task(Who::Maya, "Begin again").await, key);
}

/// Files of tasks that somebody could still read or finish.
const FILES: &str = "SELECT count(*) FROM files.object \
     WHERE starts_with(owner_prefix, 'tasks/task/') AND status IN ('pending', 'ready')";

/// The plugin lets an upload pass, and the purge happens before Files has written it down.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_that_meets_a_purge_leaves_no_file() {
    let world = World::with_plugin().await;
    let key = world.task(Who::Maya, "With a screenshot").await;
    let mut lock = world.test.admin().begin().await.unwrap();
    sqlx::query("LOCK TABLE files.object IN SHARE ROW EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let meets = async {
        let waits = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock' \
               AND query LIKE '%files.object%')";
        world
            .until("the upload waits for the table", async || {
                world.is(waits).await.then_some(())
            })
            .await;
        world
            .post(&format!("/plugins/{ID}:remove"), json!({}))
            .await;
        let purging = purge(&world);
        tokio::pin!(purging);
        // It is still at work when the upload goes on, or it has ended without it.
        let early = tokio::select! {
            purged = &mut purging => Some(purged),
            () = tokio::time::sleep(Duration::from_millis(2500)) => None,
        };
        lock.commit().await.unwrap();
        match early {
            Some(purged) => purged,
            None => purging.await,
        }
    };
    let ((uploaded, _), purged) = tokio::join!(attach(&world, &key), meets);
    assert!(uploaded < 500);
    assert_eq!(purged["state"], "purged");
    assert_eq!(world.count(FILES).await, 0);
    let left = "SELECT count(*) FROM files.object WHERE status <> 'deleted'";
    assert_eq!(world.count(left).await, 0);
    assert_eq!(world.count("SELECT count(*) FROM files.upload").await, 0);
}
