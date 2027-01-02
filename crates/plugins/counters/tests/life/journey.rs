//! An instance moves to another server, and its plugins with it.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::{Value, json};
use wrapt_app::relocation::host_cli::run_reopen;
use wrapt_identity::FIXTURE_PEOPLE;
use wrapt_plugin_sdk::official::Checkpoint;
use wrapt_plugin_sdk::process::{PLATFORMS, platform};

use crate::asked::{GOSSIP, keep_server_log, server_logged};
use crate::between::{Between, Fate};
use crate::plugin;
use crate::target::{Target, logins, reaches, refused, refused_for, start, switch};
use crate::world::{ID, OFFICIAL, Version, WAITS, World, new_project};

/// Not a test: the program of a plugin that has data and offers nothing.
#[test]
#[ignore = "started by the tests below"]
fn a_plugin_that_offers_nothing() {
    let _ = wrapt_plugin_runtime::run(|_| {});
}

/// The program `real`, which does not start while the file is there.
fn unless(file: &Path, real: &str) -> String {
    let file = file.display();
    format!("if [ -e '{file}' ]; then echo 'no luck today' >&2; exit 3; fi\n{real}")
}

/// Both plugins in their first version.
struct Plugins {
    counters: String,
    tallies: String,
    /// While this file is there, Counters does not start.
    no_counters: PathBuf,
    /// While this file is there, Tallies does not start.
    no_tallies: PathBuf,
}

impl Plugins {
    fn new(world: &World) -> Self {
        let no_counters = world.packages.path().join("no-counters");
        let no_tallies = world.packages.path().join("no-tallies");
        let real = format!("exec '{}'", env!("CARGO_BIN_EXE_wrapt-plugin-counters"));
        let quiet = format!(
            "exec '{}' --exact journey::a_plugin_that_offers_nothing --ignored --nocapture",
            std::env::current_exe().unwrap().display(),
        );
        Self {
            counters: unless(&no_counters, &real),
            tallies: unless(&no_tallies, &quiet),
            no_counters,
            no_tallies,
        }
    }

    fn counters(&self) -> Version<'_> {
        Version {
            script: Some(&self.counters),
            ..Version::default()
        }
    }

    fn tallies(&self) -> Version<'_> {
        Version {
            script: Some(&self.tallies),
            manifest: |m| {
                m["plugin"]["id"] = json!("tallies");
                m["plugin"]["name"] = json!("Tallies");
                m["process"]["paths"] = json!(["/api/v1/tallies"]);
                m["process"]["websockets"] = json!([]);
                m["database"]["key_prefixes"] = json!([]);
                m["permissions"] = json!({});
                m["uses"] = json!({});
            },
            ..Version::default()
        }
    }
}

/// Is there something that Tom made in Counters?
fn of_tom() -> String {
    let tom = FIXTURE_PEOPLE[1].id;
    format!("SELECT EXISTS (SELECT 1 FROM counters.counter WHERE created_by = '{tom}')")
}

/// The database is as before Wrapt forgot Tom. Only the ledger in the file store knows of it.
async fn tom_is_back(world: &World) {
    world.forget_tom().await;
    world
        .until("Tom is forgotten", async || {
            let done = "SELECT EXISTS (SELECT 1 FROM privacy.request WHERE status = 'completed')";
            world.is(done).await.then_some(())
        })
        .await;
    let tom = FIXTURE_PEOPLE[1].id;
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "UPDATE counters.counter SET created_by = '{tom}'; \
         DELETE FROM privacy.request_task; \
         DELETE FROM privacy.request"
    )))
    .execute(world.test.admin())
    .await
    .unwrap();
    assert!(world.is(&of_tom()).await);
}

/// Is there still a row that only the schedule of Counters deletes?
const OLD: &str = "SELECT EXISTS (SELECT 1 FROM counters.processed_event WHERE consumer = 'old')";

/// Each new project gives one more.
const COUNTERS: &str = "SELECT count(*) FROM counters.counter";

