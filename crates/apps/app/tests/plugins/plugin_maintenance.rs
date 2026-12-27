//! Maintenance and purge of a plugin through the composed app (PL1b, ADR-0115, plan task 5 and
//! amendments A1 and A4): a plugin that is not enabled keeps its privacy handler, so an erasure
//! request still fans out to it; a purge is refused while a privacy request is open, while a legal
//! hold applies to the plugin's data and while external deletions are pending, and is allowed
//! once they clear; the plugin's purge handler deletes all of its rows and the plugin is marked
//! `purged` (the real handlers of Meetings, PL5, and Tasks and Notes, PL7); a plugin without a handler answers
//! `plugin_purge_unsupported`. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::meetings_world;
use crate::support;

use meetings_world::world_with_files as world;
use support::integrations::Api;
use support::privacy::PrivacyApi;
use support::{MAYA, TestApp, session_cx};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::Role;
use wrapt_plugins_api::{PluginState, PluginsError, PluginsService, PurgeBlocker};
use wrapt_privacy_api::{
    EraseMode, Intake, RequestSource, RequestType, SubjectIdentifiers, SubjectKind,
};

fn admin(t: &TestApp) -> Ctx {
    session_cx(t, MAYA, Role::Admin, 0)
}

/// Writes the state directly (Meetings, Boards, Notes, Revenue, Tasks, Analytics and A/B Tests are among the removable plugins) and lets the gate read it.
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

async fn state_of(t: &TestApp, id: &str) -> String {
    sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

/// Verifies an erasure request and runs its jobs until the request is done. The privacy fixture
/// app has an in-memory object store, so the tombstone ledger can be written.
async fn verify_and_run(p: &PrivacyApi, id: Uuid) {
    let t = p.t();
    t.app.platform.privacy.verify(&admin(t), id).await.unwrap();
    p.drain().await;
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

async fn blockers(t: &TestApp, plugin: &str) -> Vec<PurgeBlocker> {
    match t
        .app
        .platform
        .plugins
        .purge(&admin(t), plugin, plugin)
        .await
    {
        Err(PluginsError::PurgeBlocked(b)) => b,
        other => panic!("expected a blocked purge, got {other:?}"),
    }
}

#[tokio::test]
async fn an_erasure_request_fans_out_to_a_plugin_in_maintenance() {
    let p = PrivacyApi::new().await;
    let t = p.t();
    force_state(t, "meetings", PluginState::Maintenance).await;
    let id = intake(t).await;
    verify_and_run(&p, id).await;

    let status: String = sqlx::query_scalar("SELECT status FROM privacy.request WHERE id = $1")
        .bind(id)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "completed");
    let task: String = sqlx::query_scalar(
        "SELECT status FROM privacy.request_task WHERE request_id = $1 AND module = 'meetings'",
    )
    .bind(id)
    .fetch_one(t.test.admin())
    .await
    .expect("the request has a task for the maintenance plugin's handler");
    assert_eq!(task, "done");
}

#[tokio::test]
async fn a_purge_is_refused_while_a_privacy_request_is_open_and_allowed_after() {
    let w = world().await;
    let t = &w.api.t;
    force_state(t, "meetings", PluginState::Maintenance).await;
    let id = intake(t).await;
    assert!(
        blockers(t, "meetings")
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::OpenPrivacyRequest { count: 1 })),
        "an open request blocks the purge"
    );
    assert_eq!(state_of(t, "meetings").await, "maintenance");
    assert!(count(t, "SELECT count(*) FROM meetings.meeting").await > 0);

    t.app
        .platform
        .privacy
        .reject(&admin(t), id, "not a real request")
        .await
        .unwrap();
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}

#[tokio::test]
async fn a_purge_is_refused_while_a_legal_hold_applies_to_the_plugins_data() {
    let w = world().await;
    let t = &w.api.t;
    force_state(t, "meetings", PluginState::Maintenance).await;
    let hold = t
        .app
        .platform
        .privacy
        .place_hold(&admin(t), &w.key, "litigation")
        .await
        .unwrap();
    assert!(
        blockers(t, "meetings")
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::LegalHold { count: 1 })),
        "a hold on a meeting blocks the purge"
    );
    assert!(count(t, "SELECT count(*) FROM meetings.meeting").await > 0);

    t.app
        .platform
        .privacy
        .release_hold(&admin(t), hold.id, "case closed")
        .await
        .unwrap();
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}

#[tokio::test]
async fn a_purge_is_refused_while_external_deletions_are_pending_then_allowed() {
    let p = PrivacyApi::new().await;
    let t = p.t();
    force_state(t, "meetings", PluginState::Maintenance).await;
    // A finished erasure whose meetings task still waits for its files and search documents.
    let id = intake(t).await;
    verify_and_run(&p, id).await;
    sqlx::query(
        "UPDATE privacy.request_task SET status = 'waiting' WHERE request_id = $1 AND module = 'meetings'",
    )
    .bind(id)
    .execute(t.test.admin())
    .await
    .unwrap();
    let got = blockers(t, "meetings").await;
    assert!(
        got.iter().any(|b| matches!(
            b,
            PurgeBlocker::PendingExternalDeletion { store, count: 1 } if store == "meetings"
        )),
        "{got:?}"
    );
    assert_eq!(state_of(t, "meetings").await, "maintenance");

    sqlx::query(
        "UPDATE privacy.request_task SET status = 'done' WHERE request_id = $1 AND module = 'meetings'",
    )
    .bind(id)
    .execute(t.test.admin())
    .await
    .unwrap();
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}

