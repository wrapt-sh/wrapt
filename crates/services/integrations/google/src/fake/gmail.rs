//! The Gmail slice of the fake Google (ML1a): `POST /gmail/v1/users/me/messages/send` with a
//! base64url `raw` RFC 822 message, scope-checked by the grant behind the access token, plus the
//! hooks a test uses to make a send fail, or succeed with the answer lost on the way.

use std::collections::VecDeque;
use std::io;

use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use super::{FakeGoogle, State_, bearer, failure, google_error, json_response};

/// The path of the send endpoint.
pub(super) const SEND_PATH: &str = "/gmail/v1/users/me/messages/send";

/// A message the fake accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMessage {
    /// The message id Gmail answered.
    pub id: String,
    /// The thread id Gmail answered.
    pub thread_id: String,
    /// The decoded RFC 822 text the caller sent.
    pub raw: String,
}

/// How a scripted send fails ([`FakeGoogle::fail_next_send`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GmailFailure {
    /// `429` with `Retry-After`.
    RateLimited,
    /// `503`.
    Server,
    /// `401`, as for an expired access token.
    Unauthorized,
    /// `403 insufficientPermissions`, as when `gmail.send` was removed.
    InsufficientPermissions,
    /// `400 invalidArgument`, a message Gmail refuses.
    Rejected,
}

/// The Gmail data and switches of the fake.
#[derive(Default)]
pub(super) struct GmailState {
    sent: Vec<SentMessage>,
    fail: VecDeque<GmailFailure>,
    lose_next: bool,
    /// Grants issued from now on lack `gmail.send` (the box unticked on the consent screen).
    pub(super) deny_scope: bool,
}

impl FakeGoogle {
    /// Every message the fake accepted, oldest first.
    #[must_use]
    pub fn sent_messages(&self) -> Vec<SentMessage> {
        self.state().gmail.sent.clone()
    }

    /// The next send answers `kind` and stores nothing.
    pub fn fail_next_send(&self, kind: GmailFailure) {
        self.state().gmail.fail.push_back(kind);
    }

    /// The next send is accepted and stored, but the answer never reaches the caller (the
    /// connection breaks after the response starts).
    pub fn lose_response_next_send(&self) {
        self.state().gmail.lose_next = true;
    }

    /// The person removes `gmail.send` in their Google account: every grant issued so far keeps
    /// working for the calendar but a send answers `403 insufficientPermissions`, and token
    /// answers stop listing the scope. A new consent can grant it again.
    pub fn revoke_gmail_scope(&self) {
        for refresh in self.state().refresh.values_mut() {
            refresh.gmail = false;
        }
    }

    /// Grants issued from now on lack `gmail.send`, as when the box is unticked on Google's
    /// granular consent screen.
    pub fn deny_gmail_scope(&self) {
        self.state().gmail.deny_scope = true;
    }
}

/// The `Authorization` token's grant covers `gmail.send`.
fn has_gmail(st: &State_, headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .and_then(|token| st.access.get(token))
        .and_then(|access| st.refresh.get(&access.refresh))
        .is_some_and(|refresh| refresh.gmail)
}

/// Serves `messages.send`.
pub(super) fn send(st: &mut State_, headers: &HeaderMap, body: &[u8]) -> Response {
    if let Some(kind) = st.gmail.fail.pop_front() {
        return match kind {
            GmailFailure::RateLimited => failure(429),
            GmailFailure::Server => failure(503),
            GmailFailure::Unauthorized => google_error(401, "authError", "Invalid Credentials"),
            GmailFailure::InsufficientPermissions => {
                google_error(403, "insufficientPermissions", "Insufficient Permission")
            }
            GmailFailure::Rejected => google_error(400, "invalidArgument", "Invalid To header"),
        };
    }
    if let Err(response) = bearer(st, headers) {
        return *response;
    }
    if !has_gmail(st, headers) {
        return google_error(403, "insufficientPermissions", "Insufficient Permission");
    }
    let raw = serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v.get("raw").and_then(Value::as_str).map(str::to_owned))
        .and_then(|raw| URL_SAFE_NO_PAD.decode(raw.trim_end_matches('=')).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok());
    let Some(raw) = raw.filter(|r| !r.is_empty()) else {
        return google_error(400, "invalidArgument", "Invalid value for raw");
    };
    st.counter += 1;
    let n = st.counter;
    let message = SentMessage {
        id: format!("fake-msg-{n}"),
        thread_id: format!("fake-thread-{n}"),
        raw,
    };
    let answer = json!({"id": message.id, "threadId": message.thread_id, "labelIds": ["SENT"]});
    st.gmail.sent.push(message);
    if std::mem::take(&mut st.gmail.lose_next) {
        // The head goes out, then the body breaks: the caller sees a transport failure while
        // Gmail has the message.
        let broken = futures_util::stream::once(async {
            Err::<axum::body::Bytes, _>(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "the connection was lost",
            ))
        });
        return (StatusCode::OK, Body::from_stream(broken)).into_response();
    }
    json_response(200, &answer)
}
