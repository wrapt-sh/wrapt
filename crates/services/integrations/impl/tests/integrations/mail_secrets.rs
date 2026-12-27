//! OS6j D2: the SMTP password of the instance mail settings in the credential store.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use secrecy::SecretString;
use serde_json::Value;
use support::{MAYA, World};
use wrapt_core::Ctx;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_integrations_api::{IntegrationsError, IntegrationsService as _, MailSecrets};
use wrapt_testkit::ctx_for;

const VALUE: &str = "m4il-Value-Q7w6e5";
const REF_A: &str = "0192f3a4b5c67d8e9fa0b1c2d3e4f506";
const REF_B: &str = "0192f3a4-b5c6-7d8e-9fa0-b1c2d3e4f507";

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

async fn open(w: &World, reference: &str) -> Option<String> {
    MailSecrets::open(&w.svc, &w.system(), reference)
        .await
        .unwrap()
        .map(|v| v.expose().to_owned())
}

#[tokio::test]
async fn set_then_open_returns_the_value() {
    let w = World::new().await;
    MailSecrets::set(&w.svc, &w.admin(), REF_A, secret(VALUE))
        .await
        .unwrap();
    assert_eq!(open(&w, REF_A).await.as_deref(), Some(VALUE));
    let v = MailSecrets::open(&w.svc, &service_cx(&w), REF_A)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v.expose(), VALUE);
    assert_eq!(open(&w, REF_B).await, None);
}

#[tokio::test]
async fn exists_is_a_flag() {
    let w = World::new().await;
    let a = w.admin();
    assert!(!MailSecrets::exists(&w.svc, &a, REF_A).await.unwrap());
    MailSecrets::set(&w.svc, &a, REF_A, secret(VALUE))
        .await
        .unwrap();
    assert!(MailSecrets::exists(&w.svc, &a, REF_A).await.unwrap());
    assert!(!MailSecrets::exists(&w.svc, &a, REF_B).await.unwrap());
}

#[tokio::test]
async fn a_new_reference_leaves_the_old_value_until_deleted() {
    let w = World::new().await;
    let a = w.admin();
    MailSecrets::set(&w.svc, &a, REF_A, secret("one-1111"))
        .await
        .unwrap();
    MailSecrets::set(&w.svc, &a, REF_B, secret("two-2222"))
        .await
        .unwrap();
    assert_eq!(open(&w, REF_A).await.as_deref(), Some("one-1111"));
    assert_eq!(open(&w, REF_B).await.as_deref(), Some("two-2222"));
    assert!(MailSecrets::delete(&w.svc, &a, REF_A).await.unwrap());
    assert_eq!(open(&w, REF_A).await, None);
    assert_eq!(open(&w, REF_B).await.as_deref(), Some("two-2222"));
    // a reference is immutable: setting it again is refused and keeps the value
    let err = MailSecrets::set(&w.svc, &a, REF_B, secret("three-3333"))
        .await
        .unwrap_err();
    assert!(matches!(err, IntegrationsError::InvalidConfig(_)));
    assert_eq!(open(&w, REF_B).await.as_deref(), Some("two-2222"));
}

