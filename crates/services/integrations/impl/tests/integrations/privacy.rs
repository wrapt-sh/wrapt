//! D24 and ADR-0019: the integrations service on the C15 trait.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::json;
use support::{MAYA, TOM, World, ZOE};
use uuid::Uuid;
use wrapt_integrations::privacy::IntegrationsPrivacy;
use wrapt_integrations::privacy_entry;
use wrapt_integrations_api::dto::{ConnectRequest, ConnectionId, ScopeKind, SecretValue};
use wrapt_integrations_api::{IntegrationsService as _, RunnerSecrets as _};
use wrapt_privacy_api::{
    Cutoffs, EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    SubjectIdentifiers, SubjectKind,
};

fn subject(users: &[wrapt_core::id::UserId]) -> SubjectIdentifiers {
    let mut ids = SubjectIdentifiers::new(SubjectKind::Staff);
    ids.user_ids = users.iter().map(wrapt_core::id::UserId::as_uuid).collect();
    ids
}

fn privacy(w: &World) -> IntegrationsPrivacy {
    IntegrationsPrivacy::new(w.svc.clone())
}

fn pcx(w: &World) -> PrivacyCtx {
    PrivacyCtx::system("integrations", w.clock.clone(), LegalHolds::empty(), None)
}

fn found(findings: &[wrapt_privacy_api::Finding], relation: &str) -> u64 {
    findings
        .iter()
        .filter(|f| f.relation == relation)
        .map(|f| f.count)
        .sum()
}

fn erased(report: &wrapt_privacy_api::EraseReport, action: &EraseAction) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| &e.action == action)
        .map(|e| e.count)
        .sum()
}

