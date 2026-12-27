//! Opt-in support for service/job tests and delivery through a lane-local Mailpit.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_core::future::BoxFuture;
use serde::Deserialize;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use wrapt_mail_api::EmailId;

use crate::{OutgoingEmail, SmtpConfig, TlsMode, Transport, TransportError, TransportReceipt};

/// A deterministic transport that records ids, repeating the final scripted result.
pub struct ScriptedTransport {
    state: Mutex<ScriptState>,
    hanging: bool,
    gate: Option<TransportGate>,
}

struct ScriptState {
    results: Vec<Result<TransportReceipt, TransportError>>,
    sent: Vec<EmailId>,
}

impl ScriptedTransport {
    /// Script the outcomes. An empty script succeeds without a provider id.
    #[must_use]
    pub fn new(results: Vec<Result<TransportReceipt, TransportError>>) -> Self {
        Self {
            state: Mutex::new(ScriptState {
                results,
                sent: Vec::new(),
            }),
            hanging: false,
            gate: None,
        }
    }

    /// A send that records its call and stays pending until dropped.
    #[must_use]
    pub fn hanging() -> Self {
        Self {
            hanging: true,
            ..Self::new(Vec::new())
        }
    }

    /// Block sends at a gate; the handle observes arrival and releases all blocked sends.
    #[must_use]
    pub fn with_gate(mut self) -> (Self, TransportGate) {
        let gate = TransportGate(Arc::new(GateState {
            released: CancellationToken::new(),
            blocked: watch::channel(false).0,
        }));
        self.gate = Some(gate.clone());
        (self, gate)
    }

    /// Number of send futures that have been polled, including cancelled sends.
    #[must_use]
    pub fn calls(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sent
            .len()
    }

    /// Message ids in call order, including cancelled sends.
    #[must_use]
    pub fn sent(&self) -> Vec<EmailId> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sent
            .clone()
    }
}

impl Transport for ScriptedTransport {
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>> {
        Box::pin(async move {
            let result = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let index = state.sent.len().min(state.results.len().saturating_sub(1));
                state.sent.push(email.id);
                state
                    .results
                    .get(index)
                    .cloned()
                    .unwrap_or(Ok(TransportReceipt {
                        provider_message_id: None,
                    }))
            };
            if let Some(gate) = &self.gate {
                gate.0.blocked.send_replace(true);
                gate.0.released.cancelled().await;
            }
            if self.hanging {
                return std::future::pending().await;
            }
            result
        })
    }
}

struct GateState {
    released: CancellationToken,
    blocked: watch::Sender<bool>,
}

/// A one-way test gate. Arrival and release stay observable to late subscribers.
#[derive(Clone)]
pub struct TransportGate(Arc<GateState>);

impl TransportGate {
    /// Release all current and future sends through this gate.
    pub fn release(&self) {
        self.0.released.cancel();
    }

    /// Resolve after a send reaches the gate, even if it arrived before this call.
    pub async fn wait_until_blocked(&self) {
        let mut receiver = self.0.blocked.subscribe();
        let _ = receiver.wait_for(|blocked| *blocked).await;
    }
}

/// A lane-local Mailpit SMTP endpoint and its plain HTTP API.
pub struct Mailpit {
    host: String,
    port: u16,
    api: String,
    client: reqwest::Client,
}

/// The three summary fields used in delivery assertions.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MailpitSummary {
    /// Mailpit's opaque provider id (`ID`).
    #[serde(rename = "ID")]
    pub id: String,
    /// RFC Message-ID without angle brackets (`MessageID`).
    #[serde(rename = "MessageID")]
    pub message_id: String,
    /// Decoded subject.
    #[serde(rename = "Subject")]
    pub subject: String,
}

/// Decoded content and headers returned by Mailpit's message API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MailpitMessage {
    /// Mailpit's opaque provider id.
    pub id: String,
    /// RFC Message-ID without angle brackets.
    pub message_id: String,
    /// Decoded subject.
    pub subject: String,
    /// Sender address.
    pub from_address: String,
    /// Recipients as `(display name, address)`.
    pub to: Vec<(String, String)>,
    /// Decoded plain text body.
    pub text: String,
    /// Decoded HTML body, or empty when absent.
    pub html: String,
}

