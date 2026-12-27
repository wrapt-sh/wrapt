//! ML1a task 6: the execute-and-persist boundary for mail. The receipt and the
//! `integrations.action.executed|failed` event are written in one transaction; a repeated key
//! returns the stored receipt with no second provider call; keys are namespaced by connection
//! and carry a request fingerprint; authorization runs first (ADR-0110 §3, §11 M5; review
//! answers B1, M2, M3).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use sqlx::Row;
use support::{MAYA, TOM, World, ZOE};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_events::Events;
use wrapt_integrations::{Integrations, IntegrationsDeps, module_events};
use wrapt_integrations_api::dto::{ConnectionId, GMAIL_SEND_SCOPE};
use wrapt_integrations_api::mail::{MailContext, MailInvalid, MailSendError, OutboundEmail};
use wrapt_integrations_api::sdk::{ActionReceipt, ConnSelector};
use wrapt_integrations_api::{ActionReceipts, GoogleMail, IntegrationsError, receipt_key};
use wrapt_testkit::ctx_for;

/// The raw send under the boundary: counts calls and answers what a test scripts.
#[derive(Default)]
struct Raw {
    calls: Mutex<Vec<(Uuid, String)>>,
    script: Mutex<VecDeque<Result<ActionReceipt, MailSendError>>>,
}

impl Raw {
    fn calls(&self) -> Vec<(Uuid, String)> {
        self.calls.lock().unwrap().clone()
    }

    fn push(&self, answer: Result<ActionReceipt, MailSendError>) {
        self.script.lock().unwrap().push_back(answer);
    }
}

#[async_trait]
impl GoogleMail for Raw {
    async fn send(
        &self,
        _cx: &Ctx,
        user_id: Uuid,
        _email: OutboundEmail,
        key: &str,
    ) -> Result<ActionReceipt, MailSendError> {
        let n = {
            let mut calls = self.calls.lock().unwrap();
            calls.push((user_id, key.to_owned()));
            calls.len()
        };
        self.script.lock().unwrap().pop_front().unwrap_or_else(|| {
            Ok(ActionReceipt {
                external_id: Some(format!("gmail-msg-{n}")),
                detail: json!({"thread_id": format!("gmail-thread-{n}")}),
            })
        })
    }
}

struct Mail {
    w: World,
    raw: Arc<Raw>,
    mail: Arc<dyn GoogleMail>,
}

async fn setup() -> Mail {
    let w = World::new().await;
    let raw = Arc::new(Raw::default());
    let mail = w.svc.persisting_mail(raw.clone());
    Mail { w, raw, mail }
}

/// Inserts an active Google user connection with `gmail.send` for `user`.
async fn google_connection(w: &World, user: UserId, status: &str, account: &str) -> ConnectionId {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO integrations.connection (id, provider, scope_kind, owner_user_id, \
         external_account_id, display_name, granted_scopes, status, config, metadata, created_by, \
         created_at, updated_at) \
         VALUES ($1, 'google', 'user', $2, $3, 'Google', $4, $5, '{}', $6, $2, now(), now())",
    )
    .bind(id)
    .bind(user.as_uuid())
    .bind(account)
    .bind(vec![GMAIL_SEND_SCOPE.to_owned()])
    .bind(status)
    .bind(json!({"email": format!("{account}@wrapt.example")}))
    .execute(w.test.admin())
    .await
    .unwrap();
    ConnectionId::from_uuid(id)
}

fn email() -> OutboundEmail {
    OutboundEmail {
        to: vec!["ana@partner.example".to_owned()],
        cc: vec!["bo@partner.example".to_owned()],
        subject: "Hello from Wrapt".to_owned(),
        body_md: "Hi **Ana**".to_owned(),
        context: MailContext {
            proposal_ref: Some("PC-12".to_owned()),
            source_ref: Some(json!({"kind": "meeting", "ref": "M-4"})),
            subject_refs: vec!["P-12".to_owned()],
            readers: vec![ZOE.as_uuid()],
            data_classes: {
                let mut set = DataClassSet::new();
                set.insert(DataClass::CrmPii);
                set
            },
        },
    }
}

