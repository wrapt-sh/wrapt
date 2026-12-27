//! Notes as a removable plugin through the composed app (PL7 plan T1): with Notes `disabled`, in
//! `maintenance` and `purged` its routes answer 404 `plugin_unavailable`, its MCP tools are
//! absent, the collaboration socket upgrade is refused and search has no `N-` document, while the
//! other modules keep working and a comment on a retained note answers 503; a purge through the
//! real handler deletes every Notes row, file and search document and keeps the tombstones; a
//! failed purge leaves the fence and a C15 erasure still completes; `purged` cannot be enabled;
//! the previous release's start-up check passes in the three states. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::n1_check;
use crate::support;

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::integrations::{Api, Session};
use support::mcp::{list, pat, tool_names};
use support::privacy::PrivacyApi;
use support::{MAYA, TestApp, send, session_cx};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService};
use wrapt_privacy_api::{
    EraseMode, Intake, RequestSource, RequestType, SubjectIdentifiers, SubjectKind,
};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const HOST: &str = "localhost:5173";
const WORD: &str = "zebracorn";
const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
];

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

/// Writes the state directly and lets the gate read it.
async fn force_state(t: &TestApp, id: &str, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

async fn count(t: &TestApp, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn settle(t: &TestApp) {
    for _ in 0..2 {
        drain_until_idle(
            &t.app.jobs,
            t.test.db(),
            DrainOptions::new().with_clock(t.clock.clone()),
        )
        .await
        .unwrap();
        wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
            .await
            .unwrap();
    }
}

struct World {
    api: Api,
    key: String,
    id: Uuid,
    child_key: String,
}

impl World {
    fn t(&self) -> &TestApp {
        &self.api.t
    }

    async fn call(&self, who: &Session, verb: &str, uri: &str, body: Option<&Value>) -> Value {
        let (status, _, value) = self.api.call(Some(who), verb, uri, body).await;
        assert!(status < 300, "{verb} {uri}: {status} {value}");
        value
    }
}

/// The app with a real object store, a workspace space, a page with a child, an uploaded file and
/// search and events settled.
async fn world() -> World {
    let api = Api::new_with_files(&[]).await;
    let space = {
        let (status, _, body) = api
            .call(
                Some(&api.maya),
                "POST",
                "/api/v1/notes/spaces",
                Some(&json!({"name": "Handbook", "kind": "workspace"})),
            )
            .await;
        assert_eq!(status, 201, "{body}");
        body
    };
    let page = |title: &str, parent: Option<&str>| {
        let mut body = json!({
            "space_id": space["id"], "title": title,
            "markdown": format!("# {title}\n\nThe {WORD} plan.")
        });
        if let Some(parent) = parent {
            body["parent"] = json!(parent);
        }
        body
    };
    let (status, _, root) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/notes",
            Some(&page("Zebracorn roadmap", None)),
        )
        .await;
    assert_eq!(status, 201, "{root}");
    let key = root["key"].as_str().unwrap().to_owned();
    let (status, _, child) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/notes",
            Some(&page("Zebracorn details", Some(&key))),
        )
        .await;
    assert_eq!(status, 201, "{child}");
    let (status, _, upload) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/files/uploads",
            Some(&json!({
                "filename": "fictional.png", "content_type": "image/png", "size": 64,
                "purpose": "attachment", "owner_ref": key,
            })),
        )
        .await;
    assert_eq!(status, 201, "{upload}");
    let id: Uuid = sqlx::query_scalar("SELECT id FROM notes.note WHERE number = $1")
        .bind(key.trim_start_matches("N-").parse::<i64>().unwrap())
        .fetch_one(api.t.test.admin())
        .await
        .unwrap();
    // The job that links the child page in its parent's document waits for a collaboration leader.
    // This app runs none, so every world would wait for all of its attempts, 90 seconds.
    api.t
        .app
        .jobs
        .cancel_by_kind_prefix(api.t.test.db(), &admin(&api.t), "notes.child_block")
        .await
        .unwrap();
    settle(&api.t).await;
    World {
        api,
        key,
        id,
        child_key: child["key"].as_str().unwrap().to_owned(),
    }
}

