//! Pure desired-state planning. No provider, HTTP or clock access belongs here.
use wrapt_runner_api::provider::{Capabilities, ConsoleKind, GuestTransport, Persistence};
use wrapt_threads_api::{
    SandboxDesiredState as D, SandboxState as S,
    internal::{SandboxCommand, UnsupportedFeature},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Claim,
    CreateWorkspace,
    Attach,
    BringUp,
    Shutdown,
    Detach,
    Terminate,
    Snapshot,
    DeleteWorkspace,
    DeleteSnapshot,
    Observe,
}
/// A product feature the runner lacks, with the plan still carried out (ADR-0117 section 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Degraded {
    /// `console: none`: the console tab is hidden; the plan and the chat relay are untouched.
    NoConsole,
    /// `snapshots: false`: `cold` is not offered; the sandbox stays suspended hot.
    ColdNotOffered,
    /// `snapshots: false`: finishing keeps the workspace until the retention purge.
    RetainedWorkspace,
}

/// A lifecycle step the runner cannot do at all; the plan is empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// `persistence: none`: nothing outlives the machine, so there is no suspend or resume.
    Persistence,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub actions: Vec<Action>,
    pub final_state: Option<S>,
    /// Notes about missing features the plan works around.
    pub degraded: Vec<Degraded>,
    /// Set when the plan is a typed refusal (no actions, no final state).
    pub unsupported: Option<Unsupported>,
    /// Who opens the guest relay: the control plane (`exec`, the default) or the guest (`dial-out`).
    pub transport: GuestTransport,
}

/// The guest transport a runner declares (ADR-0117 section 1, OS4c).
pub fn transport_for(caps: &Capabilities) -> GuestTransport {
    caps.guest_transport
}

impl Plan {
    /// The reason the worker puts on its state reports, if any.
    pub fn report_unsupported(&self) -> Option<UnsupportedFeature> {
        self.degraded
            .contains(&Degraded::ColdNotOffered)
            .then_some(UnsupportedFeature::Snapshots)
    }
}

pub fn resting_state(workspace: bool, snapshot: bool) -> S {
    if workspace {
        S::SuspendedHot
    } else if snapshot {
        S::SuspendedCold
    } else {
        S::Terminated
    }
}

/// Whether an inventory observation may act independently of the command flow.
/// Running/ready may still need a binding for a new generation: re-adoption is safe.
pub fn converged(c: &SandboxCommand) -> bool {
    match c.desired {
        D::Running => c.state == S::Ready,
        D::Suspended => matches!(c.state, S::SuspendedHot | S::SuspendedCold | S::Terminated),
        D::Cold => matches!(c.state, S::SuspendedCold | S::Terminated),
        D::Finished => c.state == S::Terminated,
        D::Purged => {
            c.state == S::Terminated && c.workspace_ref.is_none() && c.snapshot_ref.is_none()
        }
    }
}

/// DTO enums reject unknown wire states before planning. Inconsistent or stale
/// observations deliberately yield no actions; the caller logs that decision.
pub fn plan(c: &SandboxCommand) -> Plan {
    plan_for(c, &Capabilities::default())
}

/// [`plan`] for a runner with the given capabilities: missing features degrade the plan with a
/// typed note, or refuse the lifecycle step with a typed reason.
pub fn plan_for(c: &SandboxCommand, caps: &Capabilities) -> Plan {
    use Action::*;
    let machine = c.machine.is_some();
    let workspace = c.workspace_ref.is_some();
    let snapshot = c.snapshot_ref.is_some();
    // Reopen: a finished sandbox keeps its workspace, so `running` on `terminated` is a plan
    // when a workspace exists (and only then).
    let reopen = c.state == S::Terminated && workspace;
    if c.generation == 0
        || (c.desired == D::Running
            && ((c.state == S::Ready && !machine) || (c.state == S::Terminated && !reopen)))
    {
        return Plan {
            transport: transport_for(caps),
            ..Plan::default()
        };
    }
    if caps.persistence == Persistence::None
        && (matches!(c.desired, D::Suspended | D::Cold)
            || (c.desired == D::Running
                && matches!(c.state, S::Suspending | S::SuspendedHot | S::SuspendedCold)))
    {
        return Plan {
            unsupported: Some(Unsupported::Persistence),
            transport: transport_for(caps),
            ..Plan::default()
        };
    }
    let mut degraded = Vec::new();
    if c.desired == D::Running && caps.console == ConsoleKind::None {
        degraded.push(Degraded::NoConsole);
    }
    let snapshots = caps.snapshots;
    let mut actions = Vec::new();
    if workspace && snapshot {
        actions.push(DeleteSnapshot);
    }
    let final_state = match c.desired {
        D::Running => {
            // Resumed before the suspend had ended, whose reports the core refuses since: end it
            // here, then start on a new machine. The old one is stopping and cannot be kept.
            // Without a machine, `Terminate` still tells the core that nothing holds the seat.
            let stopping = c.state == S::Suspending;
            if stopping {
                if machine {
                    actions.push(Shutdown);
                    if workspace {
                        actions.push(Detach);
                    }
                }
                actions.push(Terminate);
            }
            if c.state != S::Ready {
                if !machine || stopping {
                    actions.push(Claim);
                }
                if !workspace {
                    actions.push(CreateWorkspace);
                }
                actions.push(Attach);
            }
            actions.push(BringUp);
            if !workspace && snapshot {
                actions.push(DeleteSnapshot);
            }
            S::Ready
        }
        D::Suspended | D::Cold | D::Finished => {
            if machine {
                actions.push(Shutdown);
                if workspace {
                    actions.push(Detach);
                }
                actions.push(Terminate);
            }
            let tier = snapshots && c.desired != D::Suspended;
            if tier && workspace {
                actions.extend([Snapshot, DeleteWorkspace]);
            }
            if !snapshots && c.desired == D::Cold {
                degraded.push(Degraded::ColdNotOffered);
            }
            if !snapshots && c.desired == D::Finished && workspace {
                degraded.push(Degraded::RetainedWorkspace);
            }
            match c.desired {
                D::Finished => S::Terminated,
                D::Cold if snapshots => resting_state(false, workspace || snapshot),
                _ => resting_state(workspace, snapshot),
            }
        }
        D::Purged => {
            if machine {
                actions.push(Terminate);
            }
            if workspace {
                actions.push(DeleteWorkspace);
            }
            if snapshot && !workspace {
                actions.push(DeleteSnapshot);
            }
            S::Terminated
        }
    };
    if actions.is_empty() {
        actions.push(Observe);
    }
    Plan {
        actions,
        final_state: Some(final_state),
        degraded,
        unsupported: None,
        transport: transport_for(caps),
    }
}
