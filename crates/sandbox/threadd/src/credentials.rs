//! Agent credentials have one owner. The relay awaits delivery to this actor; secrets never
//! enter a broadcast buffer. Refresh triggers share the actor's single in-flight request.

use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::Instant,
};

use crate::{
    agent,
    protocol::{CredentialsUnavailableReason, SandboxCredentials},
    secret_file,
};

/// Announced in `hello`: the guest understands the `refresh_credentials` command.
pub const CAPABILITY_REFRESH: &str = "refresh_credentials_v1";

/// Process environment additions; values redact Debug and zeroize when dropped.
pub type Environment = BTreeMap<String, SecretString>;

/// What the repository step needs to know about the delivered GitHub credential. Never the
/// token: git reads it through `git-credential`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GithubAccess {
    /// Whether a usable token came with the delivery (`github` was not null).
    pub has_token: bool,
    /// Repositories (`owner/name`) the token covers.
    pub covered: Vec<String>,
    /// Repositories the Wrapt GitHub App cannot access.
    pub denied: Vec<String>,
}

/// A credential could not become ready within the caller's budget.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("agent credentials unavailable")]
pub struct Unavailable;

/// G5's process environment and the forwarder's live bearer provider.
#[derive(Clone)]
pub struct Handle {
    inner: Arc<Inner>,
}
struct Inner {
    tx: mpsc::Sender<Event>,
    changed: watch::Sender<u64>,
}

pub(crate) enum Input {
    Binding(u64),
    Delivery(Box<SandboxCredentials>, Option<u64>),
    Unavailable(CredentialsUnavailableReason, Option<u64>),
    Reconnect,
}
pub(crate) enum Event {
    Input(Input, oneshot::Sender<()>),
    Read(oneshot::Sender<Option<Environment>>),
    Token(oneshot::Sender<Option<SecretString>>),
    Trigger(Option<SecretString>),
    Refresh,
    Scrub(oneshot::Sender<Result<(), Unavailable>>),
    Github(u64, oneshot::Sender<Option<GithubAccess>>),
}

pub(crate) fn channel() -> (Handle, mpsc::Receiver<Event>) {
    let (tx, rx) = mpsc::channel(32);
    let (changed, _) = watch::channel(0);
    (
        Handle {
            inner: Arc::new(Inner { tx, changed }),
        },
        rx,
    )
}

