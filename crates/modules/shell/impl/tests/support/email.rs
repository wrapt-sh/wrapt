//! A scripted in-memory `EmailSender` with SV4's semantics (plan SV8c G1): the first message per
//! idempotency key wins, a different message under the same key is `IdempotencyKeyReused`, a
//! sent key returns `created: false` without delivering again, an abandoned or rejected key
//! returns its stored code, and an agent actor is forbidden. Results of new sends come from a
//! script, `Ok` by default.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_core::actor::ActorKind;
use wrapt_mail_api::{
    Delivered, EmailError, EmailId, EmailMessage, EmailReceipt, EmailSender, EmailView, codes,
};

/// What the next send that reaches the transport does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scripted {
    /// Delivers: the key becomes sent.
    Ok,
    /// A transient failure; the key stays pending.
    Transient(&'static str),
    /// Another attempt holds the lease.
    InFlight(Duration),
    /// A permanent failure; the key is rejected with this code from now on.
    Rejected(&'static str),
    /// Mail is disabled.
    Disabled,
    /// A dependency is unavailable.
    Unavailable,
    /// SMTP accepted the message, but the outcome was not recorded: the message is delivered, the
    /// key stays pending and the call returns `Transient` (SV4's acceptance-to-recording window).
    AcceptedThenTransient,
}

#[derive(Clone, Debug)]
enum KeyState {
    Pending,
    Sent,
    Rejected(&'static str),
}

struct Entry {
    message: EmailMessage,
    id: EmailId,
    state: KeyState,
}

#[derive(Default)]
struct Inner {
    calls: Vec<EmailMessage>,
    delivered: Vec<EmailMessage>,
    keys: HashMap<String, Entry>,
    script: VecDeque<Scripted>,
}

/// See the module documentation.
#[derive(Default)]
pub struct FakeSender {
    inner: Mutex<Inner>,
}

impl FakeSender {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends results for the next sends that reach the transport (`Ok` once the queue is empty).
    pub fn script(&self, results: impl IntoIterator<Item = Scripted>) {
        self.lock().script.extend(results);
    }

    /// Every message passed to `send` that passed validation, in order, including repeats.
    pub fn calls(&self) -> Vec<EmailMessage> {
        self.lock().calls.clone()
    }

    /// Every message handed to the transport, in order.
    pub fn delivered(&self) -> Vec<EmailMessage> {
        self.lock().delivered.clone()
    }

    /// Marks a pending key as given up unsent, as SV4's purge does: it is rejected with
    /// `abandoned` from now on.
    pub fn abandon(&self, key: &str) {
        let mut inner = self.lock();
        let entry = inner.keys.get_mut(key).expect("a key that was sent to");
        assert!(
            matches!(entry.state, KeyState::Pending),
            "only a pending key is abandoned"
        );
        entry.state = KeyState::Rejected(codes::ABANDONED);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap()
    }
}

fn delivered(id: EmailId, created: bool) -> Delivered {
    Delivered {
        id,
        provider_message_id: Some(format!("fake-{}", id.as_uuid().simple())),
        created,
    }
}

#[async_trait]
impl EmailSender for FakeSender {
    async fn send(&self, cx: &Ctx, message: EmailMessage) -> Result<Delivered, EmailError> {
        if cx.actor().kind() == ActorKind::Agent {
            return Err(EmailError::Forbidden);
        }
        message.validate()?;
        let mut inner = self.lock();
        inner.calls.push(message.clone());
        let created = !inner.keys.contains_key(&message.idempotency_key);
        let entry = inner
            .keys
            .entry(message.idempotency_key.clone())
            .or_insert_with(|| Entry {
                message: message.clone(),
                id: EmailId::new(),
                state: KeyState::Pending,
            });
        if entry.message != message {
            return Err(EmailError::IdempotencyKeyReused);
        }
        let id = entry.id;
        match entry.state {
            KeyState::Sent => return Ok(delivered(id, false)),
            KeyState::Rejected(code) => return Err(EmailError::Rejected { code }),
            KeyState::Pending => {}
        }
        let key = message.idempotency_key.clone();
        let outcome = inner.script.pop_front().unwrap_or(Scripted::Ok);
        match outcome {
            Scripted::Ok => {
                inner.keys.get_mut(&key).unwrap().state = KeyState::Sent;
                inner.delivered.push(message);
                Ok(delivered(id, created))
            }
            Scripted::Transient(code) => Err(EmailError::Transient { code }),
            Scripted::InFlight(retry_after) => Err(EmailError::InFlight { retry_after }),
            Scripted::Rejected(code) => {
                inner.keys.get_mut(&key).unwrap().state = KeyState::Rejected(code);
                Err(EmailError::Rejected { code })
            }
            Scripted::Disabled => Err(EmailError::Disabled),
            Scripted::Unavailable => Err(EmailError::Unavailable("fake")),
            Scripted::AcceptedThenTransient => {
                inner.delivered.push(message);
                Err(EmailError::Transient {
                    code: codes::CONNECTION,
                })
            }
        }
    }

    async fn enqueue(&self, _cx: &Ctx, _message: EmailMessage) -> Result<EmailReceipt, EmailError> {
        Err(EmailError::Unavailable("fake"))
    }

    async fn get(&self, _cx: &Ctx, _id: EmailId) -> Result<EmailView, EmailError> {
        Err(EmailError::NotFound)
    }

    fn attempt_budget(&self) -> Duration {
        Duration::from_secs(1)
    }
}