#[tokio::test]
async fn purge_calls_the_plugins_handler_which_deletes_all_rows_and_marks_it_purged() {
    let w = world().await;
    let t = &w.api.t;
    force_state(t, "meetings", PluginState::Maintenance).await;
    assert!(count(t, "SELECT count(*) FROM meetings.meeting").await > 0);
    assert!(count(t, "SELECT count(*) FROM meetings.participant").await > 0);

    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert_eq!(state_of(t, "meetings").await, "purged");
    for table in ["meeting", "participant", "transcript_segment"] {
        assert_eq!(
            count(t, &format!("SELECT count(*) FROM meetings.{table}")).await,
            0,
            "meetings.{table} still has rows"
        );
    }
}

#[tokio::test]
async fn a_plugin_without_a_purge_handler_answers_plugin_purge_unsupported_over_rest() {
    let api = Api::new_with_files(&[]).await;
    let t = &api.t;
    // A synthetic plugin with no purge handler (no first-party module stands for "has none": each
    // becomes removable with a handler as its PL7 lane lands).
    let fixture = "fixture-fixed";
    sqlx::query(
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version, state) \
         VALUES ($1, 'first-party', 'native', 'module', '0.0.0', 'maintenance')",
    )
    .bind(fixture)
    .execute(t.test.admin())
    .await
    .unwrap();
    let (status, _, body) = api
        .call(
            Some(&api.maya),
            "POST",
            &format!("/api/v1/plugins/{fixture}:purge"),
            Some(&serde_json::json!({"confirm": fixture})),
        )
        .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["module_code"], "plugin_purge_unsupported", "{body}");
    assert_eq!(state_of(t, fixture).await, "maintenance");
}

#[tokio::test]
async fn a_purge_is_refused_while_a_hold_applies_to_an_entity_linked_to_the_plugins_data() {
    let w = world().await;
    let t = &w.api.t;
    force_state(t, "meetings", PluginState::Maintenance).await;
    // A fictional CRM company linked to the meeting (ADR-0019: a hold on it protects the data
    // about it that other modules keep).
    let company: Uuid = sqlx::query_scalar(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility) \
         VALUES (gen_random_uuid(), 'C', 9001, 'crm', 'company', 'Example Corp', 'org') RETURNING id",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    let meeting: Uuid = sqlx::query_scalar(
        "SELECT id FROM graph.entity WHERE module = 'meetings' AND state = 'active' LIMIT 1",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via) \
         SELECT gen_random_uuid(), $1, $2, (SELECT kind FROM graph.link_kind \
             WHERE allowed_from IS NULL AND allowed_to IS NULL LIMIT 1), 'test', \
             $3, '{}'::jsonb",
    )
    .bind(company)
    .bind(meeting)
    .bind(MAYA.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    let hold = t
        .app
        .platform
        .privacy
        .place_hold(&admin(t), "C-9001", "litigation")
        .await
        .unwrap();
    assert!(
        blockers(t, "meetings")
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::LegalHold { count } if *count >= 1)),
        "a hold on a linked company blocks the purge"
    );
    assert!(count(t, "SELECT count(*) FROM meetings.meeting").await > 0);

    t.app
        .platform
        .privacy
        .release_hold(&admin(t), hold.id, "case closed")
        .await
        .unwrap();
    let view = t
        .app
        .platform
        .plugins
        .purge(&admin(t), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
}

#[tokio::test]
async fn enabling_meetings_again_clears_the_purge_fence_before_the_gate_opens() {
    let api = Api::new_with_files(&[]).await;
    let t = &api.t;
    force_state(t, "meetings", PluginState::Maintenance).await;
    // A purge that failed half way leaves the fence set.
    sqlx::query("UPDATE meetings.purge_fence SET purging_since = now()")
        .execute(t.test.admin())
        .await
        .unwrap();
    let view = t
        .app
        .platform
        .plugins
        .enable(&admin(t), "meetings")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Enabled);
    // The hook clears the fence on a spawned task and then opens the gate (bounded wait).
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("meetings") && waited < 100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("meetings"), "the gate opened");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM meetings.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        0,
        "the fence is clear once the gate is open"
    );
}

