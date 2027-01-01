//! Sandbox desired-state control plane (AG6c G8a).
pub mod bridge;
pub mod core_client;
pub mod dial_out;
pub mod planner;
pub mod reconcile;
pub mod tunnel;
pub mod worker;

use self::{
    bridge::{CoreRelayBridge, RelayBridge},
    core_client::{CoreClient, CoreError, Poll},
    worker::{Worker, WorkerOptions, backoff},
};
use crate::{
    GuestLink,
    provider::{MachineEntry, SandboxProvider},
    runner::{
        DEFAULT_PROFILE, GuardedProvider, Profile, Registry,
        calls::{CallRecord, Claim},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Semaphore, mpsc, watch},
    task::JoinSet,
    time::{Instant, interval, sleep_until},
};
use wrapt_threads_api::internal::{RunnerAnnounce, RunnerRelease, RunnerReleased, SandboxCommand};

/// The least wait before the core is asked again for a lease it is about to release.
const RELEASE_PAUSE: Duration = Duration::from_secs(1);

/// Wall time seeded from the provider daemon, advanced by Tokio's monotonic
/// clock. Outside the core there is no Ctx; injecting this clock preserves the
/// repository's single clock boundary and makes timers deterministic in tests.
#[derive(Clone)]
pub struct ControlClock {
    reference: jiff::Timestamp,
    observed: Instant,
    /// Nanoseconds a test has moved the clock forward; always 0 in production.
    skew: Arc<AtomicI64>,
}
/// The handle that moves a [`ControlClock`] forward, for tests of the lease rules.
#[derive(Clone)]
pub struct ClockSkew(Arc<AtomicI64>);
impl ClockSkew {
    pub fn advance(&self, by: std::time::Duration) {
        let nanos = i64::try_from(by.as_nanos()).unwrap_or(i64::MAX);
        self.0.fetch_add(nanos, Ordering::SeqCst);
    }
}
impl ControlClock {
    pub fn new(reference: jiff::Timestamp) -> Self {
        Self {
            reference,
            observed: Instant::now(),
            skew: Arc::new(AtomicI64::new(0)),
        }
    }
    /// This clock and the handle that moves it (clock injection for tests).
    #[must_use]
    pub fn with_skew(self) -> (Self, ClockSkew) {
        let handle = ClockSkew(self.skew.clone());
        (self, handle)
    }
    pub fn now(&self) -> jiff::Timestamp {
        let elapsed = i128::try_from(self.observed.elapsed().as_nanos()).unwrap_or(i128::MAX);
        let skew = i128::from(self.skew.load(Ordering::SeqCst));
        jiff::Timestamp::from_nanosecond(
            self.reference
                .as_nanosecond()
                .saturating_add(elapsed)
                .saturating_add(skew),
        )
        .unwrap_or(self.reference)
    }
}
impl Default for ControlClock {
    fn default() -> Self {
        Self::new(jiff::Timestamp::from_second(0).unwrap_or(jiff::Timestamp::MIN))
    }
}

/// Where one served profile stands with the core (OS4b).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// Not serving: announce and acquire the lease again at `at`.
    Pending { at: Instant, failures: u32 },
    /// The lease is held; the profile's commands are served.
    Serving,
    /// The core refused the profile (its backend identity changed): serve nothing, for good.
    Refused,
    /// The profile was unpaired (OV4e): dropped from the set this process serves, for good.
    Retired,
    /// The core says this account is not (or no longer) bound to the profile (it was adopted by
    /// another machine, OV4b): dropped for good, the others keep serving.
    Dropped,
}

/// Why [`Controller::run_checked`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlEnd {
    /// The stop signal arrived.
    Stopped,
    /// Every profile was dropped (the core refused this account for each of them): there is
    /// nothing left to serve.
    NoProfilesLeft,
}

/// Every runner profile this control plane served was unpaired (OV4e) or adopted by another
/// machine (OV4b), or its token was revoked: nothing is left to serve.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct NoRunnerLeft(String);