/// Tom's own user connection to `mine`.
async fn tom_connection(w: &World, account: &str) -> ConnectionId {
    let mut secrets = BTreeMap::new();
    secrets.insert("token".to_owned(), SecretValue::new("tom-token-1"));
    w.svc
        .connect(
            &w.member(),
            ConnectRequest {
                provider: "mine".to_owned(),
                scope_kind: ScopeKind::User,
                config: json!({"account_id": account}).as_object().cloned().unwrap(),
                secrets,
            },
        )
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn find_counts_owned_and_created() {
    let w = World::new().await;
    tom_connection(&w, "tom-1").await;
    tom_connection(&w, "tom-2").await;
    w.connect_fake("org-1").await; // created by Maya
    let p = privacy(&w);
    let tom = p.find(&pcx(&w), &subject(&[TOM])).await.unwrap();
    assert_eq!(
        (found(&tom, "owner"), found(&tom, "created_by")),
        (2, 0),
        "user connections are owned, not created"
    );
    assert!(tom.iter().all(|f| f.store == "integrations.connection"));
    let maya = p.find(&pcx(&w), &subject(&[MAYA])).await.unwrap();
    assert_eq!((found(&maya, "owner"), found(&maya, "created_by")), (0, 1));
    assert!(p.find(&pcx(&w), &subject(&[ZOE])).await.unwrap().is_empty());
}

#[tokio::test]
async fn export_has_no_secrets_or_tokens() {
    let w = World::new().await;
    let mine = tom_connection(&w, "tom-1").await;
    let org = w.connect_hooked("org-1").await;
    let token = w.webhook_token(org).await;
    let p = privacy(&w);
    let bundle = p.export(&pcx(&w), &subject(&[TOM, MAYA])).await.unwrap();
    assert_eq!(bundle.row_count(), 2);
    let rows = &bundle.sections[0].rows;
    assert!(rows.iter().all(|r| r.acl.is_none()));
    let has = |id: ConnectionId| {
        rows.iter()
            .any(|r| r.data["id"] == id.as_uuid().to_string())
    };
    assert!(has(mine) && has(org));
    let text = format!("{bundle:?}");
    for forbidden in ["tom-token-1", "whs-org-1", token.as_str(), "metadata"] {
        assert!(!text.contains(forbidden), "export leaks {forbidden}");
    }
}

#[tokio::test]
async fn export_does_not_name_a_runner_secret() {
    let w = World::new().await;
    w.svc
        .set(
            &w.admin(),
            "mac-mini",
            "registry-token",
            secrecy::SecretString::from("export-secret-value".to_owned()),
        )
        .await
        .unwrap();
    let bundle = privacy(&w)
        .export(&pcx(&w), &subject(&[MAYA]))
        .await
        .unwrap();
    // The creator's record exists (an id reference), but the profile and secret names are not
    // listed.
    assert_eq!(bundle.row_count(), 1);
    let text = format!("{bundle:?}");
    for forbidden in ["mac-mini", "registry-token", "export-secret-value"] {
        assert!(!text.contains(forbidden), "export leaks {forbidden}");
    }
}

#[tokio::test]
async fn export_does_not_name_a_mail_secret() {
    let w = World::new().await;
    let reference = "0192f3a4b5c67d8e9fa0b1c2d3e4f506";
    wrapt_integrations_api::MailSecrets::set(
        &w.svc,
        &w.admin(),
        reference,
        secrecy::SecretString::from("export-mail-value".to_owned()),
    )
    .await
    .unwrap();
    let bundle = privacy(&w)
        .export(&pcx(&w), &subject(&[MAYA]))
        .await
        .unwrap();
    assert_eq!(bundle.row_count(), 1);
    let text = format!("{bundle:?}");
    for forbidden in [reference, "smtp_password", "export-mail-value"] {
        assert!(!text.contains(forbidden), "export leaks {forbidden}");
    }
}

#[tokio::test]
async fn erase_deletes_user_connections_and_pseudonymizes_creator() {
    let w = World::new().await;
    let mine = tom_connection(&w, "tom-1").await;
    let org = w.connect_fake("org-1").await; // created by Maya
    let p = privacy(&w);

    for mode in [EraseMode::Delete, EraseMode::Pseudonymize] {
        let report = p.erase(&pcx(&w), &subject(&[TOM]), mode).await.unwrap();
        // The second mode finds nothing left: a re-run reports zeros.
        let expect = u64::from(mode == EraseMode::Delete);
        assert_eq!(
            (
                erased(&report, &EraseAction::Deleted),
                erased(&report, &EraseAction::Pseudonymized)
            ),
            (expect, 0)
        );
    }
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM integrations.connection")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert_eq!(left, [org.as_uuid()]);
    let creds: i64 =
        sqlx::query_scalar("SELECT count(*) FROM integrations.credential WHERE connection_id = $1")
            .bind(mine.as_uuid())
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(creds, 0, "credentials cascade");
    assert!(p.find(&pcx(&w), &subject(&[TOM])).await.unwrap().is_empty());

    let report = p
        .erase(&pcx(&w), &subject(&[MAYA]), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(
        (
            erased(&report, &EraseAction::Deleted),
            erased(&report, &EraseAction::Pseudonymized)
        ),
        (0, 1)
    );
    let creator: Uuid =
        sqlx::query_scalar("SELECT created_by FROM integrations.connection WHERE id = $1")
            .bind(org.as_uuid())
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(creator, Uuid::nil());
    // The org connection itself stays usable.
    assert_eq!(w.status_of(org).await, "active");
    let again = p
        .erase(&pcx(&w), &subject(&[MAYA]), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0);
}

fn cutoffs(w: &World, rules: &[(&str, i64)]) -> Cutoffs {
    let day = 24 * 3600;
    Cutoffs {
        now: w.now(),
        before: rules
            .iter()
            .map(|(k, days)| {
                (
                    (*k).to_owned(),
                    wrapt_core::time::Timestamp::from_jiff(
                        w.now()
                            .as_jiff()
                            .checked_sub(jiff::SignedDuration::from_secs(days * day))
                            .unwrap(),
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>(),
        holds: LegalHolds::empty(),
    }
}

#[tokio::test]
async fn expire_applies_the_rules_whose_cutoffs_it_gets() {
    let w = World::new().await;
    let id = w.connect_hooked("org-1").await;
    let token = w.webhook_token(id).await;
    w.receive(&token, "org-1", "old", "r1").await;
    let day = 24 * 3600;
    w.advance(31 * day);
    w.receive(&token, "org-1", "recent", "r2").await;
    let p = privacy(&w);
    // No cutoff for the delivery rule: nothing is deleted.
    let none = p.expire(&pcx(&w), &cutoffs(&w, &[])).await.unwrap();
    assert_eq!(none.total_deleted(), 0);
    assert_eq!(w.deliveries().await.len(), 2);
    let report = p
        .expire(
            &pcx(&w),
            &cutoffs(&w, &[("integrations.webhook_delivery", 30)]),
        )
        .await
        .unwrap();
    assert_eq!(report.total_deleted(), 1);
    let keys: Vec<String> = w.deliveries().await.into_iter().map(|d| d.0).collect();
    assert_eq!(keys, ["recent"]);
    let again = p
        .expire(
            &pcx(&w),
            &cutoffs(&w, &[("integrations.webhook_delivery", 30)]),
        )
        .await
        .unwrap();
    assert_eq!(again.total_deleted(), 0);
}

#[tokio::test]
async fn only_the_system_may_call_the_handler() {
    let w = World::new().await;
    let p = privacy(&w);
    for cx in [w.member(), w.guest(), w.admin()] {
        let pc = PrivacyCtx {
            ctx: cx,
            holds: LegalHolds::empty(),
            request: None,
        };
        assert_eq!(
            p.find(&pc, &subject(&[TOM])).await,
            Err(PrivacyError::Forbidden)
        );
        assert_eq!(
            p.erase(&pc, &subject(&[TOM]), EraseMode::Delete)
                .await
                .err(),
            Some(PrivacyError::Forbidden)
        );
        assert_eq!(
            p.expire(&pc, &cutoffs(&w, &[])).await.err(),
            Some(PrivacyError::Forbidden)
        );
    }
    assert!(p.find(&pcx(&w), &subject(&[TOM])).await.is_ok());
}

#[tokio::test]
async fn the_entry_lists_every_table_and_sweeps_four_rules() {
    let w = World::new().await;
    let entry = privacy_entry(Arc::new(privacy(&w)));
    assert_eq!(entry.module, "integrations");
    let listed: BTreeSet<String> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter())
        .chain(entry.not_personal.iter())
        .map(|s| (*s).to_owned())
        .collect();
    let tables: BTreeSet<String> = sqlx::query_scalar(
        "SELECT 'integrations.' || table_name FROM information_schema.tables \
         WHERE table_schema = 'integrations' AND table_type = 'BASE TABLE' AND table_name <> '_sqlx_migrations'",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap()
    .into_iter()
    .collect();
    assert_eq!(listed, tables);
    let sweeper: Vec<&str> = entry
        .retention
        .iter()
        .filter(|r| r.enforcement.overridable())
        .map(|r| r.key)
        .collect();
    assert_eq!(
        sweeper,
        [
            "integrations.webhook_delivery",
            "integrations.inactive_credential",
            "integrations.oauth_state",
            "integrations.issued_token"
        ]
    );
}

/// Connects a personal Acme-style key for `ctx`'s person.
async fn personal_acme_key(
    w: &World,
    cx: &wrapt_core::Ctx,
    token: &str,
    base: &str,
) -> ConnectionId {
    let mut secrets = BTreeMap::new();
    secrets.insert("token".to_owned(), SecretValue::new(token));
    w.svc
        .connect(
            cx,
            ConnectRequest {
                provider: "acme".to_owned(),
                scope_kind: ScopeKind::User,
                config: json!({"base_url": base}).as_object().cloned().unwrap(),
                secrets,
            },
        )
        .await
        .unwrap()
        .id
}

async fn credential_rows(w: &World, id: ConnectionId) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM integrations.credential WHERE connection_id = $1")
        .bind(id.as_uuid())
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn erase_removes_a_personal_acme_key_and_leaves_other_peoples() {
    let w = World::new().await;
    let tom = personal_acme_key(
        &w,
        &w.cx(TOM, wrapt_core::principal::Role::Member),
        "tk_fictional_0001",
        "https://acme.example",
    )
    .await;
    let zoe = personal_acme_key(
        &w,
        &w.cx(ZOE, wrapt_core::principal::Role::Member),
        "tk_fictional_0002",
        "https://acme.example",
    )
    .await;
    assert!(credential_rows(&w, tom).await > 0);
    assert!(credential_rows(&w, zoe).await > 0);
    let p = privacy(&w);

    // The export names the connection but never the key.
    let bundle = p.export(&pcx(&w), &subject(&[TOM, ZOE])).await.unwrap();
    assert_eq!(bundle.row_count(), 2);
    let text = format!("{bundle:?}");
    for key in ["tk_fictional_0001", "tk_fictional_0002"] {
        assert!(!text.contains(key), "export leaks {key}");
    }

    let report = p
        .erase(&pcx(&w), &subject(&[TOM]), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(erased(&report, &EraseAction::Deleted), 1);
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM integrations.connection")
        .fetch_all(w.test.admin())
        .await
        .unwrap();
    assert_eq!(left, [zoe.as_uuid()]);
    assert_eq!(credential_rows(&w, tom).await, 0, "the key cascades");
    assert!(
        credential_rows(&w, zoe).await > 0,
        "another person's key stays"
    );
    assert!(p.find(&pcx(&w), &subject(&[TOM])).await.unwrap().is_empty());
}