async fn receipts(w: &World) -> Vec<sqlx::postgres::PgRow> {
    sqlx::query("SELECT * FROM integrations.action_receipt ORDER BY created_at, id")
        .fetch_all(w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_send_stores_the_receipt_and_the_executed_event_together() {
    let m = setup().await;
    let conn = google_connection(&m.w, TOM, "active", "tom").await;
    let cx = m.w.member();
    let got = m
        .mail
        .send(&cx, TOM.as_uuid(), email(), "user:tom:k1")
        .await
        .unwrap();
    assert_eq!(got.external_id.as_deref(), Some("gmail-msg-1"));
    // The raw send saw the namespaced key.
    let stored_key = receipt_key(conn, "user:tom:k1");
    assert_eq!(m.raw.calls(), vec![(TOM.as_uuid(), stored_key.clone())]);

    let rows = receipts(&m.w).await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.get::<String, _>("idempotency_key"), stored_key);
    assert_eq!(row.get::<Uuid, _>("connection_id"), conn.as_uuid());
    assert_eq!(row.get::<String, _>("kind"), "email");
    assert_eq!(row.get::<String, _>("provider"), "google");
    assert_eq!(row.get::<String, _>("status"), "executed");
    assert_eq!(
        row.get::<Option<String>, _>("external_id").as_deref(),
        Some("gmail-msg-1")
    );
    assert_eq!(
        row.get::<Option<String>, _>("thread_id").as_deref(),
        Some("gmail-thread-1")
    );
    // No address, subject or body in the receipt table.
    let dump: String = sqlx::query_scalar("SELECT t::text FROM integrations.action_receipt t")
        .fetch_one(m.w.test.admin())
        .await
        .unwrap();
    for secret in [
        "ana@partner.example",
        "bo@partner.example",
        "Hello from Wrapt",
        "Hi **Ana**",
    ] {
        assert!(
            !dump.contains(secret),
            "{secret} leaked into the receipt: {dump}"
        );
    }

    let events = m.w.emitted("integrations.action.executed").await;
    assert_eq!(events.len(), 1);
    let (_subject, payload, acl) = &events[0];
    assert_eq!(payload["kind"], "email");
    assert_eq!(payload["provider"], "google");
    assert_eq!(payload["receipt"]["id"], json!(row.get::<Uuid, _>("id")));
    assert_eq!(payload["receipt"]["external_id"], "gmail-msg-1");
    assert_eq!(payload["receipt"]["thread_id"], "gmail-thread-1");
    assert_eq!(payload["proposal_ref"], "PC-12");
    assert_eq!(
        payload["source_ref"],
        json!({"kind": "meeting", "ref": "M-4"})
    );
    assert_eq!(payload["to"], json!(["ana@partner.example"]));
    assert_eq!(payload["cc"], json!(["bo@partner.example"]));
    assert_eq!(payload["subject"], "Hello from Wrapt");
    assert_eq!(payload["subject_refs"], json!(["P-12"]));
    // B1: restricted to the sender and the source's readers, with the source's data class.
    assert_eq!(acl["visibility"], "restricted");
    let principals: Vec<String> = acl["principals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect();
    assert!(principals.contains(&TOM.as_uuid().to_string()), "{acl}");
    assert!(principals.contains(&ZOE.as_uuid().to_string()), "{acl}");
    assert_eq!(principals.len(), 2, "{acl}");
    assert_eq!(acl["data_class"], "crm.pii");
    assert!(m.w.emitted("integrations.action.failed").await.is_empty());
}

#[tokio::test]
async fn the_same_key_twice_returns_the_stored_receipt_and_calls_gmail_once() {
    let m = setup().await;
    google_connection(&m.w, TOM, "active", "tom").await;
    let cx = m.w.member();
    let first = m.mail.send(&cx, TOM.as_uuid(), email(), "k").await.unwrap();
    let second = m.mail.send(&cx, TOM.as_uuid(), email(), "k").await.unwrap();
    assert_eq!(first, second);
    assert_eq!(m.raw.calls().len(), 1);
    assert_eq!(receipts(&m.w).await.len(), 1);
    assert_eq!(m.w.emitted("integrations.action.executed").await.len(), 1);
}

#[tokio::test]
async fn the_same_key_with_another_message_is_refused() {
    let m = setup().await;
    google_connection(&m.w, TOM, "active", "tom").await;
    let cx = m.w.member();
    m.mail.send(&cx, TOM.as_uuid(), email(), "k").await.unwrap();
    let mut other = email();
    other.subject = "A different subject".to_owned();
    let err = m
        .mail
        .send(&cx, TOM.as_uuid(), other, "k")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::IdempotencyKeyReused);
    let mut other = email();
    other.to = vec!["someone.else@partner.example".to_owned()];
    assert_eq!(
        m.mail
            .send(&cx, TOM.as_uuid(), other, "k")
            .await
            .unwrap_err(),
        MailSendError::IdempotencyKeyReused
    );
    assert_eq!(m.raw.calls().len(), 1);
    assert_eq!(receipts(&m.w).await.len(), 1);
}

#[tokio::test]
async fn keys_are_namespaced_by_connection() {
    let m = setup().await;
    let tom = google_connection(&m.w, TOM, "active", "tom").await;
    let zoe = google_connection(&m.w, ZOE, "active", "zoe").await;
    // Two people use the same key with the same text: two sends, two receipts.
    m.mail
        .send(&m.w.member(), TOM.as_uuid(), email(), "same-key")
        .await
        .unwrap();
    m.mail
        .send(
            &m.w.cx(ZOE, Role::Admin),
            ZOE.as_uuid(),
            email(),
            "same-key",
        )
        .await
        .unwrap();
    assert_eq!(m.raw.calls().len(), 2);
    let keys: Vec<String> = receipts(&m.w)
        .await
        .iter()
        .map(|r| r.get("idempotency_key"))
        .collect();
    assert!(keys.contains(&receipt_key(tom, "same-key")));
    assert!(keys.contains(&receipt_key(zoe, "same-key")));
}

#[tokio::test]
async fn a_provider_failure_writes_the_failed_event_and_no_receipt() {
    let m = setup().await;
    google_connection(&m.w, TOM, "active", "tom").await;
    let cx = m.w.member();
    m.raw.push(Err(MailSendError::Rejected));
    let err = m
        .mail
        .send(&cx, TOM.as_uuid(), email(), "k")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::Rejected);
    assert!(receipts(&m.w).await.is_empty());
    let failed = m.w.emitted("integrations.action.failed").await;
    assert_eq!(failed.len(), 1);
    let (_s, payload, acl) = &failed[0];
    assert_eq!(payload["error_code"], "provider_rejected");
    assert_eq!(payload["kind"], "email");
    assert_eq!(payload["proposal_ref"], "PC-12");
    assert_eq!(payload["subject"], "Hello from Wrapt");
    assert_eq!(acl["visibility"], "restricted");
    assert_eq!(acl["data_class"], "crm.pii");
    assert!(m.w.emitted("integrations.action.executed").await.is_empty());

    // A certain failure leaves the key free: the retry sends and succeeds.
    let ok = m.mail.send(&cx, TOM.as_uuid(), email(), "k").await.unwrap();
    assert_eq!(ok.external_id.as_deref(), Some("gmail-msg-2"));
    assert_eq!(receipts(&m.w).await.len(), 1);
}

