//! Updates that work and updates that are taken back.

use serde_json::Value;

use crate::between::{Between, Fate};
use crate::world::{Version, World};

const RESUME: &str = "/_wrapt/v0/resume";

const BROKEN: &str = "echo 'a broken release' >&2; exit 1";

/// Installed, with a counter at 7.
async fn with_data() -> (World, String) {
    let world = World::with_counters().await;
    let key = world.create("Cups of tea").await;
    world.add(&key, 7).await;
    world.reaches(&key, 7).await;
    (world, key)
}

/// The update did not work, and the old version runs with its data and works on.
async fn as_before(world: &World, key: &str, answer: &(u16, Value)) {
    assert!((400..600).contains(&answer.0), "{answer:?}");
    old_one_works(world, key).await;
}

async fn old_one_works(world: &World, key: &str) {
    world.running().await;
    let plugin = world.plugin().await;
    assert_eq!(
        plugin["installed_version"]
            .as_str()
            .or(plugin["version"].as_str()),
        Some("1.0.0"),
        "{plugin}"
    );
    assert_eq!(plugin["program"]["version"], "1.0.0", "{plugin}");
    assert_eq!(world.value(key).await, Some(7));
    world.add(key, 1).await;
    world.reaches(key, 8).await;
    // The numbers go on.
    let next = world.create("Cups of coffee").await;
    assert_eq!(next, "CNT-2");
    // The dump holds people's data.
    let folder = world.store.path().join("programs/counters");
    assert!(!folder.join("before-update.dump").exists());
    assert!(folder.join("1.0.0").is_dir());
    assert_eq!(world.archives(), [archive("1.0.0")]);
}

/// How the archive of a version is called in the store.
fn archive(version: &str) -> String {
    let platform = wrapt_plugin_sdk::process::platform().unwrap();
    format!("{version}-{platform}.zip")
}