/// Work of Counters that waits: a count, a job that also runs while the plugin is off, a schedule
/// that is due and an event nobody took.
async fn work_waits(world: &World) {
    sqlx::raw_sql(
        "INSERT INTO counters.processed_event (consumer, event_id, processed_at) \
         VALUES ('old', gen_random_uuid(), now() - interval '100 days'); \
         UPDATE jobs.schedule SET next_run_at = now() WHERE kind = 'counters.tidy'; \
         INSERT INTO jobs.job SELECT (jsonb_populate_record(job, more || jsonb_build_object( \
           'id', gen_random_uuid(), 'state', 'available', 'attempt', 0, \
           'run_at', now(), 'lease_until', NULL, 'worker_id', NULL, \
           'finished_at', NULL))).* \
         FROM jobs.job, (VALUES ('{}'::jsonb), ('{\"kind\": \"counters.tidy\"}')) AS kinds (more) \
         WHERE kind = 'counters.add'",
    )
    .execute(world.test.admin())
    .await
    .unwrap();
    new_project(world, 1).await;
}

/// Counters with a number, and another plugin that was removed while its data stays. The move to
/// `target` is prepared.
async fn two_plugins(target: &Target) -> (World, Plugins, String) {
    let mut world = World::with_hooks(Some(target.hooks())).await;
    let plugins = Plugins::new(&world);
    world.publish_beside("tallies", &[], &plugins.tallies());
    world.publish(&[plugins.counters()]).await;
    for id in [ID, "tallies"] {
        let (status, body) = world.install_of(id, "1.0.0").await;
        assert_eq!(status, 200, "{body}\n{}", world.log());
    }
    world.post("/plugins/tallies:remove", json!({})).await;
    let key = world.create("Cups of tea").await;
    world.add(&key, 7).await;
    world.reaches(&key, 7).await;
    target.connect(&world).await;
    (world, plugins, key)
}