impl Handle {
    pub(crate) async fn input(&self, input: Input) {
        let (tx, rx) = oneshot::channel();
        if self.inner.tx.send(Event::Input(input, tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// A fresh snapshot for a driver or exec-agent; never returns an expired token.
    pub async fn environment(&self) -> Option<Environment> {
        let (tx, rx) = oneshot::channel();
        self.inner.tx.send(Event::Read(tx)).await.ok()?;
        rx.await.ok().flatten()
    }

    /// Request credentials before starting an agent and return a usable environment within
    /// the budget. A still-valid current delivery can be used while that request completes;
    /// concurrent ensure/401/timer triggers share one request. Scrub/revocation stays disabled
    /// until another binding arrives.
    ///
    /// # Errors
    /// No usable credential within the budget, or the service stopped.
    pub async fn ensure(&self, timeout: Duration) -> Result<Environment, Unavailable> {
        let mut changed = self.inner.changed.subscribe();
        tokio::time::timeout(timeout, async {
            self.request().await;
            loop {
                if let Some(env) = self.environment().await {
                    return Ok(env);
                }
                changed.changed().await.map_err(|_| Unavailable)?;
            }
        })
        .await
        .map_err(|_| Unavailable)?
    }

    /// The credential barrier of the repository step: waits up to `timeout` for a
    /// delivery that belongs to binding `generation` and answers what it says about GitHub.
    /// `has_token == false` is the explicit "no App" outcome and returns at once. `None` on
    /// timeout: the caller proceeds anonymously.
    pub async fn github_access(&self, generation: u64, timeout: Duration) -> Option<GithubAccess> {
        let mut changed = self.inner.changed.subscribe();
        tokio::time::timeout(timeout, async {
            loop {
                let (tx, rx) = oneshot::channel();
                self.inner
                    .tx
                    .send(Event::Github(generation, tx))
                    .await
                    .ok()?;
                if let Some(access) = rx.await.ok().flatten() {
                    return Some(access);
                }
                changed.changed().await.ok()?;
            }
        })
        .await
        .ok()
        .flatten()
    }

    pub(crate) async fn token(&self) -> Option<SecretString> {
        let (tx, rx) = oneshot::channel();
        self.inner.tx.send(Event::Token(tx)).await.ok()?;
        rx.await.ok().flatten()
    }

    /// The agent token, waiting up to `timeout` for a delivery. A command can follow a binding
    /// before the credentials that binding asked for (a first input is queued at admission), so a
    /// caller that needs the token now waits as `ensure` does instead of failing (TC6 review).
    pub(crate) async fn token_within(&self, timeout: Duration) -> Option<SecretString> {
        let mut changed = self.inner.changed.subscribe();
        if let Some(token) = self.token().await {
            return Some(token);
        }
        tokio::time::timeout(timeout, async {
            self.request().await;
            loop {
                if let Some(token) = self.token().await {
                    return Some(token);
                }
                changed.changed().await.ok()?;
            }
        })
        .await
        .ok()
        .flatten()
    }

    pub(crate) async fn request(&self) {
        let _ = self.inner.tx.send(Event::Trigger(None)).await;
    }

    /// Fetch the credentials again now (the core's `refresh_credentials` command).
    pub(crate) async fn refresh(&self) {
        let _ = self.inner.tx.send(Event::Refresh).await;
    }

    pub(crate) async fn refresh_after_401(
        &self,
        used: &SecretString,
        timeout: Duration,
    ) -> Option<SecretString> {
        let mut changed = self.inner.changed.subscribe();
        tokio::time::timeout(timeout, async {
            let _ = self.inner.tx.send(Event::Trigger(Some(used.clone()))).await;
            loop {
                if let Some(token) = self.token().await
                    && token.expose_secret() != used.expose_secret()
                {
                    return Some(token);
                }
                changed.changed().await.ok()?;
            }
        })
        .await
        .ok()
        .flatten()
    }

    /// Drop the memory copy and remove/verify the tmpfs file. Normally called through
    /// `seat::Handle::scrub` after G5's stop hook and the final subscription write-back.
    ///
    /// # Errors
    /// The service is gone or the credential file could not be removed.
    pub async fn scrub(&self) -> Result<(), Unavailable> {
        let (tx, rx) = oneshot::channel();
        self.inner
            .tx
            .send(Event::Scrub(tx))
            .await
            .map_err(|_| Unavailable)?;
        rx.await.map_err(|_| Unavailable)?
    }

    fn changed(&self) {
        self.inner.changed.send_modify(|n| *n = n.wrapping_add(1));
    }
}

struct Worker {
    handle: Handle,
    agent: agent::Handle,
    path: PathBuf,
    github_path: PathBuf,
    config: agent::Config,
    generation: Option<u64>,
    enabled: bool,
    credentials: Option<SandboxCredentials>,
    request_deadline: Option<Instant>,
    retry_at: Option<Instant>,
    refresh_at: Option<Instant>,
    retry_delay: Duration,
    /// Refresh commands received so far.
    wanted: u64,
    /// `wanted` when the outstanding request was sent: a reply to a request sent before the
    /// latest refresh must not install GitHub.
    sent_at: u64,
    /// The held delivery answered a pre-refresh request: its GitHub part was left out and a new
    /// request is out, so the repository step keeps waiting.
    github_pending: bool,
    /// The number of the latest `need_credentials` sent (they count up from 1).
    last_sent: u64,
    /// The highest request number whose reply was applied.
    last_applied: u64,
    /// The first request number sent at or after the latest refresh.
    fresh_from: u64,
}

pub(crate) async fn run(
    agent: agent::Handle,
    path: PathBuf,
    config: agent::Config,
    mut rx: mpsc::Receiver<Event>,
) {
    let mut w = Worker {
        handle: agent.credentials(),
        agent,
        github_path: secret_file::github_path(&path),
        path,
        retry_delay: config.credentials_retry_initial,
        config,
        generation: None,
        enabled: false,
        credentials: None,
        request_deadline: None,
        retry_at: None,
        refresh_at: None,
        wanted: 0,
        sent_at: 0,
        github_pending: false,
        last_sent: 0,
        last_applied: 0,
        fresh_from: 1,
    };
    if w.drop_credentials().is_err() {
        tracing::warn!("old agent or github credential file could not be removed");
    }
    loop {
        w.expire();
        let expiry = w.credentials.as_ref().map(|c| instant(first_expiry(c)));
        let wake = [w.request_deadline, w.retry_at, w.refresh_at, expiry]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(86400));
        tokio::select! {
            event = rx.recv() => match event {
                Some(Event::Input(input, done)) => {w.input(input); let _ = done.send(());},
                Some(Event::Read(reply)) => {w.expire(); let _ = reply.send(w.credentials.as_ref().map(environment));},
                Some(Event::Github(generation, reply)) => {
                    w.expire();
                    let _ = reply.send(w.github_access(generation));
                },
                Some(Event::Token(reply)) => {w.expire(); let _ = reply.send(w.credentials.as_ref().map(|c|c.agent.token.clone()));},
                Some(Event::Trigger(used)) => {
                    let already_rotated = used.as_ref().is_some_and(|used| w.credentials.as_ref()
                        .is_some_and(|c| c.agent.token.expose_secret() != used.expose_secret()));
                    if !already_rotated { w.request(); }
                },
                Some(Event::Refresh) => w.refresh(),
                Some(Event::Scrub(reply)) => {
                    w.enabled = false; w.request_deadline = None; w.retry_at = None; w.refresh_at = None;
                    let result = w.drop_credentials(); let _ = reply.send(result);
                },
                None => return,
            },
            () = tokio::time::sleep_until(wake) => {
                w.expire();
                let now = Instant::now();
                if w.request_deadline.is_some_and(|at| at <= now) {w.retry();}
                if w.retry_at.is_some_and(|at| at <= now) {w.retry_at = None; w.request();}
                if w.refresh_at.is_some_and(|at| at <= now) {w.refresh_at = None; w.request();}
            },
        }
    }
}

impl Worker {
    fn input(&mut self, input: Input) {
        match input {
            Input::Binding(generation) => {
                self.generation = Some(generation);
                self.enabled = true;
                self.request_deadline = None;
                self.retry_at = None;
                self.refresh_at = None;
                self.retry_delay = self.config.credentials_retry_initial;
                if self.drop_credentials().is_err() {
                    tracing::warn!("previous agent credentials could not be removed");
                }
                self.request();
            }
            Input::Delivery(delivery, request) if self.enabled => {
                if request.is_some_and(|r| r <= self.last_applied) {
                    // Superseded: an equal or newer reply was already applied.
                    return;
                }
                if !valid(&delivery) {
                    tracing::warn!("invalid agent credential delivery refused");
                    self.retry();
                    return;
                }
                // Learned before the file exists, so no event can carry a value unredacted.
                self.agent
                    .redactor
                    .learn(delivery.agent.token.expose_secret());
                for c in delivery.credentials.values() {
                    self.agent.redactor.learn(c.token.expose_secret());
                }
                if let Some(g) = &delivery.github {
                    self.agent.redactor.learn(g.token.expose_secret());
                }
                // An in-flight request does not absorb a refresh: the reply is applied for the
                // agent token and environment, but GitHub is not installed and a new request
                // follows at once.
                let stale = request.map_or(self.sent_at < self.wanted, |r| r < self.fresh_from);
                // A numbered reply keeps a newer, still unanswered request alive; only a
                // reply to the latest request (or an unnumbered one) ends the wait.
                let newer_outstanding =
                    request.is_some_and(|r| r < self.last_sent) && self.request_deadline.is_some();
                let mut delivery = delivery;
                if stale {
                    delivery.github = None;
                    delivery.github_public_read_only.clear();
                }
                // The sandbox key comes from the applied binding: the CLI sends it as X-Workplace-Sandbox.
                let sandbox = self.agent.binding().map(|b| b.fields.sandbox);
                let text = file_content(&delivery, sandbox.as_deref());
                if secret_file::write(&self.path, text.expose_secret().as_bytes(), false).is_err() {
                    tracing::warn!("agent credential file could not be written");
                    self.retry();
                    return;
                }
                let written = match github_file_content(&delivery).filter(|_| !stale) {
                    Some(text) => secret_file::write(
                        &self.github_path,
                        text.expose_secret().as_bytes(),
                        false,
                    ),
                    None => secret_file::remove(&self.github_path),
                };
                if written.is_err() {
                    tracing::warn!("github credential file could not be updated");
                    // Nothing is published half-way: neither file stays.
                    let _ = self.drop_credentials();
                    self.retry();
                    return;
                }
                if let Some(r) = request {
                    self.last_applied = r;
                }
                if !newer_outstanding {
                    self.request_deadline = None;
                }
                self.retry_at = None;
                self.retry_delay = self.config.credentials_retry_initial;
                self.refresh_at = Some(instant(first_refresh(&delivery)));
                self.credentials = Some(*delivery);
                self.github_pending = stale;
                if stale {
                    self.refresh_at = None;
                    // A request sent after the refresh may already be out; otherwise send one.
                    if !(newer_outstanding && self.last_sent >= self.fresh_from) {
                        self.request_deadline = None;
                        self.request();
                    }
                }
                self.handle.changed();
            }
            Input::Unavailable(reason, request) if self.enabled => match reason {
                CredentialsUnavailableReason::GrantRevoked
                | CredentialsUnavailableReason::StaleGeneration => {
                    self.enabled = false;
                    self.request_deadline = None;
                    self.retry_at = None;
                    self.refresh_at = None;
                    if self.drop_credentials().is_err() {
                        tracing::warn!("agent credential file could not be removed");
                    }
                }
                CredentialsUnavailableReason::Unknown
                | CredentialsUnavailableReason::Unavailable => {
                    // A superseded reply, or one for a request a newer one has overtaken,
                    // changes nothing: the newer request has its own timer.
                    if request.is_some_and(|r| r <= self.last_applied || r < self.last_sent) {
                        return;
                    }
                    if let Some(r) = request {
                        self.last_applied = r;
                    }
                    self.retry();
                }
            },
            Input::Reconnect
                if self.enabled
                    && (self.request_deadline.is_some()
                        || self.retry_at.is_some()
                        || self.credentials.is_none()) =>
            {
                self.request_deadline = None;
                self.retry_at = None;
                self.request();
            }
            _ => {}
        }
    }

    fn request(&mut self) {
        if !self.enabled || self.request_deadline.is_some() || self.retry_at.is_some() {
            return;
        }
        let Some(generation) = self.generation else {
            return;
        };
        self.refresh_at = None;
        if self
            .agent
            .send_relay(json!({"t":"need_credentials","generation":generation,"request":self.last_sent + 1}))
            .is_ok()
        {
            self.last_sent += 1;
            self.sent_at = self.wanted;
            self.request_deadline = Some(Instant::now() + self.config.credentials_request_timeout);
        } else {
            self.retry();
        }
    }

    /// The core's `refresh_credentials`: with a request outstanding it is not absorbed (the
    /// reply is treated as older and a new request follows); otherwise one is sent now.
    fn refresh(&mut self) {
        self.wanted = self.wanted.wrapping_add(1);
        self.fresh_from = self.last_sent + 1;
        if self.request_deadline.is_none() {
            self.retry_at = None;
            self.request();
        }
    }

    fn retry(&mut self) {
        self.request_deadline = None;
        self.refresh_at = None;
        self.retry_at = Some(Instant::now() + self.retry_delay);
        self.retry_delay = (self.retry_delay * 2).min(self.config.credentials_retry_max);
    }

    fn expire(&mut self) {
        if self
            .credentials
            .as_ref()
            .is_some_and(|c| first_expiry(c) <= crate::now())
        {
            if self.drop_credentials().is_err() {
                tracing::warn!("expired agent credential file could not be removed");
            }
            self.refresh_at = None;
            self.request();
        }
    }

    /// What the delivery of binding `generation` says about GitHub; `None` until one arrived.
    fn github_access(&self, generation: u64) -> Option<GithubAccess> {
        if !self.enabled || self.generation != Some(generation) || self.github_pending {
            return None;
        }
        let c = self.credentials.as_ref()?;
        Some(GithubAccess {
            has_token: c.github.is_some(),
            covered: c
                .github
                .as_ref()
                .map(|g| g.repositories.clone())
                .unwrap_or_default(),
            denied: c.github_denied.clone(),
        })
    }

    fn drop_credentials(&mut self) -> Result<(), Unavailable> {
        self.credentials = None;
        self.github_pending = false;
        self.handle.changed();
        // Both files go; the first failure is reported after the second removal was tried.
        let agent = secret_file::remove(&self.path);
        let github = secret_file::remove(&self.github_path);
        agent.and(github).map_err(|_| Unavailable)
    }
}

fn environment(c: &SandboxCredentials) -> Environment {
    variables(c).unwrap_or_default()
}

/// Every variable a delivery fills, by name: the ones each harness credential declares (OS7d-1).
/// The same name with the same value is one variable; the same name with different values is a
/// conflict and `None`, so the delivery is refused whole.
fn variables(c: &SandboxCredentials) -> Option<Environment> {
    let mut env = Environment::new();
    let mut put = |name: &str, value: SecretString| -> bool {
        match env.get(name) {
            Some(old) if old.expose_secret() != value.expose_secret() => false,
            _ => {
                env.insert(name.to_owned(), value);
                true
            }
        }
    };
    for credential in c.credentials.values() {
        for (name, field) in &credential.env {
            let value = match field.as_str() {
                "token" => credential.token.clone(),
                "base_url" => SecretString::from(credential.base_url.clone()),
                _ => return None,
            };
            if !put(name, value) {
                return None;
            }
        }
    }
    Some(env)
}

fn file_content(c: &SandboxCredentials, sandbox: Option<&str>) -> SecretString {
    let mut content = format!("WRAPT_TOKEN={}\n", c.agent.token.expose_secret());
    // The wrapper accepts `[A-Za-z0-9._~-]{1,128}`; anything else is left out.
    if let Some(key) = sandbox.filter(|k| valid_sandbox(k)) {
        content.push_str("WRAPT_SANDBOX=");
        content.push_str(key);
        content.push('\n');
    }
    for (name, value) in variables(c).unwrap_or_default() {
        content.push_str(&name);
        content.push('=');
        content.push_str(value.expose_secret());
        content.push('\n');
    }
    SecretString::from(content)
}

/// The GitHub file git's helper reads: `{token, expires_at, repositories, denied,
/// public_read_only}`. Written when a token came or the read-only list is non-empty; without a
/// token (public-only delivery) the token is empty and the expiry is the agent credential's.
fn github_file_content(c: &SandboxCredentials) -> Option<SecretString> {
    if c.github.is_none() && c.github_public_read_only.is_empty() {
        return None;
    }
    let (token, expires_at, repositories) = c.github.as_ref().map_or_else(
        || (String::new(), c.agent.expires_at, Vec::new()),
        |g| {
            (
                g.token.expose_secret().to_owned(),
                g.expires_at,
                g.repositories.clone(),
            )
        },
    );
    Some(SecretString::from(
        json!({
            "token": token,
            "expires_at": expires_at,
            "repositories": repositories,
            "denied": c.github_denied,
            "public_read_only": c.github_public_read_only,
        })
        .to_string(),
    ))
}

/// The earlier of the agent's and GitHub's expiry: a delivery is dropped and re-requested then.
fn first_expiry(c: &SandboxCredentials) -> jiff::Timestamp {
    c.github
        .as_ref()
        .map_or(c.agent.expires_at, |g| c.agent.expires_at.min(g.expires_at))
}

/// The earlier of the agent's and GitHub's `refresh_after`.
fn first_refresh(c: &SandboxCredentials) -> jiff::Timestamp {
    c.github.as_ref().map_or(c.agent.refresh_after, |g| {
        c.agent.refresh_after.min(g.refresh_after)
    })
}

/// A GitHub installation token (`ghs_...`; `github_pat_...`): ASCII letters, digits, `_`, `-`, `.`.
fn valid_github_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 255
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

fn valid_repository(name: &str) -> bool {
    name.split_once('/').is_some_and(|(owner, repo)| {
        [owner, repo].iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        })
    })
}

