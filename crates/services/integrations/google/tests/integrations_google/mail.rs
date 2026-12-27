//! `GoogleMail` and the Gmail `ActionSink` (ML1a task 5, ADR-0110 §3): the RFC 5322 message,
//! validation, the principal check, token refresh, the error mapping and the scope drift, all
//! against the fake Gmail.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use secrecy::SecretString;
use serde_json::{Value, json};
use support::*;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_integrations_api::GoogleMail;
use wrapt_integrations_api::dto::{ConnectionId, Status};
use wrapt_integrations_api::error::IntegrationsError;
use wrapt_integrations_api::mail::{MailInvalid, MailSendError, OutboundEmail};
use wrapt_integrations_api::sdk::{
    ConnCtx, ConnSelector, ConnectionInfo, ConnectorError, Host, OutboundAction, TokenSource,
};
use wrapt_integrations_google::fake::GmailFailure;

/// A host that serves one connection to its owner and records the scopes removed.
struct FakeHost {
    ctx: Mutex<Option<ConnCtx>>,
    removed: Mutex<Vec<(ConnectionId, String)>>,
    selectors: Mutex<Vec<ConnSelector>>,
}

#[async_trait]
impl Host for FakeHost {
    async fn conn_ctx(
        &self,
        _cx: &Ctx,
        provider: &str,
        selector: ConnSelector,
    ) -> Result<Option<ConnCtx>, IntegrationsError> {
        assert_eq!(provider, "google");
        self.selectors.lock().unwrap().push(selector.clone());
        Ok(match selector {
            ConnSelector::UserProvider(user) => self
                .ctx
                .lock()
                .unwrap()
                .clone()
                .filter(|c| c.connection.owner_user_id == Some(user)),
            _ => None,
        })
    }

    async fn active_connections(
        &self,
        _cx: &Ctx,
        _provider: &str,
    ) -> Result<Vec<ConnectionInfo>, IntegrationsError> {
        Ok(vec![])
    }

    async fn update_metadata(
        &self,
        _cx: &Ctx,
        _id: ConnectionId,
        _metadata: Value,
    ) -> Result<(), IntegrationsError> {
        Ok(())
    }

    async fn remove_granted_scope(
        &self,
        _cx: &Ctx,
        id: ConnectionId,
        scope: &str,
    ) -> Result<(), IntegrationsError> {
        self.removed.lock().unwrap().push((id, scope.to_owned()));
        Ok(())
    }
}

struct Mail {
    w: World,
    mail: Arc<dyn GoogleMail>,
    host: Arc<FakeHost>,
}

async fn setup() -> Mail {
    let w = World::new().await;
    w.granted_scopes
        .lock()
        .unwrap()
        .push(wrapt_integrations_api::GMAIL_SEND_SCOPE.to_owned());
    let ctx = w.conn_ctx_at("2026-11-03T09:00:00Z");
    let host = Arc::new(FakeHost {
        ctx: Mutex::new(Some(ctx)),
        removed: Mutex::new(vec![]),
        selectors: Mutex::new(vec![]),
    });
    w.connector.bind_host(host.clone());
    let mail = w.connector.mail();
    Mail { w, mail, host }
}

/// The signed-in person: the owner of the connection.
fn person(w: &World) -> Ctx {
    session(w, UserId::from_uuid(OWNER), PrincipalKind::Session)
}

fn session(w: &World, user: UserId, kind: PrincipalKind) -> Ctx {
    let actor = if kind == PrincipalKind::System {
        return Ctx::system("test", w.clock.clone());
    } else {
        Actor::User { user_id: user }
    };
    Ctx::builder(
        actor,
        Principal::new(user, Role::Member, kind),
        w.clock.clone(),
    )
    .build()
    .unwrap()
}

fn email() -> OutboundEmail {
    OutboundEmail {
        to: vec!["ana@partner.example".to_owned()],
        cc: vec!["bo@partner.example".to_owned()],
        subject: "Hello from Wrapt".to_owned(),
        body_md: "Hi **Ana**,\n\nsee [the plan](https://plan.example/x).\n".to_owned(),
        ..OutboundEmail::default()
    }
}

