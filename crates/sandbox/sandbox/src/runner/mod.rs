//! Runner profiles on the control plane (OS4b, ADR-0117 section 5).
//!
//! One control-plane process serves a set of named profiles. Each profile is a provider plus the
//! guest link that reaches its machines, the lease epoch the core granted for it and the clock
//! of its last confirmed renewal. A [`GuardedProvider`] is what the workers see: it refuses to
//! mutate once the lease cannot be renewed and bounds every call by [`MAX_OPERATION`].
//!
//! * [`Registry`]: name to [`Profile`].
//! * [`build`]: profiles other than `default` are fetched from the core and built from their
//!   kind (`docker`, `k8s` or `host`); secrets are controller-local references resolved here.
use crate::{
    GuestLink,
    fence::EpochCell,
    provider::{
        Capabilities, ClaimRequest, ClientToken, Inventory, Machine, RuntimeFile, RuntimePath,
        SandboxError, SandboxProvider, SnapshotId, Workspace, WorkspaceId, WorkspaceRequest,
    },
};
use std::{
    collections::BTreeMap,
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};
use wrapt_threads_api::internal::{RunnerAnnounce, SandboxCommand};

pub mod build;
pub mod calls;
pub mod check;

pub use build::{Defaults, ProviderSpec, SecretResolver, provider_spec};

/// How long the core keeps a lease without a renewal (mirrors the core's `TTL`).
pub const LEASE_TTL: Duration = Duration::from_secs(90);
/// The control plane stops mutating this long before the lease would lapse, so a call that
/// starts in time is covered by the core's takeover grace.
pub const LEASE_MARGIN: Duration = Duration::from_secs(15);
/// The longest provider call: a snapshot is 900 s plus a margin. The core lets another owner
/// take a profile over only this long after the lease lapsed (mirrors the core's constant), and
/// every provider call here is bounded by it.
pub const MAX_OPERATION: Duration = Duration::from_secs(960);
/// The profile the implicit `--provider` setup yields.
pub const DEFAULT_PROFILE: &str = "default";

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("runner profile {0:?} is not a valid name (lowercase letters, digits and '-')")]
    InvalidName(String),
    #[error("runner profile {0:?} is named twice")]
    Duplicate(String),
    #[error("runner kind {0:?} is not served by this control plane (docker, k8s, host)")]
    UnknownKind(String),
    #[error("runner profile {profile:?}: {detail}")]
    Config { profile: String, detail: String },
    #[error("secret reference {reference:?} could not be resolved")]
    Secret { reference: String },
    /// A `store:` secret the core did not deliver (OS4b-4). Status-level cause only.
    #[error(
        "runner profile {profile:?}: secret {reference:?} could not be fetched from the core: {cause}"
    )]
    SecretFetch {
        profile: String,
        reference: String,
        cause: crate::control::core_client::CoreError,
    },
}

/// Whether `name` is a profile name; the same rule as the core's.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 40
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The kinds this release serves: `docker`, `k8s` and `host`.
///
/// `host` is served, but it refuses everything at claim unless the server configuration file
/// enables it (OS4d, prohibition 1): accepting the kind here only builds the provider.
///
/// # Errors
/// `UnknownKind` for anything else.
pub fn check_kind(kind: &str) -> Result<(), RunnerError> {
    match kind {
        "docker" | "k8s" | "host" => Ok(()),
        other => Err(RunnerError::UnknownKind(other.into())),
    }
}

/// When the core last confirmed this process's lease on a profile.
#[derive(Debug, Default)]
pub struct Lease {
    renewed: Mutex<Option<jiff::Timestamp>>,
}

impl Lease {
    /// A poll that named the profile succeeded; `at` is when it was sent (the core renewed at or
    /// after that instant, never before).
    pub fn renewed(&self, at: jiff::Timestamp) {
        if let Ok(mut renewed) = self.renewed.lock() {
            *renewed = Some(renewed.map_or(at, |old| old.max(at)));
        }
    }

    /// The lease is gone: another process owns the profile, or the core refused this one.
    pub fn revoke(&self) {
        if let Ok(mut renewed) = self.renewed.lock() {
            *renewed = None;
        }
    }

    /// Whether the lease is confirmed and young enough to start a mutation at `now`.
    #[must_use]
    pub fn live(&self, now: jiff::Timestamp) -> bool {
        let Some(at) = self.renewed.lock().ok().and_then(|r| *r) else {
            return false;
        };
        let limit = jiff::SignedDuration::try_from(LEASE_TTL.saturating_sub(LEASE_MARGIN))
            .unwrap_or(jiff::SignedDuration::ZERO);
        now.duration_since(at) < limit
    }

    /// # Errors
    /// A retryable backend error when the lease is not live: the caller reports it and retries,
    /// and the core refuses the report with `stale_epoch` once another owner holds the profile.
    pub fn check(&self, now: jiff::Timestamp) -> Result<(), SandboxError> {
        if self.live(now) {
            Ok(())
        } else {
            Err(SandboxError::Backend(
                "runner lease is not live; not mutating".into(),
            ))
        }
    }
}

/// A provider that must know what the core said about the sandbox it acts for (OS4d amendment
/// M1): the host runner's policy needs the binding owner, the kind and the member count, none of
/// which the provider trait carries. The worker calls [`CommandContext::prepare`] with the
/// generation-checked command at the start of every transition, before the provider is called.
pub trait CommandContext: Send + Sync {
    /// Record `command` for its sandbox. A generation older than one already seen must make
    /// later operations refuse (fail closed).
    fn prepare(&self, command: &SandboxCommand);

    /// The OS user the sandbox runs as, for the audit event of prohibition 7; `None` when the
    /// runner kind does not report one.
    fn runner_user(&self, _sandbox: &str) -> Option<String> {
        None
    }

