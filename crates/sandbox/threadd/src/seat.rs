//! Subscription seat activation, Codex write-back and the credential release barrier.
//! Activation metadata stays with the driver even when the current binding changes.

use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::{
    sync::{Mutex, OwnedMutexGuard, mpsc, oneshot},
    time::Instant,
};

use crate::{
    Error, agent,
    credentials::Environment,
    protocol::{CredentialType, SeatDelivery, SeatUnavailableReason, WriteBackResult},
    secret_file,
};

/// Immutable metadata captured at acquisition. Contains no secret and may stay with a stopped
/// driver so late limits still carry its original generation and lease fence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Activation {
    /// Sandbox generation at acquisition.
    pub generation: u64,
    /// Seat lease fence at acquisition.
    pub fence: u64,
    /// Credential receiving refreshed file content.
    pub credential_id: String,
    /// How the credential is presented to the driver.
    pub credential_type: CredentialType,
    /// The login revision of the delivery (ADR-0054, 2026-12-09); sent with every write-back.
    pub login_revision: u64,
}

/// A driver limit/meter reading, without its immutable activation's fences.
#[derive(Clone, Debug, Serialize)]
pub struct Limit {
    /// `limit_hit` or `window_report`.
    pub signal: String,
    /// Optional provider reset time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<jiff::Timestamp>,
    /// Five-hour window utilization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub five_hour_pct: Option<f64>,
    /// Weekly window utilization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weekly_pct: Option<f64>,
}

impl Activation {
    /// Send a limit using this activation's original fences, never the current binding's.
    ///
    /// # Errors
    /// The relay is disconnected or its output queue is unavailable.
    pub fn report_limit(&self, agent: &agent::Handle, limit: Limit) -> Result<(), Error> {
        let mut message = serde_json::to_value(limit)
            .map_err(|_| Error::Message("invalid limit report".into()))?;
        message["t"] = "limit".into();
        message["generation"] = self.generation.into();
        message["lease_fence"] = self.fence.into();
        agent.send_relay(message)
    }
}

/// Typed seat acquisition outcome; errors contain no credential values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AcquireError {
    /// No binding has been adopted.
    #[error("binding unavailable")]
    NoBinding,
    /// The binding has no subscription seat.
    #[error("seat not assigned")]
    NoSeat,
    /// The control plane could not deliver a seat.
    #[error("seat unavailable: {0:?}")]
    Unavailable(SeatUnavailableReason),
    /// No matching delivery in time.
    #[error("seat acquisition timed out")]
    Timeout,
    /// A newer binding replaced this acquisition.
    #[error("binding changed during seat acquisition")]
    BindingChanged,
    /// A credential release barrier is running.
    #[error("credentials are being scrubbed")]
    Scrubbing,
    /// Runtime credential publication failed.
    #[error("seat credential file could not be written")]
    Storage,
    /// The seat owner has stopped.
    #[error("seat service unavailable")]
    Stopped,
}