fn gmail_requests(w: &World) -> usize {
    count_requests(&w.fake, "/messages/send")
}

fn header_names(raw: &str) -> Vec<String> {
    raw.split("\r\n\r\n")
        .next()
        .unwrap()
        .split("\r\n")
        .filter(|l| !l.starts_with(' ') && !l.starts_with('\t'))
        .filter_map(|l| l.split_once(':').map(|(n, _)| n.to_ascii_lowercase()))
        .collect()
}

#[tokio::test]
async fn sends_multipart_alternative_with_text_and_html_from_markdown() {
    let m = setup().await;
    let receipt = m
        .mail
        .send(&person(&m.w), OWNER, email(), "user:a:key-1")
        .await
        .unwrap();
    let sent = m.w.fake.sent_messages();
    assert_eq!(sent.len(), 1);
    assert_eq!(receipt.external_id.as_deref(), Some(sent[0].id.as_str()));
    assert_eq!(receipt.detail["thread_id"], json!(sent[0].thread_id));
    let raw = &sent[0].raw;
    assert!(raw.contains("multipart/alternative"), "{raw}");
    assert!(raw.contains("text/plain; charset=utf-8"), "{raw}");
    assert!(raw.contains("text/html; charset=utf-8"), "{raw}");
    assert!(raw.contains("From: maya@wrapt.example"), "{raw}");
    assert!(raw.contains("To: ana@partner.example"), "{raw}");
    assert!(raw.contains("Cc: bo@partner.example"), "{raw}");
    assert!(raw.contains("Subject: Hello from Wrapt"), "{raw}");
    // The plain part is the Markdown source; the HTML part is its rendering.
    assert!(raw.contains("Hi **Ana**"), "{raw}");
    assert!(raw.contains("<strong>Ana</strong>"), "{raw}");
    assert!(
        raw.contains("<a href=\"https://plan.example/x\">the plan</a>"),
        "{raw}"
    );
}

#[tokio::test]
async fn raw_html_in_the_markdown_is_not_rendered() {
    let m = setup().await;
    let mut e = email();
    e.body_md =
        "Hi\n\n<script>alert(1)</script>\n\n<img src=\"https://track.example/p.gif\">\n".to_owned();
    m.mail
        .send(&person(&m.w), OWNER, e, "user:a:key-raw")
        .await
        .unwrap();
    let raw = &m.w.fake.sent_messages()[0].raw;
    // The plain part keeps the author's text; the HTML part must not contain live tags.
    let html_part = raw.split("text/html").nth(1).expect("an html part");
    assert!(!html_part.contains("<script"), "{html_part}");
    assert!(!html_part.contains("<img"), "{html_part}");
}

#[tokio::test]
async fn no_tracking_headers_and_message_id_comes_from_the_key() {
    let m = setup().await;
    m.mail
        .send(&person(&m.w), OWNER, email(), "user:a:key-1")
        .await
        .unwrap();
    m.mail
        .send(&person(&m.w), OWNER, email(), "user:a:key-1")
        .await
        .unwrap();
    m.mail
        .send(&person(&m.w), OWNER, email(), "user:a:key-2")
        .await
        .unwrap();
    let sent = m.w.fake.sent_messages();
    let allowed = [
        "from",
        "to",
        "cc",
        "subject",
        "date",
        "message-id",
        "mime-version",
        "content-type",
        "content-transfer-encoding",
    ];
    for name in header_names(&sent[0].raw) {
        assert!(allowed.contains(&name.as_str()), "unexpected header {name}");
    }
    let id = |raw: &str| {
        raw.lines()
            .find(|l| l.to_ascii_lowercase().starts_with("message-id:"))
            .unwrap()
            .to_owned()
    };
    assert_eq!(id(&sent[0].raw), id(&sent[1].raw), "same key, same id");
    assert_ne!(
        id(&sent[0].raw),
        id(&sent[2].raw),
        "another key, another id"
    );
    assert!(
        id(&sent[0].raw).contains("@wrapt.example>"),
        "{}",
        id(&sent[0].raw)
    );
    assert!(
        !sent[0].raw.contains("user:a:key-1"),
        "the key itself is not exposed"
    );
    // No pixel and no link rewriting.
    assert!(sent[0].raw.contains("https://plan.example/x"));
}

