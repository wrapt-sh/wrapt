//! The automatic switch to multi-project mode (projects-default-on T2). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use serde_json::json;
use support::{FakeAdoption, World};
use wrapt_projects::AutoActivation;
use wrapt_projects_api::NotReady;
use wrapt_settings::{SettingPatch, SettingsError};

async fn setting_version(w: &World) -> Option<i64> {
    sqlx::query_scalar("SELECT version FROM settings.value WHERE key = 'projects.isolation'")
        .fetch_optional(w.test.admin())
        .await
        .unwrap()
}

async fn activate_audit_count(w: &World) -> usize {
    w.audit_actions()
        .await
        .iter()
        .filter(|a| *a == "projects.isolation.activate")
        .count()
}

#[tokio::test]
async fn not_ready_names_the_module_and_changes_nothing() {
    let w = World::new().await;
    w.all_ready();
    w.projects
        .register_adoption(FakeAdoption::new("tasks", false));
    let out = w
        .projects
        .auto_activate_isolation(&w.system())
        .await
        .unwrap();
    assert_eq!(
        out,
        AutoActivation::NotReady(vec![NotReady {
            what: "tasks".into(),
            reason: "not_adopted".into()
        }])
    );
    assert!(!w.projects.isolation_on());
    assert_eq!(setting_version(&w).await, None);
    assert_eq!(activate_audit_count(&w).await, 0);
}

#[tokio::test]
async fn ready_activates_once_with_one_system_audit_entry() {
    let w = World::new().await;
    w.all_ready();
    let before = w.cache.all.load(Ordering::SeqCst);
    let out = w
        .projects
        .auto_activate_isolation(&w.system())
        .await
        .unwrap();
    assert_eq!(out, AutoActivation::Activated);
    assert!(w.projects.isolation_on());
    assert!(
        w.cache.all.load(Ordering::SeqCst) > before,
        "caches evicted"
    );
    assert_eq!(activate_audit_count(&w).await, 1);
    let details = w.audit_details("projects.isolation.activate").await;
    assert_eq!(details["automatic"], json!(true));
    assert_eq!(details["setting"], json!("projects.isolation"));
    let actor: serde_json::Value = sqlx::query_scalar(
        "SELECT actor FROM audit.entry WHERE action = 'projects.isolation.activate'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(actor["type"], json!("system"));
}

#[tokio::test]
async fn later_calls_are_already_on_and_write_nothing() {
    let w = World::new().await;
    w.all_ready();
    assert_eq!(
        w.projects
            .auto_activate_isolation(&w.system())
            .await
            .unwrap(),
        AutoActivation::Activated
    );
    let version = setting_version(&w).await;
    for _ in 0..2 {
        assert_eq!(
            w.projects
                .auto_activate_isolation(&w.system())
                .await
                .unwrap(),
            AutoActivation::AlreadyOn
        );
    }
    assert_eq!(activate_audit_count(&w).await, 1);
    assert_eq!(setting_version(&w).await, version);
}

#[tokio::test]
async fn a_later_ready_state_activates() {
    let w = World::new().await;
    w.all_ready();
    let tasks = FakeAdoption::new("tasks", false);
    w.projects.register_adoption(tasks.clone());
    assert!(matches!(
        w.projects
            .auto_activate_isolation(&w.system())
            .await
            .unwrap(),
        AutoActivation::NotReady(_)
    ));
    assert!(!w.projects.isolation_on());
    tasks.adopted.store(true, Ordering::SeqCst);
    assert_eq!(
        w.projects
            .auto_activate_isolation(&w.system())
            .await
            .unwrap(),
        AutoActivation::Activated
    );
    assert!(w.projects.isolation_on());
}

#[tokio::test]
async fn there_is_no_switch_back() {
    let w = World::new().await;
    w.all_ready();
    let tasks = FakeAdoption::new("tasks", true);
    w.projects.register_adoption(tasks.clone());
    assert_eq!(
        w.projects
            .auto_activate_isolation(&w.system())
            .await
            .unwrap(),
        AutoActivation::Activated
    );
    tasks.adopted.store(false, Ordering::SeqCst);
    assert_eq!(
        w.projects
            .auto_activate_isolation(&w.system())
            .await
            .unwrap(),
        AutoActivation::AlreadyOn
    );
    assert!(w.projects.isolation_on());
}

#[tokio::test]
async fn the_generic_settings_api_still_refuses_the_key() {
    let w = World::new().await;
    w.all_ready();
    w.projects
        .auto_activate_isolation(&w.system())
        .await
        .unwrap();
    let err = w
        .settings
        .update(
            &w.admin(),
            "projects.isolation",
            SettingPatch::Merge(json!(false)),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, SettingsError::Guarded(_)));
    assert!(w.projects.isolation_on());
}

#[tokio::test]
async fn a_value_written_by_another_process_is_reloaded_and_not_rewritten() {
    let w = World::new().await;
    w.all_ready();
    assert!(!w.projects.isolation_on());
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at) \
         VALUES ('projects.isolation', 'true'::jsonb, 1, NULL, now())",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    // The in-memory snapshot is stale: still off until the call reloads it.
    assert!(!w.projects.isolation_on());
    assert_eq!(
        w.projects
            .auto_activate_isolation(&w.system())
            .await
            .unwrap(),
        AutoActivation::AlreadyOn
    );
    assert!(w.projects.isolation_on());
    assert_eq!(activate_audit_count(&w).await, 0);
    assert_eq!(setting_version(&w).await, Some(1));
}