#[tokio::test]
async fn mail_not_enabled_without_a_connection_is_reported_and_recorded() {
    let m = setup().await;
    let err = m
        .mail
        .send(&m.w.member(), TOM.as_uuid(), email(), "k")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::NotEnabled);
    assert!(
        m.raw.calls().is_empty(),
        "there is no connection to send on"
    );
    let failed = m.w.emitted("integrations.action.failed").await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].1["error_code"], "mail_not_enabled");
}

#[tokio::test]
async fn validation_and_authorization_failures_write_nothing() {
    let m = setup().await;
    google_connection(&m.w, TOM, "active", "tom").await;
    m.raw
        .push(Err(MailSendError::Invalid(MailInvalid::InvalidRecipient)));
    let err = m
        .mail
        .send(&m.w.member(), TOM.as_uuid(), email(), "k")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::Invalid(MailInvalid::InvalidRecipient));
    assert!(m.w.emitted("integrations.action.failed").await.is_empty());
    assert!(receipts(&m.w).await.is_empty());
}

#[tokio::test]
async fn authorization_runs_before_a_stored_result_is_returned() {
    let m = setup().await;
    google_connection(&m.w, TOM, "active", "tom").await;
    m.mail
        .send(&m.w.member(), TOM.as_uuid(), email(), "k")
        .await
        .unwrap();
    let before = m.raw.calls().len();
    let pat = ctx_for(
        Principal::new(TOM, Role::Member, PrincipalKind::Pat),
        m.w.clock.clone(),
    );
    let sa = ctx_for(
        Principal::new(TOM, Role::Member, PrincipalKind::ServiceAccount),
        m.w.clock.clone(),
    );
    let maya_session = m.w.cx(MAYA, Role::Admin);
    for cx in [pat, sa, m.w.system(), maya_session] {
        let err = m
            .mail
            .send(&cx, TOM.as_uuid(), email(), "k")
            .await
            .unwrap_err();
        assert_eq!(err, MailSendError::Forbidden);
    }
    assert_eq!(m.raw.calls().len(), before);
    assert_eq!(m.w.emitted("integrations.action.executed").await.len(), 1);
}