/// G5 installs this hook to stop its driver and TUI before the final write-back check.
/// A timed-out hook is cancelled at the scrub deadline; credential removal still runs.
pub trait StopHook: Send + Sync {
    /// Stop the processes that might still use or rewrite a subscription credential.
    fn stop(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}
struct Noop;
impl StopHook for Noop {
    fn stop(&self) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

/// Release-barrier result. A missing acknowledgement never prevents credential deletion.
#[derive(Clone, Debug)]
pub struct ScrubResult {
    /// Every final write-back was stored, unchanged, or fenced out before the deadline.
    pub write_back_confirmed: bool,
    /// A short, credential-free removal failure, suitable for a command result.
    pub error: Option<&'static str>,
}

/// G5's subscription credential owner. All secret deliveries are lossless actor messages.
#[derive(Clone)]
pub struct Handle {
    inner: Arc<Inner>,
}
struct Inner {
    tx: mpsc::Sender<Event>,
    stop_hook: RwLock<Arc<dyn StopHook>>,
    acquire: Mutex<()>,
    scrub: Arc<Mutex<()>>,
}

/// A stopped driver/TUI barrier. Holding it blocks seat acquisition and serializes scrubs.
/// Shutdown archives the final session while holding this guard, then calls `scrub_until`.
pub struct StoppedAgents {
    handle: Handle,
    _guard: OwnedMutexGuard<()>,
    ready: bool,
}

impl StoppedAgents {
    /// Flush the final credential write-back and remove credentials, without stopping twice.
    pub async fn scrub_until(self, until: Instant) -> ScrubResult {
        if !self.ready {
            return stopped();
        }
        let (tx, rx) = oneshot::channel();
        if self
            .handle
            .inner
            .tx
            .send(Event::FlushScrub(until, tx))
            .await
            .is_err()
        {
            return stopped();
        }
        rx.await.unwrap_or_else(|_| stopped())
    }
}

pub(crate) enum Input {
    Delivery(SeatDelivery),
    Unavailable(SeatUnavailableReason),
    Ack(uuid::Uuid, WriteBackResult),
    Reconnect,
}
pub(crate) enum Event {
    Input(Input, oneshot::Sender<()>),
    Acquire(Instant, oneshot::Sender<Result<Activation, AcquireError>>),
    Environment(Activation, oneshot::Sender<Option<Environment>>),
    Check(oneshot::Sender<()>),
    BeginScrub(oneshot::Sender<()>),
    FlushScrub(Instant, oneshot::Sender<ScrubResult>),
}

pub(crate) fn channel() -> (Handle, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel(32);
    (
        Handle {
            inner: Arc::new(Inner {
                tx,
                stop_hook: RwLock::new(Arc::new(Noop)),
                acquire: Mutex::new(()),
                scrub: Arc::new(Mutex::new(())),
            }),
        },
        rx,
    )
}

impl Handle {
    /// Acquire the current binding's seat before starting a driver. The wait is bounded;
    /// mismatched deliveries are ignored. Concurrent callers are serialized.
    ///
    /// # Errors
    /// Returns a typed binding, control-plane, timeout or local file failure.
    pub async fn acquire(&self, timeout: Duration) -> Result<Activation, AcquireError> {
        let until = Instant::now() + timeout;
        let _guard = tokio::time::timeout_at(until, self.inner.acquire.lock())
            .await
            .map_err(|_| AcquireError::Timeout)?;
        let (tx, rx) = oneshot::channel();
        self.inner
            .tx
            .send(Event::Acquire(until, tx))
            .await
            .map_err(|_| AcquireError::Stopped)?;
        rx.await.map_err(|_| AcquireError::Stopped)?
    }

    /// Claude's in-memory `CLAUDE_CODE_OAUTH_TOKEN`, or an empty map for Codex. A scrubbed or
    /// superseded activation returns None. Callers must drop environment snapshots on stop.
    pub async fn environment(&self, activation: &Activation) -> Option<Environment> {
        let (tx, rx) = oneshot::channel();
        self.inner
            .tx
            .send(Event::Environment(activation.clone(), tx))
            .await
            .ok()?;
        rx.await.ok().flatten()
    }

    /// Replace the no-op default with G5's driver and TUI stop barrier.
    pub fn set_stop_hook(&self, hook: Arc<dyn StopHook>) {
        *self
            .inner
            .stop_hook
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
    }

