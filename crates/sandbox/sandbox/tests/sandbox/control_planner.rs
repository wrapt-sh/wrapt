#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_sandbox::control::planner::{Action::*, plan};
use wrapt_threads_api::{SandboxDesiredState as D, SandboxState as S, internal::*};

use crate::fixtures;

#[test]
fn every_d8_row_and_snapshot_retirement() {
    let cases = [
        (
            D::Running,
            S::Pending,
            false,
            false,
            false,
            vec![Claim, CreateWorkspace, Attach, BringUp],
            S::Ready,
        ),
        (
            D::Running,
            S::Failed,
            false,
            false,
            false,
            vec![Claim, CreateWorkspace, Attach, BringUp],
            S::Ready,
        ),
        (
            D::Running,
            S::Claiming,
            false,
            false,
            false,
            vec![Claim, CreateWorkspace, Attach, BringUp],
            S::Ready,
        ),
        (
            D::Running,
            S::SuspendedHot,
            false,
            true,
            false,
            vec![Claim, Attach, BringUp],
            S::Ready,
        ),
        (
            D::Running,
            S::SuspendedCold,
            false,
            false,
            true,
            vec![Claim, CreateWorkspace, Attach, BringUp, DeleteSnapshot],
            S::Ready,
        ),
        (
            D::Running,
            S::Attaching,
            true,
            false,
            false,
            vec![CreateWorkspace, Attach, BringUp],
            S::Ready,
        ),
        (
            D::Running,
            S::Booting,
            true,
            true,
            false,
            vec![Attach, BringUp],
            S::Ready,
        ),
        (
            D::Running,
            S::Resuming,
            true,
            true,
            false,
            vec![Attach, BringUp],
            S::Ready,
        ),
        // A resume that arrived before the suspend had ended: the suspend is finished first.
        (
            D::Running,
            S::Suspending,
            true,
            true,
            false,
            vec![Shutdown, Detach, Terminate, Claim, Attach, BringUp],
            S::Ready,
        ),
        (
            D::Running,
            S::Suspending,
            false,
            true,
            false,
            vec![Terminate, Claim, Attach, BringUp],
            S::Ready,
        ),
        (
            D::Suspended,
            S::Ready,
            true,
            true,
            false,
            vec![Shutdown, Detach, Terminate],
            S::SuspendedHot,
        ),
        (
            D::Suspended,
            S::Suspending,
            true,
            true,
            false,
            vec![Shutdown, Detach, Terminate],
            S::SuspendedHot,
        ),
        (
            D::Suspended,
            S::Pending,
            false,
            true,
            false,
            vec![Observe],
            S::SuspendedHot,
        ),
        (
            D::Suspended,
            S::Pending,
            false,
            false,
            true,
            vec![Observe],
            S::SuspendedCold,
        ),
        (
            D::Suspended,
            S::Pending,
            false,
            false,
            false,
            vec![Observe],
            S::Terminated,
        ),
        (
            D::Cold,
            S::Ready,
            true,
            true,
            false,
            vec![Shutdown, Detach, Terminate, Snapshot, DeleteWorkspace],
            S::SuspendedCold,
        ),
        (
            D::Cold,
            S::SuspendedHot,
            false,
            true,
            false,
            vec![Snapshot, DeleteWorkspace],
            S::SuspendedCold,
        ),
        (
            D::Finished,
            S::Ready,
            true,
            true,
            false,
            vec![Shutdown, Detach, Terminate, Snapshot, DeleteWorkspace],
            S::Terminated,
        ),
        (
            D::Finished,
            S::SuspendedCold,
            false,
            false,
            true,
            vec![Observe],
            S::Terminated,
        ),
        (
            D::Purged,
            S::Ready,
            true,
            true,
            true,
            vec![DeleteSnapshot, Terminate, DeleteWorkspace],
            S::Terminated,
        ),
        (
            D::Cold,
            S::Ready,
            true,
            true,
            true,
            vec![
                DeleteSnapshot,
                Shutdown,
                Detach,
                Terminate,
                Snapshot,
                DeleteWorkspace,
            ],
            S::SuspendedCold,
        ),
        (
            D::Running,
            S::Ready,
            true,
            true,
            true,
            vec![DeleteSnapshot, BringUp],
            S::Ready,
        ),
    ];
    for (desired, state, machine, workspace, snapshot, expected, end) in cases {
        let mut c = fixtures::command();
        c.desired = desired;
        c.state = state;
        c.machine = machine.then(fixtures::machine_info);
        c.workspace_ref = workspace.then(|| "harness-ws-example".into());
        c.snapshot_ref = snapshot.then(|| "harness-snap-example".into());
        let p = plan(&c);
        assert_eq!(
            p.actions, expected,
            "{desired:?} {state:?} {machine} {workspace} {snapshot}"
        );
        assert_eq!(p.final_state, Some(end));
    }
}