/// One control-plane process: a set of runner profiles served as one lease owner (ADR-0117
/// section 5). With one profile named `default` this is the single-provider setup.
pub struct Controller {
    registry: Registry,
    core: CoreClient,
    options: WorkerOptions,
    clock: ControlClock,
    permits: Arc<Semaphore>,
    bridge: Arc<dyn RelayBridge>,
    /// This process incarnation's id: random per start, so a restart is a new owner.
    owner: String,
    dial_out: Option<dial_out::DialOut>,
    /// The identity the core recorded before the key identity existed (`host:<hostname>`): the
    /// one rebind of the managed local runner starts from it (OV3, plan D6). Only a profile whose
    /// identity is a `host-key:` one uses it.
    rebind_from: Option<String>,
    /// A paired runner's record of its provider calls: what it knows about the processes before it.
    record: Option<Arc<CallRecord>>,
    /// Profiles whose rebind the core refused: announced under the old identity from now on.
    announced_as: std::sync::Mutex<BTreeMap<String, String>>,
}
/// A fresh process incarnation id: random per start, so a restart is a new owner unless the
/// caller keeps the id (the secret prefetch and the poll must use the same one).
#[must_use]
pub fn new_owner_id() -> String {
    format!("cp-{}", uuid::Uuid::now_v7())
}

impl NoRunnerLeft {
    /// The core refused the control plane's token for good (HTTP 401): the unpair of its last
    /// runner signs the account out, so the answer to the next poll is a 401, not `retired`.
    fn token_revoked() -> Self {
        Self(
            "the control plane's token was revoked (its account was signed out, as the unpair of \
             its last runner does); no runner is left to serve"
                .into(),
        )
    }
    /// The core says this account is no longer bound to any profile this process served (each
    /// was adopted by another machine, OV4b).
    fn not_bound() -> Self {
        Self(
            "the core says this machine is no longer bound to any runner profile it served; stopping"
                .into(),
        )
    }
    fn of(dropped: &[String]) -> Self {
        Self(match dropped {
            [one] => format!("runner {one} was unpaired; no runner is left to serve"),
            many => format!(
                "runners {} were unpaired; no runner is left to serve",
                many.join(", ")
            ),
        })
    }
}

impl Controller {
    /// The single-provider setup: one profile `default` over `provider`.
    pub fn new(
        provider: Arc<dyn SandboxProvider>,
        link: Arc<dyn GuestLink>,
        core: CoreClient,
        options: WorkerOptions,
        concurrency: usize,
    ) -> Result<Self, CoreError> {
        let kind = if provider.capabilities().provider == "k8s" {
            "k8s"
        } else {
            "docker"
        };
        let profile = Profile::new(DEFAULT_PROFILE, kind, provider, link, "unspecified");
        Self::with_registry(
            Registry::single_default(profile),
            core,
            options,
            concurrency,
        )
    }
    /// A control plane over `registry`'s profiles.
    pub fn with_registry(
        registry: Registry,
        core: CoreClient,
        options: WorkerOptions,
        concurrency: usize,
    ) -> Result<Self, CoreError> {
        if concurrency == 0 || registry.is_empty() {
            return Err(CoreError::Configuration);
        }
        Ok(Self {
            registry,
            core,
            options,
            clock: ControlClock::default(),
            permits: Arc::new(Semaphore::new(concurrency)),
            bridge: Arc::new(CoreRelayBridge),
            owner: new_owner_id(),
            dial_out: None,
            rebind_from: None,
            record: None,
            announced_as: std::sync::Mutex::default(),
        })
    }
    pub fn with_clock(mut self, clock: ControlClock) -> Self {
        self.clock = clock;
        self
    }
    /// Serves runners that declare `guest_transport: dial-out`.
    pub fn with_dial_out(mut self, dial_out: dial_out::DialOut) -> Self {
        self.dial_out = Some(dial_out);
        self
    }
    pub fn with_bridge(mut self, bridge: Arc<dyn RelayBridge>) -> Self {
        self.bridge = bridge;
        self
    }
    /// Replaces the random incarnation id (tests).
    #[must_use]
    pub fn with_owner(mut self, owner: impl Into<String>) -> Self {
        self.owner = owner.into();
        self
    }

