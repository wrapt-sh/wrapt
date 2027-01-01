//! The versions of Wrapt that Tasks is for, a new version of Tasks, and the way back from one that
//! does not work.

use crate::plugin::VERSION;
use crate::world::{Version, Who, World};

/// What ties the tables of Tasks to people and projects, and what guards them.
pub(crate) const TIES: &str = "SELECT count(*) FROM pg_constraint c JOIN pg_class t ON t.oid = c.conrelid \
     JOIN pg_namespace n ON n.oid = t.relnamespace WHERE n.nspname = 'tasks'";
pub(crate) const GUARDS: &str = "SELECT count(*) FROM pg_trigger g JOIN pg_class t ON t.oid = g.tgrelid \
     JOIN pg_namespace n ON n.oid = t.relnamespace WHERE n.nspname = 'tasks'";

#[tokio::test(flavor = "multi_thread")]
async fn a_wrapt_before_0_2_refuses_tasks_and_says_which_one_it_needs() {
    let mut world = World::of_release("0.1.9").await;
    world.publish(&[Version::default()]).await;
    let (status, refused) = world.plan(VERSION).await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["module_code"], "version_incompatible", "{refused}");
    let sentence = "tasks 0.1.0 needs Wrapt >=0.2.0. This is Wrapt 0.1.9.";
    assert_eq!(refused["detail"], sentence, "{refused}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_keeps_the_tasks() {
    let mut world = World::with_plugin().await;
    let key = world.task(Who::Maya, "Plan the release").await;
    let next = Version {
        number: "0.2.0",
        migration: Some("ALTER TABLE tasks.task ADD COLUMN mood text;"),
        ..Version::default()
    };
    world.publish(&[next]).await;
    let (status, answer) = world.update("0.2.0").await;
    assert_eq!(status, 200, "{answer}\n{}", world.log());
    world.running().await;
    let plugin = world.plugin().await;
    assert_eq!(plugin["program"]["version"], "0.2.0", "{plugin}");
    assert_eq!(world.title(&key).await.unwrap(), "Plan the release");
    assert_eq!(world.task(Who::Tom, "Write the notes").await, "T-2");
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_failed_update_the_old_version_has_its_tasks_again() {
    let mut world = World::with_plugin().await;
    let key = world.task(Who::Maya, "Plan the release").await;
    let (ties, guards) = (world.count(TIES).await, world.count(GUARDS).await);
    assert!(ties > 0);
    let broken = Version {
        number: "1.0.0",
        // The old version cannot read this table any more.
        oldest: "1.0.0",
        migration: Some("ALTER TABLE tasks.task RENAME COLUMN title TO name;"),
        script: Some("echo 'a broken release' >&2; exit 1"),
        ..Version::default()
    };
    world.publish(&[broken]).await;
    let (status, answer) = world.update("1.0.0").await;
    assert!((400..600).contains(&status), "{status} {answer}");
    assert!(answer.to_string().contains("a broken release"), "{answer}");
    world.running().await;
    let plugin = world.plugin().await;
    assert_eq!(plugin["program"]["version"], VERSION, "{plugin}");
    let problem = plugin["program"]["problem"].to_string();
    assert!(problem.contains("1.0.0"), "{problem}");
    assert_eq!(world.title(&key).await.unwrap(), "Plan the release");
    assert_eq!(world.task(Who::Tom, "Write the notes").await, "T-2");
    assert_eq!(world.count(TIES).await, ties);
    assert_eq!(world.count(GUARDS).await, guards);
}