#[test]
fn stale_inconsistent_and_unknown_states_do_not_transition() {
    let mut c = fixtures::command();
    c.generation = 0;
    assert!(plan(&c).actions.is_empty());
    c.generation = 2;
    c.state = S::Ready;
    assert!(plan(&c).actions.is_empty());
    let mut wire = serde_json::to_value(c).unwrap();
    wire["state"] = "future_state".into();
    assert!(serde_json::from_value::<SandboxCommand>(wire).is_err());
}

#[test]
fn all_typed_inputs_are_total_and_purge_never_snapshots() {
    for desired in D::ALL {
        for state in S::ALL {
            for mask in 0..8 {
                let mut c = fixtures::command();
                c.desired = *desired;
                c.state = *state;
                c.machine = (mask & 1 != 0).then(fixtures::machine_info);
                c.workspace_ref = (mask & 2 != 0).then(|| "harness-ws-example".into());
                c.snapshot_ref = (mask & 4 != 0).then(|| "harness-snap-example".into());
                let p = plan(&c);
                if *desired == D::Purged {
                    assert!(!p.actions.contains(&Snapshot));
                }
                if let Some(index) = p.actions.iter().position(|a| *a == Snapshot)
                    && c.snapshot_ref.is_some()
                {
                    assert!(p.actions[..index].contains(&DeleteSnapshot));
                }
            }
        }
    }
}

// OS4a: capability-aware planning (ADR-0117 section 1, "Planner rules for missing features").
mod capabilities {
    use super::*;
    use wrapt_sandbox::control::planner::{Degraded, Unsupported, plan_for};
    use wrapt_sandbox::provider::{Capabilities, ConsoleKind, Persistence};

    fn snapshotless() -> Capabilities {
        Capabilities {
            snapshots: false,
            persistence: Persistence::Directory,
            ..Capabilities::default()
        }
    }

    fn command(
        desired: D,
        state: S,
        machine: bool,
        workspace: bool,
        snapshot: bool,
    ) -> SandboxCommand {
        let mut c = fixtures::command();
        c.desired = desired;
        c.state = state;
        c.machine = machine.then(fixtures::machine_info);
        c.workspace_ref = workspace.then(|| "harness-ws-example".into());
        c.snapshot_ref = snapshot.then(|| "harness-snap-example".into());
        c
    }

    #[test]
    fn full_capabilities_plan_exactly_like_the_wrapper() {
        let full = Capabilities::default();
        for desired in D::ALL {
            for state in S::ALL {
                for mask in 0..8 {
                    let c = command(
                        *desired,
                        *state,
                        mask & 1 != 0,
                        mask & 2 != 0,
                        mask & 4 != 0,
                    );
                    let p = plan_for(&c, &full);
                    assert_eq!(p.actions, plan(&c).actions);
                    assert_eq!(p.final_state, plan(&c).final_state);
                    assert!(p.degraded.is_empty(), "{desired:?} {state:?} {mask}");
                    assert_eq!(p.unsupported, None);
                }
            }
        }
    }