async fn search_refs(w: &World, q: &str) -> Vec<String> {
    let (status, _, body) = w
        .api
        .call(
            Some(&w.api.maya),
            "GET",
            &format!("/api/v1/search?q={q}"),
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

async fn tools_of(w: &World) -> Vec<String> {
    let token = pat(w.t(), MAYA).await;
    let res = send(&w.api.app, list(HOST, Some(&token)), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    tool_names(&support::body_json(res).await)
}

async fn ref_state(w: &World, key: &str) -> String {
    let uri = format!("/api/v1/refs:resolve?refs={key}");
    let (status, _, body) = w.api.call(Some(&w.api.maya), "GET", &uri, None).await;
    assert_eq!(status, 200, "{body}");
    body["items"][0]["state"].as_str().unwrap().to_owned()
}

/// Purges Notes, sweeping the files between the attempts a purge asks for: a fresh pending
/// upload keeps `remaining` above zero until `files.sweep` has run (the Boards change to Files).
async fn purge_swept(t: &TestApp) -> wrapt_plugins_api::PluginView {
    for _ in 0..4 {
        match t
            .app
            .platform
            .plugins
            .purge(&admin(t), "notes", "notes")
            .await
        {
            Ok(view) => return view,
            Err(PluginsError::PurgeFailed) => {
                // The erased upload's bytes are removed after the upload URL lifetime.
                t.clock.advance(jiff::SignedDuration::from_hours(3));
                let jobs = t.app.platform.late_jobs.get().unwrap();
                let cx = Ctx::system("test", t.clock.clone());
                let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_files::SCHEMA, &cx)
                    .await
                    .unwrap();
                jobs.enqueue(
                    &mut tx,
                    wrapt_jobs::JobDraft::new("files.sweep", &json!({})),
                )
                .await
                .unwrap();
                tx.commit().await.unwrap();
                settle(t).await;
            }
            Err(other) => panic!("the purge failed: {other:?}"),
        }
    }
    panic!("the purge never finished");
}

async fn purge(w: &World) {
    let t = w.t();
    force_state(t, "notes", PluginState::Maintenance).await;
    let view = purge_swept(t).await;
    assert_eq!(view.state, PluginState::Purged);
}

async fn data_tables(t: &TestApp) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'notes' \
         AND table_type = 'BASE TABLE' AND table_name NOT IN ('purge_fence', '_sqlx_migrations') \
         ORDER BY 1",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn notes_is_unavailable_and_the_other_modules_work_in_every_state_but_enabled() {
    let w = world().await;
    assert_eq!(
        ref_state(&w, &w.key).await,
        "active",
        "enabled: it resolves"
    );
    assert!(
        search_refs(&w, WORD)
            .await
            .iter()
            .any(|r| r.starts_with("N-")),
        "enabled: search has the pages"
    );
    assert!(
        tools_of(&w).await.iter().any(|n| n.starts_with("notes_")),
        "enabled: the tools are listed"
    );
    let maya = &w.api.maya;
    let tom = &w.api.tom;

    for (i, state) in STATES.into_iter().enumerate() {
        force_state(w.t(), "notes", state).await;
        let at = format!("{state:?}");

        for route in [
            format!("/api/v1/notes/{}", w.key),
            "/api/v1/notes".to_owned(),
            "/api/v1/notes/spaces".to_owned(),
        ] {
            let (status, _, body) = w.api.call(Some(tom), "GET", &route, None).await;
            assert_eq!(status, 404, "{at} {route}: {body}");
            assert_eq!(body["module_code"], "plugin_unavailable", "{at}: {body}");
        }
        let names = tools_of(&w).await;
        assert!(
            names.iter().all(|n| !n.starts_with("notes_")),
            "{at}: {names:?}"
        );
        let refs = search_refs(&w, WORD).await;
        assert!(refs.iter().all(|r| !r.starts_with("N-")), "{at}: {refs:?}");
        assert_eq!(ref_state(&w, &w.key).await, "unavailable", "{at}");

        // Other modules.
        let task = w
            .call(
                maya,
                "POST",
                "/api/v1/tasks",
                Some(&json!({"title": format!("Task during {at}")})),
            )
            .await;
        assert!(task["key"].as_str().unwrap().starts_with("T-"), "{task}");
        let company = w
            .call(
                maya,
                "POST",
                "/api/v1/companies",
                Some(&json!({"name": format!("Acme {i} Example")})),
            )
            .await;
        w.call(
            maya,
            "GET",
            &format!("/api/v1/companies/{}", company["key"].as_str().unwrap()),
            None,
        )
        .await;
        let board = w
            .call(
                maya,
                "POST",
                "/api/v1/boards",
                Some(&json!({"title": format!("Board {i}")})),
            )
            .await;
        assert!(board["key"].as_str().unwrap().starts_with("B-"), "{board}");
        // The control plane's announce (OS4b): threads need an enabled runner profile.
        sqlx::query("WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING")
            .execute(w.t().test.admin())
            .await
            .unwrap();
        // A Claude account: a thread for a person with none is refused (OS5b-1).
        support::claude_account(w.t()).await;
        let thread = w
            .call(
                maya,
                "POST",
                "/api/v1/threads",
                Some(&json!({"goal": "Summarize the numbers", "project": "default"})),
            )
            .await;
        assert!(
            thread["key"].as_str().unwrap().starts_with("TH-"),
            "{thread}"
        );
        for uri in [
            "/api/v1/inbox/items",
            "/api/v1/inbox/counts",
            "/api/v1/bootstrap",
            "/api/v1/tasks",
        ] {
            w.call(maya, "GET", uri, None).await;
        }
        w.call(
            maya,
            "POST",
            "/api/v1/comments",
            Some(&json!({"subject": task["key"], "body_md": "Fine"})),
        )
        .await;
        // A comment on a retained note: unavailable, not forbidden and not created.
        if state != PluginState::Purged {
            let (status, _, body) = w
                .api
                .call(
                    Some(maya),
                    "POST",
                    "/api/v1/comments",
                    Some(&json!({"subject": w.key, "body_md": "Hello"})),
                )
                .await;
            assert_eq!(status, 503, "{at}: {body}");
        }
    }
}

#[tokio::test]
async fn the_collaboration_socket_upgrade_is_refused_in_every_state_but_enabled() {
    let t = support::app_with(vec![]).await;
    support::load_fixture_people(&t).await;
    let (app, _tasks) = support::http_app_with_extensions(&t);
    let cookie = support::sign_in(&app, MAYA).await;
    let enabled = send(&app, support::get_with("/api/v1/collab", &cookie), None)
        .await
        .status();
    assert_ne!(enabled, StatusCode::NOT_FOUND, "the socket route exists");
    for state in STATES {
        force_state(&t, "notes", state).await;
        let res = send(&app, support::get_with("/api/v1/collab", &cookie), None).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{state:?}");
        let body = support::body_json(res).await;
        assert_eq!(
            body["module_code"], "plugin_unavailable",
            "{state:?}: {body}"
        );
    }
}

#[tokio::test]
async fn retained_notes_events_do_not_park_or_block_any_consumer_while_notes_is_not_enabled() {
    let w = world().await;
    let t = w.t();
    // A fresh note whose events are still in the outbox when Notes stops being enabled.
    let space: Value = w
        .call(&w.api.maya, "GET", "/api/v1/notes/spaces", None)
        .await;
    let space_id = space["items"][0]["id"].clone();
    w.call(
        &w.api.maya,
        "POST",
        "/api/v1/notes",
        Some(&json!({"space_id": space_id, "title": "Late page", "markdown": "late"})),
    )
    .await;
    for state in [PluginState::Disabled, PluginState::Maintenance] {
        force_state(t, "notes", state).await;
        let report = wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
            .await
            .unwrap();
        assert!(
            report.parked.values().all(|n| *n == 0),
            "{state:?}: {report:?}"
        );
        assert!(report.blocked.is_empty(), "{state:?}: {report:?}");
    }
}

#[tokio::test]
async fn a_purge_through_the_real_handler_deletes_everything_and_keeps_the_tombstones() {
    let w = world().await;
    let t = w.t();
    assert!(count(t, "SELECT count(*) FROM notes.note").await >= 2);
    assert!(
        count(
            t,
            "SELECT count(*) FROM files.object WHERE owner_prefix LIKE 'notes/%'"
        )
        .await
            >= 1,
        "the page has a file"
    );
    assert!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'notes'"
        )
        .await
            >= 1
    );
    purge(&w).await;

    for table in data_tables(t).await {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM notes.\"{table}\"")).await,
            0,
            "notes.{table}"
        );
    }
    // Only the fence row stays.
    assert_eq!(count(t, "SELECT count(*) FROM notes.purge_fence").await, 1);
    let tombstone: (String, String) =
        sqlx::query_as("SELECT state, title FROM graph.entity WHERE id = $1")
            .bind(w.id)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(tombstone, ("purged".to_owned(), String::new()));
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM graph.link l JOIN graph.entity e \
             ON e.id IN (l.from_id, l.to_id) WHERE e.module = 'notes'"
        )
        .await,
        0,
        "no link of a Notes entity"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM search.document WHERE module = 'notes'"
        )
        .await,
        0
    );
    assert!(
        search_refs(&w, WORD)
            .await
            .iter()
            .all(|r| !r.starts_with("N-"))
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM files.object WHERE owner_prefix LIKE 'notes/%' \
             AND status <> 'deleted'"
        )
        .await,
        0,
        "no live file under notes/"
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM jobs.job WHERE kind LIKE 'notes.%' \
             AND state IN ('available', 'retryable')"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM events.outbox WHERE module = 'notes' AND feed_seq IS NULL"
        )
        .await,
        0
    );
    let state: String = sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = 'notes'")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "purged");
    // Other modules still work, and the key of a purged note answers unavailable, not a 500.
    assert_eq!(ref_state(&w, &w.child_key).await, "unavailable");
    w.call(
        &w.api.maya,
        "POST",
        "/api/v1/tasks",
        Some(&json!({"title": "After the purge"})),
    )
    .await;
    n1_check::assert_the_previous_release_starts(&t.test, "notes").await;
}