    /// Lets a profile whose identity is `host-key:...` move once from the recorded `from`
    /// (`host:<hostname>`) to it (OV3, plan D6). Without it, a changed identity is final.
    #[must_use]
    pub fn with_rebind_from(mut self, from: impl Into<String>) -> Self {
        self.rebind_from = Some(from.into());
        self
    }

    /// Writes the provider calls in flight into `record`, and asks the core for the lease of an
    /// earlier owner that the record shows to have ended. Set the owner before.
    #[must_use]
    pub fn with_record(mut self, record: Option<Arc<CallRecord>>) -> Self {
        if let Some(record) = &record {
            record.serve_as(&self.owner);
        }
        self.record = record;
        self
    }

    /// One announce-and-acquire round for the profile `name`, as the serve loop does when the
    /// profile is not serving; whether it ended serving. For tests of the start-up sequence, which
    /// otherwise waits a minute of backoff for a second round.
    #[doc(hidden)]
    pub async fn join_for_tests(&self, name: &str) -> bool {
        match self.registry.get(name) {
            Some(profile) => self.join(profile, 0).await == Phase::Serving,
            None => false,
        }
    }

    /// What `profile` announces now: its own identity, or the old one after a refused rebind.
    fn announce_body(&self, profile: &Profile) -> RunnerAnnounce {
        let mut body = profile.announce();
        if let Some(identity) = self
            .announced_as
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&profile.name)
        {
            body.backend_identity.clone_from(identity);
        }
        body
    }

    /// The old identity `profile` may move from: set for a `host-key:` profile whose rebind was
    /// not already refused in this process.
    fn rebind_source(&self, profile: &Profile) -> Option<String> {
        let from = self.rebind_from.as_ref()?;
        let refused = self
            .announced_as
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(&profile.name);
        (profile.backend_identity.starts_with("host-key:") && !refused).then(|| from.clone())
    }

    /// The fenced sequence after the core refused the key identity (plan D6, steps 2 and 3):
    /// announce the old identity, take the lease through the normal poll under this incarnation,
    /// then ask for the rebind. `Ok` is a served profile (rebound, or kept under the old
    /// identity when the core refused the rebind); `Err` is the phase to stay in.
    async fn rebind_sequence(
        &self,
        profile: &Profile,
        from: &str,
        failures: u32,
    ) -> Result<(), Phase> {
        let retry = Phase::Pending {
            at: Instant::now() + backoff(failures),
            failures,
        };
        let name = profile.name.as_str();
        let mut previous = profile.announce();
        from.clone_into(&mut previous.backend_identity);
        match self
            .core
            .announce_previous(name, &self.owner, &previous)
            .await
        {
            Ok(view) => {
                if let Some(epoch) = view.epoch {
                    profile.epoch.set(epoch);
                }
            }
            Err(CoreError::Replayed { .. }) => {}
            Err(CoreError::RunnerRetired) => return Err(Phase::Retired),
            Err(CoreError::RunnerNotBound) => return Err(Self::drop_profile(profile)),
            Err(CoreError::RunnerIdentityChanged) => {
                tracing::error!(
                    profile = name,
                    "the backend behind this runner profile is neither the key identity nor the old identity the core recorded; refusing to serve it"
                );
                return Err(Phase::Refused);
            }
            Err(error) => {
                tracing::warn!(profile = name, %error, "announcing the old identity of a runner profile failed");
                return Err(retry);
            }
        }
        match self.acquire(profile).await {
            Ok(()) => {}
            Err(CoreError::RunnerNotBound) => return Err(Self::drop_profile(profile)),
            Err(CoreError::RunnerRetired) => return Err(Phase::Retired),
            Err(error) => {
                tracing::warn!(profile = name, %error, "acquiring a runner profile failed");
                return Err(retry);
            }
        }
        match self
            .core
            .rebind(name, &self.owner, from, &profile.backend_identity)
            .await
        {
            Ok(view) => {
                if let Some(epoch) = view.epoch {
                    profile.epoch.set(epoch);
                }
                tracing::info!(
                    profile = name,
                    "the runner profile now announces its key identity"
                );
                Ok(())
            }
            Err(CoreError::Replayed { .. }) => Ok(()),
            Err(error) if error.retryable() => {
                tracing::warn!(profile = name, %error, "the identity rebind failed; trying again");
                Err(retry)
            }
            Err(error) => {
                tracing::warn!(
                    profile = name,
                    %error,
                    "the core refused the identity rebind; serving under the old identity, the next start tries again"
                );
                self.announced_as
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(name.to_owned(), from.to_owned());
                Ok(())
            }
        }
    }

    /// Announces `profile` and acquires its lease, with one poll that does not wait.
    async fn join(&self, profile: &Profile, failed: u32) -> Phase {
        let retry = |failures: u32| Phase::Pending {
            at: Instant::now() + backoff(failures),
            failures,
        };
        let failures = failed.saturating_add(1);
        let name = profile.name.as_str();
        match self
            .core
            .announce(name, &self.owner, &self.announce_body(profile))
            .await
        {
            Ok(view) => {
                if let Some(epoch) = view.epoch {
                    profile.epoch.set(epoch);
                }
            }
            // The announce of this incarnation already completed (its lease acquisition was
            // refused earlier): the core answers the repeated key with a replay and no body.
            // The profile is announced; learn its epoch if it has one and acquire the lease.
            Err(CoreError::Replayed { .. }) => {
                if let Ok(view) = self.core.runner(name).await
                    && let Some(epoch) = view.epoch
                {
                    profile.epoch.set(epoch);
                }
            }
            Err(CoreError::RunnerRetired) => return Phase::Retired,
            Err(CoreError::RunnerIdentityChanged) => {
                let Some(from) = self.rebind_source(profile) else {
                    tracing::error!(
                        profile = name,
                        "the backend behind this runner profile is not the one the core recorded; refusing to serve it"
                    );
                    return Phase::Refused;
                };
                return match self.rebind_sequence(profile, &from, failures).await {
                    Ok(()) => Phase::Serving,
                    Err(phase) => phase,
                };
            }
            Err(CoreError::RunnerNotBound) => return Self::drop_profile(profile),
            Err(error) => {
                tracing::warn!(profile = name, %error, "announcing a runner profile failed");
                return retry(failures);
            }
        }
        match self.acquire(profile).await {
            Ok(()) => Phase::Serving,
            Err(CoreError::RunnerNotBound) => Self::drop_profile(profile),
            Err(CoreError::RunnerRetired) => Phase::Retired,
            Err(CoreError::RunnerOwned) => {
                let left = self.release_ended(name).await;
                if left == Some(Duration::ZERO) && self.acquire(profile).await.is_ok() {
                    return Phase::Serving;
                }
                tracing::warn!(
                    profile = name,
                    "another control plane owns this runner profile; serving nothing for it"
                );
                match (left, retry(failures)) {
                    (Some(left), Phase::Pending { at, failures }) => Phase::Pending {
                        at: at.min(Instant::now() + left.max(RELEASE_PAUSE)),
                        failures,
                    },
                    (_, phase) => phase,
                }
            }
            Err(error) => {
                tracing::warn!(profile = name, %error, "acquiring a runner profile failed");
                retry(failures)
            }
        }
    }

    /// Asks the core for the lease of `name` when an earlier owner holds it that the record shows
    /// to have ended. How long the lease still has to run before the core releases it: zero when
    /// it is released, `None` when it is not.
    async fn release_ended(&self, name: &str) -> Option<Duration> {
        let record = self.record.as_ref()?;
        let mut claim = record.claim()?;
        if claim.locked_at.is_none() {
            let asked = self.ask_release(name, claim).await?;
            record.core_says(asked.now.as_jiff());
            claim = record.claim()?;
        }
        let answer = self.ask_release(name, claim).await?;
        if answer.released {
            tracing::info!(
                profile = name,
                "the previous process of this runner has ended; taking its lease over"
            );
            return Some(Duration::ZERO);
        }
        answer.wait_ms.map(Duration::from_millis)
    }

    async fn ask_release(&self, name: &str, claim: Claim) -> Option<RunnerReleased> {
        let body = RunnerRelease {
            incarnation: self.owner.clone(),
            ended: claim.owners,
            locked_at: claim.locked_at.map(Into::into),
        };
        let answer = self.core.release(name, &body).await;
        answer
            .inspect_err(|error| {
                tracing::debug!(profile = name, %error, "the core did not release the lease of the previous process");
            })
            .ok()
    }

    /// The core says the account is not bound to `profile`: stop mutating it at once and never
    /// serve it again in this process. Only its name is logged.
    fn drop_profile(profile: &Profile) -> Phase {
        profile.lease.revoke();
        tracing::warn!(
            profile = %profile.name,
            "the core says this machine is not bound to this runner profile; dropping it and serving the others"
        );
        Phase::Dropped
    }

    /// One poll that names only `profile` and does not wait: renews (or takes) its lease and
    /// learns its epoch.
    async fn acquire(&self, profile: &Profile) -> Result<(), CoreError> {
        let sent = self.clock.now();
        let runners = [profile.name.clone()];
        let answer = self
            .core
            .poll(&Poll {
                after: None,
                runners: &runners,
                owner: Some(&self.owner),
                wait: None,
            })
            .await?;
        // The core leaves an unpaired profile out of the renewal and lists it instead.
        if answer
            .as_ref()
            .is_some_and(|a| a.retired.contains(&profile.name))
        {
            return Err(CoreError::RunnerRetired);
        }
        if let Some(epoch) = answer.and_then(|a| a.epochs.get(&profile.name).copied()) {
            profile.epoch.set(epoch);
        }
        profile.lease.renewed(sent);
        Ok(())
    }

    /// Drops an unpaired profile from the set this process serves, for good: it is removed from
    /// `phases` (so it is never joined, polled or scanned again), its lease is revoked (so no
    /// provider call starts for it) and the drop is logged once.
    fn drop_retired(
        &self,
        name: &str,
        phases: &mut BTreeMap<String, Phase>,
        dropped: &mut Vec<String>,
    ) {
        if phases.remove(name).is_none() {
            return;
        }
        if let Some(profile) = self.registry.get(name) {
            profile.lease.revoke();
        }
        tracing::warn!("runner {name} was unpaired; no longer serving it");
        dropped.push(name.to_owned());
    }

    /// [`serve`](Self::serve) for callers that have no use for its error (it is logged).
    pub async fn run(self, stop: watch::Receiver<bool>) {
        if let Err(error) = self.serve(stop).await {
            tracing::error!("{error}");
        }
    }

    /// [`serve`](Self::serve), telling only why it ended: the stop signal, or that no profile is
    /// left to serve (each was unpaired, OV4e, or adopted by another machine, OV4b), so a paired
    /// machine can say so and exit. The reason is logged.
    pub async fn run_checked(self, stop: watch::Receiver<bool>) -> ControlEnd {
        match self.serve(stop).await {
            Ok(()) => ControlEnd::Stopped,
            Err(error) => {
                tracing::error!("{error}");
                ControlEnd::NoProfilesLeft
            }
        }
    }

    /// SIGINT/SIGTERM arrive through stop. Workers complete an in-flight provider
    /// call and its reports; they do not begin the next transition after stop.
    pub async fn serve(self, mut stop: watch::Receiver<bool>) -> Result<(), NoRunnerLeft> {
        let (stopping, workers_stop) = watch::channel(*stop.borrow());
        let mut dispatcher = Dispatcher {
            controller: &self,
            guards: self
                .registry
                .iter()
                .map(|p| {
                    (
                        p.name.clone(),
                        Arc::new(
                            GuardedProvider::new(
                                p.provider.clone(),
                                p.lease.clone(),
                                self.clock.clone(),
                            )
                            .with_record(self.record.clone()),
                        ),
                    )
                })
                .collect(),
            workers: HashMap::new(),
            tasks: JoinSet::new(),
            stop: workers_stop,
        };
        let mut phases: BTreeMap<String, Phase> = self
            .registry
            .names()
            .map(|n| {
                (
                    n.to_owned(),
                    Phase::Pending {
                        at: Instant::now(),
                        failures: 0,
                    },
                )
            })
            .collect();
        let mut dropped: Vec<String> = Vec::new();
        let mut outcome = Ok(());
        let mut cursor: Option<String> = None;
        let mut serving: Vec<String> = Vec::new();
        let mut failures = 0;
        let mut next_poll = Instant::now();
        let mut ticked = false;
        // Profiles served once in this run, for `release_unused`.
        let mut begun: BTreeSet<String> = BTreeSet::new();
        let mut inventory = interval(reconcile::RECONCILE_INTERVAL);
        inventory.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if *stop.borrow() {
                break;
            }
            // Profiles not serving yet: announce, then acquire the lease, before polling for them.
            let due: Vec<String> = phases
                .iter()
                .filter(|(_, p)| matches!(p, Phase::Pending { at, .. } if *at <= Instant::now()))
                .map(|(n, _)| n.clone())
                .collect();
            let mut joined = Vec::new();
            for name in due {
                let Some(profile) = self.registry.get(&name) else {
                    continue;
                };
                let failed = match phases.get(&name) {
                    Some(Phase::Pending { failures, .. }) => *failures,
                    _ => 0,
                };
                let outcome = tokio::select! {biased;
                    _=stop.changed()=>break,
                    outcome=self.join(profile, failed)=>outcome,
                };
                if outcome == Phase::Serving {
                    joined.push(name.clone());
                    // Only the first time: later a worker of the profile may be at work.
                    if begun.insert(name.clone()) {
                        self.release_unused(profile).await;
                    }
                }
                phases.insert(name, outcome);
            }
            if *stop.borrow() {
                break;
            }
            let unpaired: Vec<String> = phases
                .iter()
                .filter(|(_, p)| **p == Phase::Retired)
                .map(|(n, _)| n.clone())
                .collect();
            for name in &unpaired {
                self.drop_retired(name, &mut phases, &mut dropped);
            }
            if phases.is_empty() {
                outcome = Err(NoRunnerLeft::of(&dropped));
                break;
            }
            // Adopted away (OV4b): the profiles the core says this account is not bound to stay
            // in `phases` as `Dropped`; with nothing else left to serve, the loop ends.
            if phases.values().any(|p| *p == Phase::Dropped)
                && phases
                    .values()
                    .all(|p| matches!(p, Phase::Dropped | Phase::Refused))
            {
                outcome = Err(NoRunnerLeft::not_bound());
                break;
            }
            let now_serving: Vec<String> = phases
                .iter()
                .filter(|(_, p)| **p == Phase::Serving)
                .map(|(n, _)| n.clone())
                .collect();
            if now_serving != serving {
                // The set the cursor was computed over changed: ask for everything that differs.
                serving = now_serving;
                cursor = None;
            }
            if ticked {
                for name in &joined {
                    dispatcher.scan(name).await;
                }
            }
            let next_join = phases
                .values()
                .filter_map(|p| match p {
                    Phase::Pending { at, .. } => Some(*at),
                    _ => None,
                })
                .min();
            let join_due = async {
                match next_join {
                    Some(at) => sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            if serving.is_empty() {
                tokio::select! {biased;
                    _=stop.changed()=>break,
                    _=inventory.tick()=>{ticked=true;},
                    ()=join_due=>{},
                }
                continue;
            }
            let poll = async {
                sleep_until(next_poll).await;
                let sent = self.clock.now();
                let result = self
                    .core
                    .poll(&Poll {
                        after: cursor.as_deref(),
                        runners: &serving,
                        owner: Some(&self.owner),
                        wait: Some("20s"),
                    })
                    .await;
                (sent, result)
            };
            tokio::select! {biased;
                _=stop.changed()=>break,
                _=inventory.tick()=>{
                    ticked=true;
                    for name in &serving {dispatcher.scan(name).await;}
                }
                ()=join_due=>{}
                (sent,result)=poll=>match result {
                    Ok(answer)=>{
                        failures=0;next_poll=Instant::now();
                        for name in &serving {
                            if let Some(profile)=self.registry.get(name){profile.lease.renewed(sent);}
                        }
                        if let Some(response)=answer {
                            for (name,epoch) in &response.epochs {
                                if let Some(profile)=self.registry.get(name){profile.epoch.set(*epoch);}
                            }
                            cursor=Some(response.cursor);
                            for name in &response.retired {
                                self.drop_retired(name,&mut phases,&mut dropped);
                                serving.retain(|n| n != name);
                            }
                            for command in response.commands {
                                // A command of a dropped profile is never run.
                                let of = command.runner.as_deref().unwrap_or(DEFAULT_PROFILE);
                                if !dropped.iter().any(|d| d == of) {dispatcher.command(command);}
                            }
                        }
                    }
                    Err(error @ CoreError::ProofRefused{..})=>{
                        // Wrapt refused the machine's proof (most likely its clock): not a
                        // revoked token. Keep polling with a backoff; leases that cannot be
                        // renewed lapse locally as when Wrapt is unreachable.
                        failures+=1;next_poll=Instant::now()+backoff(failures);
                        tracing::error!("{error}");
                    }
                    Err(CoreError::Http(401))=>{
                        // Permanent: the account was signed out. Nothing it serves can be
                        // reported or renewed any more, so stop mutating and exit.
                        for profile in self.registry.iter() {profile.lease.revoke();}
                        tracing::error!("the core refused the control plane's token (HTTP 401)");
                        outcome = Err(NoRunnerLeft::token_revoked());
                        break;
                    }
                    Err(CoreError::RunnerOwned)=>{
                        // One of ours was taken over (its lease lapsed here): find out which, keep
                        // serving the others and stop mutating the lost one.
                        tracing::warn!("a runner profile is owned by another control plane");
                        cursor=None;
                        for name in serving.clone() {
                            let Some(profile)=self.registry.get(&name) else {continue;};
                            match self.acquire(profile).await {
                                Err(CoreError::RunnerOwned)=>{
                                    profile.lease.revoke();
                                    phases.insert(name,Phase::Pending{at:Instant::now()+backoff(6),failures:6});
                                }
                                Err(CoreError::RunnerRetired)=>self.drop_retired(&name,&mut phases,&mut dropped),
                                Err(CoreError::RunnerNotBound)=>{phases.insert(name,Self::drop_profile(profile));}
                                _=>{}
                            }
                        }
                    }
                    Err(CoreError::RunnerNotBound)=>{
                        // The poll names every served profile; the answer names (in the problem)
                        // the one this account lost. Ask about each alone to find which, drop
                        // those and keep serving the others.
                        cursor=None;
                        for name in serving.clone() {
                            let Some(profile)=self.registry.get(&name) else {continue;};
                            match self.acquire(profile).await {
                                Err(CoreError::RunnerNotBound)=>{phases.insert(name,Self::drop_profile(profile));}
                                Err(CoreError::RunnerRetired)=>self.drop_retired(&name,&mut phases,&mut dropped),
                                _=>{}
                            }
                        }
                    }
                    Err(error)=>{failures+=1;next_poll=Instant::now()+backoff(failures);tracing::warn!(%error,"sandbox command poll failed");}
                },
            }
        }
        stopping.send_replace(true);
        // Dropping senders also wakes idle workers if the watch sender disappeared.
        dispatcher.workers.clear();
        while let Some(result) = dispatcher.tasks.join_next().await {
            if result.is_err() {
                tracing::error!("sandbox worker task failed");
            }
        }
        for name in &begun {
            if let Some(profile) = self.registry.get(name) {
                self.release_unused(profile).await;
            }
        }
        outcome
    }

    /// Lets the runner of `profile` give back what nobody uses, while this process holds its
    /// lease (another owner's threads may use it otherwise).
    async fn release_unused(&self, profile: &Profile) {
        if let Some(context) = profile.context.clone()
            && profile.lease.live(self.clock.now())
            && let Err(error) = tokio::task::spawn_blocking(move || context.release_unused()).await
        {
            tracing::error!(%error, "giving back unused resources failed");
        }
    }
}
struct Mailbox {
    command: watch::Sender<Option<SandboxCommand>>,
    observe: mpsc::UnboundedSender<MachineEntry>,
}
struct Dispatcher<'a> {
    controller: &'a Controller,
    guards: HashMap<String, Arc<GuardedProvider>>,
    /// Keyed by profile and sandbox: two profiles can see the same sandbox in their inventories
    /// (a shared daemon or namespace), and each gets its own worker, routed by the core's pin.
    workers: HashMap<(String, String), Mailbox>,
    tasks: JoinSet<()>,
    stop: watch::Receiver<bool>,
}
impl Dispatcher<'_> {
    /// The worker of sandbox `id` on `profile`, started on first use.
    fn mailbox(&mut self, id: &str, profile: &str) -> Option<&Mailbox> {
        let key = (profile.to_owned(), id.to_owned());
        if !self.workers.contains_key(&key) {
            let controller = self.controller;
            let profile = controller.registry.get(profile)?;
            let guard = self.guards.get(&profile.name)?.clone();
            let (command, commands) = watch::channel(None);
            let (observe, observations) = mpsc::unbounded_channel();
            let worker = Worker::new(
                guard,
                profile.link.clone(),
                controller.core.clone().with_epoch(profile.epoch.clone()),
                controller.options.clone(),
            )
            .with_profile(profile.name.clone())
            .with_context(profile.context.clone())
            .with_clock(controller.clock.clone())
            .with_bridge(controller.bridge.clone());
            let worker = match &controller.dial_out {
                Some(dial_out) => worker.with_dial_out(dial_out.clone()),
                None => worker,
            }
            .with_runtime(controller.permits.clone(), self.stop.clone());
            self.tasks.spawn(worker.run(commands, observations));
            self.workers
                .insert(key.clone(), Mailbox { command, observe });
        }
        self.workers.get(&key)
    }
    fn command(&mut self, command: SandboxCommand) {
        // A core that predates runner profiles names none: that is `default`.
        let profile = command
            .runner
            .clone()
            .unwrap_or_else(|| DEFAULT_PROFILE.into());
        let Some(mailbox) = self.mailbox(&command.sandbox, &profile) else {
            tracing::error!(sandbox = %command.sandbox, profile = %profile, "command for a runner profile this control plane does not serve; skipping it");
            return;
        };
        let stale = mailbox
            .command
            .borrow()
            .as_ref()
            .is_some_and(|c| c.generation > command.generation);
        if !stale {
            mailbox.command.send_replace(Some(command));
        }
    }
    fn observe(&mut self, profile: &str, entry: MachineEntry) {
        if let Some(mailbox) = self.mailbox(entry.sandbox.as_str(), profile) {
            let _ = mailbox.observe.send(entry);
        }
    }
    /// The inventory of one served profile, enqueued as observations: orphans of other profiles'
    /// providers are never looked at.
    async fn scan(&mut self, profile: &str) {
        let Some(guard) = self.guards.get(profile).cloned() else {
            return;
        };
        if let Err(error) =
            reconcile::scan(guard.as_ref(), |entry| self.observe(profile, entry)).await
        {
            tracing::warn!(
                profile,
                retryable = error.is_retryable(),
                "sandbox inventory scan failed"
            );
        }
    }
}
