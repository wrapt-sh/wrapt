//! Core runs alone (PL7-0, plan T1 and T5): with every plugin whose manifest says `core: false`
//! persisted as `disabled` (or `maintenance`), a freshly built app over that database seeds
//! without a manual gate refresh, skips the seeders of the modules that are not enabled, and
//! serves the bootstrap, Home, the review queue, search and Threads; a non-core route answers 404
//! `plugin_unavailable`. A comment on a retained Note does not run Notes' comment policy. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::build::of_this_build;
use support::integrations::{Api, session};
use support::spec::Spec;
use support::{
    MAYA, TOM, TestApp, app_with, build_on, claude_account, config, http_app, load_fixture_people,
    session_cx, sync_jobs,
};
use wrapt_app::ProcessRole;
use wrapt_app::seed::{self, Dataset};
use wrapt_core::principal::Role;
use wrapt_plugins_api::PluginsService;

/// The ids of every plugin whose manifest has `core: false`.
async fn non_core(t: &TestApp) -> Vec<String> {
    let cx = session_cx(t, MAYA, Role::Admin, 0);
    t.app
        .platform
        .plugins
        .list(&cx)
        .await
        .unwrap()
        .into_iter()
        .filter(|p| !p.core)
        .map(|p| p.id)
        .collect()
}

/// Persists `state` for `ids`; nothing refreshes a gate.
async fn persist(t: &TestApp, ids: &[String], state: &str) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = ANY($1)")
        .bind(ids)
        .bind(state)
        .execute(t.test.admin())
        .await
        .unwrap();
}

async fn count(t: &TestApp, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT count(*) FROM {table}")))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// A fresh app (a new process) over the database of `old`, with the persisted states.
async fn restart(old: TestApp) -> TestApp {
    let TestApp { test, app, .. } = old;
    drop(app);
    let cfg = config(&test, &[]);
    build_on(test, cfg, ProcessRole::Server, vec![]).await
}

pub(crate) async fn api(t: TestApp) -> Api {
    let app = http_app(&t);
    let spec = Spec::new(&wrapt_app::http::document(&t.app).unwrap());
    let maya = session(&t, &app, MAYA).await;
    let tom = session(&t, &app, TOM).await;
    Api {
        t,
        app,
        spec,
        maya,
        tom,
    }
}

async fn ok(api: &Api, verb: &str, uri: &str, body: Option<Value>) -> Value {
    let (status, _, body) = api.call(Some(&api.maya), verb, uri, body.as_ref()).await;
    assert!(status < 300, "{verb} {uri} answered {status}: {body}");
    body
}

/// What a core-only process must serve.
async fn serves_core(api: &Api) {
    ok(api, "GET", "/api/v1/bootstrap", None).await;
    ok(api, "GET", "/api/v1/inbox/items", None).await;
    ok(api, "GET", "/api/v1/review/proposals", None).await;
    ok(api, "GET", "/api/v1/search?q=weekly", None).await;
    ok(api, "GET", "/api/v1/threads?project=default", None).await;
    // The control plane's announce (OS4b): threads need an enabled runner profile.
    sqlx::query("WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING")
        .execute(api.t.test.admin())
        .await
        .unwrap();
    // A Claude account: a thread for a person with none is refused (OS5b-1).
    claude_account(&api.t).await;
    let thread = ok(
        api,
        "POST",
        "/api/v1/threads",
        Some(json!({"goal": "Summarize the weekly numbers", "project": "default"})),
    )
    .await;
    let key = thread["key"].as_str().unwrap().to_owned();
    ok(
        api,
        "POST",
        "/api/v1/comments",
        Some(json!({"subject": key, "body_md": "Started"})),
    )
    .await;
    // A non-core route is gone, with the stable code.
    for uri in [
        "/api/v1/tasks",
        "/api/v1/crm/pipelines",
        "/api/v1/notes/spaces",
    ] {
        let (status, _, body) = api.call(Some(&api.maya), "GET", uri, None).await;
        assert_eq!(status, 404, "{uri}: {body}");
        assert_eq!(body["module_code"], "plugin_unavailable", "{uri}: {body}");
    }
}

#[tokio::test]
async fn core_alone_seeds_serves_and_restarts_in_disabled_then_maintenance() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    let ids = non_core(&t).await;
    if cfg!(feature = "bundled-plugins") {
        assert!(
            ids.len() >= 8
                && ids.contains(&"tasks".to_owned())
                && !ids.contains(&"loops".to_owned()),
            "{ids:?}"
        );
    } else {
        assert!(ids.is_empty(), "the core is alone: {ids:?}");
    }
    persist(&t, &ids, "disabled").await;

    // A new process over the persisted states: no refresh by the test.
    let t = restart(t).await;
    sync_jobs(&t).await;
    seed::run(&t.app, Dataset::Sample).await.unwrap();
    for table in of_this_build(&[
        "tasks.task",
        "notes.note",
        "boards.board",
        "crm.company",
        "campaigns.campaign",
        "meetings.meeting",
        "product.dashboard",
        // Loops is core, but its only seeded loop writes into Notes.
        "loops.loop",
    ]) {
        assert_eq!(count(&t, table).await, 0, "{table} was seeded");
    }
    let a = api(t).await;
    serves_core(&a).await;

    // maintenance
    persist(&a.t, &ids, "maintenance").await;
    let t = restart(a.t).await;
    // What `serve` does at start (the seed above loaded the states itself).
    t.app.platform.load_plugin_states().await;
    let a = api(t).await;
    serves_core(&a).await;
}

