//! One serial owner for each sandbox's transitions, reports, observations and relay.
use super::{
    ControlClock,
    bridge::{
        self, CoreRelayBridge, FatalReport, FromGuest, RelayBridge, RelayHandle, ShutdownRequest,
        Stopped, ToGuest,
    },
    core_client::{CoreClient, CoreError},
    dial_out::DialOut,
    planner::{self, Action},
    tunnel,
};
use crate::{
    GuestLink, GuestSession,
    provider::{self as p, GuestTransport, SandboxError, SandboxProvider},
};
use std::{collections::VecDeque, sync::Arc, time::Duration};
use tokio::{
    sync::{Semaphore, watch},
    time::{Instant, sleep, timeout_at},
};
use wrapt_threads_api::{
    SandboxDesiredState as D, SandboxState as S, StepState,
    internal::{self as api, *},
};
use wrapt_tunnel_api::TunnelCa;

#[derive(Clone)]
pub struct WorkerOptions {
    /// The tunnel CA on this host (`--tunnel-ca-dir`): this control plane signs the identities.
    pub tunnel_ca: Option<Arc<TunnelCa>>,
    /// A paired machine has no CA: the core signs the identity of each sandbox (OV4c D9). Ignored
    /// when `tunnel_ca` is set (the local CA path is unchanged).
    pub tunnel_from_core: bool,
    pub repo_url_template: String,
}
impl Default for WorkerOptions {
    fn default() -> Self {
        Self {
            tunnel_ca: None,
            tunnel_from_core: false,
            repo_url_template: "https://github.com/{repo}.git".into(),
        }
    }
}
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error(transparent)]
    Core(#[from] CoreError),
    #[error("sandbox provider transition failed")]
    Provider(#[from] SandboxError),
    #[error("control plane stopping")]
    Stopping,
}

pub struct Worker {
    /// The runner profile this worker's sandbox is pinned to (`None`: not checked).
    profile: Option<String>,
    /// Told about every command before its transition runs (the host runner's policy input).
    context: Option<Arc<dyn crate::runner::CommandContext>>,
    provider: Arc<dyn SandboxProvider>,
    link: Arc<dyn GuestLink>,
    dial_out: Option<DialOut>,
    core: CoreClient,
    options: WorkerOptions,
    clock: ControlClock,
    times: ProvisioningTimes,
    bridge: Arc<dyn RelayBridge>,
    relay: Option<RelayHandle>,
    permits: Arc<Semaphore>,
    stop: watch::Receiver<bool>,
    ready: Option<SandboxCommand>,
    reconnect_attempt: u32,
    halted_generation: Option<u64>,
    current_transition: (Transition, u64),
    reported_fatals: Vec<(u64, ReportErrorClass)>,
    /// The reason the current plan puts on its reports (`cold` without snapshots).
    unsupported: Option<UnsupportedFeature>,
    pending_fatals: VecDeque<FatalReport>,
}
impl Worker {
    pub fn new(
        provider: Arc<dyn SandboxProvider>,
        link: Arc<dyn GuestLink>,
        core: CoreClient,
        options: WorkerOptions,
    ) -> Self {
        let (_, stop) = watch::channel(false);
        Self {
            profile: None,
            context: None,
            provider,
            link,
            dial_out: None,
            core,
            options,
            clock: ControlClock::default(),
            times: ProvisioningTimes::new(ControlClock::default().now()),
            bridge: Arc::new(CoreRelayBridge),
            relay: None,
            permits: Arc::new(Semaphore::new(4)),
            stop,
            ready: None,
            reconnect_attempt: 0,
            halted_generation: None,
            current_transition: (Transition::Observe, 1),
            reported_fatals: Vec::new(),
            unsupported: None,
            pending_fatals: VecDeque::new(),
        }
    }
    pub fn with_clock(mut self, clock: ControlClock) -> Self {
        self.clock = clock;
        self
    }
    /// Pins the worker to a runner profile: an inventory entry whose sandbox the core pins to
    /// another profile is not this worker's to reap.
    #[must_use]
    pub fn with_profile(mut self, name: impl Into<String>) -> Self {
        self.profile = Some(name.into());
        self
    }
    /// Calls `context.prepare` with each command before its transition (OS4d amendment M1).
    #[must_use]
    pub fn with_context(mut self, context: Option<Arc<dyn crate::runner::CommandContext>>) -> Self {
        self.context = context;
        self
    }
    /// Opens machines of runners that declare `guest_transport: dial-out` through this link.
    pub fn with_dial_out(mut self, dial_out: DialOut) -> Self {
        self.dial_out = Some(dial_out);
        self
    }
    pub fn with_bridge(mut self, bridge: Arc<dyn RelayBridge>) -> Self {
        self.bridge = bridge;
        self
    }
    pub(crate) fn with_runtime(
        mut self,
        permits: Arc<Semaphore>,
        stop: watch::Receiver<bool>,
    ) -> Self {
        self.permits = permits;
        self.stop = stop;
        self
    }
    fn check_stop(&self) -> Result<(), WorkerError> {
        if *self.stop.borrow() {
            Err(WorkerError::Stopping)
        } else {
            Ok(())
        }
    }

    /// Process this command to completion. The mailbox retains only the newest next command.
    pub async fn converge(&mut self, mut command: SandboxCommand) -> Result<(), WorkerError> {
        if self.halted_generation == Some(command.generation) {
            return Ok(());
        }
        if let Some(context) = &self.context {
            context.prepare(&command);
        }
        if command.desired == D::Running
            && command.state == S::Ready
            && command.snapshot_ref.is_none()
            && self
                .ready
                .as_ref()
                .is_some_and(|c| c.machine == command.machine)
            && self.relay.as_ref().is_some_and(|r| !r.task.is_finished())
        {
            if self
                .ready
                .as_ref()
                .is_some_and(|c| c.generation != command.generation)
            {
                let binding = self.binding(&command).await?;
                if let Some(relay) = &self.relay {
                    relay.bindings.send_replace(Some(binding));
                }
                self.current_transition = (Transition::Observe, command.attempt.max(1));
                self.ready = Some(command);
            }
            return Ok(());
        }
        let capabilities = self.provider.capabilities();
        let first = planner::plan_for(&command, &capabilities);
        if let Some(refusal) = first.unsupported {
            tracing::warn!(sandbox=%command.sandbox,state=%command.state,desired=%command.desired,reason=?refusal,"the runner cannot do this lifecycle step");
            return Ok(());
        }
        if first.final_state.is_none() {
            tracing::warn!(sandbox=%command.sandbox,state=%command.state,"ignoring stale or inconsistent sandbox command");
            return Ok(());
        }
        let published_snapshot = self.recover_snapshot(&mut command).await?;
        let mut plan = planner::plan_for(&command, &capabilities);
        for note in &plan.degraded {
            tracing::info!(sandbox=%command.sandbox,note=?note,"the runner lacks a feature; the plan degrades");
        }
        self.unsupported = plan.report_unsupported();
        if published_snapshot {
            // Snapshot already completed and was reported before the restart.
            // Complete its deletion of the source instead of retiring/reusing it.
            plan.actions
                .retain(|a| !matches!(a, Action::DeleteSnapshot | Action::Snapshot));
        }
        let Some(final_state) = plan.final_state else {
            tracing::warn!(sandbox=%command.sandbox,state=%command.state,"ignoring stale or inconsistent sandbox command");
            return Ok(());
        };
        if command.desired != D::Running {
            self.ready = None;
        }
        let mut dirty = None;
        let mut machine = match &command.machine {
            Some(info) => {
                let (machine, running) = self.machine(&command, info).await?;
                if !running && plan.actions.contains(&Action::Shutdown) {
                    // It ended by itself: nobody is left to answer, and nobody says that the
                    // workspace is clean.
                    plan.actions.retain(|a| *a != Action::Shutdown);
                    dirty = Some(true);
                }
                Some(machine)
            }
            None => None,
        };
        // Missing inventory after a crash is handled by idempotent provider calls,
        // never by guessing that another machine belongs to this generation.
        self.times = ProvisioningTimes::new(self.clock.now());
        let initial_attempt = command.attempt.max(1);
        let mut current_attempt = initial_attempt;
        let mut last = (Transition::Observe, initial_attempt);
        for action in plan.actions {
            self.check_stop()?;
            let transition = transition(action);
            let mut attempt = current_attempt;
            let mut failures = 0_u32;
            loop {
                self.check_stop()?;
                let permit = Arc::clone(&self.permits)
                    .acquire_owned()
                    .await
                    .map_err(|_| WorkerError::Stopping)?;
                self.check_stop()?;
                self.current_transition = (transition, attempt);
                if matches!(action, Action::Claim | Action::Shutdown) {
                    command.state = if action == Action::Shutdown {
                        S::Suspending
                    } else if command.workspace_ref.is_some()
                        || command.snapshot_ref.is_some()
                        || matches!(
                            command.state,
                            S::Resuming | S::SuspendedHot | S::SuspendedCold
                        )
                    {
                        S::Resuming
                    } else {
                        S::Claiming
                    };
                    let progress = if action == Action::Shutdown || command.state == S::Resuming {
                        Transition::Observe
                    } else {
                        transition
                    };
                    self.report(&command, progress, attempt, dirty, None)
                        .await?;
                }
                self.check_stop()?;
                if action == Action::Claim {
                    self.times.vm_started = self.clock.now();
                }
                if action == Action::Attach {
                    self.times.attach_started = self.clock.now();
                }
                let result = self
                    .perform(action, &mut command, &mut machine, &mut dirty, attempt)
                    .await;
                match result {
                    Ok(()) => {
                        // Bring-up already reports ready before handing the session off.
                        if action != Action::BringUp && action != Action::Shutdown {
                            self.report(&command, transition, attempt, dirty, None)
                                .await?;
                        }
                        current_attempt = attempt;
                        last = (transition, attempt);
                        drop(permit);
                        break;
                    }
                    Err(WorkerError::Provider(error)) => {
                        failures += 1;
                        let mut report = classify(&error);
                        if command.desired == D::Running && failures >= 5 {
                            report.retryable = false;
                        }
                        if command.desired != D::Running {
                            report.retryable = true;
                        }
                        // `provider` tells the core to wait for a retry. A start that is given
                        // up, also when the runner refused it, must end and say why.
                        if !report.retryable && report.class == ReportErrorClass::Provider {
                            report.class = ReportErrorClass::Boot;
                        }
                        let retry = report.retryable;
                        self.discard_attempt_volume(action, &command, attempt).await;
                        if !retry || action == Action::Claim {
                            command.state = S::Failed;
                        } else if action == Action::BringUp {
                            command.state = S::Attaching;
                        }
                        self.report(&command, transition, attempt, dirty, Some(report))
                            .await?;
                        drop(permit);
                        if !retry {
                            self.halted_generation = Some(command.generation);
                            return Ok(());
                        }
                        attempt = attempt.saturating_add(1);
                        let delay = if command.desired == D::Running {
                            backoff(failures)
                        } else {
                            Duration::from_secs(60)
                        };
                        tracing::warn!(sandbox=%command.sandbox,transition=transition.as_str(),attempt,"retrying sandbox transition");
                        self.nap(delay).await?;
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        // Delete reports must carry the final state too: their success clears refs.
        if command.state != final_state {
            command.state = final_state;
            self.report(&command, last.0, last.1, dirty, None).await?;
        }
        if command.desired == D::Running && final_state == S::Ready {
            self.ready = Some(command);
        }
        Ok(())
    }

    /// A sandbox whose boot failed is reported without its machine, yet the machine stays
    /// attached to the workspace and a delete would conflict for ever. Detach and terminate
    /// this sandbox's own machine first; with none attached this is a no-op.
    async fn release_workspace(
        &self,
        c: &SandboxCommand,
        ws: &p::WorkspaceId,
    ) -> Result<(), WorkerError> {
        let inventory = self.provider.inventory().await?;
        let attached = inventory
            .workspaces
            .iter()
            .find(|w| w.id == *ws && w.sandbox.as_str() == c.sandbox)
            .and_then(|w| w.attached_to.clone());
        let Some(id) = attached else {
            return Ok(());
        };
        if let Some(entry) = inventory.machines.into_iter().find(|m| m.id == id) {
            let machine: p::Machine = entry.into();
            self.provider.detach(&machine, ws).await?;
            self.provider.terminate(&machine).await?;
        }
        Ok(())
    }

    /// A failed workspace or snapshot attempt leaves the volume it named after its token; the
    /// next attempt uses a new token, so nothing would ever reference or delete it. Remove it,
    /// best effort: a failed removal is logged and the attempt's own error is what gets reported.
    /// (ADR-0050, As built: failed attempts remove their volume.)
    async fn discard_attempt_volume(&self, action: Action, c: &SandboxCommand, attempt: u64) {
        if !matches!(action, Action::CreateWorkspace | Action::Snapshot) {
            return;
        }
        let Ok(token) = provider_token(c, transition(action), attempt) else {
            return;
        };
        let outcome = if action == Action::CreateWorkspace {
            match format!("harness-ws-{token}").parse() {
                Ok(id) => self.provider.delete_workspace(&id).await,
                Err(_) => return,
            }
        } else {
            match format!("harness-snap-{token}").parse() {
                Ok(id) => self.provider.delete_snapshot(&id).await,
                Err(_) => return,
            }
        };
        if let Err(e) = outcome {
            tracing::warn!(sandbox=%c.sandbox,attempt,error=%e,"could not remove the volume of a failed attempt");
        }
    }

    async fn recover_snapshot(&self, c: &mut SandboxCommand) -> Result<bool, WorkerError> {
        let (Some(workspace), Some(snapshot)) =
            (c.workspace_ref.as_deref(), c.snapshot_ref.as_deref())
        else {
            return Ok(false);
        };
        let inventory = self.provider.inventory().await?;
        let workspace_entry = inventory
            .workspaces
            .iter()
            .find(|w| w.id.as_str() == workspace && w.sandbox.as_str() == c.sandbox);
        let snapshot_entry = inventory
            .snapshots
            .iter()
            .find(|s| s.id.as_str() == snapshot && s.sandbox.as_str() == c.sandbox && s.complete);
        if workspace_entry.is_none() && snapshot_entry.is_some() {
            // DeleteWorkspace succeeded, but its report did not. Preserve the
            // snapshot, clear the stale source ref durably, then plan again.
            c.workspace_ref = None;
            c.state = if c.desired == D::Running {
                S::Resuming
            } else if c.machine.is_some() {
                S::Suspending
            } else {
                S::SuspendedCold
            };
            self.report(c, Transition::DeleteWorkspace, c.attempt.max(1), None, None)
                .await?;
            return Ok(false);
        }
        Ok(matches!(c.desired, D::Cold | D::Finished)
            && c.machine.is_none()
            && workspace_entry.is_some_and(|w| w.attached_to.is_none())
            && snapshot_entry.is_some_and(|s| s.source.as_str() == workspace))
    }

    async fn perform(
        &mut self,
        action: Action,
        c: &mut SandboxCommand,
        m: &mut Option<p::Machine>,
        dirty: &mut Option<bool>,
        attempt: u64,
    ) -> Result<(), WorkerError> {
        let token = provider_token(c, transition(action), attempt)?;
        match action {
            Action::Claim => {
                *m = Some(
                    self.provider
                        .claim(&p::ClaimRequest {
                            token,
                            sandbox: c.sandbox.parse()?,
                            launch: launch(c)?,
                            zone: None,
                        })
                        .await?,
                );
                c.machine = m.as_ref().map(machine_info);
                if let Some(info) = c.machine.as_mut() {
                    info.started_at = Some(self.times.vm_started.into());
                }
                if c.state == S::Claiming {
                    c.state = S::Attaching;
                }
            }
            Action::CreateWorkspace => {
                let ws = self
                    .provider
                    .create_workspace(&p::WorkspaceRequest {
                        token,
                        sandbox: c.sandbox.parse()?,
                        size_gb: 60,
                        zone: m.as_ref().map_or_else(p::Zone::local, |m| m.zone.clone()),
                        launch: launch(c)?,
                        from: c.snapshot_ref.as_deref().map(str::parse).transpose()?,
                    })
                    .await?;
                c.workspace_ref = Some(ws.id.to_string());
                c.state = if c.state == S::Resuming {
                    S::Resuming
                } else {
                    S::Attaching
                };
            }
            Action::Attach => {
                let machine = required_machine(m)?;
                let ws = workspace(c)?;
                let attached = self.provider.attach(machine, &ws).await?;
                *m = Some(attached);
                let started_at = c.machine.as_ref().and_then(|info| info.started_at);
                c.machine = m.as_ref().map(machine_info);
                if let Some(info) = c.machine.as_mut() {
                    info.started_at = started_at;
                }
                self.times.attached = self.clock.now();
                c.state = S::Booting;
                // The report is durably booting before bring-up, so a restart retries
                // certificate installation and relay connection without a new claim.
            }
            Action::BringUp => {
                let machine = required_machine(m)?;
                let source = match (
                    self.options.tunnel_ca.as_deref(),
                    self.options.tunnel_from_core,
                ) {
                    (Some(ca), _) => tunnel::TunnelSource::Local(ca),
                    (None, true) => tunnel::TunnelSource::Core(&self.core),
                    (None, false) => tunnel::TunnelSource::None,
                };
                tunnel::install(self.provider.as_ref(), machine, source, self.clock.now()).await?;
                if planner::transport_for(&self.provider.capabilities()) == GuestTransport::DialOut
                    && let Some(dial_out) = &self.dial_out
                {
                    tunnel::install_relay_endpoint(
                        self.provider.as_ref(),
                        machine,
                        &dial_out.endpoint,
                    )
                    .await?;
                }
                self.relay = None;
                let (session, binding, capabilities) =
                    self.open_bound(c, machine, Duration::from_secs(60)).await?;
                // What the guest announced goes to the core with the ready report: a thread
                // with library skills starts only on a guest that says `skills_v1`.
                // This control plane also forwards `refresh_credentials` unchanged: it (and `set_model`, plan mode) appends
                // its own markers (once each, after the guest's list) so the core sends the command
                // only through a control plane that can carry it.
                if let Some(info) = c.machine.as_mut() {
                    info.capabilities = capabilities;
                    for marker in [
                        wrapt_threads_api::internal::CAPABILITY_RELAY_REFRESH_CREDENTIALS_V1,
                        wrapt_threads_api::internal::CAPABILITY_RELAY_MODEL_CONTROLS_V1,
                        wrapt_threads_api::internal::CAPABILITY_RELAY_PLAN_MODE_V1,
                        // It decodes the API-key seat types of OpenCode threads (OS5c-1).
                        wrapt_threads_api::internal::CAPABILITY_RELAY_OPENCODE_V1,
                    ] {
                        if !info.capabilities.iter().any(|c| c == marker) {
                            info.capabilities.push(marker.to_owned());
                        }
                    }
                }
                let steps = StepReport {
                    epoch: self.core.epoch(),
                    generation: c.generation,
                    steps: [
                        (step_keys::START_VM, self.times.vm_started),
                        (step_keys::ATTACH_WORKSPACE, self.times.attach_started),
                    ]
                    .into_iter()
                    .map(|(key, started)| StepItem {
                        key: key.into(),
                        state: StepState::Done,
                        started_at: Some(started.into()),
                        finished_at: Some(self.times.attached.into()),
                        detail: None,
                    })
                    .collect(),
                };
                self.steps(&c.sandbox, &steps).await?;
                let transition = if c.state == S::Ready {
                    Transition::Observe
                } else {
                    Transition::Attach
                };
                c.state = S::Ready;
                self.report(c, transition, attempt, None, None).await?;
                self.set_relay(c, session, Some(binding));
            }
            Action::Shutdown => {
                if let Some(machine) = m.as_ref() {
                    *dirty = Some(
                        self.shutdown(c, machine, Duration::from_secs(60))
                            .await
                            .dirty,
                    );
                } else {
                    *dirty = Some(true);
                }
            }
            Action::Detach => {
                if let Some(machine) = m.as_ref() {
                    self.provider.detach(machine, &workspace(c)?).await?;
                }
                c.state = S::Suspending;
            }
            Action::Terminate => {
                self.relay = None;
                if let Some(machine) = m.as_ref() {
                    self.provider.terminate(machine).await?;
                }
                *m = None;
                c.machine = None;
                c.state = if c.desired == D::Running {
                    // The end of a suspend that a resume overtook. The core takes a suspended
                    // state for the end of the resume.
                    S::Resuming
                } else {
                    planner::resting_state(c.workspace_ref.is_some(), c.snapshot_ref.is_some())
                };
            }
            Action::Snapshot => {
                let snap = self.provider.snapshot(&workspace(c)?, &token).await?;
                c.snapshot_ref = Some(snap.to_string());
            }
            Action::DeleteWorkspace => {
                let ws = workspace(c)?;
                self.release_workspace(c, &ws).await?;
                self.provider.delete_workspace(&ws).await?;
                c.workspace_ref = None;
                c.state = planner::resting_state(false, c.snapshot_ref.is_some());
            }
            Action::DeleteSnapshot => {
                // Reporting a suspended state while desired is running would
                // legitimately make AG6a cancel the resume. Report its progress.
                if c.desired == D::Running && c.state != S::Ready && c.state != S::Booting {
                    c.state = S::Resuming;
                }
                if let Some(s) = c.snapshot_ref.as_deref() {
                    self.provider.delete_snapshot(&s.parse()?).await?;
                }
                c.snapshot_ref = None;
            }
            Action::Observe => {
                c.state = match c.desired {
                    D::Running => S::Ready,
                    D::Finished | D::Purged => S::Terminated,
                    _ => {
                        planner::resting_state(c.workspace_ref.is_some(), c.snapshot_ref.is_some())
                    }
                };
            }
        }
        Ok(())
    }

    /// The machine `info` names, as the provider's inventory shows it.
    async fn entry(
        &self,
        c: &SandboxCommand,
        info: &MachineInfo,
    ) -> Result<Option<p::MachineEntry>, WorkerError> {
        let inventory = self.provider.inventory().await?;
        Ok(inventory
            .machines
            .into_iter()
            .find(|m| m.id.as_str() == info.id && m.sandbox.as_str() == c.sandbox))
    }

    /// The machine `info` names, and whether it runs.
    async fn machine(
        &self,
        c: &SandboxCommand,
        info: &MachineInfo,
    ) -> Result<(p::Machine, bool), WorkerError> {
        if let Some(entry) = self.entry(c, info).await? {
            let running = entry.running;
            return Ok((entry.into(), running));
        }
        // A terminate or detach of an absent named machine is idempotent. Rebuild
        // only its metadata, never substitute a different inventory entry.
        let machine = p::Machine {
            id: info.id.parse()?,
            sandbox: c.sandbox.parse()?,
            zone: info.zone.as_deref().unwrap_or("local").parse()?,
            launch: launch(c)?,
            limits: info.limits.as_ref().map_or(
                p::Limits {
                    cpus: 4,
                    memory_mib: 6144,
                },
                |l| p::Limits {
                    cpus: l.cpus,
                    memory_mib: l.memory_mib,
                },
            ),
            image: p::ImageRef {
                reference: info.image.clone().unwrap_or_default(),
                id: String::new(),
            },
            address: info.address,
        };
        Ok((machine, false))
    }
    async fn report(
        &self,
        c: &SandboxCommand,
        transition: Transition,
        attempt: u64,
        dirty: Option<bool>,
        error: Option<ReportError>,
    ) -> Result<(), WorkerError> {
        // OS4d prohibition 7: a runner that has an OS user to name (the host runner) sends it
        // with `ready`, where the core audits the start; the core refuses a host `ready` without.
        let runner_user = if c.state == S::Ready && error.is_none() {
            self.context
                .as_ref()
                .and_then(|context| context.runner_user(c.sandbox.as_str()))
        } else {
            None
        };
        let report = StateReport {
            epoch: self.core.epoch(),
            runner_user,
            generation: c.generation,
            transition,
            attempt,
            state: c.state,
            machine: c.machine.clone(),
            workspace_ref: c.workspace_ref.clone(),
            snapshot_ref: c.snapshot_ref.clone(),
            dirty,
            error,
            unsupported: self
                .unsupported
                .filter(|_| c.desired == D::Cold && c.state == S::SuspendedHot),
        };
        self.deliver(c, &report, true).await
    }
    /// `fenced`: an acknowledgement that moved the generation or desired state on means
    /// the command is stale. An unrequested suspend moves both by design.
    async fn deliver(
        &self,
        c: &SandboxCommand,
        report: &StateReport,
        fenced: bool,
    ) -> Result<(), WorkerError> {
        let mut failures = 0;
        loop {
            match self.core.report_state(&c.sandbox, report).await {
                Ok(ack)
                    if fenced && (ack.generation != c.generation || ack.desired != c.desired) =>
                {
                    return Err(CoreError::StaleGeneration.into());
                }
                Ok(_) => return Ok(()),
                Err(CoreError::Replayed { .. }) if !fenced => return Ok(()),
                Err(CoreError::Replayed { .. }) => match self.core.sandbox(&c.sandbox).await {
                    Ok(current)
                        if current.generation != c.generation || current.desired != c.desired =>
                    {
                        return Err(CoreError::StaleGeneration.into());
                    }
                    Ok(_) => return Ok(()),
                    Err(e) if e.retryable() => {
                        failures += 1;
                        self.retry_pause(failures, &c.sandbox, "a state report")
                            .await?;
                    }
                    Err(e) => return Err(e.into()),
                },
                Err(e) if e.retryable() => {
                    failures += 1;
                    self.retry_pause(failures, &c.sandbox, "a state report")
                        .await?;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    /// The pause before a report is retried. A report is always attempted once; after the stop a
    /// retryable failure is not retried and the sleep wakes on the stop, so the control plane's
    /// join never waits on a core that cannot answer. A provider call is never cut by this: it
    /// finished before any report. The next owner reconciles from the inventory, as after a crash.
    async fn retry_pause(
        &self,
        failures: u32,
        sandbox: &str,
        what: &str,
    ) -> Result<(), WorkerError> {
        let mut stop = self.stop.clone();
        if !*stop.borrow() {
            tokio::select! {
                () = sleep(backoff(failures)) => return Ok(()),
                _ = stop.changed() => {}
            }
        }
        if *stop.borrow() {
            tracing::warn!(sandbox=%sandbox, "stopping before {what} was delivered; the next owner reconciles");
            return Err(WorkerError::Stopping);
        }
        sleep(backoff(failures)).await;
        Ok(())
    }
    async fn steps(&self, sandbox: &str, report: &StepReport) -> Result<(), WorkerError> {
        let mut failures = 0;
        loop {
            match self.core.report_steps(sandbox, report).await {
                Ok(_) | Err(CoreError::Replayed { .. }) => return Ok(()),
                Err(e) if e.retryable() => {
                    failures += 1;
                    self.retry_pause(failures, sandbox, "a step report").await?;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    async fn nap(&mut self, delay: Duration) -> Result<(), WorkerError> {
        self.check_stop()?;
        tokio::select! {()=sleep(delay)=>Ok(()),r=self.stop.changed()=>{if r.is_ok(){self.check_stop()}else{sleep(delay).await;Ok(())}}}
    }
    fn set_relay(
        &mut self,
        c: &SandboxCommand,
        session: GuestSession,
        binding: Option<serde_json::Value>,
    ) {
        self.relay = Some(RelayHandle::spawn(
            Arc::clone(&self.bridge),
            c.sandbox.clone(),
            c.generation,
            self.core.clone(),
            session,
            self.options.repo_url_template.clone(),
            binding,
        ));
        self.reconnect_attempt = 0;
    }
    /// The transport the runner declares: exec (the control plane opens the relay) or dial-out
    /// (the guest dials in).
    fn transport(&self) -> GuestTransport {
        planner::transport_for(&self.provider.capabilities())
    }
    async fn open_bound(
        &self,
        c: &SandboxCommand,
        machine: &p::Machine,
        budget: Duration,
    ) -> Result<(GuestSession, serde_json::Value, Vec<String>), WorkerError> {
        let deadline = Instant::now() + budget;
        let dial_out = self.transport() == GuestTransport::DialOut;
        let mut failures = 0;
        let mut last_error = None;
        loop {
            // The stop ends the wait for the guest's hello: only the open and the first line are
            // cut (dropping the open closes the guest session); the provider calls of the
            // bring-up have returned before this starts.
            let hello = tokio::select! {
                biased;
                () = self.stopped() => return Err(WorkerError::Stopping),
                hello = timeout_at(deadline, self.open_hello(machine)) => hello,
            };
            match hello {
                Ok(Ok((session, capabilities))) => {
                    let binding = self.binding(c).await?;
                    let repo_urls = bridge::repo_urls(&binding, &self.options.repo_url_template);
                    let push = async {
                        bridge::send(
                            &session,
                            &ToGuest::HelloAck {
                                generation: c.generation,
                            },
                        )
                        .await?;
                        bridge::send(
                            &session,
                            &ToGuest::Binding {
                                binding: &binding,
                                repo_urls,
                            },
                        )
                        .await
                    };
                    if matches!(timeout_at(deadline, push).await, Ok(Ok(()))) {
                        return Ok((session, binding, capabilities));
                    }
                }
                // A dial-out guest may arrive at any time before the deadline: keep retrying,
                // keep the typed error of the last attempt and never swallow a non-retryable one.
                Ok(Err(error)) if dial_out => {
                    if !error.is_retryable() {
                        return Err(error.into());
                    }
                    last_error = Some(error);
                }
                Ok(Err(_)) | Err(_) => {}
            }
            if Instant::now() >= deadline {
                return Err(if dial_out {
                    last_error.unwrap_or_else(|| {
                        SandboxError::Timeout("no dial-out guest attached".into())
                    })
                } else {
                    SandboxError::Boot {
                        failed_units: vec!["threadd hello".into()],
                    }
                }
                .into());
            }
            failures += 1;
            let delay = if dial_out {
                backoff(failures).min(Duration::from_secs(5))
            } else {
                backoff(failures)
            };
            tokio::select! {
                biased;
                () = self.stopped() => return Err(WorkerError::Stopping),
                () = sleep(delay.min(deadline.saturating_duration_since(Instant::now()))) => {}
            }
        }
    }
    /// Resolves when the control plane is stopping, and never when it is not: a worker whose
    /// stop sender is gone (`Worker::new` drops it) is not being stopped.
    async fn stopped(&self) {
        let mut stop = self.stop.clone();
        loop {
            if *stop.borrow_and_update() {
                return;
            }
            if stop.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }
    /// The first `hello` of the guest: its session and the capabilities it announced.
    async fn open_hello(
        &self,
        machine: &p::Machine,
    ) -> Result<(GuestSession, Vec<String>), SandboxError> {
        let mut session = match self.transport() {
            GuestTransport::Exec => self.link.open(machine).await?,
            GuestTransport::DialOut => match &self.dial_out {
                Some(dial_out) => dial_out.link.open(machine).await?,
                None => return Err(SandboxError::Unsupported("dial-out relay not configured")),
            },
        };
        loop {
            let line = session
                .rx
                .recv()
                .await
                .ok_or_else(|| SandboxError::Backend("relay closed before hello".into()))?;
            if let Ok(FromGuest::Hello { capabilities, .. }) =
                serde_json::from_str::<FromGuest>(&line)
            {
                return Ok((session, capabilities));
            }
        }
    }
    async fn binding(&self, c: &SandboxCommand) -> Result<serde_json::Value, WorkerError> {
        let mut failures = 0;
        loop {
            match self.core.raw_binding(&c.sandbox).await {
                Ok(b) => {
                    if bridge::binding_generation(&b)? != c.generation {
                        return Err(CoreError::StaleGeneration.into());
                    }
                    return Ok(b);
                }
                Err(e) if e.retryable() => {
                    failures += 1;
                    self.retry_pause(failures, &c.sandbox, "a binding fetch")
                        .await?;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    async fn shutdown(
        &mut self,
        c: &SandboxCommand,
        machine: &p::Machine,
        budget: Duration,
    ) -> Stopped {
        let deadline = Instant::now() + budget;
        // A restart during suspend reopens the relay before detaching (M5).
        if self.relay.as_ref().is_none_or(|r| r.task.is_finished()) {
            self.relay = None;
            if let Ok(Ok((session, binding, _))) =
                timeout_at(deadline, self.open_bound(c, machine, budget)).await
            {
                self.set_relay(c, session, Some(binding));
            }
        }
        let result = async {
            let relay = self.relay.as_mut()?;
            relay.shutdown.send_replace(Some(ShutdownRequest {
                generation: c.generation,
                deadline_ms: u64::try_from(
                    deadline
                        .saturating_duration_since(Instant::now())
                        .as_millis(),
                )
                .unwrap_or(u64::MAX),
            }));
            loop {
                if let Some(stopped) = *relay.stopped.borrow_and_update() {
                    return Some(stopped);
                }
                if relay.stopped.changed().await.is_err() {
                    return None;
                }
            }
        };
        let stopped = timeout_at(deadline, result)
            .await
            .ok()
            .flatten()
            .unwrap_or(Stopped {
                dirty: true,
                write_back_confirmed: false,
            });
        if !stopped.write_back_confirmed {
            tracing::warn!(sandbox=%c.sandbox,"sandbox shutdown did not confirm credential write-back");
        }
        if let Err(error) = self.report_fatals(Some(c)).await {
            tracing::warn!(%error,"sandbox fatal report failed during shutdown");
        }
        self.relay = None;
        stopped
    }

    /// Serialized inventory observation (M5). Never deletes a volume or snapshot.
    pub async fn observe(&mut self, entry: p::MachineEntry) -> Result<(), WorkerError> {
        self.check_stop()?;
        let view = match self.core.sandbox(entry.sandbox.as_str()).await {
            Ok(c) => Some(c),
            Err(CoreError::NotFound) => None,
            Err(e) => return Err(e.into()),
        };
        if let (Some(c), Some(mine)) = (view.as_ref(), self.profile.as_deref())
            && c.runner.as_deref().is_some_and(|runner| runner != mine)
        {
            // Another profile owns this sandbox; its machines are not an orphan of ours.
            tracing::warn!(sandbox=%c.sandbox,profile=mine,"inventory entry belongs to another runner profile; leaving it");
            return Ok(());
        }
        if let Some(c) = view.as_ref() {
            if !planner::converged(c) {
                return Ok(());
            }
            if !entry.running
                && c.desired == D::Running
                && c.state == S::Ready
                && c.machine
                    .as_ref()
                    .is_some_and(|m| m.id == entry.id.as_str())
            {
                return self.stopped_unrequested(c.clone(), entry).await;
            }
            if c.desired == D::Running
                && c.state == S::Ready
                && c.machine
                    .as_ref()
                    .is_some_and(|m| m.id == entry.id.as_str())
            {
                if self.relay.as_ref().is_none_or(|r| r.task.is_finished()) {
                    let permit = Arc::clone(&self.permits)
                        .acquire_owned()
                        .await
                        .map_err(|_| WorkerError::Stopping)?;
                    let (session, binding, _) = self
                        .open_bound(c, &entry.into(), Duration::from_secs(60))
                        .await?;
                    self.set_relay(c, session, Some(binding));
                    self.ready = Some(c.clone());
                    drop(permit);
                } else if self
                    .ready
                    .as_ref()
                    .is_none_or(|ready| ready.generation != c.generation)
                {
                    let binding = self.binding(c).await?;
                    if let Some(relay) = &self.relay {
                        relay.bindings.send_replace(Some(binding));
                    }
                    self.ready = Some(c.clone());
                    self.current_transition = (Transition::Observe, c.attempt.max(1));
                }
                return Ok(());
            }
            // Any other state that still names this machine is left to a command
            // rather than confusing state with machine identity.
            if c.machine
                .as_ref()
                .is_some_and(|m| m.id == entry.id.as_str())
            {
                return Ok(());
            }
        }
        let permit = Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .map_err(|_| WorkerError::Stopping)?;
        self.check_stop()?;
        let workspace = entry.attached_workspace.clone();
        let machine: p::Machine = entry.into();
        let mut orphan = view.clone().unwrap_or_else(|| orphan_command(&machine));
        // The host runner refuses an operation that has no current command (fail closed); the
        // reaping of an orphan is guarded by the same context as every transition.
        if let Some(context) = &self.context {
            context.prepare(&orphan);
        }
        let saved_relay = self.relay.take();
        // This may be a second, orphaned machine of the same sandbox. Never send
        // its shutdown through the core's live machine's relay.
        let deadline = Instant::now() + Duration::from_secs(30);
        if let Ok(Ok((session, _))) = timeout_at(deadline, self.open_hello(&machine)).await {
            let _ = bridge::send(
                &session,
                &ToGuest::HelloAck {
                    generation: orphan.generation,
                },
            )
            .await;
            self.set_relay(&orphan, session, None);
        }
        self.shutdown(
            &orphan,
            &machine,
            deadline.saturating_duration_since(Instant::now()),
        )
        .await;
        self.relay = saved_relay;
        if let Some(ws) = workspace {
            self.provider.detach(&machine, &ws).await?;
        }
        self.provider.terminate(&machine).await?;
        tracing::warn!(sandbox=%machine.sandbox,machine=%machine.id,"reaped orphan sandbox machine");
        if view.is_some() {
            // The observed orphan does not replace the core's named machine.
            orphan.machine = view.as_ref().and_then(|c| c.machine.clone());
            self.report(
                &orphan,
                Transition::Observe,
                orphan.attempt.max(1),
                None,
                None,
            )
            .await?;
        }
        drop(permit);
        Ok(())
    }
    /// The machine the core names as ready stopped without a command: an eviction, a crash
    /// or a lost node. Release it exactly like a suspend and report `suspended_hot` (ADR-0050
    /// amendment: an eviction is a suspend). The core then makes the desired state
    /// `suspended`, and a resume claims a new machine on the same workspace.
    async fn stopped_unrequested(
        &mut self,
        mut c: SandboxCommand,
        entry: p::MachineEntry,
    ) -> Result<(), WorkerError> {
        let permit = Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .map_err(|_| WorkerError::Stopping)?;
        self.check_stop()?;
        self.relay = None;
        self.ready = None;
        let attached = entry
            .attached_workspace
            .clone()
            .or_else(|| workspace(&c).ok());
        let machine: p::Machine = entry.into();
        if let Some(ws) = attached {
            self.provider.detach(&machine, &ws).await?;
        }
        self.provider.terminate(&machine).await?;
        tracing::warn!(sandbox=%machine.sandbox,machine=%machine.id,"sandbox machine stopped without a command; reporting it suspended");
        c.machine = None;
        c.state = planner::resting_state(c.workspace_ref.is_some(), c.snapshot_ref.is_some());
        // No shutdown handshake ran, so nothing confirms the workspace is clean.
        self.deliver(
            &c,
            &StateReport {
                epoch: self.core.epoch(),
                runner_user: None,
                generation: c.generation,
                transition: Transition::Observe,
                attempt: c.attempt.max(1),
                state: c.state,
                machine: None,
                workspace_ref: c.workspace_ref.clone(),
                snapshot_ref: c.snapshot_ref.clone(),
                dirty: Some(true),
                error: None,
                unsupported: None,
            },
            false,
        )
        .await?;
        drop(permit);
        Ok(())
    }
    /// Reopens a relay that ended; clears the machine away if it ended with it.
    pub async fn maintain_relay(&mut self) -> Result<(), WorkerError> {
        match self.reconnect().await? {
            Some(dead) => self.observe(dead).await,
            None => Ok(()),
        }
    }
    /// Called by the worker event loop, never by the inventory scanner. It has no provider side
    /// effects, so the loop may abandon it at any time. A machine that does not run any more is
    /// returned: clearing it away must not be abandoned half way.
    async fn reconnect(&mut self) -> Result<Option<p::MachineEntry>, WorkerError> {
        self.report_fatals(None).await?;
        if self.relay.as_ref().is_some_and(|r| !r.task.is_finished()) {
            return Ok(None);
        }
        let Some(c) = self.ready.clone() else {
            return Ok(None);
        };
        self.relay = None;
        // Check the current desired state before reopening; a pending suspend owns it.
        let current = self.core.sandbox(&c.sandbox).await?;
        if current.desired != D::Running || current.state != S::Ready {
            self.ready = None;
            return Ok(None);
        }
        if current.generation != c.generation {
            self.current_transition = (Transition::Observe, current.attempt.max(1));
        }
        self.ready = Some(current.clone());
        let Some(info) = current.machine.clone() else {
            return Ok(None);
        };
        // The relay ends with the machine: say so now, not at the next inventory scan.
        if let Some(entry) = self.entry(&current, &info).await?
            && !entry.running
        {
            return Ok(Some(entry));
        }
        self.reconnect_attempt += 1;
        self.nap(backoff(self.reconnect_attempt)).await?;
        let (machine, _) = self.machine(&current, &info).await?;
        let permit = Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .map_err(|_| WorkerError::Stopping)?;
        self.check_stop()?;
        let (session, binding, _) = self
            .open_bound(&current, &machine, Duration::from_secs(60))
            .await?;
        self.set_relay(&current, session, Some(binding));
        drop(permit);
        Ok(None)
    }

    async fn report_fatals(&mut self, active: Option<&SandboxCommand>) -> Result<(), WorkerError> {
        if let Some(relay) = self.relay.as_mut() {
            while let Ok(error) = relay.fatal.try_recv() {
                self.pending_fatals.push_back(error);
            }
        }
        // Retain each notification until its state report is acknowledged or
        // fenced out. In particular, a failed sandbox refetch must not lose it.
        while let Some(fatal) = self.pending_fatals.front().cloned() {
            if self
                .reported_fatals
                .contains(&(fatal.generation, fatal.error.class))
            {
                let _ = self.pending_fatals.pop_front();
                continue;
            }
            let Some(mut command) = active.cloned().or_else(|| self.ready.clone()) else {
                return Ok(());
            };
            if command.generation != fatal.generation {
                command = match self.core.sandbox(&command.sandbox).await {
                    Ok(current) => current,
                    Err(CoreError::NotFound) => {
                        let _ = self.pending_fatals.pop_front();
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                };
                if command.generation != fatal.generation {
                    let _ = self.pending_fatals.pop_front();
                    continue;
                }
                self.current_transition = (Transition::Observe, command.attempt.max(1));
                self.ready = Some(command.clone());
            }
            command.state = S::Failed;
            match self
                .report(
                    &command,
                    self.current_transition.0,
                    self.current_transition.1,
                    None,
                    Some(fatal.error.clone()),
                )
                .await
            {
                Ok(())
                | Err(WorkerError::Core(
                    CoreError::StaleGeneration | CoreError::StaleEpoch | CoreError::NotFound,
                )) => {}
                Err(error) => return Err(error),
            }
            self.reported_fatals
                .push((fatal.generation, fatal.error.class));
            self.halted_generation = Some(fatal.generation);
            let _ = self.pending_fatals.pop_front();
        }
        Ok(())
    }
}

pub fn backoff(failures: u32) -> Duration {
    Duration::from_secs(2_u64.saturating_pow(failures.min(6)).min(60))
}
fn transition(a: Action) -> Transition {
    match a {
        Action::Claim => Transition::Claim,
        Action::CreateWorkspace => Transition::CreateWorkspace,
        Action::Attach | Action::BringUp => Transition::Attach,
        Action::Shutdown | Action::Detach => Transition::Detach,
        Action::Terminate => Transition::Terminate,
        Action::Snapshot => Transition::Snapshot,
        Action::DeleteWorkspace => Transition::DeleteWorkspace,
        Action::DeleteSnapshot => Transition::DeleteSnapshot,
        Action::Observe => Transition::Observe,
    }
}
fn provider_token(
    c: &SandboxCommand,
    t: Transition,
    attempt: u64,
) -> Result<p::ClientToken, SandboxError> {
    api::ClientToken::for_transition(&c.sandbox, c.generation, t, attempt)
        .map_err(|_| SandboxError::InvalidRequest("invalid transition token".into()))?
        .as_str()
        .parse()
}
fn launch(c: &SandboxCommand) -> Result<p::LaunchSettings, SandboxError> {
    Ok(p::LaunchSettings {
        size: c.size.as_str().parse()?,
        channel: match c.image_channel {
            wrapt_threads_api::ImageChannel::Stable => p::ImageChannel::Stable,
            wrapt_threads_api::ImageChannel::Canary => p::ImageChannel::Canary,
        },
        thread: Some(c.thread.parse()?),
    })
}
fn workspace(c: &SandboxCommand) -> Result<p::WorkspaceId, SandboxError> {
    c.workspace_ref
        .as_deref()
        .ok_or_else(|| SandboxError::InvalidRequest("missing workspace reference".into()))?
        .parse()
}
fn required_machine(m: &Option<p::Machine>) -> Result<&p::Machine, SandboxError> {
    m.as_ref()
        .ok_or_else(|| SandboxError::InvalidRequest("missing machine reference".into()))
}
pub fn machine_info(m: &p::Machine) -> MachineInfo {
    MachineInfo {
        id: m.id.to_string(),
        address: m.address,
        image: Some(m.image.reference.clone()),
        limits: Some(MachineLimits {
            cpus: m.limits.cpus,
            memory_mib: m.limits.memory_mib,
        }),
        zone: Some(m.zone.to_string()),
        started_at: None,
        wrapt: None,
        capabilities: Vec::new(),
    }
}
pub fn classify(e: &SandboxError) -> ReportError {
    // The host runner's policy refusals (OS4d) carry a stable code and a plain sentence with no
    // content in it; the failed card shows them so the owner knows what to change.
    if let SandboxError::InvalidRequest(m) | SandboxError::Conflict(m) = e
        && let Some(reason) = m.strip_prefix(crate::host::REFUSED_PREFIX)
    {
        // A start branch no repository has (TC3): the repository step failed, as in threadd.
        if let Some(text) = reason.strip_prefix(crate::host::START_BRANCH_MISSING) {
            return ReportError {
                class: ReportErrorClass::RepoAccess,
                retryable: false,
                detail: text.trim_start_matches(':').trim().to_owned(),
            };
        }
        return ReportError {
            class: ReportErrorClass::Provider,
            retryable: false,
            detail: reason.trim().to_owned(),
        };
    }
    let (class, detail) = match e {
        SandboxError::CapacityExhausted { .. } => {
            (ReportErrorClass::Capacity, "sandbox capacity exhausted")
        }
        SandboxError::ImageMissing(_)
        | SandboxError::Boot { .. }
        | SandboxError::NotThreadsVm(_)
        | SandboxError::PlaneUnavailable(_) => (ReportErrorClass::Boot, "sandbox could not boot"),
        SandboxError::Timeout(_) => (ReportErrorClass::Timeout, "sandbox operation timed out"),
        _ => (
            ReportErrorClass::Provider,
            "sandbox provider operation failed",
        ),
    };
    ReportError {
        class,
        retryable: e.is_retryable(),
        detail: detail.into(),
    }
}
fn orphan_command(m: &p::Machine) -> SandboxCommand {
    SandboxCommand {
        runner: None,
        instance_members: None,
        sandbox: m.sandbox.to_string(),
        thread: m
            .launch
            .thread
            .as_ref()
            .map_or_else(|| "TH-1".into(), ToString::to_string),
        generation: 1,
        desired: D::Suspended,
        state: S::Ready,
        attempt: 1,
        size: match m.launch.size {
            p::Size::TwoX8 => wrapt_threads_api::SandboxSize::S2x8,
            p::Size::FourX16 => wrapt_threads_api::SandboxSize::S4x16,
            p::Size::EightX32 => wrapt_threads_api::SandboxSize::S8x32,
            p::Size::SixteenX64 => wrapt_threads_api::SandboxSize::S16x64,
        },
        image_channel: wrapt_threads_api::ImageChannel::Stable,
        workspace_ref: None,
        snapshot_ref: None,
        machine: Some(machine_info(m)),
        repos: vec![],
        binding: None,
    }
}

impl Worker {
    pub(crate) async fn run(
        mut self,
        mut commands: watch::Receiver<Option<SandboxCommand>>,
        mut observations: tokio::sync::mpsc::UnboundedReceiver<p::MachineEntry>,
    ) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut pending: Option<SandboxCommand> = None;
        loop {
            if *self.stop.borrow() {
                break;
            }
            if let Some(command) = pending.take() {
                // A command queued while busy can describe an intermediate state
                // that this worker already passed. Read the current core view.
                let result = match self.core.sandbox(&command.sandbox).await {
                    Ok(current) => self.converge(current).await,
                    Err(e) => Err(e.into()),
                };
                if let Err(error) = result {
                    let retry = matches!(&error,WorkerError::Core(e) if e.retryable())
                        || matches!(&error,WorkerError::Provider(e) if e.is_retryable());
                    tracing::warn!(sandbox=%command.sandbox,%error,"sandbox command ended");
                    if retry {
                        pending = Some(command);
                        if self.nap(Duration::from_secs(2)).await.is_err() {
                            break;
                        }
                    }
                }
                continue;
            }
            tokio::select! {biased;
                _=self.stop.changed()=>break,
                changed=commands.changed()=>{if changed.is_err(){break;}pending=commands.borrow_and_update().clone();}
                entry=observations.recv()=>{
                    let Some(entry)=entry else{break;};
                    if let Err(error)=self.observe(entry).await {tracing::warn!(%error,"sandbox observation failed");}
                }
                _=tick.tick()=>{
                    // A reconnect has no provider side effects, and can be abandoned
                    // immediately for a newer command or process shutdown.
                    let mut stopping=self.stop.clone();
                    let dead=tokio::select! {biased;
                        _=stopping.changed()=>break,
                        changed=commands.changed()=>{if changed.is_err(){break;}pending=commands.borrow_and_update().clone();None}
                        result=self.reconnect()=>match result {
                            Ok(dead)=>dead,
                            Err(error)=>{tracing::warn!(%error,"sandbox relay reconnect failed");None}
                        },
                    };
                    if let Some(entry)=dead
                        && let Err(error)=self.observe(entry).await
                    {
                        tracing::warn!(%error,"clearing away a dead sandbox machine failed");
                    }
                }
            }
        }
    }
}

struct ProvisioningTimes {
    vm_started: jiff::Timestamp,
    attach_started: jiff::Timestamp,
    attached: jiff::Timestamp,
}
impl ProvisioningTimes {
    fn new(now: jiff::Timestamp) -> Self {
        Self {
            vm_started: now,
            attach_started: now,
            attached: now,
        }
    }
}