#[tokio::test]
async fn header_injection_is_refused_before_any_call() {
    let m = setup().await;
    for (subject, to) in [
        ("Hi\r\nBcc: evil@x.example", "ana@partner.example"),
        ("Hi\nX-Evil: 1", "ana@partner.example"),
        ("Hi", "ana@partner.example\r\nBcc: evil@x.example"),
        ("Hi", "ana@partner.example\n"),
    ] {
        let mut e = email();
        e.subject = subject.to_owned();
        e.to = vec![to.to_owned()];
        let err = m
            .mail
            .send(&person(&m.w), OWNER, e, "user:a:inj")
            .await
            .unwrap_err();
        assert_eq!(
            err,
            MailSendError::Invalid(MailInvalid::HeaderInjection),
            "{subject:?} {to:?}"
        );
    }
    assert_eq!(gmail_requests(&m.w), 0);
}

#[tokio::test]
async fn recipients_are_validated_and_capped_at_twenty() {
    let m = setup().await;
    let cx = person(&m.w);
    let mut e = email();
    e.to = vec!["not an address".to_owned()];
    assert_eq!(
        m.mail.send(&cx, OWNER, e, "k").await.unwrap_err(),
        MailSendError::Invalid(MailInvalid::InvalidRecipient)
    );
    let mut e = email();
    e.to = vec![];
    e.cc = vec![];
    assert_eq!(
        m.mail.send(&cx, OWNER, e, "k").await.unwrap_err(),
        MailSendError::Invalid(MailInvalid::InvalidRecipient)
    );
    // Twenty in total pass; twenty-one are refused.
    let mut e = email();
    e.to = (0..10).map(|i| format!("p{i}@partner.example")).collect();
    e.cc = (10..20).map(|i| format!("p{i}@partner.example")).collect();
    m.mail.send(&cx, OWNER, e.clone(), "k20").await.unwrap();
    e.cc.push("p20@partner.example".to_owned());
    assert_eq!(
        m.mail.send(&cx, OWNER, e, "k21").await.unwrap_err(),
        MailSendError::Invalid(MailInvalid::TooManyRecipients)
    );
    assert_eq!(gmail_requests(&m.w), 1);
}

#[tokio::test]
async fn subject_and_body_limits() {
    let m = setup().await;
    let cx = person(&m.w);
    let mut e = email();
    e.subject = "s".repeat(201);
    assert_eq!(
        m.mail.send(&cx, OWNER, e, "k").await.unwrap_err(),
        MailSendError::Invalid(MailInvalid::SubjectLength)
    );
    let mut e = email();
    e.body_md = "b".repeat(100 * 1024 + 1);
    assert_eq!(
        m.mail.send(&cx, OWNER, e, "k").await.unwrap_err(),
        MailSendError::Invalid(MailInvalid::BodySize)
    );
    assert_eq!(gmail_requests(&m.w), 0);
}

#[tokio::test]
async fn only_a_persons_own_session_may_send() {
    let m = setup().await;
    let other = UserId::new();
    for cx in [
        session(&m.w, UserId::from_uuid(OWNER), PrincipalKind::Pat),
        session(
            &m.w,
            UserId::from_uuid(OWNER),
            PrincipalKind::ServiceAccount,
        ),
        session(&m.w, UserId::from_uuid(OWNER), PrincipalKind::System),
        session(&m.w, UserId::from_uuid(OWNER), PrincipalKind::Ticket),
        // A session of someone else may not send from this person's connection.
        session(&m.w, other, PrincipalKind::Session),
    ] {
        let err = m.mail.send(&cx, OWNER, email(), "k").await.unwrap_err();
        assert_eq!(err, MailSendError::Forbidden);
    }
    assert_eq!(gmail_requests(&m.w), 0);
    assert!(
        m.host.selectors.lock().unwrap().is_empty(),
        "refused before the host is asked"
    );
}