/// Cancels the move. The plugin works again at once, whatever the new server does.
async fn cancel(world: &World, key: &str) {
    let before = world.value(key).await.expect("people read all the time");
    world.post("/admin/move:cancel", json!({})).await;
    world.running().await;
    world.add(key, 1).await;
    world.reaches(key, before + 1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_plugins_move_along_with_their_data() {
    let target = Target::new().await;
    let (mut world, _, key) = two_plugins(&target).await;
    tom_is_back(&world).await;
    let file = world.attach(&key).await;
    world.until_found("tea", &key, true).await;
    target
        .before_the_copy(&world, async || {
            work_waits(&world).await;
        })
        .await;
    reaches(&world, "ready").await;

    // Both programs ran on the new server and did nothing of their own there.
    assert_eq!(target.programs(), ["counters", "tallies"]);
    assert_eq!(target.logins().await, 2);
    assert!(target.one::<bool>(OLD).await);
    let waits = "SELECT count(*) FROM jobs.job WHERE kind = 'counters.add' AND state = 'available'";
    assert_eq!(target.one::<i64>(waits).await, 1);
    // Except that Counters forgot Tom, as the ledger says.
    assert!(!target.one::<bool>(&of_tom()).await);
    assert_eq!(target.one::<i64>(COUNTERS).await, 1);

    let after = switch(&world, &target, false).await;
    world
        .until("the old copy is deleted", async || {
            let place = "SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'counters')";
            (!world.is(place).await && logins(&world.test).await == 0).then_some(())
        })
        .await;
    assert!(!world.store.path().join("programs").exists());
    after.cancel();

    let back = Target::new().await;
    world.hooks = Some(back.hooks());
    world.arrive(target).await;
    world.running().await;
    // What waited is done here, once.
    world.reaches(&key, 14).await;
    world
        .until("the schedule and the event", async || {
            let done = !world.is(OLD).await && world.one::<i64>(COUNTERS).await == 2;
            done.then_some(())
        })
        .await;
    world.add(&key, 1).await;
    world.reaches(&key, 15).await;
    world.has_file(&file).await;
    world.attach(&key).await;
    world.until_found("tea", &key, true).await;

    // The way back, to a computer that is empty.
    back.connect(&world).await;
    start(&world, "ready").await;
    let after = switch(&world, &back, true).await;
    after.cancel();
    world.arrive(back).await;
    world.running().await;
    assert_eq!(world.value(&key).await, Some(15));
    world.has_file(&file).await;
    let removed = world.get("/plugins/tallies").await;
    assert_eq!(removed["state"], "maintenance", "{removed}");
    // It can still be purged, and Counters can still be updated from its marketplace.
    world
        .post("/plugins/tallies:purge", json!({"confirm": "tallies"}))
        .await;
    world
        .publish(&[Version {
            number: "1.1.0",
            ..Version::default()
        }])
        .await;
    let (status, updated) = world.update("1.1.0").await;
    assert_eq!(status, 200, "{updated}\n{}", world.log());
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_cancel_the_plugins_work_here_and_nothing_stays_there() {
    let target = Target::new().await;
    let (world, _, key) = two_plugins(&target).await;
    start(&world, "ready").await;
    assert_eq!(target.programs(), ["counters", "tallies"]);

    // The new server is off when the administrator changes their mind.
    target.way().down.store(true, Ordering::SeqCst);
    cancel(&world, &key).await;
    target.is_empty_again(&world).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_package_is_refused_by_the_new_server_and_a_retry_works() {
    let target = Target::new().await;
    let (world, _, _) = two_plugins(&target).await;
    // Counters is in its place already when the other package comes.
    *target.way().adjust.lock().unwrap() = Some(Box::new(|request| {
        request.plugins[1].archive = request.plugins[0].archive.clone();
    }));
    let view = start(&world, "failed").await;
    let failure = &view["attempt"]["failure"];
    assert_eq!(failure["step"], "restore", "{view}");
    assert_eq!(failure["reason"], "plugins", "{view}");
    let detail = failure["detail"].as_str().unwrap();
    assert!(detail.contains("Tallies 1.0.0"), "{detail}");
    assert!(detail.contains("hash"), "{detail}");

    world.post("/admin/move:retry", json!({})).await;
    reaches(&world, "ready").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_server_that_was_updated_meanwhile_checks_whether_a_plugin_fits() {
    let target = Target::new().await;
    let (world, _, _) = two_plugins(&target).await;
    target.place.lock().unwrap().release = "2.0.0";
    let view = start(&world, "failed").await;
    let failure = &view["attempt"]["failure"];
    assert_eq!(failure["reason"], "plugins", "{view}");
    let detail = failure["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("Counters 1.0.0 does not run with Wrapt 2.0.0"),
        "{detail}"
    );
    assert_eq!(target.programs(), [""; 0]);

    target.place.lock().unwrap().release = plugin::RELEASE;
    world.post("/admin/move:retry", json!({})).await;
    reaches(&world, "ready").await;
}

/// The new server has a later release than the old one: it knows of a list of our marketplace that
/// the old one has not read yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_newer_server_takes_the_packages_that_the_old_one_accepted() {
    let here = platform().unwrap();
    let there = PLATFORMS.iter().find(|p| **p != here).unwrap();
    let mut world = World::with_official().await;
    let version = Version::default();
    let mut both = world.pack(&version);
    let program = Version {
        files: 1,
        ..Version::default()
    };
    let other = world.pack_for(&program, there)["archives"][0].clone();
    assert_ne!(both["archives"][0]["sha256"], other["sha256"]);
    both["archives"].as_array_mut().unwrap().push(other.clone());
    world.publish_entries(vec![both]).await;
    world.publish_official(&[]).await;
    world.from = OFFICIAL;
    let (status, body) = world.install(version.number).await;
    assert_eq!(status, 200, "{body}\n{}", world.log());
    let key = world.create("Cups of tea").await;
    // As if the old server were a computer of another kind: it runs the other package.
    sqlx::query("UPDATE plugins.plugin_version SET sha256 = $2 WHERE plugin_id = $1")
        .bind(ID)
        .bind(other["sha256"].as_str().unwrap())
        .execute(world.test.admin())
        .await
        .unwrap();

    let target = Target::like(&world).await;
    let mut next = target.place.lock().unwrap().clone();
    next.official.as_mut().unwrap().checkpoint = Some(Checkpoint {
        serial: 1_000_000,
        sha256: "0".repeat(64),
    });
    *target.place.lock().unwrap() = next;
    world.hooks = Some(target.hooks());
    world.restart().await;
    target.connect(&world).await;
    start(&world, "ready").await;
    switch(&world, &target, true).await.cancel();
    world.arrive(target).await;
    world.running().await;
    world.add(&key, 1).await;
    world.reaches(&key, 1).await;
    // It comes from the official marketplace as before.
    let plugin = world.plugin().await;
    assert_eq!(plugin["marketplace"], OFFICIAL, "{plugin}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancel_while_a_package_is_unpacked_leaves_nothing_on_the_new_server() {
    let target = Target::new().await;
    let mut world = World::with_hooks(Some(target.hooks())).await;
    let many = Version {
        files: 6_000,
        ..Version::default()
    };
    world.publish(&[many]).await;
    let (status, body) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{body}\n{}", world.log());
    let key = world.create("Cups of tea").await;
    target.connect(&world).await;
    world.post("/admin/move:start", json!({})).await;
    let folder = target.store.path().join("programs/counters");
    let has = |what: &dyn Fn(&str) -> bool| {
        let names = std::fs::read_dir(&folder).into_iter().flatten().flatten();
        names
            .into_iter()
            .any(|e| what(&e.file_name().to_string_lossy()))
    };
    while !has(&|name| name.starts_with(".unpack-")) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    cancel(&world, &key).await;
    target.is_empty_again(&world).await;
    // Nothing comes back from what was under way.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(target.programs(), [""; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_does_not_start_on_the_new_server_fails_the_move() {
    let target = Target::new().await;
    let (world, plugins, key) = two_plugins(&target).await;
    target
        .before_the_copy(&world, async || {
            std::fs::write(&plugins.no_counters, "").unwrap();
        })
        .await;
    let view = reaches(&world, "failed").await;
    let failure = &view["attempt"]["failure"];
    assert_eq!(failure["step"], "verify", "{view}");
    let detail = failure["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("Counters arrived, but does not run on this server"),
        "{detail}"
    );
    cancel(&world, &key).await;
    target.is_empty_again(&world).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plugin_that_does_not_run_is_named_before_anything_stops() {
    let target = Target::new().await;
    let (world, plugins, key) = two_plugins(&target).await;

    // Nobody noticed yet: the plugin was removed, and its program starts only when it is needed.
    std::fs::write(&plugins.no_tallies, "").unwrap();
    let why = refused(&world).await;
    assert!(
        why.starts_with("Tallies does not run on this server"),
        "{why}"
    );
    assert!(why.contains("purge"), "{why}");
    std::fs::remove_file(&plugins.no_tallies).unwrap();

    std::fs::write(&plugins.no_counters, "").unwrap();
    world.kill();
    world
        .until("the program does not start", async || {
            let plugin = world.plugin().await;
            (plugin["program"]["state"] == "failed").then_some(())
        })
        .await;
    let why = refused(&world).await;
    assert!(
        why.starts_with("Counters does not run on this server"),
        "{why}"
    );
    std::fs::remove_file(&plugins.no_counters).unwrap();
    world.running().await;

    start(&world, "ready").await;
    assert_eq!(world.value(&key).await, Some(7));
}

/// What the plugin and its package say is for the administrator who moves. The server's log can
/// leave the server, so it has Wrapt's words only.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_plugin_says_about_a_move_is_not_in_the_log() {
    keep_server_log();
    let between = Between::new();
    let target = Target::new().await;
    let mut world = World::with_hooks(Some(target.hooks())).await;
    let counters = Version {
        script: Some(&between.script()),
        ..Version::default()
    };
    world.publish(&[counters]).await;
    let (status, body) = world.install(plugin::VERSION).await;
    assert_eq!(status, 200, "{body}\n{}", world.log());
    target.connect(&world).await;

    between.next(1000, "/_wrapt/v0/health", Fate::Refused);
    let why = refused(&world).await;
    let begin = "Counters does not run on this server: its program does not work";
    assert!(why.starts_with(begin), "{why}");
    assert!(why.contains(GOSSIP), "{why}");
    between.next(0, "/_wrapt/v0/health", Fate::Refused);

    let kept = world.store.path().join("programs").join(ID);
    std::fs::write(kept.join(&world.archives()[0]), GOSSIP).unwrap();
    between.next(2, "/_wrapt/v0/pause", Fate::Refused);
    start(&world, "ready").await;
    assert_eq!(between.seen(Fate::Refused), 2);
    for line in [
        "a kept package is fetched again plugin=\"counters\" problem=its hash is not the one",
        "a plugin is not quiet yet plugin=\"counters\" problem=the program could not be paused",
    ] {
        server_logged(line, GOSSIP);
    }
}

/// Changes what the new server said about its computer when it was connected.
async fn target_says(world: &World, computer: Value) {
    sqlx::query(
        "UPDATE relocation.attempt \
         SET target_facts = jsonb_strip_nulls(target_facts || jsonb_build_object('computer', $1::jsonb))",
    )
    .bind(computer)
    .execute(world.test.admin())
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_package_for_the_new_server_that_cannot_be_had_is_named_before_anything_stops() {
    let here = platform().unwrap();
    let there = PLATFORMS.iter().find(|p| **p != here).unwrap();
    let target = Target::new().await;
    let (mut world, plugins, key) = two_plugins(&target).await;

    // An older server does not know plugins of this kind.
    target_says(&world, Value::Null).await;
    let why = refused(&world).await;
    assert!(why.contains("Update Wrapt there"), "{why}");

    // A computer of another kind, and packages only for this kind.
    let says =
        json!({"platform": there, "protocol": 0, "plugins": {"id": 1, "free": 1_000_000_000}});
    target_says(&world, says).await;
    let why = refused(&world).await;
    assert!(why.contains("has no Counters 1.0.0 for"), "{why}");

    // Counters has one now. The plugin that was removed has none: its data still needs it.
    let with_both = |mut entry: Value, more: &Value| {
        let archives = entry["archives"].as_array_mut().unwrap();
        archives.push(more["archives"][0].clone());
        entry
    };
    let more = world.pack_for(&plugins.counters(), there);
    let both = with_both(world.pack(&plugins.counters()), &more);
    world.publish_entries(vec![both.clone()]).await;
    let why = refused(&world).await;
    assert!(why.starts_with("Tallies was removed"), "{why}");
    assert!(why.contains("Purge the plugin"), "{why}");
    assert!(why.contains("same kind"), "{why}");

    // It is in the index, but the marketplace does not give it.
    let more = world.pack_for(&plugins.tallies(), there);
    let versions = with_both(world.pack(&plugins.tallies()), &more);
    world.beside[0]["versions"] = json!([versions]);
    world.publish_entries(vec![both.clone()]).await;
    let file = more["archives"][0]["url"].as_str().unwrap();
    let file = Path::new(file.strip_prefix("file://").unwrap());
    let away = file.with_extension("away");
    std::fs::rename(file, &away).unwrap();
    let why = refused(&world).await;
    assert!(
        why.starts_with("The package of Tallies 1.0.0 for the new server"),
        "{why}"
    );
    // Or another one than the index says.
    std::fs::write(file, "something else").unwrap();
    let why = refused(&world).await;
    assert!(
        why.starts_with("The package of Tallies 1.0.0 for the new server"),
        "{why}"
    );
    std::fs::rename(&away, file).unwrap();

    // Too little room there.
    let says = json!({"platform": there, "protocol": 0, "plugins": {"id": 1, "free": 1000}});
    target_says(&world, says).await;
    let why = refused_for(&world, "no_space").await;
    assert!(
        why.starts_with("The new server has 0 MB free where its plugins are"),
        "{why}"
    );

    // Everything is here. The new server is of this kind in truth, so it refuses the packages
    // before it touches anything.
    let says = json!({"platform": there, "protocol": 0});
    target_says(&world, says).await;
    let view = start(&world, "failed").await;
    let failure = &view["attempt"]["failure"];
    assert_eq!(failure["reason"], "plugins", "{view}");
    assert!(
        failure["detail"]
            .as_str()
            .unwrap()
            .contains("another kind of computer"),
        "{view}"
    );
    assert_eq!(target.programs(), [""; 0]);
    let mut kept = [here, there].map(|platform| format!("1.0.0-{platform}.zip"));
    kept.sort();
    assert_eq!(world.archives(), kept);
    cancel(&world, &key).await;
    assert_eq!(world.archives(), [format!("1.0.0-{here}.zip")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_opens_again_forgets_people_with_its_plugins() {
    let target = Target::new().await;
    let (mut world, _, key) = two_plugins(&target).await;
    tom_is_back(&world).await;
    start(&world, "ready").await;
    // The new server was destroyed before it served anybody.
    let way = target.way().clone();
    way.dies_at_the_switch.store(true, Ordering::SeqCst);
    world
        .post("/admin/move:switch", json!({"keep_fallback": true}))
        .await;
    world
        .command(async |app| {
            let lines = Box::pin(run_reopen(app, &way, true)).await.unwrap();
            assert!(lines[0].contains("replayed"), "{lines:?}");
        })
        .await;
    world.running().await;
    assert!(!world.is(&of_tom()).await);
    assert_eq!(world.value(&key).await, Some(7));
    world.add(&key, 1).await;
    world.reaches(&key, 8).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn until_a_server_is_open_again_its_plugins_only_forget() {
    let target = Target::new().await;
    let (mut world, _, key) = two_plugins(&target).await;
    tom_is_back(&world).await;
    target
        .before_the_copy(&world, async || work_waits(&world).await)
        .await;
    reaches(&world, "ready").await;
    let way = target.way().clone();
    way.dies_at_the_switch.store(true, Ordering::SeqCst);
    world
        .post("/admin/move:switch", json!({"keep_fallback": true}))
        .await;

    // Counters cannot forget Tom.
    let db = world.test.admin().clone();
    let nothing_else = async |mode: &str| {
        let seen: (i64, bool, String) = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT ({COUNTERS}), ({OLD}), (SELECT mode FROM relocation.instance)"
        )))
        .fetch_one(&db)
        .await
        .unwrap();
        assert_eq!(seen, (1, true, mode.to_owned()));
    };
    sqlx::raw_sql(
        "CREATE FUNCTION counters.fails() RETURNS trigger LANGUAGE plpgsql \
           AS 'BEGIN RAISE EXCEPTION ''no luck today''; END'; \
         CREATE TRIGGER fails BEFORE UPDATE ON counters.counter \
           FOR EACH ROW EXECUTE FUNCTION counters.fails()",
    )
    .execute(&db)
    .await
    .unwrap();
    let place = world.stop().await;
    let app = place.app("127.0.0.1:0", None).await;
    let refused = Box::pin(run_reopen(&app, &way, true)).await.unwrap_err();
    assert!(refused.contains("stays moved"), "{refused}");
    nothing_else("moved").await;
    drop(app);

    // Or it takes long.
    sqlx::raw_sql("DROP TRIGGER fails ON counters.counter")
        .execute(&db)
        .await
        .unwrap();
    let mut holds = db.begin().await.unwrap();
    sqlx::query("SELECT FROM counters.counter FOR UPDATE")
        .execute(&mut *holds)
        .await
        .unwrap();
    let app = place.app("127.0.0.1:0", None).await;
    let reopens = Box::pin(run_reopen(&app, &way, true));
    let meanwhile = async {
        while !sqlx::query_scalar::<_, bool>(WAITS)
            .fetch_one(&db)
            .await
            .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        nothing_else("moved").await;
        holds.rollback().await.unwrap();
    };
    let (lines, ()) = tokio::join!(reopens, meanwhile);
    assert!(lines.unwrap()[0].contains("replayed"));
    // The next server has all of it to do.
    nothing_else("normal").await;
    drop(app);
    world.start().await;
    world.running().await;
    assert!(!world.is(&of_tom()).await);
    world.reaches(&key, 14).await;
    world
        .until("the schedule and the event", async || {
            let done = !world.is(OLD).await && world.one::<i64>(COUNTERS).await == 2;
            done.then_some(())
        })
        .await;
}
