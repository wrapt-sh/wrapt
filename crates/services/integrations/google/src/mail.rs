//! Sending mail through a person's own Gmail (ML1a task 5, ADR-0110 §3): `GoogleMail` for
//! modules and the Gmail `ActionSink` for the outbound layer.
//!
//! A message is built as RFC 5322 `multipart/alternative` (UTF-8): the Markdown source as the
//! plain part and its rendering, with raw HTML switched off, as the HTML part. There are no
//! tracking headers, pixels or rewritten links, and the `Message-ID` is derived from the
//! idempotency key. A CR or LF in any header value is refused. The call goes to
//! `users.messages.send` with the person's access token through the [`CallGate`] under the key
//! `google:gmail:<user>` (60 a minute per person). Tokens never reach an error or a log line.
//!
//! This layer does not remember anything: a repeated key sends again. The core's
//! execute-and-persist boundary writes the receipt and answers a repeated key from it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use http::Method;
use lettre::Message;
use lettre::message::header::ContentType;
use lettre::message::{Mailbox, MultiPart, SinglePart};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::principal::PrincipalKind;
use wrapt_integrations_api::domain::GoogleMail;
use wrapt_integrations_api::dto::{GMAIL_SEND_SCOPE, Status};
use wrapt_integrations_api::mail::{
    KIND_EMAIL, MAX_BODY_BYTES, MAX_RECIPIENTS, MAX_SUBJECT_CHARS, MailInvalid, MailSendError,
    OutboundEmail,
};
use wrapt_integrations_api::sdk::{
    ActionReceipt, ActionSink, CallGate, CallOutcome, ConnCtx, ConnSelector, ConnectorError,
    OutboundAction, TokenSource,
};

use crate::client::{
    Client, INSUFFICIENT_PERMISSIONS, KEY_GMAIL, READ_FAILED, Surface, TRANSPORT_FAILED, Via,
};
use crate::connector::{GoogleConnector, PROVIDER};

impl GoogleConnector {
    /// This connector as the [`GoogleMail`] domain trait (the raw send, with no receipt).
    #[must_use]
    pub fn mail(self: &Arc<Self>) -> Arc<dyn GoogleMail> {
        self.clone()
    }
}

/// Wraps the connection's gate so that Gmail calls are admitted under `google:gmail:<user>`.
struct UserGate<'a> {
    inner: &'a dyn CallGate,
    key: String,
}

#[async_trait]
impl CallGate for UserGate<'_> {
    async fn admit(&self, _key: &str, per_minute: u32) -> Result<(), ConnectorError> {
        self.inner.admit(&self.key, per_minute).await
    }

    async fn record(&self, outcome: CallOutcome) {
        self.inner.record(outcome).await;
    }
}

fn has_control(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\r' | '\n' | '\0'))
}

/// The request checks that need no network.
fn validate(email: &OutboundEmail) -> Result<(), MailInvalid> {
    let all = || email.to.iter().chain(&email.cc);
    if has_control(&email.subject) || all().any(|a| has_control(a)) {
        return Err(MailInvalid::HeaderInjection);
    }
    if email.to.is_empty() {
        return Err(MailInvalid::InvalidRecipient);
    }
    if email.to.len() + email.cc.len() > MAX_RECIPIENTS {
        return Err(MailInvalid::TooManyRecipients);
    }
    if all().any(|a| a.parse::<lettre::Address>().is_err()) {
        return Err(MailInvalid::InvalidRecipient);
    }
    if email.subject.trim().is_empty() || email.subject.chars().count() > MAX_SUBJECT_CHARS {
        return Err(MailInvalid::SubjectLength);
    }
    if email.body_md.trim().is_empty() || email.body_md.len() > MAX_BODY_BYTES {
        return Err(MailInvalid::BodySize);
    }
    Ok(())
}

/// A message id that is a pure function of the idempotency key (and does not show it).
fn message_id(key: &str, domain: &str) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(format!("workplace-mail:{key}").as_bytes());
    let mut local = String::with_capacity(32);
    for b in &digest[..16] {
        let _ = write!(local, "{b:02x}");
    }
    format!("<{local}@{domain}>")
}

fn html_of(markdown: &str) -> String {
    // The default options render raw HTML as a comment and drop unsafe URL schemes.
    comrak::markdown_to_html(markdown, &comrak::Options::default())
}