#[tokio::test]
async fn the_senders_own_connection_is_selected() {
    let m = setup().await;
    m.mail
        .send(&person(&m.w), OWNER, email(), "k")
        .await
        .unwrap();
    assert_eq!(
        m.host.selectors.lock().unwrap().clone(),
        vec![ConnSelector::UserProvider(OWNER)]
    );
}

#[tokio::test]
async fn no_connection_or_no_scope_is_mail_not_enabled() {
    let m = setup().await;
    // Another person with no connection.
    let tom = UserId::new();
    let err = m
        .mail
        .send(
            &session(&m.w, tom, PrincipalKind::Session),
            tom.as_uuid(),
            email(),
            "k",
        )
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::NotEnabled);
    // The connection exists but gmail.send was never granted.
    m.w.grant_calendar_only();
    *m.host.ctx.lock().unwrap() = Some(m.w.conn_ctx());
    let err = m
        .mail
        .send(&person(&m.w), OWNER, email(), "k")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::NotEnabled);
    assert_eq!(
        gmail_requests(&m.w),
        0,
        "Google is not called without the scope"
    );
}

#[tokio::test]
async fn a_connection_that_needs_reauth_is_not_mail_not_enabled() {
    let m = setup().await;
    let mut ctx = m.w.conn_ctx();
    ctx.connection.status = Status::NeedsReauth;
    *m.host.ctx.lock().unwrap() = Some(ctx);
    let err = m
        .mail
        .send(&person(&m.w), OWNER, email(), "k")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::NeedsReauth);
    assert_eq!(gmail_requests(&m.w), 0);
}

#[tokio::test]
async fn a_401_refreshes_the_token_once() {
    let m = setup().await;
    m.w.fake.expire_access_tokens();
    *m.w.tokens.after_reject.lock().unwrap() = Some(m.w.fake.issue_access_token());
    m.mail
        .send(&person(&m.w), OWNER, email(), "k")
        .await
        .unwrap();
    assert_eq!(m.w.tokens.rejected().len(), 1);
    assert_eq!(gmail_requests(&m.w), 2, "one rejected, one accepted");
    assert_eq!(m.w.fake.sent_messages().len(), 1);

    // A second 401 in a row is not retried again and is not mail_not_enabled.
    m.w.fake.fail_next_send(GmailFailure::Unauthorized);
    m.w.fake.fail_next_send(GmailFailure::Unauthorized);
    let err = m
        .mail
        .send(&person(&m.w), OWNER, email(), "k2")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::Transient);
    assert_eq!(m.w.fake.sent_messages().len(), 1);
}

#[tokio::test]
async fn rate_limit_and_server_errors_are_transient_failures() {
    let m = setup().await;
    let cx = person(&m.w);
    m.w.fake.fail_next_send(GmailFailure::RateLimited);
    let err = m.mail.send(&cx, OWNER, email(), "k1").await.unwrap_err();
    assert!(
        matches!(err, MailSendError::RateLimited { retry_after } if retry_after > Duration::ZERO),
        "{err:?}"
    );
    m.w.fake.fail_next_send(GmailFailure::Server);
    assert_eq!(
        m.mail.send(&cx, OWNER, email(), "k2").await.unwrap_err(),
        MailSendError::Transient
    );
    m.w.fake.fail_next_send(GmailFailure::Rejected);
    assert_eq!(
        m.mail.send(&cx, OWNER, email(), "k3").await.unwrap_err(),
        MailSendError::Rejected
    );
    assert!(m.w.fake.sent_messages().is_empty());
}

#[tokio::test]
async fn a_lost_response_is_an_unknown_outcome() {
    let m = setup().await;
    m.w.fake.lose_response_next_send();
    let err = m
        .mail
        .send(&person(&m.w), OWNER, email(), "k")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::OutcomeUnknown);
    assert_eq!(m.w.fake.sent_messages().len(), 1, "Gmail has it");
}