async fn has_column(world: &World, name: &str) -> bool {
    world
        .is(&format!(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns \
             WHERE table_schema = 'counters' AND table_name = 'counter' AND column_name = '{name}')"
        ))
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_keeps_the_data() {
    let (mut world, key) = with_data().await;
    world
        .publish(&[Version {
            number: "1.1.0",
            migration: Some(
                "ALTER TABLE counters.counter ADD COLUMN note text; \
                 CREATE INDEX counter_name_idx ON counters.counter \
                     USING gin (name public.gin_trgm_ops);",
            ),
            manifest: |m| m["database"]["extensions"] = serde_json::json!(["pg_trgm"]),
            ..Version::default()
        }])
        .await;
    let (status, answer) = world.update("1.1.0").await;
    assert_eq!(status, 200, "{answer}\n{}", world.log());
    world.running().await;
    let plugin = world.plugin().await;
    assert_eq!(plugin["program"]["version"], "1.1.0", "{plugin}");
    assert!(has_column(&world, "note").await);
    assert_eq!(world.value(&key).await, Some(7));
    world.add(&key, 1).await;
    world.reaches(&key, 8).await;
    let folder = world.store.path().join("programs/counters");
    // Of the version before only the screens stay, for pages that are still open.
    let before = folder.join("1.0.0");
    assert!(before.join("web").exists());
    assert!(!before.join("bin").exists() && !before.join("migrations").exists());
    assert!(!folder.join("before-update.dump").exists());
    assert_eq!(world.archives(), [archive("1.1.0")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_migration_that_fails_changes_nothing() {
    let (mut world, key) = with_data().await;
    world
        .publish(&[Version {
            number: "1.1.0",
            migration: Some(
                "ALTER TABLE counters.counter ADD COLUMN note text; \
                 UPDATE counters.counter SET value = 1 / 0;",
            ),
            ..Version::default()
        }])
        .await;
    let answer = world.update("1.1.0").await;
    assert!(
        answer.1.to_string().contains("division by zero"),
        "{answer:?}"
    );
    as_before(&world, &key, &answer).await;
    assert!(!has_column(&world, "note").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_may_go_back_leaves_its_tables_to_the_old_one() {
    let (mut world, key) = with_data().await;
    world
        .publish(&[Version {
            number: "1.1.0",
            // The old program runs on these tables.
            oldest: "1.0.0",
            migration: Some("ALTER TABLE counters.counter ADD COLUMN note text;"),
            script: Some(BROKEN),
            ..Version::default()
        }])
        .await;
    let answer = world.update("1.1.0").await;
    assert!(
        answer.1.to_string().contains("a broken release"),
        "{answer:?}"
    );
    as_before(&world, &key, &answer).await;
    assert!(has_column(&world, "note").await);
    // The administrator reads about it later, too.
    let problem = world.plugin().await["program"]["problem"].to_string();
    assert!(problem.contains("1.1.0"), "{problem}");

    // A repaired version continues from there.
    world
        .publish(&[Version {
            number: "1.1.1",
            migration: Some("ALTER TABLE counters.counter ADD COLUMN note text;"),
            ..Version::default()
        }])
        .await;
    let (status, answer) = world.update("1.1.1").await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(world.value(&key).await, Some(8));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_may_not_go_back_gives_the_old_one_its_data_again() {
    let (mut world, key) = with_data().await;
    world
        .publish(&[Version {
            number: "2.0.0",
            // The old program does not know this column.
            oldest: "2.0.0",
            migration: Some("ALTER TABLE counters.counter RENAME COLUMN value TO amount;"),
            script: Some(BROKEN),
            ..Version::default()
        }])
        .await;
    let answer = world.update("2.0.0").await;
    as_before(&world, &key, &answer).await;
    assert!(has_column(&world, "value").await);
    // The restore brought back the ties to people and projects, and the rights.
    let ties: i64 = world
        .one(
            "SELECT count(*) FROM pg_constraint c JOIN pg_namespace n ON n.oid = c.connamespace \
             JOIN pg_class t ON t.oid = c.confrelid JOIN pg_namespace tn ON tn.oid = t.relnamespace \
             WHERE n.nspname = 'counters' AND c.contype = 'f' AND tn.nspname <> 'counters'",
        )
        .await;
    assert_eq!(ties, 3);
    let owner: String = world
        .one("SELECT tableowner::text FROM pg_tables WHERE schemaname = 'counters' LIMIT 1")
        .await;
    assert_eq!(owner, "harness_counters");
}

/// A version whose tables the old one does not know, with a program between it and Wrapt.
fn newer<'a>(script: &'a str) -> Version<'a> {
    Version {
        number: "2.0.0",
        oldest: "2.0.0",
        migration: Some("ALTER TABLE counters.counter ADD COLUMN note text;"),
        script: Some(script),
        ..Version::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_version_that_cannot_begin_its_work_gives_the_old_one_its_data_again() {
    let (mut world, key) = with_data().await;
    let between = Between::new();
    world.publish(&[newer(&between.script())]).await;
    between.next(1000, RESUME, Fate::Dropped);
    let answer = world.update("2.0.0").await;
    assert!(between.seen(Fate::Dropped) > 0);
    as_before(&world, &key, &answer).await;
    assert!(!has_column(&world, "note").await);
    let problem = world.plugin().await["program"]["problem"].to_string();
    assert!(problem.contains("2.0.0"), "{problem}");
    let folder = world.store.path().join("programs/counters");
    assert!(!folder.join("2.0.0").exists());

    // The same version works when it can begin.
    between.next(0, RESUME, Fate::Dropped);
    let (status, answer) = world.update("2.0.0").await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(world.value(&key).await, Some(8));
}

/// A server that ends while the new version is asked to begin its work.
async fn crash_at_the_begin() -> (World, String, Between) {
    let (mut world, key) = with_data().await;
    let between = Between::new();
    world.publish(&[newer(&between.script())]).await;
    world.restart_apart().await;
    world.running().await;
    between.next(1000, RESUME, Fate::Waits);
    tokio::select! {
        answer = world.update("2.0.0") => panic!("{answer:?}"),
        () = world.until("the new version is asked to begin", async || {
            (between.seen(Fate::Waits) > 0).then_some(())
        }) => {}
    }
    world.crash().await;
    between.next(0, RESUME, Fate::Waits);
    (world, key, between)
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_crash_at_the_begin_the_new_version_goes_on() {
    let (mut world, key, _between) = crash_at_the_begin().await;
    world.start().await;
    world.running().await;
    let plugin = world.plugin().await;
    assert_eq!(plugin["program"]["version"], "2.0.0", "{plugin}");
    assert_eq!(world.value(&key).await, Some(7));
    world.add(&key, 1).await;
    world.reaches(&key, 8).await;
    let folder = world.store.path().join("programs/counters");
    world
        .until("the dump goes", async || {
            (!folder.join("before-update.dump").exists()).then_some(())
        })
        .await;
    assert!(!folder.join("1.0.0/bin").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_crash_at_the_begin_the_old_version_can_still_come_back() {
    let (mut world, key, between) = crash_at_the_begin().await;
    between.next(1000, RESUME, Fate::Dropped);
    world.start().await;
    world
        .until("the old version runs", async || {
            (world.plugin().await["program"]["version"] == "1.0.0").then_some(())
        })
        .await;
    old_one_works(&world, &key).await;
    assert!(!has_column(&world, "note").await);
}

#[tokio::test(flavor = "multi_thread")]
async fn what_an_interrupted_migration_left_is_undone() {
    let (mut world, key) = with_data().await;
    world
        .publish(&[Version {
            number: "1.1.0",
            migration: Some("SELECT pg_sleep(600);"),
            ..Version::default()
        }])
        .await;
    world.restart_apart().await;
    world.running().await;
    tokio::select! {
        answer = world.update("1.1.0") => panic!("{answer:?}"),
        () = world.until("the migration runs", async || {
            world.is(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                 AND state = 'active' AND query LIKE 'SELECT pg_sleep(600)%')",
            ).await.then_some(())
        }) => {}
    }
    // As if a migration had saved a part of its work: the list of migrations says nothing of it.
    sqlx::query("UPDATE counters.counter SET value = 99")
        .execute(world.test.admin())
        .await
        .unwrap();
    world.crash().await;
    world.start().await;
    old_one_works(&world, &key).await;
}