#[tokio::test]
async fn the_receipt_and_the_event_commit_or_fail_together() {
    let w = World::new().await;
    google_connection(&w, TOM, "active", "tom").await;
    // The same service over the same database, but an event registry that does not know the
    // action events: writing the event fails.
    let svc = Integrations::new(
        IntegrationsDeps {
            db: w.db.clone(),
            clock: w.clock.clone(),
            events: Events::builder().build().unwrap(),
            identity: w.identity.clone(),
        },
        support::config_with_key(),
        w.connectors.all(),
    )
    .unwrap();
    let raw = Arc::new(Raw::default());
    let mail = svc.persisting_mail(raw.clone());
    let err = mail
        .send(&w.member(), TOM.as_uuid(), email(), "k")
        .await
        .unwrap_err();
    // Gmail accepted the message but it was not recorded: the caller must treat it as unknown,
    // never as a failure it may retry.
    assert_eq!(err, MailSendError::OutcomeUnknown);
    assert_eq!(raw.calls().len(), 1);
    assert!(
        receipts(&w).await.is_empty(),
        "no receipt without its event"
    );
    let _ = module_events;
}

#[tokio::test]
async fn the_read_only_lookup_returns_a_receipt_to_the_system_only() {
    let m = setup().await;
    let conn = google_connection(&m.w, TOM, "active", "tom").await;
    m.mail
        .send(&m.w.member(), TOM.as_uuid(), email(), "k")
        .await
        .unwrap();
    let lookup: &dyn ActionReceipts = &m.w.svc;
    let key = receipt_key(conn, "k");
    let found = lookup
        .action_receipt(&m.w.system(), &key)
        .await
        .unwrap()
        .expect("the receipt");
    assert_eq!(found.idempotency_key, key);
    assert_eq!(found.connection_id, conn);
    assert_eq!(found.kind, "email");
    assert_eq!(found.provider, "google");
    assert_eq!(found.external_id.as_deref(), Some("gmail-msg-1"));
    assert_eq!(found.thread_id.as_deref(), Some("gmail-thread-1"));
    assert_eq!(found.status, "executed");
    assert!(
        lookup
            .action_receipt(&m.w.system(), &receipt_key(conn, "other"))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        lookup
            .action_receipt(&m.w.member(), &key)
            .await
            .unwrap_err(),
        IntegrationsError::Forbidden
    );
}

#[tokio::test]
async fn the_user_provider_selector_finds_the_persons_own_connection() {
    let w = World::new().await;
    let host = w.svc.host();
    let cx = w.system();
    // Nothing yet.
    assert!(
        host.conn_ctx(&cx, "google", ConnSelector::UserProvider(TOM.as_uuid()))
            .await
            .unwrap()
            .is_none()
    );
    let stale = google_connection(&w, TOM, "needs_reauth", "tom-old").await;
    let got = host
        .conn_ctx(&cx, "google", ConnSelector::UserProvider(TOM.as_uuid()))
        .await
        .unwrap()
        .expect("a needs_reauth connection is still the person's");
    assert_eq!(got.connection.id, stale);
    // An active one wins over it; a revoked one and another person's never match.
    let active = google_connection(&w, TOM, "active", "tom-new").await;
    google_connection(&w, TOM, "revoked", "tom-gone").await;
    google_connection(&w, ZOE, "active", "zoe").await;
    let got = host
        .conn_ctx(&cx, "google", ConnSelector::UserProvider(TOM.as_uuid()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.connection.id, active);
    assert_eq!(got.connection.owner_user_id, Some(TOM.as_uuid()));
}

#[tokio::test]
async fn the_host_removes_a_revoked_scope_from_the_stored_connection() {
    let w = World::new().await;
    let conn = google_connection(&w, TOM, "active", "tom").await;
    w.svc
        .host()
        .remove_granted_scope(&w.system(), conn, GMAIL_SEND_SCOPE)
        .await
        .unwrap();
    let scopes: Vec<String> = sqlx::query_scalar(
        "SELECT unnest(granted_scopes) FROM integrations.connection WHERE id = $1",
    )
    .bind(conn.as_uuid())
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert!(scopes.is_empty(), "{scopes:?}");
    let _: Value = json!(null);
}