fn valid(c: &SandboxCredentials) -> bool {
    valid_token(c.agent.token.expose_secret())
        && c.agent.expires_at > crate::now()
        && c.agent.refresh_after <= c.agent.expires_at
        && c.github.as_ref().is_none_or(|g| {
            valid_github_token(g.token.expose_secret())
                && g.expires_at > crate::now()
                && g.refresh_after <= g.expires_at
                && g.repositories.iter().all(|r| valid_repository(r))
        })
        && c.github_denied.iter().all(|r| valid_repository(r))
        && c.github_public_read_only
            .iter()
            .all(|r| valid_repository(r))
        && c.credentials.values().all(|d| {
            valid_token(d.token.expose_secret())
                && valid_url(&d.base_url).is_some()
                && d.env.keys().all(|name| valid_variable(name))
        })
        && variables(c).is_some()
}

/// A variable name a harness credential may fill: a plain identifier that is neither one of
/// Wrapt's own nor one that changes how processes load (`PATH`, `HOME`, `LD_*`, ...).
fn valid_variable(name: &str) -> bool {
    name.bytes()
        .next()
        .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
        && name.len() <= 128
        && name.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
        && !name.starts_with("WRAPT_")
        && !name.starts_with("LD_")
        && !name.starts_with("DYLD_")
        && ![
            "PATH",
            "HOME",
            "USER",
            "SHELL",
            "IFS",
            "PWD",
            "TMPDIR",
            "CLAUDE_CODE_OAUTH_TOKEN",
        ]
        .contains(&name)
}

fn valid_sandbox(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 128
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
}

fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._~+/=-".contains(&b))
}

pub(crate) fn valid_url(value: &str) -> Option<reqwest::Url> {
    if value.chars().any(char::is_whitespace)
        || value.split_once("://")?.1.split('/').next()?.contains('@')
    {
        return None;
    }
    let url = reqwest::Url::parse(value).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn instant(time: jiff::Timestamp) -> Instant {
    let nanos = (time.as_nanosecond() - crate::now().as_nanosecond()).max(0);
    Instant::now() + Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}