    #[test]
    fn cold_is_not_offered_without_snapshots_and_carries_the_typed_reason() {
        let caps = snapshotless();
        let p = plan_for(&command(D::Cold, S::Ready, true, true, false), &caps);
        assert_eq!(p.actions, vec![Shutdown, Detach, Terminate]);
        assert_eq!(p.final_state, Some(S::SuspendedHot));
        assert_eq!(p.degraded, vec![Degraded::ColdNotOffered]);
        assert_eq!(
            p.report_unsupported(),
            Some(wrapt_threads_api::internal::UnsupportedFeature::Snapshots)
        );
        let p = plan_for(
            &command(D::Cold, S::SuspendedHot, false, true, false),
            &caps,
        );
        assert_eq!(p.actions, vec![Observe]);
        assert_eq!(p.final_state, Some(S::SuspendedHot));
        assert_eq!(p.degraded, vec![Degraded::ColdNotOffered]);
        // With snapshots the same command tiers as before.
        let p = plan_for(
            &command(D::Cold, S::SuspendedHot, false, true, false),
            &Capabilities::default(),
        );
        assert_eq!(p.actions, vec![Snapshot, DeleteWorkspace]);
        assert_eq!(p.report_unsupported(), None);
    }

    #[test]
    fn finish_keeps_a_retained_workspace_without_snapshots() {
        let caps = snapshotless();
        let p = plan_for(&command(D::Finished, S::Ready, true, true, false), &caps);
        assert_eq!(p.actions, vec![Shutdown, Detach, Terminate]);
        assert_eq!(p.final_state, Some(S::Terminated));
        assert_eq!(p.degraded, vec![Degraded::RetainedWorkspace]);
        let p = plan_for(
            &command(D::Finished, S::SuspendedHot, false, true, false),
            &caps,
        );
        assert_eq!(p.actions, vec![Observe]);
        assert_eq!(p.final_state, Some(S::Terminated));
        // With snapshots Finish snapshots and deletes the workspace, as today.
        let p = plan_for(
            &command(D::Finished, S::SuspendedHot, false, true, false),
            &Capabilities::default(),
        );
        assert_eq!(p.actions, vec![Snapshot, DeleteWorkspace]);
        assert!(p.degraded.is_empty());
    }

    #[test]
    fn purge_deletes_the_retained_workspace() {
        let caps = snapshotless();
        let p = plan_for(
            &command(D::Purged, S::Terminated, false, true, false),
            &caps,
        );
        assert_eq!(p.actions, vec![DeleteWorkspace]);
        assert_eq!(p.final_state, Some(S::Terminated));
        let p = plan_for(&command(D::Purged, S::Ready, true, true, false), &caps);
        assert_eq!(p.actions, vec![Terminate, DeleteWorkspace]);
    }

    #[test]
    fn reopen_plans_running_on_a_terminated_sandbox_only_with_a_workspace() {
        for caps in [Capabilities::default(), snapshotless()] {
            let p = plan_for(
                &command(D::Running, S::Terminated, false, true, false),
                &caps,
            );
            assert_eq!(p.actions, vec![Claim, Attach, BringUp]);
            assert_eq!(p.final_state, Some(S::Ready));
            let p = plan_for(
                &command(D::Running, S::Terminated, false, false, false),
                &caps,
            );
            assert!(p.actions.is_empty());
            assert_eq!(p.final_state, None);
        }
        // The wrapper behaves the same: a snapshot alone is not a kept workspace.
        let c = command(D::Running, S::Terminated, false, true, false);
        assert_eq!(plan(&c).actions, vec![Claim, Attach, BringUp]);
        let c = command(D::Running, S::Terminated, false, false, true);
        assert!(plan(&c).actions.is_empty());
    }

    #[test]
    fn no_console_is_a_note_not_a_change_to_the_running_plan() {
        let caps = Capabilities {
            console: ConsoleKind::None,
            ..Capabilities::default()
        };
        let c = command(D::Running, S::Pending, false, false, false);
        let p = plan_for(&c, &caps);
        assert_eq!(p.actions, plan(&c).actions);
        assert_eq!(p.final_state, Some(S::Ready));
        assert_eq!(p.degraded, vec![Degraded::NoConsole]);
        assert_eq!(p.unsupported, None);
        // Suspend and the rest are untouched.
        let c = command(D::Suspended, S::Ready, true, true, false);
        let p = plan_for(&c, &caps);
        assert_eq!(p.actions, plan(&c).actions);
        assert_eq!(p.unsupported, None);
    }