/// The RFC 5322 message, as bytes.
fn build(
    from: &lettre::Address,
    email: &OutboundEmail,
    key: &str,
    now: SystemTime,
) -> Result<Vec<u8>, MailSendError> {
    let invalid = || MailSendError::Invalid(MailInvalid::InvalidRecipient);
    let mut builder = Message::builder()
        .from(Mailbox::new(None, from.clone()))
        .subject(email.subject.clone())
        .date(now)
        .message_id(Some(message_id(key, from.domain())));
    for to in &email.to {
        builder = builder.to(Mailbox::new(None, to.parse().map_err(|_| invalid())?));
    }
    for cc in &email.cc {
        builder = builder.cc(Mailbox::new(None, cc.parse().map_err(|_| invalid())?));
    }
    let plain = SinglePart::builder()
        .header(ContentType::TEXT_PLAIN)
        .body(email.body_md.clone());
    let html = SinglePart::builder()
        .header(ContentType::TEXT_HTML)
        .body(html_of(&email.body_md));
    builder
        .multipart(MultiPart::alternative().singlepart(plain).singlepart(html))
        .map(|m| m.formatted())
        .map_err(|_| MailSendError::Internal)
}

/// The connection's token source, remembering that a token could not be had: such a failure
/// happens before any request to Gmail, so nothing was dispatched.
struct StageTokens<'a> {
    inner: &'a dyn TokenSource,
    failed: AtomicBool,
}

#[async_trait]
impl TokenSource for StageTokens<'_> {
    async fn access_token(&self) -> Result<secrecy::SecretString, ConnectorError> {
        let token = self.inner.access_token().await;
        if token.is_err() {
            self.failed.store(true, Ordering::SeqCst);
        }
        token
    }

    async fn rejected(&self, used: &secrecy::SecretString) {
        self.inner.rejected(used).await;
    }
}

/// What a call's failure means for a send. `before_dispatch` is true when the failure came from
/// getting a token, before any request was made.
fn classify(error: ConnectorError, before_dispatch: bool) -> MailSendError {
    match error {
        ConnectorError::InvalidGrant(_) | ConnectorError::Revoked(_) => MailSendError::NeedsReauth,
        ConnectorError::RateLimited { retry_after } => MailSendError::RateLimited { retry_after },
        ConnectorError::Transient(text)
            if !before_dispatch
                && (text.starts_with(TRANSPORT_FAILED) || text.starts_with(READ_FAILED)) =>
        {
            // The request may have reached Gmail: never retried automatically.
            MailSendError::OutcomeUnknown
        }
        ConnectorError::Permanent { .. } | ConnectorError::NotFound => MailSendError::Rejected,
        // A second 401 after a refresh, the breaker, a 5xx and a gate failure: nothing was sent.
        _ => MailSendError::Transient,
    }
}