impl Mailpit {
    /// Read both test endpoints, without falling back to the shared development Mailpit.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let smtp = std::env::var("WRAPT_TEST_MAILPIT_SMTP").ok()?;
        let api = std::env::var("WRAPT_TEST_MAILPIT_API").ok()?;
        let (host, port) = smtp.rsplit_once(':')?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let port: u16 = port.parse().ok()?;
        if host.is_empty() || port == 0 || api.is_empty() {
            return None;
        }
        // The workspace reqwest is built without a crypto provider; install ring, as the rest
        // of the workspace does. A provider installed earlier stays (the error is ignored).
        let _ = rustls::crypto::ring::default_provider().install_default();
        Some(Self {
            host: host.to_owned(),
            port,
            api: api.trim_end_matches('/').to_owned(),
            client: reqwest::Client::new(),
        })
    }

    /// Announce a local skip when unconfigured; CI must provide both endpoints.
    ///
    /// # Panics
    /// In CI if either endpoint is missing or invalid.
    #[must_use]
    #[allow(clippy::print_stderr)] // Test skips must remain visible without a tracing subscriber.
    pub fn require(test_name: &str) -> Option<Self> {
        let mailpit = Self::from_env();
        if mailpit.is_none() {
            let message = format!(
                "skipped {test_name}: set WRAPT_TEST_MAILPIT_SMTP and WRAPT_TEST_MAILPIT_API"
            );
            assert!(std::env::var_os("CI").is_none(), "{message}");
            eprintln!("{message}");
        }
        mailpit
    }

    /// Plain development SMTP, no credentials, with a ten-second attempt budget.
    #[must_use]
    pub fn smtp_config(&self) -> SmtpConfig {
        SmtpConfig {
            host: self.host.clone(),
            port: self.port,
            tls: TlsMode::None,
            username: None,
            password: None,
            timeout_secs: 10,
        }
    }

    /// Search by recipient using an encoded query parameter.
    pub async fn search_to(&self, address: &str) -> Vec<MailpitSummary> {
        self.search("to", address).await
    }

    /// Search by RFC Message-ID using an encoded query parameter.
    pub async fn search_message_id(&self, id: &str) -> Vec<MailpitSummary> {
        self.search("message-id", id).await
    }

    async fn search(&self, field: &str, value: &str) -> Vec<MailpitSummary> {
        let mut url = reqwest::Url::parse(&format!("{}/api/v1/search", self.api))
            .unwrap_or_else(|_| panic!("invalid Mailpit API URL"));
        url.query_pairs_mut()
            .append_pair("query", &format!("{field}:{value}"));
        let bytes = self
            .client
            .get(url)
            .send()
            .await
            .unwrap_or_else(|_| panic!("Mailpit search request failed"))
            .error_for_status()
            .unwrap_or_else(|_| panic!("Mailpit search returned an error status"))
            .bytes()
            .await
            .unwrap_or_else(|_| panic!("Mailpit search body could not be read"));
        let response: SearchResponse = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("invalid Mailpit search response"));
        response.messages
    }

    /// Read one message's decoded headers and both bodies.
    pub async fn message(&self, mailpit_id: &str) -> MailpitMessage {
        let bytes = self
            .client
            .get(format!("{}/api/v1/message/{mailpit_id}", self.api))
            .send()
            .await
            .unwrap_or_else(|_| panic!("Mailpit message request failed"))
            .error_for_status()
            .unwrap_or_else(|_| panic!("Mailpit message returned an error status"))
            .bytes()
            .await
            .unwrap_or_else(|_| panic!("Mailpit message body could not be read"));
        let response: MessageResponse = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("invalid Mailpit message response"));
        MailpitMessage {
            id: response.id,
            message_id: response.message_id,
            subject: response.subject,
            from_address: response.from.address,
            to: response
                .to
                .into_iter()
                .map(|to| (to.name, to.address))
                .collect(),
            text: response.text,
            html: response.html,
        }
    }

    /// Poll for at least `count` messages within a deadline, including HTTP request time.
    ///
    /// # Panics
    /// If the API fails or the deadline expires before enough messages arrive.
    pub async fn wait_for_to(
        &self,
        address: &str,
        count: usize,
        timeout: Duration,
    ) -> Vec<MailpitSummary> {
        tokio::time::timeout(timeout, async {
            loop {
                let messages = self.search_to(address).await;
                if messages.len() >= count {
                    return messages;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("Mailpit delivery wait timed out"))
    }
}

#[derive(Deserialize)]
struct SearchResponse {
    messages: Vec<MailpitSummary>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Address {
    #[serde(default)]
    name: String,
    address: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MessageResponse {
    #[serde(rename = "ID")]
    id: String,
    #[serde(rename = "MessageID")]
    message_id: String,
    subject: String,
    from: Address,
    to: Vec<Address>,
    #[serde(default)]
    text: String,
    #[serde(rename = "HTML", default)]
    html: String,
}

/// A unique fictional recipient so concurrent tests never need to empty Mailpit.
#[must_use]
pub fn fresh_recipient() -> String {
    format!("t-{}@wrapt.example", uuid::Uuid::now_v7())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{OutgoingEmail, Transport};
    use wrapt_mail_api::{EmailId, Mailbox, codes};

    fn email() -> OutgoingEmail {
        OutgoingEmail {
            id: EmailId::new(),
            from: Mailbox::new("wrapt@wrapt.example", None).unwrap(),
            to: Mailbox::new(&fresh_recipient(), None).unwrap(),
            subject: "Test".to_owned(),
            text: "Hello".to_owned(),
            html: None,
        }
    }

    #[tokio::test]
    async fn scripted_results_repeat_the_last_and_record_ids_in_order() {
        let failure = TransportError::Transient {
            code: codes::CONNECTION,
            smtp_status: None,
        };
        let success = TransportReceipt {
            provider_message_id: Some("ABC123".to_owned()),
        };
        let transport = ScriptedTransport::new(vec![Err(failure.clone()), Ok(success.clone())]);
        let first = email();
        let second = email();
        assert_eq!(transport.send(&first).await, Err(failure));
        assert_eq!(transport.send(&second).await, Ok(success.clone()));
        assert_eq!(transport.send(&first).await, Ok(success));
        assert_eq!(transport.calls(), 3);
        assert_eq!(transport.sent(), vec![first.id, second.id, first.id]);
    }

    #[tokio::test]
    async fn hanging_transport_records_the_call_before_cancellation() {
        let transport = ScriptedTransport::hanging();
        let email = email();
        assert!(
            tokio::time::timeout(Duration::from_millis(10), transport.send(&email))
                .await
                .is_err()
        );
        assert_eq!(transport.sent(), vec![email.id]);
        assert_eq!(transport.calls(), 1);
    }

    #[tokio::test]
    async fn gate_announces_a_waiting_send_and_release_unblocks_it() {
        let receipt = TransportReceipt {
            provider_message_id: None,
        };
        let (transport, gate) = ScriptedTransport::new(vec![Ok(receipt.clone())]).with_gate();
        let email = email();
        let mut send = transport.send(&email);
        tokio::select! {
            () = gate.wait_until_blocked() => {}
            result = &mut send => panic!("gate did not block: {result:?}"),
        }
        assert_eq!(transport.calls(), 1);
        gate.release();
        assert_eq!(send.await, Ok(receipt.clone()));
        // Both notifications remain observable even when subscribed after the event.
        gate.wait_until_blocked().await;
        assert_eq!(transport.send(&email).await, Ok(receipt));
    }

    #[test]
    fn fresh_recipients_are_distinct_fictional_mailboxes() {
        let first = fresh_recipient();
        let second = fresh_recipient();
        assert_ne!(first, second);
        assert!(first.starts_with("t-"));
        assert!(first.ends_with("@wrapt.example"));
        assert!(Mailbox::new(&first, None).is_ok());
    }
}