    /// Check Codex's file now, in addition to the periodic timer. Useful at process boundaries.
    pub async fn check_write_back(&self) {
        let (tx, rx) = oneshot::channel();
        if self.inner.tx.send(Event::Check(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// Stop driver/TUI, check final Codex content, wait for its acknowledgement, then drop
    /// secrets and remove/verify both credential files. Commands use a 30-second budget.
    pub async fn scrub(&self, budget: Duration) -> ScrubResult {
        self.scrub_until(Instant::now() + budget).await
    }

    /// Same release barrier with an absolute deadline, measured from relay receipt.
    pub async fn scrub_until(&self, until: Instant) -> ScrubResult {
        self.stop_agents(until).await.scrub_until(until).await
    }

    /// Block acquisition and stop G5's driver/TUI once. Shutdown holds the returned barrier
    /// while archiving, then consumes it with `StoppedAgents::scrub_until` by the same deadline.
    pub async fn stop_agents(&self, until: Instant) -> StoppedAgents {
        let stopped = self.begin_scrub().await;
        if !stopped.ready {
            return stopped;
        }
        let hook = self
            .inner
            .stop_hook
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let _ = tokio::time::timeout_at(until, hook.stop()).await;
        stopped
    }

    // The supervisor has already reaped its driver/TUI at the turn boundary. Do not call
    // its StopHook from this work item: that would cancel the restart that owns the scrub.
    pub(crate) async fn scrub_stopped(&self, budget: Duration) -> ScrubResult {
        let until = Instant::now() + budget;
        self.begin_scrub().await.scrub_until(until).await
    }

    async fn begin_scrub(&self) -> StoppedAgents {
        let guard = self.inner.scrub.clone().lock_owned().await;
        let (tx, rx) = oneshot::channel();
        if self.inner.tx.send(Event::BeginScrub(tx)).await.is_err() || rx.await.is_err() {
            return StoppedAgents {
                handle: self.clone(),
                _guard: guard,
                ready: false,
            };
        }
        StoppedAgents {
            handle: self.clone(),
            _guard: guard,
            ready: true,
        }
    }

    pub(crate) async fn input(&self, input: Input) {
        let (tx, rx) = oneshot::channel();
        if self.inner.tx.send(Event::Input(input, tx)).await.is_ok() {
            let _ = rx.await;
        }
    }
}

fn stopped() -> ScrubResult {
    ScrubResult {
        write_back_confirmed: false,
        error: Some("credential service unavailable"),
    }
}

struct Active {
    activation: Activation,
    /// A secret the driver gets in one environment variable: Claude's token or an API key.
    env: Option<(&'static str, SecretString)>,
    hash: Option<[u8; 32]>,
}
struct Acquisition {
    generation: u64,
    lease_id: String,
    fence: u64,
    kind: CredentialType,
    until: Instant,
    reply: oneshot::Sender<Result<Activation, AcquireError>>,
    /// How many deliveries were older than the pair the last holder of a shared login removed;
    /// the core was asked again for each ([`crate::codex_login::Published::Older`]).
    older_asks: u8,
}

/// After this many older deliveries in a row the delivery is used: the core lost the newer pair.
const OLDER_ASKS: u8 = 3;
struct WriteBack {
    id: uuid::Uuid,
    activation: Activation,
    content: SecretString,
    retry: bool,
}
impl WriteBack {
    fn message(&self) -> serde_json::Value {
        json!({"t":"write_back", "id":self.id,"credential_id":self.activation.credential_id,
            "generation":self.activation.generation,"fence":self.activation.fence,"content":self.content.expose_secret(),
            "login_revision":self.activation.login_revision})
    }
}
struct Scrubbing {
    until: Instant,
    checked: bool,
    reply: oneshot::Sender<ScrubResult>,
}
struct Worker {
    agent: agent::Handle,
    path: PathBuf,
    /// A host runner's shared Codex logins (`--codex-auth-shared-dir`): `path` then links to one
    /// file per login that every thread of the runner holding it uses.
    shared: Option<PathBuf>,
    /// A shared login (credential, login revision) whose release has not succeeded yet: every
    /// later scrub retries it and fails until it does, and no seat is taken before it did.
    unreleased: Option<(String, u64)>,
    active: Option<Active>,
    acquisition: Option<Acquisition>,
    pending: Option<WriteBack>,
    blocked: bool,
    scrubbing: Option<Scrubbing>,
}

pub(crate) async fn run(
    agent: agent::Handle,
    path: PathBuf,
    shared: Option<PathBuf>,
    interval: Duration,
    mut rx: mpsc::Receiver<Event>,
) {
    let mut w = Worker {
        agent,
        path,
        shared,
        unreleased: None,
        active: None,
        acquisition: None,
        pending: None,
        blocked: false,
        scrubbing: None,
    };
    if secret_file::remove(&w.path).is_err() {
        tracing::warn!("old Codex credential file could not be removed");
    }
    let mut tick = tokio::time::interval(interval.max(Duration::from_millis(1)));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let wake = [
            w.acquisition.as_ref().map(|a| a.until),
            w.scrubbing.as_ref().map(|s| s.until),
        ]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(86400));
        tokio::select! {
            event = rx.recv() => match event {
                Some(Event::Input(input, done)) => {w.input(input); let _ = done.send(());},
                Some(Event::Acquire(until, reply)) => w.acquire(until, reply),
                Some(Event::Environment(activation, reply)) => {
                    let env = w.active.as_ref().filter(|a| a.activation == activation).map(|a| {
                        a.env.as_ref().map_or_else(Environment::new, |(name, secret)| Environment::from([((*name).to_owned(), secret.clone())]))
                    });
                    let _ = reply.send(env);
                },
                Some(Event::Check(done)) => {w.check(); let _ = done.send(());},
                Some(Event::BeginScrub(done)) => {
                    w.blocked = true;
                    if let Some(a) = w.acquisition.take() {let _ = a.reply.send(Err(AcquireError::Scrubbing));}
                    let _ = done.send(());
                },
                Some(Event::FlushScrub(until, reply)) => {
                    let checked = w.check();
                    w.scrubbing = Some(Scrubbing {until, checked, reply});
                },
                None => return,
            },
            _ = tick.tick() => {
                // Between BeginScrub and FlushScrub, shutdown is stopping processes and
                // archiving their final session. Do not read the final credential early.
                if !w.blocked || w.scrubbing.is_some() {
                    w.check();
                    if w.pending.as_ref().is_some_and(|p| p.retry) { w.send_pending(); }
                }
            },
            () = tokio::time::sleep_until(wake) => {},
        }
        if w.acquisition
            .as_ref()
            .is_some_and(|a| a.until <= Instant::now())
            && let Some(a) = w.acquisition.take()
        {
            let _ = a.reply.send(Err(AcquireError::Timeout));
        }
        if w.scrubbing
            .as_ref()
            .is_some_and(|s| w.pending.is_none() || s.until <= Instant::now())
        {
            w.finish_scrub().await;
        }
    }
}

impl Worker {
    fn acquire(
        &mut self,
        until: Instant,
        reply: oneshot::Sender<Result<Activation, AcquireError>>,
    ) {
        let target = (|| {
            if self.blocked {
                return Err(AcquireError::Scrubbing);
            }
            let binding = self.agent.binding().ok_or(AcquireError::NoBinding)?;
            let seat = binding.fields.seat.ok_or(AcquireError::NoSeat)?;
            let kind = match seat.credential_type.as_str() {
                "claude_oauth_token" => CredentialType::ClaudeOauthToken,
                "codex_auth_json" => CredentialType::CodexAuthJson,
                "anthropic_api_key" => CredentialType::AnthropicApiKey,
                "openai_api_key" => CredentialType::OpenaiApiKey,
                _ => return Err(AcquireError::NoSeat),
            };
            Ok((binding.fields.generation, seat, kind))
        })();
        let (generation, seat, kind) = match target {
            Ok(t) => t,
            Err(e) => {
                let _ = reply.send(Err(e));
                return;
            }
        };
        if let Some(a) = &self.active {
            if a.activation.generation == generation
                && a.activation.fence == seat.fence
                && a.activation.credential_type == kind
            {
                let _ = reply.send(Ok(a.activation.clone()));
            } else {
                let _ = reply.send(Err(AcquireError::Scrubbing));
            } // G5 scrubs the previous driver before rotation.
            return;
        }
        self.acquisition = Some(Acquisition {
            generation,
            lease_id: seat.lease_id,
            fence: seat.fence,
            kind,
            until,
            reply,
            older_asks: 0,
        });
        let _ = self
            .agent
            .send_relay(json!({"t":"need_seat","fence":seat.fence}));
    }

    /// Retries a shared login's release that a scrub could not finish.
    fn release_outstanding(&mut self) -> std::io::Result<()> {
        if let (Some(root), Some((credential, revision))) = (&self.shared, &self.unreleased) {
            crate::codex_login::release(root, credential, *revision, &self.path)?;
        }
        self.unreleased = None;
        Ok(())
    }

    fn input(&mut self, input: Input) {
        match input {
            Input::Delivery(delivery) => {
                let Some(request) = &self.acquisition else {
                    return;
                };
                if delivery.fence != request.fence
                    || delivery.lease_id != request.lease_id
                    || delivery.credential_type != request.kind
                {
                    return;
                }
                let Some(request) = self.acquisition.take() else {
                    return;
                };
                if request.until <= Instant::now() {
                    let _ = request.reply.send(Err(AcquireError::Timeout));
                    return;
                }
                if !self.agent.binding().is_some_and(|b| {
                    b.fields.generation == request.generation
                        && b.fields.seat.is_some_and(|s| {
                            s.fence == request.fence && s.lease_id == request.lease_id
                        })
                }) {
                    let _ = request.reply.send(Err(AcquireError::BindingChanged));
                    return;
                }
                let activation = Activation {
                    generation: request.generation,
                    fence: delivery.fence,
                    credential_id: delivery.credential_id,
                    credential_type: delivery.credential_type,
                    login_revision: delivery.login_revision,
                };
                self.agent
                    .redactor
                    .learn_document(delivery.secret.expose_secret());
                let (env, hash) = match delivery.credential_type {
                    CredentialType::ClaudeOauthToken => {
                        (Some(("CLAUDE_CODE_OAUTH_TOKEN", delivery.secret)), None)
                    }
                    // OpenCode reads the vendor's key from its environment (OS5c-1): in memory and
                    // in the driver's environment only, never in a file or a console shell.
                    CredentialType::AnthropicApiKey => {
                        (Some(("ANTHROPIC_API_KEY", delivery.secret)), None)
                    }
                    CredentialType::OpenaiApiKey => {
                        (Some(("OPENAI_API_KEY", delivery.secret)), None)
                    }
                    CredentialType::CodexAuthJson => {
                        let text = delivery.secret.expose_secret();
                        let published =
                            if serde_json::from_str::<serde::de::IgnoredAny>(text).is_err() {
                                Err(std::io::Error::other("not JSON"))
                            } else if let Some(root) = self.shared.clone() {
                                // A release a scrub could not finish comes first: the thread's
                                // holder name is the same for its next login.
                                self.release_outstanding().and_then(|()| {
                                    crate::codex_login::publish(
                                        &root,
                                        &activation.credential_id,
                                        activation.login_revision,
                                        text,
                                        &self.path,
                                        request.older_asks >= OLDER_ASKS,
                                    )
                                })
                            } else {
                                secret_file::write(&self.path, text.as_bytes(), true)
                                    .map(|()| crate::codex_login::Published::Linked)
                            };
                        if let Err(e) = &published {
                            tracing::warn!(kind = ?e.kind(), "the Codex login could not be stored");
                        }
                        if matches!(published, Ok(crate::codex_login::Published::Older)) {
                            // Older than what the last holder removed: ask the core again.
                            let fence = request.fence;
                            self.acquisition = Some(Acquisition {
                                older_asks: request.older_asks + 1,
                                ..request
                            });
                            let _ = self
                                .agent
                                .send_relay(json!({"t":"need_seat","fence":fence}));
                            return;
                        }
                        if published.is_err() {
                            let _ = request.reply.send(Err(AcquireError::Storage));
                            return;
                        }
                        (
                            None,
                            Some(Sha256::digest(delivery.secret.expose_secret().as_bytes()).into()),
                        )
                    }
                };
                self.active = Some(Active {
                    activation: activation.clone(),
                    env,
                    hash,
                });
                let _ = request.reply.send(Ok(activation));
            }
            Input::Unavailable(reason) => {
                if let Some(a) = self.acquisition.take() {
                    let _ = a.reply.send(Err(AcquireError::Unavailable(reason)));
                }
            }
            Input::Ack(id, result) => {
                if self.pending.as_ref().is_some_and(|p| p.id == id) {
                    if result == WriteBackResult::Failed {
                        if let Some(p) = &mut self.pending {
                            p.retry = true;
                        }
                    } else {
                        self.pending = None;
                    }
                }
            }
            Input::Reconnect => {
                self.send_pending();
                if let Some(a) = &self.acquisition {
                    let _ = self
                        .agent
                        .send_relay(json!({"t":"need_seat","fence":a.fence}));
                }
            }
        }
    }

    fn check(&mut self) -> bool {
        let Some(active) = &mut self.active else {
            return true;
        };
        if active.activation.credential_type != CredentialType::CodexAuthJson {
            return true;
        }
        let Ok(content) = read_content(&self.path) else {
            tracing::warn!("Codex credential file could not be read");
            return false;
        };
        // The agent may have refreshed its tokens: they are secrets too.
        self.agent.redactor.learn_document(content.expose_secret());
        let hash: [u8; 32] = Sha256::digest(content.expose_secret().as_bytes()).into();
        if active.hash == Some(hash) {
            return true;
        }
        if serde_json::from_str::<serde::de::IgnoredAny>(content.expose_secret()).is_err() {
            return true;
        }
        let pending = WriteBack {
            id: uuid::Uuid::new_v4(),
            activation: active.activation.clone(),
            content,
            retry: false,
        };
        if serde_json::to_vec(&pending.message())
            .map_or(true, |v| v.len() > crate::socket::MAX_LINE_BYTES)
        {
            tracing::warn!("Codex write-back exceeds relay limit");
            return false;
        }
        active.hash = Some(hash);
        self.pending = Some(pending);
        self.send_pending();
        true
    }

    fn send_pending(&mut self) {
        if let Some(p) = &mut self.pending {
            p.retry = self.agent.send_relay(p.message()).is_err();
        }
    }

    async fn finish_scrub(&mut self) {
        let Some(scrub) = self.scrubbing.take() else {
            return;
        };
        let write_back_confirmed = scrub.checked && self.pending.is_none();
        if let Some(a) = self.active.take()
            && a.activation.credential_type == CredentialType::CodexAuthJson
            && self.shared.is_some()
        {
            self.unreleased = Some((a.activation.credential_id, a.activation.login_revision));
        }
        self.pending = None;
        let mut seat_error = secret_file::remove(&self.path).err();
        // The thread's link is gone; the shared login goes with its last holder. A release that
        // fails stays outstanding: the next scrub retries it and only its success clears it.
        if seat_error.is_none() {
            seat_error = self.release_outstanding().err();
        }
        let credential_error = self.agent.credentials().scrub().await.err();
        self.blocked = false;
        let error = if seat_error.is_some() {
            Some("Codex credential file could not be removed")
        } else if credential_error.is_some() {
            Some("agent credential file could not be removed")
        } else {
            None
        };
        let _ = scrub.reply.send(ScrubResult {
            write_back_confirmed,
            error,
        });
    }
}

fn read_content(path: &std::path::Path) -> std::io::Result<SecretString> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let mut text = String::new();
    file.take((crate::socket::MAX_LINE_BYTES + 1) as u64)
        .read_to_string(&mut text)?;
    if text.len() > crate::socket::MAX_LINE_BYTES {
        return Err(std::io::Error::other("credential exceeds relay limit"));
    }
    Ok(SecretString::from(text))
}