#[tokio::test]
async fn delete_removes_the_secret() {
    let w = World::new().await;
    let a = w.admin();
    MailSecrets::set(&w.svc, &a, REF_A, secret(VALUE))
        .await
        .unwrap();
    assert!(MailSecrets::delete(&w.svc, &a, REF_A).await.unwrap());
    assert!(!MailSecrets::delete(&w.svc, &a, REF_A).await.unwrap());
    assert!(!MailSecrets::exists(&w.svc, &a, REF_A).await.unwrap());
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM integrations.credential WHERE kind = 'mail_secret'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn open_is_refused_for_humans_and_agents() {
    let w = World::new().await;
    MailSecrets::set(&w.svc, &w.admin(), REF_A, secret(VALUE))
        .await
        .unwrap();
    for cx in [w.admin(), w.member(), w.guest(), agent_cx(&w)] {
        assert_eq!(
            MailSecrets::open(&w.svc, &cx, REF_A).await.unwrap_err(),
            IntegrationsError::Forbidden
        );
    }
}

#[tokio::test]
async fn set_delete_exists_need_a_human_administrator() {
    let w = World::new().await;
    for cx in [w.member(), w.guest(), agent_cx(&w), service_cx(&w)] {
        assert_eq!(
            MailSecrets::set(&w.svc, &cx, REF_A, secret(VALUE))
                .await
                .unwrap_err(),
            IntegrationsError::Forbidden
        );
        assert_eq!(
            MailSecrets::delete(&w.svc, &cx, REF_A).await.unwrap_err(),
            IntegrationsError::Forbidden
        );
        assert_eq!(
            MailSecrets::exists(&w.svc, &cx, REF_A).await.unwrap_err(),
            IntegrationsError::Forbidden
        );
    }
}

#[tokio::test]
async fn invalid_input_is_rejected() {
    let w = World::new().await;
    let a = w.admin();
    let bad = |e: IntegrationsError| matches!(e, IntegrationsError::InvalidConfig(_));
    for reference in [
        "",
        "short",
        "ABCDEF0123456789",
        "has_underscore_1234",
        "a/b/c/d/e/f/g",
        &"a".repeat(65),
    ] {
        assert!(
            bad(MailSecrets::set(&w.svc, &a, reference, secret(VALUE))
                .await
                .unwrap_err()),
            "{reference}"
        );
        assert!(bad(MailSecrets::delete(&w.svc, &a, reference)
            .await
            .unwrap_err()));
        assert!(bad(MailSecrets::exists(&w.svc, &a, reference)
            .await
            .unwrap_err()));
        assert!(bad(MailSecrets::open(&w.svc, &w.system(), reference)
            .await
            .unwrap_err()));
    }
    assert!(bad(MailSecrets::set(&w.svc, &a, REF_A, secret(""))
        .await
        .unwrap_err()));
    let big = "x".repeat(4 * 1024 + 1);
    assert!(bad(MailSecrets::set(&w.svc, &a, REF_A, secret(&big))
        .await
        .unwrap_err()));
    let edge = "x".repeat(4 * 1024);
    MailSecrets::set(&w.svc, &a, REF_A, secret(&edge))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_missing_key_answers_key_missing() {
    let w = World::with_config(serde_json::from_value(serde_json::json!({})).unwrap()).await;
    assert_eq!(
        MailSecrets::set(&w.svc, &w.admin(), REF_A, secret(VALUE))
            .await
            .unwrap_err(),
        IntegrationsError::KeyMissing
    );
    assert_eq!(open(&w, REF_A).await, None);
}

#[tokio::test]
async fn the_value_is_in_no_debug_error_or_audit_row() {
    let w = World::new().await;
    let a = w.admin();
    MailSecrets::set(&w.svc, &a, REF_A, secret(VALUE))
        .await
        .unwrap();
    let opened = MailSecrets::open(&w.svc, &w.system(), REF_A).await.unwrap();
    assert!(!format!("{opened:?}").contains(VALUE));
    let err = MailSecrets::set(&w.svc, &a, "Bad", secret(VALUE))
        .await
        .unwrap_err();
    assert!(!format!("{err:?} {err}").contains(VALUE));
    let err = MailSecrets::open(&w.svc, &a, REF_A).await.unwrap_err();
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
    MailSecrets::set(&w.svc, &a, REF_A, secret(VALUE))
        .await
        .unwrap();
    open(&w, REF_A).await;
    MailSecrets::delete(&w.svc, &a, REF_A).await.unwrap();
    let rows: Vec<(String, String, Value)> = sqlx::query_as(
        "SELECT action, category, details FROM audit.entry \
         WHERE action LIKE 'integrations.mail_secret_%' ORDER BY occurred_at, id",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    let by = |action: &str| rows.iter().find(|r| r.0 == action).unwrap().clone();
    let set = by("integrations.mail_secret_set");
    assert_eq!(set.1, "security");
    assert_eq!(set.2["reference"], REF_A);
    let opened = by("integrations.mail_secret_open");
    assert_eq!(opened.1, "sensitive_read");
    assert!(opened.2["caller"].is_string());
    let del = by("integrations.mail_secret_delete");
    assert_eq!(del.1, "security");
    assert_eq!(rows.len(), 3);
}

#[tokio::test]
async fn the_provider_is_hidden_from_connection_reads() {
    let w = World::new().await;
    MailSecrets::set(&w.svc, &w.admin(), REF_A, secret(VALUE))
        .await
        .unwrap();
    let id: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM integrations.connection WHERE provider = 'mail_secret'")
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
    assert!(w.svc.disconnect(&w.admin(), id).await.is_err());
    assert_eq!(open(&w, REF_A).await.as_deref(), Some(VALUE));
}
