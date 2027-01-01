//! Removing, privacy work after it, and the purge.

use reqwest::Method;
use serde_json::{Value, json};
use wrapt_identity::FIXTURE_PEOPLE;

use crate::world::{ID, Version, Who, World};

pub(crate) const REQUESTS: &str = "/admin/privacy/requests";

/// Asks for a person's data or its erasure and waits for the end.
pub(crate) async fn privacy(world: &World, mut request: Value) -> String {
    let tom = &FIXTURE_PEOPLE[1];
    request["subject_kind"] = json!("staff");
    request["identifiers"] = json!({"user_ids": [tom.id], "emails": [tom.email]});
    let made = world.post(REQUESTS, request).await;
    let id = made["id"].as_str().unwrap().to_owned();
    world
        .post(&format!("{REQUESTS}/{id}:verify"), json!({}))
        .await;
    world
        .until("the request is complete", async || {
            let detail = world.get(&format!("{REQUESTS}/{id}")).await;
            let status = detail["request"]["status"].as_str()?;
            assert_ne!(status, "failed", "{detail}");
            (status == "completed").then_some(())
        })
        .await;
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_plugin_still_answers_for_people_until_it_is_purged() {
    let mut world = World::with_plugin().await;
    let tom = FIXTURE_PEOPLE[1].id.as_uuid();
    // Tom makes a counter and changes it.
    let (status, counter) = world
        .call_as(
            Who::Tom,
            Method::POST,
            "/counters",
            json!({"name": "Tom's laps"}),
        )
        .await;
    assert_eq!(status, 201, "{counter}");
    let key = counter["key"].as_str().unwrap().to_owned();
    let (status, _) = world
        .call_as(
            Who::Tom,
            Method::POST,
            &format!("/counters/{key}:add"),
            json!({"amount": 5}),
        )
        .await;
    assert_eq!(status, 202);
    world.reaches(&key, 5).await;
    world
        .until("the history", async || {
            world
                .is("SELECT EXISTS (SELECT 1 FROM events.activity WHERE kind = 'added')")
                .await
                .then_some(())
        })
        .await;

    let removed = world
        .post(&format!("/plugins/{ID}:remove"), json!({}))
        .await;
    // By now the program may have stopped, and then it has no version to name.
    let program = &removed["program"];
    assert!(
        program["version"] == "1.0.0" || program["state"] == "stopped",
        "{removed}"
    );
    world
        .until("the program stops", async || {
            world.pids().is_empty().then_some(())
        })
        .await;
    world.restart().await;
    let (status, _) = world.call(Method::GET, "/counters", Value::Null).await;
    assert_eq!(status, 404);
    assert_eq!(world.plugin().await["state"], "maintenance");

    // What the plugin holds about Tom.
    let id = privacy(&world, json!({"request_type": "access"})).await;
    let export = world
        .get(&format!("{REQUESTS}/{id}/export"))
        .await
        .to_string();
    assert!(export.contains("Tom's laps"), "{export}");
    assert!(export.contains("counters.change"), "{export}");

    // While a request is open the data stays.
    let open = world
        .post(
            REQUESTS,
            json!({
                "request_type": "erasure", "erase_mode": "pseudonymize", "subject_kind": "staff",
                "identifiers": {"user_ids": [tom]},
            }),
        )
        .await;
    let (status, blocked) = world
        .call(
            Method::POST,
            &format!("/plugins/{ID}:purge"),
            json!({"confirm": ID}),
        )
        .await;
    assert_eq!(status, 409, "{blocked}");
    assert!(
        world
            .is("SELECT EXISTS (SELECT 1 FROM counters.counter)")
            .await
    );
    let open = open["id"].as_str().unwrap();
    world
        .post(
            &format!("{REQUESTS}/{open}:reject"),
            json!({"reason": "Asked twice"}),
        )
        .await;

    // Tom is forgotten; the counter stays.
    privacy(
        &world,
        json!({"request_type": "erasure", "erase_mode": "pseudonymize"}),
    )
    .await;
    let left: i64 = world
        .one(&format!(
            "SELECT (SELECT count(*) FROM counters.counter WHERE created_by = '{tom}') \
                  + (SELECT count(*) FROM counters.change WHERE made_by = '{tom}')"
        ))
        .await;
    assert_eq!(left, 0);
    let counters: i64 = world.one("SELECT count(*) FROM counters.counter").await;
    assert_eq!(counters, 1);

    purge_leaves_what_the_contract_says(&mut world, &key).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn when_the_kept_program_does_not_start_a_working_version_answers() {
    let mut world = World::with_plugin().await;
    world.create("Cups of tea").await;
    world
        .post(&format!("/plugins/{ID}:remove"), json!({}))
        .await;
    world
        .until("the program stops", async || {
            world.pids().is_empty().then_some(())
        })
        .await;
    let folder = world.store.path().join("programs").join(ID);
    std::fs::write(
        folder.join("1.0.0/bin/wrapt-plugin-counters"),
        "#!/bin/sh\necho 'no such library' >&2\nexit 7\n",
    )
    .unwrap();

    let maya = FIXTURE_PEOPLE[0].id;
    let made = world
        .post(
            REQUESTS,
            json!({
                "request_type": "access", "subject_kind": "staff",
                "identifiers": {"user_ids": [maya]},
            }),
        )
        .await;
    let request = format!("{REQUESTS}/{}", made["id"].as_str().unwrap());
    world.post(&format!("{request}:verify"), json!({})).await;
    world
        .until("the administrator sees why", async || {
            let plugin = world.plugin().await;
            let problem = plugin["program"]["problem"].as_str()?;
            problem.contains("no such library").then_some(())
        })
        .await;
    let detail = world.get(&request).await;
    assert_ne!(detail["request"]["status"], "completed", "{detail}");

    // The way out: a version that starts. It stays removed.
    world
        .publish(&[Version {
            number: "1.0.1",
            ..Version::default()
        }])
        .await;
    let (status, answer) = world.update("1.0.1").await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(world.plugin().await["state"], "maintenance");
    let (status, _) = world.call(Method::GET, "/counters", Value::Null).await;
    assert_eq!(status, 404);
    world
        .until("the request is complete", async || {
            let detail = world.get(&request).await;
            let status = detail["request"]["status"].as_str()?;
            if status == "failed" {
                // Too many attempts went by while nothing worked.
                world.post(&format!("{request}:retry"), json!({})).await;
            }
            (status == "completed").then_some(())
        })
        .await;
    let export = world.get(&format!("{request}/export")).await.to_string();
    assert!(export.contains("Cups of tea"), "{export}");
}

async fn purge_leaves_what_the_contract_says(world: &mut World, key: &str) {
    // Two Inbox items: one of the plugin's own, and one of Wrapt about its record.
    for (kind, class) in [("counters.reached", "alert"), ("shell.mention", "mention")] {
        sqlx::query(
            "INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, severity, \
                 subject_ref, actor, title, primary_action, lifecycle) \
             VALUES ($1, $2, $3, $4, 'info', $5, '{\"type\": \"system\"}', 'Cups', 'open', 'event')",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(FIXTURE_PEOPLE[0].id.as_uuid())
        .bind(kind)
        .bind(class)
        .bind(key)
        .execute(world.test.admin())
        .await
        .unwrap();
    }
    let lines: i64 = world
        .one("SELECT count(*) FROM events.activity WHERE kind = 'added' AND summary <> ''")
        .await;
    assert!(lines > 0, "no history to clean up");
    let audit = "SELECT count(*) FROM audit.entry WHERE action LIKE 'plugins.%'";
    let audit_before: i64 = world.one(audit).await;
    let (status, purged) = world
        .call(
            Method::POST,
            &format!("/plugins/{ID}:purge"),
            json!({"confirm": ID}),
        )
        .await;
    assert_eq!(status, 200, "{purged}");
    assert_eq!(purged["state"], "purged", "{purged}");

    // Gone: tables, login, packages, jobs, schedules, places in the event feed, search.
    for (what, sql) in [
        (
            "the schema",
            "SELECT count(*) FROM pg_namespace WHERE nspname = 'counters'",
        ),
        (
            "the login",
            "SELECT count(*) FROM pg_roles WHERE rolname = 'wrapt_p_' || \
             left(encode(sha256(convert_to(current_database() || ':counters', 'UTF8')), 'hex'), 8) \
             || '_counters'",
        ),
        (
            "the owner, unless another database has the plugin too",
            "SELECT count(*) FROM pg_roles r WHERE rolname = 'harness_counters' AND NOT EXISTS (\
               SELECT 1 FROM pg_shdepend d WHERE d.refobjid = r.oid AND d.dbid NOT IN (0, \
                 (SELECT oid FROM pg_database WHERE datname = current_database())))",
        ),
        (
            "jobs",
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'counters.%'",
        ),
        (
            "schedules",
            "SELECT count(*) FROM jobs.schedule WHERE kind LIKE 'counters.%'",
        ),
        (
            "queues",
            "SELECT count(*) FROM jobs.queue WHERE name LIKE 'counters%'",
        ),
        (
            "places in the feed",
            "SELECT count(*) FROM events.consumer WHERE name LIKE 'counters.%'",
        ),
        (
            "search documents",
            "SELECT count(*) FROM search.document WHERE module = 'counters'",
        ),
        (
            "settings",
            "SELECT count(*) FROM settings.value WHERE key LIKE 'counters.%'",
        ),
        ("Inbox items", "SELECT count(*) FROM shell.inbox_item"),
        (
            "a title",
            "SELECT count(*) FROM graph.entity WHERE module = 'counters' AND title <> ''",
        ),
        (
            "what an event says",
            "SELECT count(*) FROM events.outbox \
             WHERE type LIKE 'counters.%' AND payload <> '{}'::jsonb",
        ),
        (
            "what the history says",
            "SELECT count(*) FROM events.activity \
             WHERE kind = 'added' AND (data <> '{}'::jsonb OR summary <> '')",
        ),
        (
            "what the search finds",
            "SELECT count(*) FROM search.document WHERE module = 'counters'",
        ),
        (
            "links",
            "SELECT count(*) FROM graph.link l JOIN graph.entity e \
               ON e.id IN (l.from_id, l.to_id) WHERE e.module = 'counters'",
        ),
    ] {
        let n: i64 = world.one(sql).await;
        assert_eq!(n, 0, "{what} is still there");
    }
    assert!(!world.store.path().join("programs").join(ID).exists());

    // Kept: the key means this counter for ever, the events leave with the others, and the audit
    // trail is as it was, with the purge in it.
    let state: String = world
        .one("SELECT state::text FROM graph.entity WHERE module = 'counters'")
        .await;
    assert_eq!(state, "purged");
    let events: i64 = world
        .one("SELECT count(*) FROM events.outbox WHERE type LIKE 'counters.%'")
        .await;
    assert!(events > 0);
    let audit_after: i64 = world.one(audit).await;
    assert!(audit_after > audit_before);

    // Installed again it starts empty, and the key is not given out a second time.
    let (status, installed) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{installed}\n{}", world.log());
    world.running().await;
    assert_eq!(world.get("/counters").await["items"], json!([]));
    let next = world.create("Again").await;
    assert_ne!(next, key);
}