    /// Give back what the runner keeps between threads and nobody uses now. The control plane
    /// calls it when it starts to serve the profile and when it ends, while it holds the lease
    /// and no command runs. Blocking.
    fn release_unused(&self) {}
}

/// One served profile.
pub struct Profile {
    pub name: String,
    /// `docker` or `k8s`.
    pub kind: String,
    pub provider: Arc<dyn SandboxProvider>,
    pub link: Arc<dyn GuestLink>,
    /// Derived from the live provider: the daemon id, or the cluster plus namespace.
    pub backend_identity: String,
    /// The lease epoch the core granted; shared with the provider that stamps it.
    pub epoch: EpochCell,
    pub lease: Arc<Lease>,
    /// The hook the worker calls before each transition (the host runner sets it).
    pub context: Option<Arc<dyn CommandContext>>,
}

impl Profile {
    pub fn new(
        name: impl Into<String>,
        kind: impl Into<String>,
        provider: Arc<dyn SandboxProvider>,
        link: Arc<dyn GuestLink>,
        backend_identity: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            kind: kind.into(),
            provider,
            link,
            backend_identity: backend_identity.into(),
            epoch: EpochCell::new(),
            lease: Arc::new(Lease::default()),
            context: None,
        }
    }

    /// Sets the command-context hook the worker calls before each transition.
    #[must_use]
    pub fn with_context(mut self, context: Arc<dyn CommandContext>) -> Self {
        self.context = Some(context);
        self
    }

    /// Uses `epoch` as this profile's cell: the one the provider was built with.
    #[must_use]
    pub fn with_epoch(mut self, epoch: EpochCell) -> Self {
        self.epoch = epoch;
        self
    }

    /// What the profile's provider declares today.
    #[must_use]
    pub fn capabilities(&self) -> Capabilities {
        self.provider.capabilities()
    }

    /// The body of `POST /sandbox/runners/{name}:announce`.
    #[must_use]
    pub fn announce(&self) -> RunnerAnnounce {
        RunnerAnnounce {
            kind: self.kind.clone(),
            capabilities: serde_json::to_value(self.capabilities()).unwrap_or_default(),
            backend_identity: self.backend_identity.clone(),
        }
    }
}

/// The profiles one process serves.
#[derive(Default)]
pub struct Registry {
    profiles: BTreeMap<String, Arc<Profile>>,
}

impl Registry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The implicit setup: one profile `default` built from `--provider`.
    #[must_use]
    pub fn single_default(profile: Profile) -> Self {
        let mut registry = Self::new();
        registry
            .profiles
            .insert(DEFAULT_PROFILE.into(), Arc::new(profile));
        registry
    }

    /// # Errors
    /// A bad name, a repeated name or a kind this release does not serve.
    pub fn insert(&mut self, profile: Profile) -> Result<(), RunnerError> {
        if !valid_name(&profile.name) {
            return Err(RunnerError::InvalidName(profile.name));
        }
        check_kind(&profile.kind)?;
        if self.profiles.contains_key(&profile.name) {
            return Err(RunnerError::Duplicate(profile.name));
        }
        self.profiles
            .insert(profile.name.clone(), Arc::new(profile));
        Ok(())
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Arc<Profile>> {
        self.profiles.get(name)
    }

    /// The profile names, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.profiles.keys().map(String::as_str)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<Profile>> {
        self.profiles.values()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }
}

/// The provider the workers see: no mutation without a live lease, no call longer than
/// [`MAX_OPERATION`].
pub struct GuardedProvider {
    inner: Arc<dyn SandboxProvider>,
    lease: Arc<Lease>,
    clock: crate::control::ControlClock,
    bound: Duration,
    /// A paired runner's record of the calls in flight.
    record: Option<Arc<calls::CallRecord>>,
}

impl GuardedProvider {
    pub fn new(
        inner: Arc<dyn SandboxProvider>,
        lease: Arc<Lease>,
        clock: crate::control::ControlClock,
    ) -> Self {
        Self {
            inner,
            lease,
            clock,
            bound: MAX_OPERATION,
            record: None,
        }
    }

    /// Writes each call that changes something into `record` while it is in flight.
    #[must_use]
    pub fn with_record(mut self, record: Option<Arc<calls::CallRecord>>) -> Self {
        self.record = record;
        self
    }

    async fn call<T>(
        &self,
        mutating: bool,
        call: impl Future<Output = Result<T, SandboxError>>,
    ) -> Result<T, SandboxError> {
        if mutating {
            self.lease.check(self.clock.now())?;
        }
        let call = tokio::time::timeout(self.bound, call);
        match &self.record {
            Some(record) => record.scope(call).await,
            None => call.await,
        }
        .unwrap_or_else(|_| {
            Err(SandboxError::Timeout(
                "a provider call exceeded the longest allowed operation".into(),
            ))
        })
    }
}

#[async_trait::async_trait]
impl SandboxProvider for GuardedProvider {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        self.call(true, self.inner.claim(req)).await
    }
    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        self.call(true, self.inner.create_workspace(req)).await
    }
    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        self.call(true, self.inner.attach(m, ws)).await
    }
    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.call(true, self.inner.detach(m, ws)).await
    }
    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        self.call(true, self.inner.terminate(m)).await
    }
    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        self.call(true, self.inner.snapshot(ws, token)).await
    }
    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.call(true, self.inner.delete_workspace(ws)).await
    }
    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        self.call(true, self.inner.delete_snapshot(s)).await
    }
    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        self.call(false, self.inner.inventory()).await
    }
    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        self.call(true, self.inner.put_runtime_file(m, f)).await
    }
    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        self.call(true, self.inner.remove_runtime_files(m, paths))
            .await
    }
}
