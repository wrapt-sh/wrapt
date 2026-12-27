//! The guarded `projects.isolation` setting and `:activateIsolation` (PJ1a T3/T6 logic). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use serde_json::json;
use support::{FakeAdoption, MAYA, MODULES, Platform, TOM, World};
use wrapt_core::HasErrorCode;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_projects_api::{NotReady, ProjectsError, ProjectsService};
use wrapt_settings::{SettingPatch, SettingsError};
use wrapt_testkit::ctx_for;

fn not_ready(err: ProjectsError) -> Vec<NotReady> {
    match err {
        ProjectsError::IsolationNotReady(v) => v,
        other => panic!("expected not ready, got {other:?}"),
    }
}

#[tokio::test]
async fn the_generic_settings_api_cannot_write_isolation() {
    let w = World::new().await;
    for patch in [SettingPatch::Merge(json!(true)), SettingPatch::Reset] {
        let err = w
            .settings
            .update(&w.admin(), "projects.isolation", patch, None)
            .await
            .unwrap_err();
        assert!(matches!(err, SettingsError::Guarded(_)));
        assert_eq!(
            err.error_code(),
            wrapt_core::ErrorCode::ProjectsIsolationGuarded
        );
    }
    assert!(!w.projects.isolation_on());
}

#[tokio::test]
async fn activation_lists_every_module_that_has_not_reported() {
    let w = World::new().await;
    // Nothing registered: every module and every platform table is listed.
    let list = not_ready(w.projects.activate_isolation(&w.admin()).await.unwrap_err());
    for m in MODULES {
        assert!(
            list.iter()
                .any(|n| n.what == *m && n.reason == "not_reported"),
            "{m}"
        );
    }
    assert!(
        list.iter()
            .any(|n| n.what == "graph.entity" && n.reason == "not_reported")
    );
    assert!(!w.projects.isolation_on());
    // One module not adopted, one with unscoped rows, one platform table not done.
    w.all_ready();
    let tasks = FakeAdoption::new("tasks", false);
    w.projects.register_adoption(tasks.clone());
    let notes = FakeAdoption::new("notes", true);
    notes.unscoped.store(7, Ordering::SeqCst);
    w.projects.register_adoption(notes.clone());
    w.projects
        .set_platform_readiness(std::sync::Arc::new(Platform(std::sync::Mutex::new(vec![
            "search.document".to_owned(),
        ]))));
    let list = not_ready(w.projects.activate_isolation(&w.admin()).await.unwrap_err());
    assert_eq!(list.len(), 3, "{list:?}");
    assert!(list.contains(&NotReady {
        what: "tasks".into(),
        reason: "not_adopted".into()
    }));
    assert!(list.contains(&NotReady {
        what: "notes".into(),
        reason: "unscoped_rows".into()
    }));
    assert!(list.contains(&NotReady {
        what: "search.document".into(),
        reason: "not_done".into()
    }));
    assert!(!w.projects.isolation_on());
}

#[tokio::test]
async fn activation_succeeds_when_everything_is_ready_and_is_audited_and_safe_to_repeat() {
    let w = World::new().await;
    w.all_ready();
    // Not a workspace admin: refused. No recent sign-in: step-up.
    assert_eq!(
        w.projects
            .activate_isolation(&w.member())
            .await
            .unwrap_err(),
        ProjectsError::Forbidden
    );
    let stale = ctx_for(
        Principal::new(MAYA, Role::Admin, PrincipalKind::Session),
        w.clock.clone(),
    );
    assert_eq!(
        w.projects.activate_isolation(&stale).await.unwrap_err(),
        ProjectsError::StepUpRequired
    );
    assert!(!w.projects.isolation_on());
    let report = w.projects.activate_isolation(&w.admin()).await.unwrap();
    assert!(report.isolation_on && report.activated_now);
    assert!(w.projects.isolation_on());
    assert!(
        w.cache.all.load(Ordering::SeqCst) >= 1,
        "caches were evicted"
    );
    assert!(
        w.audit_actions()
            .await
            .contains(&"projects.isolation.activate".to_owned())
    );
    // Again: no second activation, still ok.
    let again = w.projects.activate_isolation(&w.admin()).await.unwrap();
    assert!(again.isolation_on && !again.activated_now);
    // The setting row holds true.
    let v: serde_json::Value =
        sqlx::query_scalar("SELECT value FROM settings.value WHERE key = 'projects.isolation'")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(v, json!(true));
    let _ = TOM;
}

#[tokio::test]
async fn activation_is_not_atomic_and_a_rerun_finishes_it() {
    // The setting write commits in its own transaction. Simulate a crash right after it: the
    // setting is on, nothing was evicted or audited. A rerun evicts and ends cleanly.
    let w = World::new().await;
    w.all_ready();
    w.force_isolation().await;
    assert!(w.audit_actions().await.is_empty());
    let before = w.cache.all.load(Ordering::SeqCst);
    let report = w.projects.activate_isolation(&w.admin()).await.unwrap();
    assert!(report.isolation_on);
    assert!(!report.activated_now);
    assert_eq!(w.cache.all.load(Ordering::SeqCst), before + 1);
    // A failing readiness check after a half-done run still does not undo anything.
    w.projects
        .register_adoption(FakeAdoption::new("tasks", false));
    assert!(
        w.projects
            .activate_isolation(&w.admin())
            .await
            .unwrap()
            .isolation_on
    );
}