#[tokio::test]
async fn a_paused_enable_does_not_reopen_the_gate_or_clear_the_fence_after_a_remove_and_a_purge() {
    use std::sync::Arc;
    use tokio::sync::Notify;
    let api = Api::new_with_files(&[]).await;
    let t = &api.t;
    force_state(t, "meetings", PluginState::Maintenance).await;
    let gate = &t.app.platform.plugin_gate;
    let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    {
        let (entered, release) = (entered.clone(), release.clone());
        gate.wrap_enable("meetings", move |inner| {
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
    plugins.enable(&admin(t), "meetings").await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), entered.notified())
        .await
        .expect("the enable step started");
    // While the step is paused: the plugin is disabled, removed and purged.
    plugins.disable(&admin(t), "meetings").await.unwrap();
    plugins.remove(&admin(t), "meetings").await.unwrap();
    let view = plugins
        .purge(&admin(t), "meetings", "meetings")
        .await
        .unwrap();
    assert_eq!(view.state, PluginState::Purged);
    assert!(!gate.module_enabled("meetings"));

    // The old enable finishes now: it must change nothing.
    release.notify_one();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!gate.module_enabled("meetings"), "the gate stays closed");
    assert_eq!(state_of(t, "meetings").await, "purged");
    assert_eq!(
        count(
            t,
            "SELECT count(*) FROM meetings.purge_fence WHERE purging_since IS NOT NULL"
        )
        .await,
        1,
        "the stale enable did not clear the purge fence"
    );
}

// ---- Tasks (PL7): the same blockers, then the real handler ---------------------------------------------

async fn purge_tasks(t: &TestApp) -> PluginState {
    t.app
        .platform
        .plugins
        .purge(&admin(t), "tasks", "tasks")
        .await
        .unwrap()
        .state
}

#[tokio::test]
async fn a_tasks_purge_is_refused_while_a_privacy_request_is_open_and_allowed_after() {
    let api = Api::new_with_files(&[]).await;
    let t = &api.t;
    force_state(t, "tasks", PluginState::Maintenance).await;
    let id = intake(t).await;
    assert!(
        blockers(t, "tasks")
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::OpenPrivacyRequest { count: 1 })),
        "an open request blocks the purge"
    );
    assert_eq!(state_of(t, "tasks").await, "maintenance");
    t.app
        .platform
        .privacy
        .reject(&admin(t), id, "not a real request")
        .await
        .unwrap();
    assert_eq!(purge_tasks(t).await, PluginState::Purged);
}

#[tokio::test]
async fn a_tasks_purge_is_refused_while_a_legal_hold_applies_to_a_task() {
    let api = Api::new_with_files(&[]).await;
    let t = &api.t;
    let (status, _, made) = api
        .call(
            Some(&api.maya),
            "POST",
            "/api/v1/tasks",
            Some(&serde_json::json!({"title": "Held task"})),
        )
        .await;
    assert_eq!(status, 201, "{made}");
    let key = made["key"].as_str().unwrap().to_owned();
    force_state(t, "tasks", PluginState::Maintenance).await;
    let hold = t
        .app
        .platform
        .privacy
        .place_hold(&admin(t), &key, "litigation")
        .await
        .unwrap();
    assert!(
        blockers(t, "tasks")
            .await
            .iter()
            .any(|b| matches!(b, PurgeBlocker::LegalHold { count: 1 })),
        "a hold on a task blocks the purge"
    );
    assert!(count(t, "SELECT count(*) FROM tasks.task").await > 0);
    t.app
        .platform
        .privacy
        .release_hold(&admin(t), hold.id, "case closed")
        .await
        .unwrap();
    assert_eq!(purge_tasks(t).await, PluginState::Purged);
}

#[tokio::test]
async fn a_tasks_purge_is_refused_while_external_deletions_are_pending_then_allowed() {
    let p = PrivacyApi::new().await;
    let t = p.t();
    force_state(t, "tasks", PluginState::Maintenance).await;
    let id = intake(t).await;
    verify_and_run(&p, id).await;
    sqlx::query(
        "UPDATE privacy.request_task SET status = 'waiting' WHERE request_id = $1 AND module = 'tasks'",
    )
    .bind(id)
    .execute(t.test.admin())
    .await
    .unwrap();
    let got = blockers(t, "tasks").await;
    assert!(
        got.iter().any(|b| matches!(
            b,
            PurgeBlocker::PendingExternalDeletion { store, count: 1 } if store == "tasks"
        )),
        "{got:?}"
    );
    sqlx::query(
        "UPDATE privacy.request_task SET status = 'done' WHERE request_id = $1 AND module = 'tasks'",
    )
    .bind(id)
    .execute(t.test.admin())
    .await
    .unwrap();
    assert_eq!(purge_tasks(t).await, PluginState::Purged);
}

#[tokio::test]
async fn enabling_tasks_again_clears_the_purge_fence_before_the_gate_opens() {
    let api = Api::new_with_files(&[]).await;
    let t = &api.t;
    force_state(t, "tasks", PluginState::Maintenance).await;
    // A purge that failed half way leaves the fence set.
    sqlx::query("UPDATE tasks.purge_fence SET purging_since = now()")
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugins
        .enable(&admin(t), "tasks")
        .await
        .unwrap();
    let gate = &t.app.platform.plugin_gate;
    let mut waited = 0;
    while !gate.module_enabled("tasks") && waited < 100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        waited += 1;
    }
    assert!(gate.module_enabled("tasks"), "the gate opened");
    let set: bool = sqlx::query_scalar("SELECT purging_since IS NOT NULL FROM tasks.purge_fence")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert!(!set, "the enable cleared the fence before the gate opened");
}