#[tokio::test]
async fn insufficient_permissions_removes_the_scope_and_is_mail_not_enabled() {
    let m = setup().await;
    m.w.fake.revoke_gmail_scope();
    let err = m
        .mail
        .send(&person(&m.w), OWNER, email(), "k")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::NotEnabled);
    assert_eq!(
        m.host.removed.lock().unwrap().clone(),
        vec![(
            m.w.conn_id,
            "https://www.googleapis.com/auth/gmail.send".to_owned()
        )]
    );
    assert!(m.w.fake.sent_messages().is_empty());
}

/// A token source whose grant is gone.
struct DeadGrant;

#[async_trait]
impl TokenSource for DeadGrant {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Err(ConnectorError::InvalidGrant("invalid_grant".to_owned()))
    }

    async fn rejected(&self, _used: &SecretString) {}
}

#[tokio::test]
async fn invalid_grant_is_needs_reauth_never_mail_not_enabled() {
    let m = setup().await;
    let mut ctx = m.w.conn_ctx();
    ctx.tokens = Arc::new(DeadGrant);
    *m.host.ctx.lock().unwrap() = Some(ctx);
    let err = m
        .mail
        .send(&person(&m.w), OWNER, email(), "k")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::NeedsReauth);
    assert!(m.host.removed.lock().unwrap().is_empty(), "the scope stays");
}

/// A token source whose refresh times out on the wire (the same message prefix a Gmail
/// transport failure carries).
struct RefreshTimesOut;

#[async_trait]
impl TokenSource for RefreshTimesOut {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Err(ConnectorError::Transient(
            "request failed: operation timed out".to_owned(),
        ))
    }

    async fn rejected(&self, _used: &SecretString) {}
}

#[tokio::test]
async fn a_token_refresh_failure_is_transient_not_an_unknown_outcome() {
    let m = setup().await;
    let mut ctx = m.w.conn_ctx();
    ctx.tokens = Arc::new(RefreshTimesOut);
    *m.host.ctx.lock().unwrap() = Some(ctx);
    let err = m
        .mail
        .send(&person(&m.w), OWNER, email(), "k")
        .await
        .unwrap_err();
    assert_eq!(err, MailSendError::Transient);
    assert_eq!(gmail_requests(&m.w), 0, "nothing reached Gmail");
}

#[tokio::test]
async fn the_gate_key_is_google_gmail_per_user_at_sixty_a_minute() {
    let m = setup().await;
    m.mail
        .send(&person(&m.w), OWNER, email(), "k")
        .await
        .unwrap();
    assert_eq!(m.w.gate.keys(), vec![(format!("google:gmail:{OWNER}"), 60)]);
}

#[tokio::test]
async fn tokens_never_reach_errors() {
    let m = setup().await;
    let token = m.w.tokens.current.lock().unwrap().clone();
    m.w.fake.fail_next_send(GmailFailure::Server);
    let err = m
        .mail
        .send(&person(&m.w), OWNER, email(), "k")
        .await
        .unwrap_err();
    assert!(!format!("{err:?} {err}").contains(&token));
}

#[tokio::test]
async fn the_action_sink_executes_kind_email_and_nothing_else() {
    let m = setup().await;
    let connector = m.w.dyn_connector();
    let sink = connector.actions().expect("the connector has actions");
    let ctx = m.w.conn_ctx();
    let receipt = sink
        .execute(
            &ctx,
            OutboundAction {
                kind: "email".to_owned(),
                payload: json!({
                    "to": ["ana@partner.example"],
                    "cc": [],
                    "subject": "Hi",
                    "body_md": "Hello",
                }),
            },
            "user:a:sink",
        )
        .await
        .unwrap();
    assert_eq!(m.w.fake.sent_messages().len(), 1);
    assert_eq!(
        receipt.external_id.as_deref(),
        Some(m.w.fake.sent_messages()[0].id.as_str())
    );
    let err = sink
        .execute(
            &ctx,
            OutboundAction {
                kind: "calendar.insert".to_owned(),
                payload: json!({}),
            },
            "k",
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::Permanent { .. }), "{err:?}");
    assert_eq!(m.w.fake.sent_messages().len(), 1);
}