/// The start writes it from what the build has. A release has no plugins of its own to list.
#[tokio::test]
async fn our_marketplace_is_there_from_the_start() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    t.app.platform.load_plugin_states().await;
    let a = api(t).await;
    let found = ok(&a, "GET", "/api/v1/marketplaces", None).await;
    let items = found["items"].as_array().unwrap();
    let ids: Vec<&str> = items.iter().map(|m| m["id"].as_str().unwrap()).collect();
    let bundled = cfg!(feature = "bundled-plugins").then_some("first-party");
    assert_eq!(
        ids,
        Vec::from_iter(["wrapt-official"].into_iter().chain(bundled))
    );
    let build = wrapt_plugins::official_marketplace().unwrap();
    assert_eq!(items[0]["url"], build.url);
    assert_eq!(items[0]["trust"], "first-party");
    assert_eq!(items[0]["keys"].as_array().unwrap().len(), build.keys.len());
    let no_keys = build.keys.is_empty().then_some("no_keys");
    assert_eq!(items[0]["unavailable"].as_str(), no_keys);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_comment_on_a_retained_note_is_unavailable_and_notes_policy_is_not_asked() {
    let t = app_with(vec![]).await;
    load_fixture_people(&t).await;
    // Pages are graph entities and a flush enqueues a job: the prefixes and queues are in the
    // database, as a server's startup leaves them.
    let system = wrapt_core::Ctx::system("core_only_start", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &system)
        .await
        .unwrap();
    sync_jobs(&t).await;
    let a = api(t).await;
    let space = ok(
        &a,
        "POST",
        "/api/v1/notes/spaces",
        Some(json!({"name": "Handbook", "kind": "workspace", "default_role": "viewer"})),
    )
    .await;
    let page = ok(
        &a,
        "POST",
        "/api/v1/notes",
        Some(json!({"space_id": space["id"], "title": "Rules", "markdown": "# Rules"})),
    )
    .await;
    let key = page["key"].as_str().unwrap().to_owned();
    let comment = Some(json!({"subject": key, "body_md": "Looks good"}));

    // Tom is a viewer: with Notes on, its policy refuses him (403 forbidden).
    let (status, _, body) = a
        .call(Some(&a.tom), "POST", "/api/v1/comments", comment.as_ref())
        .await;
    assert_eq!(status, 403, "{body}");

    let cx = session_cx(&a.t, MAYA, Role::Admin, 0);
    a.t.app
        .platform
        .plugins
        .disable(&cx, "notes")
        .await
        .unwrap();
    // Notes is not asked: the comment is unavailable (503), not forbidden and not created.
    for who in [&a.tom, &a.maya] {
        let (status, _, body) = a
            .call(Some(who), "POST", "/api/v1/comments", comment.as_ref())
            .await;
        assert_eq!(status, 503, "{body}");
    }
    assert_eq!(count(&a.t, "shell.comment").await, 0);
}