#[tokio::test]
async fn a_repeated_purge_answers_plugin_not_in_maintenance_and_purged_cannot_be_enabled() {
    let w = world().await;
    purge(&w).await;
    let t = w.t();
    let err = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "notes", "notes")
        .await
        .unwrap_err();
    assert_eq!(err, PluginsError::NotInMaintenance);
    let (status, _, body) = w
        .api
        .call(
            Some(&w.api.maya),
            "POST",
            "/api/v1/plugins/notes:purge",
            Some(&json!({"confirm": "notes"})),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["module_code"], "plugin_not_in_maintenance", "{body}");
    let err = t
        .app
        .platform
        .plugins
        .enable(&admin(t), "notes")
        .await
        .unwrap_err();
    assert!(matches!(err, PluginsError::InvalidState(_)), "{err:?}");
    assert!(!t.app.platform.plugin_gate.module_enabled("notes"));
}

/// An erasure request for a fictional external person, `received`.
async fn intake(t: &TestApp) -> Uuid {
    let identifiers = SubjectIdentifiers {
        kind: SubjectKind::ExternalPerson,
        user_ids: vec![],
        emails: vec!["rowan.vale@wrapt.example".to_owned()],
        names: vec![],
        handles: vec![],
        person_refs: vec![],
        visitor_ids: vec![],
        stripe_customer_ids: vec![],
        user_ids_by_namespace: Default::default(),
        anonymous_ids_by_namespace: Default::default(),
    };
    t.app
        .platform
        .privacy
        .intake(
            &admin(t),
            Intake {
                request_type: RequestType::Erasure,
                subject_kind: SubjectKind::ExternalPerson,
                identifiers,
                erase_mode: Some(EraseMode::Delete),
                source: RequestSource::Admin,
                received_at: None,
                notes: None,
            },
        )
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn a_failed_purge_leaves_maintenance_and_the_fence_and_a_c15_erasure_still_completes() {
    let p = PrivacyApi::new().await;
    let t = p.t();
    force_state(t, "notes", PluginState::Maintenance).await;
    // A running Notes job makes the purge fail after it set the fence.
    let jobs = t.app.platform.late_jobs.get().unwrap();
    let cx = Ctx::system("test", t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(t.test.db(), wrapt_notes::SCHEMA, &cx)
        .await
        .unwrap();
    jobs.enqueue(
        &mut tx,
        wrapt_jobs::JobDraft::new("notes.project", &json!({})),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE jobs.job SET state = 'running' WHERE kind = 'notes.project'")
        .execute(t.test.admin())
        .await
        .unwrap();
    let err = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "notes", "notes")
        .await
        .unwrap_err();
    assert!(matches!(err, PluginsError::PurgeFailed), "{err:?}");
    let state: String = sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = 'notes'")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "maintenance");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM notes.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1,
        "the fence stays set"
    );

    // A C15 erasure still fans out to Notes and completes under the fence.
    let id = intake(t).await;
    t.app.platform.privacy.verify(&admin(t), id).await.unwrap();
    p.drain().await;
    let status: String = sqlx::query_scalar("SELECT status FROM privacy.request WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "completed");
    let task: String = sqlx::query_scalar(
        "SELECT status FROM privacy.request_task WHERE request_id = $1 AND module = 'notes'",
    )
    .bind(id)
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert!(
        ["completed", "done", "not_applicable"].contains(&task.as_str()),
        "{task}"
    );
}

#[tokio::test]
async fn enabling_notes_again_clears_the_purge_fence_before_the_gate_opens() {
    let w = world().await;
    let t = w.t();
    force_state(t, "notes", PluginState::Maintenance).await;
    sqlx::query("UPDATE notes.purge_fence SET purging_since = now()")
        .execute(t.test.admin())
        .await
        .unwrap();
    let view = t
        .app
        .platform
        .plugins
        .enable(&admin(t), "notes")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Enabled);
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("notes") && waited < 100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("notes"), "the gate opened");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM notes.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        0,
        "the fence is clear once the gate is open"
    );
    // Writes work again.
    let space = w
        .call(&w.api.maya, "GET", "/api/v1/notes/spaces", None)
        .await;
    w.call(
        &w.api.maya,
        "POST",
        "/api/v1/notes",
        Some(&json!({"space_id": space["items"][0]["id"], "title": "Again", "markdown": "x"})),
    )
    .await;
}

