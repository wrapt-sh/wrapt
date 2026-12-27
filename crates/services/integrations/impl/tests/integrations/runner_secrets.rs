//! OS4b-4 D1: runner secrets in the credential store.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use secrecy::SecretString;
use serde_json::Value;
use support::{IVY, MAYA, TOM, World};
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_integrations_api::{IntegrationsError, IntegrationsService as _, RunnerSecrets};
use wrapt_testkit::ctx_for;

const VALUE: &str = "s3cr3t-Value-Z9x8y7";

fn secret(s: &str) -> SecretString {
    SecretString::from(s.to_owned())
}

fn service_cx(w: &World) -> Ctx {
    ctx_for(
        Principal::new(MAYA, Role::Admin, PrincipalKind::ServiceAccount),
        w.clock.clone(),
    )
}

fn agent_cx(w: &World) -> Ctx {
    ctx_for(
        Principal::new(MAYA, Role::Admin, PrincipalKind::Agent),
        w.clock.clone(),
    )
}

async fn open(w: &World, profile: &str, name: &str) -> Option<String> {
    w.svc
        .open(&w.system(), profile, name)
        .await
        .unwrap()
        .map(|v| v.expose().to_owned())
}

#[tokio::test]
async fn set_then_open_returns_the_value() {
    let w = World::new().await;
    w.svc
        .set(&w.admin(), "mac-mini", "repo_token", secret(VALUE))
        .await
        .unwrap();
    assert_eq!(
        open(&w, "mac-mini", "repo_token").await.as_deref(),
        Some(VALUE)
    );
    // a service account may open too
    let v = w
        .svc
        .open(&service_cx(&w), "mac-mini", "repo_token")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v.expose(), VALUE);
    assert_eq!(open(&w, "mac-mini", "other").await, None);
    assert_eq!(open(&w, "other-profile", "repo_token").await, None);
}

#[tokio::test]
async fn names_lists_names_only_sorted_per_profile() {
    let w = World::new().await;
    let a = w.admin();
    w.svc.set(&a, "p1", "zeta", secret(VALUE)).await.unwrap();
    w.svc.set(&a, "p1", "alpha", secret(VALUE)).await.unwrap();
    w.svc.set(&a, "p10", "other", secret(VALUE)).await.unwrap();
    w.svc.set(&a, "p2", "x", secret(VALUE)).await.unwrap();
    assert_eq!(w.svc.names(&a, "p1").await.unwrap(), ["alpha", "zeta"]);
    assert_eq!(w.svc.names(&a, "p10").await.unwrap(), ["other"]);
    assert!(w.svc.names(&a, "nobody").await.unwrap().is_empty());
}

#[tokio::test]
async fn a_second_set_rotates() {
    let w = World::new().await;
    let a = w.admin();
    w.svc
        .set(&a, "p1", "tok", secret("one-1111"))
        .await
        .unwrap();
    w.svc
        .set(&a, "p1", "tok", secret("two-2222"))
        .await
        .unwrap();
    assert_eq!(open(&w, "p1", "tok").await.as_deref(), Some("two-2222"));
    let rows: Vec<(i32, bool)> = sqlx::query_as(
        "SELECT cr.version, cr.active FROM integrations.credential cr \
         JOIN integrations.connection c ON c.id = cr.connection_id \
         WHERE c.provider = 'runner_secret' AND cr.kind = 'runner_secret' ORDER BY cr.version",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(rows, [(1, false), (2, true)]);
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM integrations.connection WHERE provider = 'runner_secret'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 1, "one connection per (profile, name)");
}