impl GoogleConnector {
    /// Sends `email` on `conn`. `cx` is given when the caller can have a revoked scope removed
    /// from the stored connection.
    async fn send_on(
        &self,
        conn: &ConnCtx,
        cx: Option<&Ctx>,
        email: &OutboundEmail,
        key: &str,
    ) -> Result<ActionReceipt, MailSendError> {
        match conn.connection.status {
            Status::Active => {}
            Status::NeedsReauth => return Err(MailSendError::NeedsReauth),
            Status::Revoked | Status::Expired => return Err(MailSendError::NotEnabled),
            Status::Paused | Status::Error => return Err(MailSendError::Transient),
        }
        if !conn
            .connection
            .granted_scopes
            .iter()
            .any(|s| s == GMAIL_SEND_SCOPE)
        {
            return Err(MailSendError::NotEnabled);
        }
        let user = conn
            .connection
            .owner_user_id
            .ok_or(MailSendError::Forbidden)?;
        let from = conn
            .connection
            .metadata
            .get("email")
            .and_then(Value::as_str)
            .and_then(|a| a.parse::<lettre::Address>().ok())
            .ok_or_else(|| {
                tracing::warn!("google mail: the connection has no usable sender address");
                MailSendError::Internal
            })?;
        let raw = build(&from, email, key, SystemTime::from(conn.now.as_jiff()))?;
        let body = json!({"raw": URL_SAFE_NO_PAD.encode(raw)});
        let url = Client::url(
            &self.settings().api_base_url,
            &["gmail", "v1", "users", "me", "messages", "send"],
            &[],
        );
        let gate = UserGate {
            inner: conn.gate.as_ref(),
            key: format!("{KEY_GMAIL}:{user}"),
        };
        let tokens = StageTokens {
            inner: conn.tokens.as_ref(),
            failed: AtomicBool::new(false),
        };
        let reply = self
            .client()
            .with_tokens(
                &tokens,
                Via {
                    gate: &gate,
                    now: conn.now,
                },
                Surface::Gmail,
                Method::POST,
                &url,
                Some(&body),
            )
            .await;
        match reply {
            Ok(reply) => {
                let answer: Value = reply.json().map_err(|_| MailSendError::OutcomeUnknown)?;
                let id = answer.get("id").and_then(Value::as_str).map(str::to_owned);
                let thread = answer
                    .get("threadId")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                Ok(ActionReceipt {
                    external_id: id,
                    detail: json!({"thread_id": thread}),
                })
            }
            Err(ConnectorError::Permanent { code, .. }) if code == INSUFFICIENT_PERMISSIONS => {
                // The person removed `gmail.send` in their Google account: say so on the spot.
                if let (Some(cx), Some(host)) = (cx, self.host())
                    && let Err(error) = host
                        .remove_granted_scope(cx, conn.connection.id, GMAIL_SEND_SCOPE)
                        .await
                {
                    tracing::warn!(%error, "google mail: could not remove the revoked scope");
                }
                Err(MailSendError::NotEnabled)
            }
            Err(error) => Err(classify(error, tokens.failed.load(Ordering::SeqCst))),
        }
    }
}

#[async_trait]
impl GoogleMail for GoogleConnector {
    async fn send(
        &self,
        cx: &Ctx,
        user_id: Uuid,
        email: OutboundEmail,
        idempotency_key: &str,
    ) -> Result<ActionReceipt, MailSendError> {
        let principal = cx.principal();
        if principal.kind != PrincipalKind::Session
            || matches!(cx.actor(), Actor::Agent { .. })
            || principal.user_id.as_uuid() != user_id
        {
            return Err(MailSendError::Forbidden);
        }
        validate(&email).map_err(MailSendError::Invalid)?;
        let host = self.host().ok_or(MailSendError::Transient)?.clone();
        let conn = host
            .conn_ctx(cx, PROVIDER, ConnSelector::UserProvider(user_id))
            .await
            .map_err(|error| {
                tracing::warn!(%error, "google mail: the connection could not be read");
                MailSendError::Transient
            })?
            .ok_or(MailSendError::NotEnabled)?;
        self.send_on(&conn, Some(cx), &email, idempotency_key).await
    }
}

/// The payload of an `email` action.
#[derive(Deserialize)]
struct EmailPayload {
    to: Vec<String>,
    #[serde(default)]
    cc: Vec<String>,
    subject: String,
    body_md: String,
}

fn permanent(code: &str) -> ConnectorError {
    ConnectorError::Permanent {
        code: code.to_owned(),
        message: String::new(),
    }
}

#[async_trait]
impl ActionSink for GoogleConnector {
    async fn execute(
        &self,
        cx: &ConnCtx,
        a: OutboundAction,
        idem: &str,
    ) -> Result<ActionReceipt, ConnectorError> {
        if a.kind != KIND_EMAIL {
            return Err(permanent("unsupported_action"));
        }
        let payload: EmailPayload =
            serde_json::from_value(a.payload).map_err(|_| permanent("invalid_payload"))?;
        let email = OutboundEmail {
            to: payload.to,
            cc: payload.cc,
            subject: payload.subject,
            body_md: payload.body_md,
            ..OutboundEmail::default()
        };
        validate(&email).map_err(|why| permanent(why.code()))?;
        self.send_on(cx, None, &email, idem)
            .await
            .map_err(|error| match error {
                MailSendError::NeedsReauth => {
                    ConnectorError::InvalidGrant("invalid_grant".to_owned())
                }
                MailSendError::RateLimited { retry_after } => {
                    ConnectorError::RateLimited { retry_after }
                }
                MailSendError::Transient | MailSendError::OutcomeUnknown => {
                    ConnectorError::Transient(error.code().to_owned())
                }
                other => permanent(other.code()),
            })
    }
}