    #[test]
    fn no_persistence_refuses_suspend_and_resume_with_a_typed_reason() {
        let caps = Capabilities {
            persistence: Persistence::None,
            ..Capabilities::default()
        };
        for c in [
            command(D::Suspended, S::Ready, true, true, false),
            command(D::Cold, S::Ready, true, true, false),
            command(D::Running, S::SuspendedHot, false, true, false),
            command(D::Running, S::SuspendedCold, false, false, true),
        ] {
            let p = plan_for(&c, &caps);
            assert!(p.actions.is_empty(), "{:?} {:?}", c.desired, c.state);
            assert_eq!(p.final_state, None);
            assert_eq!(p.unsupported, Some(Unsupported::Persistence));
        }
        // A first start and a finish are not suspend or resume.
        let p = plan_for(&command(D::Running, S::Pending, false, false, false), &caps);
        assert_eq!(p.final_state, Some(S::Ready));
        assert_eq!(p.unsupported, None);
        let p = plan_for(&command(D::Finished, S::Ready, true, false, false), &caps);
        assert_eq!(p.unsupported, None);
        assert_eq!(p.final_state, Some(S::Terminated));
    }

    #[test]
    fn capability_plans_are_total_and_never_snapshot_without_snapshots() {
        let caps = snapshotless();
        for desired in D::ALL {
            for state in S::ALL {
                for mask in 0..8 {
                    let c = command(
                        *desired,
                        *state,
                        mask & 1 != 0,
                        mask & 2 != 0,
                        mask & 4 != 0,
                    );
                    let p = plan_for(&c, &caps);
                    assert!(
                        !p.actions.contains(&Snapshot),
                        "{desired:?} {state:?} {mask}"
                    );
                    if *desired == D::Finished {
                        assert!(
                            !p.actions.contains(&DeleteWorkspace),
                            "finish keeps the workspace: {state:?} {mask}"
                        );
                    }
                }
            }
        }
    }
}

// OS4c: the transport follows `guest_transport` and never changes the plan's actions.
mod transport {
    use super::*;
    use wrapt_sandbox::control::planner::{plan_for, transport_for};
    use wrapt_sandbox::provider::{Capabilities, GuestTransport};

    fn caps(guest_transport: GuestTransport) -> Capabilities {
        Capabilities {
            guest_transport,
            ..Capabilities::default()
        }
    }

    #[test]
    fn transport_for_follows_guest_transport() {
        for (declared, expected) in [
            (GuestTransport::Exec, GuestTransport::Exec),
            (GuestTransport::DialOut, GuestTransport::DialOut),
        ] {
            assert_eq!(transport_for(&caps(declared)), expected);
            let c = fixtures::command();
            assert_eq!(plan_for(&c, &caps(declared)).transport, expected);
        }
        assert_eq!(plan(&fixtures::command()).transport, GuestTransport::Exec);
    }

    #[test]
    fn the_transport_changes_nothing_else_in_any_plan() {
        for desired in D::ALL {
            for state in S::ALL {
                for mask in 0..8 {
                    let mut c = fixtures::command();
                    c.desired = *desired;
                    c.state = *state;
                    c.generation = 1;
                    c.machine = (mask & 1 != 0).then(fixtures::machine_info);
                    c.workspace_ref = (mask & 2 != 0).then(|| "ws-1".into());
                    c.snapshot_ref = (mask & 4 != 0).then(|| "snap-1".into());
                    let exec = plan_for(&c, &caps(GuestTransport::Exec));
                    let dial = plan_for(&c, &caps(GuestTransport::DialOut));
                    assert_eq!(dial.actions, exec.actions, "{desired:?} {state:?} {mask}");
                    assert_eq!(dial.final_state, exec.final_state);
                    assert_eq!(dial.degraded, exec.degraded);
                    assert_eq!(dial.unsupported, exec.unsupported);
                    assert_eq!(exec.transport, GuestTransport::Exec);
                    assert_eq!(dial.transport, GuestTransport::DialOut);
                }
            }
        }
    }
}