#[tokio::test]
async fn delete_removes_the_secret() {
    let w = World::new().await;
    let a = w.admin();
    w.svc.set(&a, "p1", "tok", secret(VALUE)).await.unwrap();
    assert!(w.svc.delete(&a, "p1", "tok").await.unwrap());
    assert!(!w.svc.delete(&a, "p1", "tok").await.unwrap());
    assert_eq!(open(&w, "p1", "tok").await, None);
    assert!(w.svc.names(&a, "p1").await.unwrap().is_empty());
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM integrations.credential WHERE kind = 'runner_secret'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn open_is_refused_for_humans_and_agents() {
    let w = World::new().await;
    w.svc
        .set(&w.admin(), "p1", "tok", secret(VALUE))
        .await
        .unwrap();
    for cx in [w.admin(), w.member(), w.guest(), agent_cx(&w)] {
        assert_eq!(
            w.svc.open(&cx, "p1", "tok").await.unwrap_err(),
            IntegrationsError::Forbidden
        );
    }
}

#[tokio::test]
async fn set_delete_names_need_a_human_administrator() {
    let w = World::new().await;
    for cx in [w.member(), w.guest(), agent_cx(&w), service_cx(&w)] {
        assert_eq!(
            w.svc
                .set(&cx, "p1", "tok", secret(VALUE))
                .await
                .unwrap_err(),
            IntegrationsError::Forbidden
        );
        assert_eq!(
            w.svc.delete(&cx, "p1", "tok").await.unwrap_err(),
            IntegrationsError::Forbidden
        );
        assert_eq!(
            w.svc.names(&cx, "p1").await.unwrap_err(),
            IntegrationsError::Forbidden
        );
    }
}

#[tokio::test]
async fn invalid_input_is_rejected() {
    let w = World::new().await;
    let a = w.admin();
    let bad = |e: IntegrationsError| matches!(e, IntegrationsError::InvalidConfig(_));
    for profile in ["", "Mac", "a_b", "a/b"] {
        assert!(
            bad(w
                .svc
                .set(&a, profile, "tok", secret(VALUE))
                .await
                .unwrap_err()),
            "{profile}"
        );
        assert!(bad(w.svc.names(&a, profile).await.unwrap_err()));
        assert!(bad(w
            .svc
            .open(&w.system(), profile, "tok")
            .await
            .unwrap_err()));
    }
    for name in ["", "_x", "Tok", "a.b", "a/b", &"a".repeat(65)] {
        assert!(
            bad(w.svc.set(&a, "p1", name, secret(VALUE)).await.unwrap_err()),
            "{name}"
        );
        assert!(bad(w.svc.delete(&a, "p1", name).await.unwrap_err()));
        assert!(bad(w.svc.open(&w.system(), "p1", name).await.unwrap_err()));
    }
    assert!(bad(w
        .svc
        .set(&a, "p1", "tok", secret(""))
        .await
        .unwrap_err()));
    let big = "x".repeat(64 * 1024 + 1);
    assert!(bad(w
        .svc
        .set(&a, "p1", "tok", secret(&big))
        .await
        .unwrap_err()));
    let edge = "x".repeat(64 * 1024);
    w.svc.set(&a, "p1", "tok", secret(&edge)).await.unwrap();
}

#[tokio::test]
async fn a_missing_key_answers_key_missing() {
    let w = World::with_config(serde_json::from_value(serde_json::json!({})).unwrap()).await;
    assert_eq!(
        w.svc
            .set(&w.admin(), "p1", "tok", secret(VALUE))
            .await
            .unwrap_err(),
        IntegrationsError::KeyMissing
    );
    assert_eq!(open(&w, "p1", "tok").await, None);
}

#[tokio::test]
async fn the_value_is_in_no_debug_error_or_audit_row() {
    let w = World::new().await;
    let a = w.admin();
    w.svc.set(&a, "p1", "tok", secret(VALUE)).await.unwrap();
    let opened = w.svc.open(&w.system(), "p1", "tok").await.unwrap();
    assert!(!format!("{opened:?}").contains(VALUE));
    let err = w
        .svc
        .set(&a, "Bad", "tok", secret(VALUE))
        .await
        .unwrap_err();
    assert!(!format!("{err:?} {err}").contains(VALUE));
    let err = w.svc.open(&a, "p1", "tok").await.unwrap_err();
    assert!(!format!("{err:?} {err}").contains(VALUE));
    let all: Vec<(String, Value)> =
        sqlx::query_as("SELECT e.action, to_jsonb(e) FROM audit.entry e")
            .fetch_all(w.test.admin())
            .await
            .unwrap();
    assert!(!all.is_empty());
    for (action, row) in all {
        assert!(!row.to_string().contains(VALUE), "{action}");
    }
    // the connection row and its listing hold no value either
    let conn: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(c) FROM integrations.connection c")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert!(conn.iter().all(|c| !c.to_string().contains(VALUE)));
}

#[tokio::test]
async fn audit_rows_are_written_with_the_right_categories() {
    let w = World::new().await;
    let a = w.admin();
    w.svc.set(&a, "p1", "tok", secret(VALUE)).await.unwrap();
    open(&w, "p1", "tok").await;
    w.svc.delete(&a, "p1", "tok").await.unwrap();
    let rows: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT action, category, details FROM audit.entry \
         WHERE action LIKE 'integrations.runner_secret_%' ORDER BY occurred_at, id",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    let by = |action: &str| rows.iter().find(|r| r.0 == action).unwrap().clone();
    let set = by("integrations.runner_secret_set");
    assert_eq!(set.1, "security");
    assert_eq!(set.2["profile"], "p1");
    assert_eq!(set.2["name"], "tok");
    let opened = by("integrations.runner_secret_open");
    assert_eq!(opened.1, "sensitive_read");
    assert_eq!(opened.2["profile"], "p1");
    assert_eq!(opened.2["name"], "tok");
    assert!(opened.2["caller"].is_string());
    let del = by("integrations.runner_secret_delete");
    assert_eq!(del.1, "security");
    assert_eq!(rows.len(), 3);
}

#[tokio::test]
async fn the_provider_is_hidden_from_connection_reads() {
    let w = World::new().await;
    w.svc
        .set(&w.admin(), "p1", "tok", secret(VALUE))
        .await
        .unwrap();
    let id: uuid::Uuid = sqlx::query_scalar(
        "SELECT id FROM integrations.connection WHERE provider = 'runner_secret'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    let id = wrapt_integrations_api::ConnectionId::from_uuid(id);
    for cx in [w.admin(), w.member()] {
        assert!(w.svc.list_for(&cx).await.unwrap().is_empty());
        assert_eq!(
            w.svc.get(&cx, id).await.unwrap_err(),
            IntegrationsError::NotFound
        );
    }
    let _ = (TOM, IVY);
    assert!(w.svc.disconnect(&w.admin(), id).await.is_err());
    assert_eq!(
        open(&w, "p1", "tok").await.as_deref(),
        Some(VALUE),
        "disconnect did nothing"
    );
}

#[tokio::test]
async fn background_jobs_ignore_the_connections() {
    let w = World::new().await;
    w.svc
        .set(&w.admin(), "p1", "tok", secret(VALUE))
        .await
        .unwrap();
    w.svc.run_poll().await.unwrap();
    w.svc.run_reconcile().await.unwrap();
    w.svc.refresh_sweep().await.unwrap();
    let (status, last_error): (String, Option<String>) = sqlx::query_as(
        "SELECT status, last_error FROM integrations.connection WHERE provider = 'runner_secret'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!((status.as_str(), last_error), ("active", None));
    assert_eq!(open(&w, "p1", "tok").await.as_deref(), Some(VALUE));
}