#[tokio::test]
async fn a_paused_enable_does_not_reopen_the_gate_or_clear_the_fence_after_a_remove_and_a_purge() {
    use std::sync::Arc;
    use tokio::sync::Notify;
    let w = world().await;
    let t = w.t();
    force_state(t, "notes", PluginState::Maintenance).await;
    let gate = &t.app.platform.plugin_gate;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    {
        let (entered, release) = (entered.clone(), release.clone());
        gate.wrap_enable("notes", move |inner| {
            Arc::new(move |started| {
                let (inner, entered, release) = (inner.clone(), entered.clone(), release.clone());
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                    inner(started).await
                })
            })
        });
    }
    let plugins = &t.app.platform.plugins;
    plugins.enable(&admin(t), "notes").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
        .await
        .expect("the enable step started");
    plugins.disable(&admin(t), "notes").await.unwrap();
    plugins.remove(&admin(t), "notes").await.unwrap();
    let view = purge_swept(t).await;
    assert_eq!(view.state, PluginState::Purged);
    assert!(!gate.module_enabled("notes"));

    release.notify_one();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!gate.module_enabled("notes"), "the gate stays closed");
    let state: String = sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = 'notes'")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "purged");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM notes.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1,
        "the stale enable did not clear the purge fence"
    );
}
